//! One-click ffmpeg download for PCs that don't have it. Uses the curl.exe, certutil.exe and tar.exe
//! that ship with Windows 10/11. The file is checked against the checksum its publisher posts.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

const ZIP_URL: &str = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Working(String),
    Done,
    Failed(String),
}

pub type Shared = Arc<Mutex<State>>;

pub fn new() -> Shared {
    Arc::new(Mutex::new(State::Idle))
}

/// Where the downloaded ffmpeg.exe is kept (found automatically by `find_ffmpeg`).
pub fn dir() -> PathBuf {
    crate::config::config_dir().join("ffmpeg")
}

pub fn start(state: &Shared) {
    {
        let mut s = state.lock().unwrap();
        if matches!(*s, State::Working(_)) {
            return;
        }
        *s = State::Working("Starting…".into());
    }
    let state = state.clone();
    std::thread::spawn(move || {
        let r = run(&state);
        *state.lock().unwrap() = match r {
            Ok(()) => {
                crate::health::tag("INSTALL", "ffmpeg installed");
                State::Done
            }
            Err(e) => {
                crate::health::tag("INSTALL", &format!("ffmpeg install failed: {e}"));
                State::Failed(e)
            }
        };
    });
}

fn step(state: &Shared, text: &str) {
    crate::health::tag("INSTALL", text);
    *state.lock().unwrap() = State::Working(text.to_string());
}

fn run_cmd(cmd: &mut Command, what: &str) -> Result<Vec<u8>, String> {
    let out = crate::update::quiet(cmd).output().map_err(|e| format!("{what}: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("{what} failed ({})", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn run(state: &Shared) -> Result<(), String> {
    let dir = dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create the folder: {e}"))?;
    let zip = dir.join("ffmpeg.zip");
    let unpack = dir.join("unpack");
    let _ = std::fs::remove_dir_all(&unpack);

    step(state, "Downloading ffmpeg (about 120 MB)…");
    // A failed or cut-off download leaves no half file behind.
    let r = run_cmd(
        Command::new("curl.exe").args(["-fsSL", "--retry", "2", "--max-time", "1800", "-A", "Lightcast-installer", "-o"]).arg(&zip).arg(ZIP_URL),
        "download",
    );
    if r.is_err() {
        let _ = std::fs::remove_file(&zip);
    }
    r?;

    step(state, "Checking the download…");
    let want = run_cmd(Command::new("curl.exe").args(["-fsSL", "--max-time", "30", "-A", "Lightcast-installer", &format!("{ZIP_URL}.sha256")]), "checksum download")
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&zip);
        })?;
    let want = String::from_utf8_lossy(&want).split_whitespace().next().unwrap_or("").to_lowercase();
    if want.len() != 64 {
        let _ = std::fs::remove_file(&zip);
        return Err("could not read the published checksum".into());
    }
    if crate::update::sha256_of(&zip)? != want {
        let _ = std::fs::remove_file(&zip);
        return Err("the download did not match its checksum, so it was not installed".into());
    }

    step(state, "Unpacking…");
    std::fs::create_dir_all(&unpack).map_err(|e| e.to_string())?;
    let placed = run_cmd(Command::new("tar.exe").arg("-xf").arg(&zip).arg("-C").arg(&unpack), "unpack").and_then(|_| {
        let exe = find_exe(&unpack, 0).ok_or("ffmpeg.exe was not inside the download")?;
        std::fs::copy(&exe, dir.join("ffmpeg.exe")).map_err(|e| format!("cannot save ffmpeg.exe: {e}"))
    });
    let _ = std::fs::remove_dir_all(&unpack);
    let _ = std::fs::remove_file(&zip);
    placed?;

    run_cmd(Command::new(dir.join("ffmpeg.exe")).arg("-version"), "test run")?;
    Ok(())
}

fn find_exe(dir: &std::path::Path, depth: u32) -> Option<PathBuf> {
    if depth > 4 {
        return None;
    }
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_exe(&p, depth + 1) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("ffmpeg.exe")) {
            return Some(p);
        }
    }
    None
}
