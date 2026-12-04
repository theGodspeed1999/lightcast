//! Tiny health log: one text file, one line every 10 seconds (CPU, memory, frames), plus a note
//! when the program panics, hits a native crash, or the last run ended without a clean exit.
//! No personal data is written (no paths, names or stream keys). Kept to about 512 KB by rotating
//! at start-up.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_BYTES: u64 = 512 * 1024;
static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
static LAST_SAMPLE: Mutex<String> = Mutex::new(String::new());
static ONCE: Mutex<Vec<String>> = Mutex::new(Vec::new());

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

/// Seconds since 1970 of a log line's "YYYY-MM-DD HH:MM:SSZ" stamp.
fn parse_stamp(line: &str) -> Option<u64> {
    let s = line.get(..20)?;
    if !s.ends_with('Z') {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    // Days since 1970-01-01 from a civil date (the inverse of `stamp`).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + h * 3600 + mi * 60 + se).ok()
}

/// When Windows last started, in seconds since 1970.
fn boot_time() -> Option<u64> {
    #[cfg(windows)]
    {
        let up = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } / 1000;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        return Some(now.saturating_sub(up));
    }
    #[allow(unreachable_code)]
    None
}

/// Opens the log for writing without a START line.
fn attach() {
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path()) {
        *FILE.lock().unwrap() = Some(f);
    }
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
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let previous_clean = text.lines().rev().find(|l| l.contains(" START ") || l.contains(" EXIT ")).map(|l| l.contains(" EXIT ")).unwrap_or(true);
    attach();
    if !previous_clean {
        // A run cut short by Windows shutting down or restarting is not a crash: its last line is
        // older than this start of Windows.
        let last = text.lines().rev().find_map(parse_stamp);
        let booted = boot_time();
        if matches!((last, booted), (Some(l), Some(b)) if l < b) {
            write_line("NOTE previous run was still open when the PC shut down or restarted (not a crash)");
        } else {
            write_line("NOTE previous run ended without a clean exit (crash, freeze, or closed from Task Manager)");
        }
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

fn sample(cpu: f32, app: f32, mem_mb: f32, fps: f32, render_ms: f32, late: u64, lagged: u64, dropped: u64, rec: bool, live: bool) {
    let line = format!(
        "cpu={cpu:.0}% app={app:.0}% mem={mem_mb:.0}MB fps={fps:.1} render={render_ms:.1}ms late={late} lagged={lagged} dropped={dropped}{}{}",
        if rec { " REC" } else { "" },
        if live { " LIVE" } else { "" }
    );
    if let Ok(mut s) = LAST_SAMPLE.lock() {
        *s = line.clone();
    }
    write_line(&line);
}

/// This program's own CPU time so far, in 100 ns units.
fn process_time() -> u64 {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.is_ok() {
            let v = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
            return v(k) + v(u);
        }
    }
    0
}

/// Writes a usage line every 10 seconds from its own thread, so the log keeps going while the
/// window is minimised or stuck. `cpu` is the whole PC, `app` is this program (both as % of the PC).
pub fn start_sampler(video: std::sync::Arc<crate::video::VideoState>, outputs: std::sync::Arc<crate::output::Outputs>) {
    let _ = std::thread::Builder::new().name("health".into()).spawn(move || {
        use std::sync::atomic::Ordering::Relaxed;
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;
        let mut meter = crate::hotkeys::CpuMeter::new();
        meter.sample();
        let (mut last_proc, mut last_t) = (process_time(), std::time::Instant::now());
        loop {
            std::thread::sleep(std::time::Duration::from_secs(10));
            meter.sample();
            let (p, t) = (process_time(), std::time::Instant::now());
            let secs = t.duration_since(last_t).as_secs_f32().max(0.001);
            let app = (p.saturating_sub(last_proc) as f32 / 1e7) / secs / cores * 100.0;
            (last_proc, last_t) = (p, t);
            let st = outputs.status();
            sample(
                meter.percent,
                app,
                crate::hotkeys::memory_mb(),
                video.fps_x100.load(Relaxed) as f32 / 100.0,
                video.render_us.load(Relaxed) as f32 / 1000.0,
                video.late.load(Relaxed),
                st.lagged,
                st.dropped,
                st.recording.is_some(),
                st.streaming.is_some(),
            );
        }
    });
}

pub fn note(text: &str) {
    write_line(&scrub(&format!("NOTE {text}")));
}

/// A line with its own tag (CLICK, ERROR, SYS, DEPENDENCY, ...), so a log can be searched by kind.
pub fn tag(tag: &str, text: &str) {
    write_line(&scrub(&format!("{tag} {}", text.replace(['\r', '\n'], " "))));
}

/// Like `note`, but only the first time this exact text is seen.
pub fn note_once(text: &str) {
    {
        let mut seen = ONCE.lock().unwrap();
        if seen.iter().any(|t| t == text) {
            return;
        }
        seen.push(text.to_string());
    }
    note(text);
}

/// A button, menu item or box the person clicked.
pub fn click(kind: &str, label: &str) {
    let label: String = label.replace(['\r', '\n'], " ").chars().take(60).collect();
    tag("CLICK", &format!("{kind} \"{label}\""));
}

fn run_text(cmd: &mut std::process::Command) -> Option<String> {
    let out = crate::update::quiet(cmd).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        || std::path::Path::new(&format!(r"C:\Windows\System32\{name}")).is_file()
}

/// Writes what this PC is like and which helper programs are present. Runs once at start-up;
/// the slower lookups happen on a background thread so start-up is not delayed.
pub fn log_system(gpu: Option<String>, ffmpeg: Option<PathBuf>) {
    let cpu = std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default();
    #[cfg(windows)]
    let (total, free) = {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() { (ms.ullTotalPhys / 1048576, ms.ullAvailPhys / 1048576) } else { (0, 0) }
    };
    #[cfg(not(windows))]
    let (total, free) = (0u64, 0u64);
    tag("SYS", &format!("cpu=\"{cpu}\" arch={} ram_total_mb={total} ram_free_mb={free}", std::env::var("PROCESSOR_ARCHITECTURE").unwrap_or_default()));
    match gpu {
        Some(g) => tag("SYS", &format!("graphics={g}")),
        None => tag("SYS", "graphics=unknown (no wgpu adapter info)"),
    }
    let mons: Vec<String> = crate::capture::monitors().iter().map(|m| format!("{}x{}{}", m.w, m.h, if m.primary { " primary" } else { "" })).collect();
    tag("SYS", &format!("monitors={}", mons.join(", ")));
    std::thread::spawn(move || {
        if let Some(v) = run_text(std::process::Command::new("cmd").args(["/c", "ver"])) {
            tag("SYS", &format!("os=\"{v}\""));
        }
        tag("SYS", &format!("curl={} certutil={} tar={}", on_path("curl.exe"), on_path("certutil.exe"), on_path("tar.exe")));
        match ffmpeg {
            Some(p) => {
                let v = run_text(std::process::Command::new(&p).arg("-version")).and_then(|t| t.lines().next().map(str::to_string)).unwrap_or_else(|| "did not run".into());
                tag("SYS", &format!("ffmpeg={} version=\"{v}\"", p.display()));
            }
            None => tag("DEPENDENCY", "ffmpeg is missing: recording and streaming cannot work until it is installed (Help > Install ffmpeg)"),
        }
    });
}

/// What a problem report should carry besides the usage lines: this PC's details and anything
/// that went wrong in the latest session.
pub fn report_extract() -> (String, String) {
    let t = std::fs::read_to_string(log_path()).unwrap_or_default();
    let lines: Vec<&str> = t.lines().collect();
    let start = lines.iter().rposition(|l| l.contains(" START ")).unwrap_or(0);
    let strip = |l: &&str| l.get(20..).unwrap_or(l).to_string();
    let sys: Vec<String> = lines[start..].iter().filter(|l| l.contains(" SYS ") || l.contains(" DEPENDENCY ")).map(strip).collect();
    let bad: Vec<String> = lines[start..]
        .iter()
        .filter(|l| ["ERROR ", "PANIC ", "CRASH ", "STATUS ", "SOURCE ", "INSTALL ", "NOTE "].iter().any(|k| l.contains(&format!(" {k}"))))
        .rev()
        .take(12)
        .map(strip)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (sys.join("
"), bad.join("
"))
}

/// One line in the log from a copy that is not going to run (the log is not opened by `init`, so
/// no START line is written and the next real start does not see an unclean exit).
pub fn note_standalone(text: &str) {
    attach();
    note(text);
}

/// For runs without a window (--self-update, --install-version): their notes go in the log, but no
/// START/EXIT lines, which would hide whether a window running at the same time closed cleanly.
pub fn attach_quietly() {
    attach();
}

pub fn clean_exit() {
    write_line("EXIT clean");
}

/// Runs when Windows shuts down, restarts or signs out: the program is then ended without its
/// window closing, so without this the next start reports a crash and a recording may be cut.
static ON_SESSION_END: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);
#[cfg(windows)]
static SESSION_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Watches for Windows ending the session, from a hidden window on its own thread (only top-level
/// windows are told). `on_end` gets a few seconds to finish files before Windows ends the program.
pub fn watch_session_end(on_end: impl Fn() + Send + 'static) {
    *ON_SESSION_END.lock().unwrap() = Some(Box::new(on_end));
    #[cfg(windows)]
    let _ = std::thread::Builder::new().name("session".into()).spawn(|| unsafe {
        use windows::core::w;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;
        let Ok(module) = GetModuleHandleW(None) else { return };
        let class = WNDCLASSW { lpfnWndProc: Some(session_proc), hInstance: module.into(), lpszClassName: w!("Lightcast.SessionWatch"), ..Default::default() };
        RegisterClassW(&class);
        let Ok(hwnd) = CreateWindowExW(Default::default(), w!("Lightcast.SessionWatch"), w!(""), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(module.into()), None) else {
            return;
        };
        SESSION_WINDOW.store(hwnd.0 as isize, std::sync::atomic::Ordering::Release);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

#[cfg(windows)]
unsafe extern "system" fn session_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wp: windows::Win32::Foundation::WPARAM,
    lp: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_ENDSESSION, WM_QUERYENDSESSION};
    match msg {
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                write_line("EXIT Windows is shutting down, restarting or signing out");
                if let Some(f) = ON_SESSION_END.lock().unwrap().as_ref() {
                    f();
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The last `n` lines of the log, for the problem report.
pub fn tail(n: usize) -> String {
    let t = std::fs::read_to_string(log_path()).unwrap_or_default();
    let lines: Vec<&str> = t.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_back_its_own_time_stamps() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let line = format!("{} START v1", super::stamp());
        let back = super::parse_stamp(&line).unwrap();
        assert!(back.abs_diff(now) <= 1, "{back} vs {now}");
        assert_eq!(super::parse_stamp("2024-02-29 12:00:00Z NOTE x"), Some(1709208000));
        assert_eq!(super::parse_stamp("not a stamp at all here"), None);
    }

    /// Sends the hidden window the message Windows sends at shutdown and checks the program reacts.
    #[cfg(windows)]
    #[test]
    fn reacts_when_windows_shuts_down() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_ENDSESSION, WM_QUERYENDSESSION};
        let hit = Arc::new(AtomicBool::new(false));
        let h = hit.clone();
        super::watch_session_end(move || h.store(true, Ordering::SeqCst));
        let start = std::time::Instant::now();
        let mut hwnd = 0;
        while hwnd == 0 && start.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            hwnd = super::SESSION_WINDOW.load(Ordering::Acquire);
        }
        assert_ne!(hwnd, 0, "hidden window was created");
        let hwnd = HWND(hwnd as *mut _);
        unsafe {
            assert_eq!(SendMessageW(hwnd, WM_QUERYENDSESSION, Some(WPARAM(0)), Some(LPARAM(0))).0, 1, "may end");
            SendMessageW(hwnd, WM_ENDSESSION, Some(WPARAM(0)), Some(LPARAM(0)));
            assert!(!hit.load(Ordering::SeqCst), "a cancelled shutdown does nothing");
            SendMessageW(hwnd, WM_ENDSESSION, Some(WPARAM(1)), Some(LPARAM(0)));
        }
        assert!(hit.load(Ordering::SeqCst), "shutdown ran the clean-up");
    }
}
