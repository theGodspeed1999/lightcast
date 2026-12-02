//! Tiny health log: one text file, one line every 10 seconds (CPU, memory, frames), plus a note
//! when the program panics, hits a native crash, or the last run ended without a clean exit.
//! No personal data is written (no paths, names or stream keys). Kept to ~200 KB by rotation.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_BYTES: u64 = 200 * 1024;
static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
static LAST_SAMPLE: Mutex<String> = Mutex::new(String::new());

pub fn log_path() -> PathBuf {
    crate::config::config_dir().join("health.log")
}

fn stamp() -> String {
    // Seconds since the program started are enough to read a log; the date helps across runs.
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    let days = secs / 86400;
    // Civil date from days since 1970-01-01 (UTC).
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if mo <= 2 { 1 } else { 0 };
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}Z")
}

fn write_line(line: &str) {
    if let Ok(mut g) = FILE.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{} {}", stamp(), line);
            let _ = f.flush();
        }
    }
}

/// Removes the user's name from any text before it goes in the log.
fn scrub(s: &str) -> String {
    let mut out = s.to_string();
    for var in ["USERPROFILE", "USERNAME"] {
        if let Ok(v) = std::env::var(var) {
            if v.len() > 2 {
                out = out.replace(&v, "<user>");
            }
        }
    }
    out
}

fn system_line() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO};
        let mut si = SYSTEM_INFO::default();
        unsafe { GetSystemInfo(&mut si) };
        let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let ram = if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() { ms.ullTotalPhys / 1048576 } else { 0 };
        return format!("cores={} ram_mb={}", si.dwNumberOfProcessors, ram);
    }
    #[allow(unreachable_code)]
    String::new()
}

/// Call first thing in main(): opens the log, notes an unclean previous exit, installs crash hooks.
pub fn init() {
    let path = log_path();
    let _ = std::fs::create_dir_all(crate::config::config_dir());
    if std::fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(&path, path.with_extension("old"));
    }
    let previous_clean = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| t.lines().rev().find(|l| l.contains(" START ") || l.contains(" EXIT ")).map(|l| l.contains(" EXIT ")))
        .unwrap_or(true);
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        *FILE.lock().unwrap() = Some(f);
    }
    if !previous_clean {
        write_line("NOTE previous run ended without a clean exit (crash, freeze, kill or power loss)");
    }
    write_line(&format!("START v{VERSION} {}", system_line()));

    let old = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let last = LAST_SAMPLE.lock().map(|s| s.clone()).unwrap_or_default();
        write_line(&scrub(&format!("PANIC thread={thread} at {place}: {msg} | last: {last}")));
        old(info);
    }));
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter;
        SetUnhandledExceptionFilter(Some(native_crash));
    }
}

#[cfg(windows)]
unsafe extern "system" fn native_crash(info: *const windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    let (code, addr) = if info.is_null() || (*info).ExceptionRecord.is_null() {
        (0, 0)
    } else {
        let r = &*(*info).ExceptionRecord;
        (r.ExceptionCode.0 as u32, r.ExceptionAddress as usize)
    };
    let last = LAST_SAMPLE.lock().map(|s| s.clone()).unwrap_or_default();
    write_line(&format!("CRASH native exception code=0x{code:08x} addr=0x{addr:x} | last: {last}"));
    0 // EXCEPTION_CONTINUE_SEARCH: let Windows finish the normal crash handling
}

/// One line of usage numbers. Called by the window every 10 seconds.
pub fn sample(cpu: f32, mem_mb: f32, fps: f32, render_ms: f32, late: u64, lagged: u64, dropped: u64, rec: bool, live: bool) {
    let line = format!(
        "cpu={cpu:.0}% mem={mem_mb:.0}MB fps={fps:.1} render={render_ms:.1}ms late={late} lagged={lagged} dropped={dropped}{}{}",
        if rec { " REC" } else { "" },
        if live { " LIVE" } else { "" }
    );
    if let Ok(mut s) = LAST_SAMPLE.lock() {
        *s = line.clone();
    }
    write_line(&line);
}

pub fn note(text: &str) {
    write_line(&scrub(&format!("NOTE {text}")));
}

pub fn clean_exit() {
    write_line("EXIT clean");
}

/// The last `n` lines of the log, for the problem report.
pub fn tail(n: usize) -> String {
    let t = std::fs::read_to_string(log_path()).unwrap_or_default();
    let lines: Vec<&str> = t.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}
