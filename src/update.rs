//! Update check and one-click update from GitHub Releases. Uses the `curl.exe` and `certutil.exe`
//! that ship with Windows 10/11, so no extra libraries are added to the program.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

pub const REPO: &str = "theGodspeed1999/lightcast";
const ASSET: &str = "lightcast.exe";

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    Available { version: String, url: String, sha256: String },
    Downloading,
    Restarting,
    Failed(String),
}

pub type Shared = Arc<Mutex<State>>;

pub fn new() -> Shared {
    Arc::new(Mutex::new(State::Idle))
}

pub(crate) fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = quiet(Command::new("curl.exe").args(["-fsSL", "--retry", "2", "--max-time", "600", "-A", "Lightcast-updater"]).args(args))
        .output()
        .map_err(|e| format!("curl.exe not available: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("download failed ({})", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn parse_version(v: &str) -> Vec<u32> {
    v.trim_start_matches(['v', 'V']).split('.').map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)).collect()
}

/// The running version. Debug builds can pretend to be older (LIGHTCAST_FAKE_VERSION) to test updating.
fn local_version() -> String {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("LIGHTCAST_FAKE_VERSION") {
        return v;
    }
    crate::health::VERSION.to_string()
}

/// `lightcast --self-update`: check and install without a window (for testing). Returns what happened.
pub fn headless() -> String {
    match fetch_latest() {
        Ok(State::Available { version, url, sha256 }) => match do_install(&url, &sha256) {
            Ok(()) => format!("updated to {version}"),
            Err(e) => format!("install failed: {e}"),
        },
        Ok(s) => format!("{s:?}"),
        Err(e) => format!("check failed: {e}"),
    }
}

pub fn is_newer(remote: &str, local: &str) -> bool {
    parse_version(remote) > parse_version(local)
}

/// Asks GitHub for the latest release, on a background thread.
pub fn check(state: &Shared) {
    {
        let mut s = state.lock().unwrap();
        if matches!(*s, State::Checking | State::Downloading | State::Restarting) {
            return;
        }
        *s = State::Checking;
    }
    let state = state.clone();
    std::thread::spawn(move || {
        let r = fetch_latest();
        *state.lock().unwrap() = match r {
            Ok(s) => s,
            Err(e) => {
                crate::health::note(&format!("update check failed: {e}"));
                State::Failed(e)
            }
        };
    });
}

fn fetch_latest() -> Result<State, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let body = curl(&["--max-time", "20", "-H", "Accept: application/vnd.github+json", &url])?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().ok_or("no release found")?.to_string();
    if !is_newer(&tag, &local_version()) {
        return Ok(State::UpToDate);
    }
    let asset = v["assets"].as_array().and_then(|a| a.iter().find(|x| x["name"] == ASSET)).ok_or("release has no lightcast.exe")?;
    let url = asset["browser_download_url"].as_str().ok_or("no download link")?.to_string();
    let sha256 = asset["digest"].as_str().unwrap_or("").trim_start_matches("sha256:").to_lowercase();
    Ok(State::Available { version: tag.trim_start_matches(['v', 'V']).to_string(), url, sha256 })
}

pub(crate) fn sha256_of(path: &std::path::Path) -> Result<String, String> {
    let out = quiet(Command::new("certutil.exe").args(["-hashfile"]).arg(path).arg("SHA256")).output().map_err(|e| e.to_string())?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .nth(1)
        .map(|l| l.replace(' ', "").to_lowercase())
        .filter(|l| l.len() == 64)
        .ok_or_else(|| "could not read the file's checksum".to_string())
}

fn exe_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

/// Removes the leftover from the last update. Call at start-up.
pub fn cleanup() {
    if let Ok(exe) = exe_path() {
        let _ = std::fs::remove_file(exe.with_extension("old.exe"));
    }
}

/// Downloads the new program, checks it, swaps it in and starts it. On success the caller closes.
pub fn install(state: &Shared) {
    let (url, sha) = match &*state.lock().unwrap() {
        State::Available { url, sha256, .. } => (url.clone(), sha256.clone()),
        _ => return,
    };
    *state.lock().unwrap() = State::Downloading;
    let state = state.clone();
    std::thread::spawn(move || {
        let r = do_install(&url, &sha);
        *state.lock().unwrap() = match r {
            Ok(()) => State::Restarting,
            Err(e) => {
                crate::health::note(&format!("update install failed: {e}"));
                State::Failed(e)
            }
        };
    });
}

fn do_install(url: &str, sha: &str) -> Result<(), String> {
    if sha.len() != 64 {
        return Err("the release has no checksum, so it was not installed".into());
    }
    let exe = exe_path()?;
    let new = exe.with_extension("new.exe");
    let old = exe.with_extension("old.exe");
    let data = curl(&[url])?;
    std::fs::write(&new, &data).map_err(|e| format!("cannot save update: {e}"))?;
    if sha256_of(&new)? != sha {
        let _ = std::fs::remove_file(&new);
        return Err("downloaded file did not match its checksum; update cancelled".into());
    }
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| format!("cannot replace the program: {e}"))?;
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(format!("cannot place the new program: {e}"));
    }
    crate::health::note("updated, restarting");
    Command::new(&exe).spawn().map_err(|e| format!("updated, but could not restart: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.5"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.1.1"));
    }
}
