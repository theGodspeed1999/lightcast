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
        let next = match r {
            Ok(s) => s,
            Err(e) => {
                crate::health::note(&format!("update check failed: {e}"));
                State::Failed(e)
            }
        };
        let mut g = state.lock().unwrap();
        if !matches!(*g, State::Restarting) {
            *g = next;
        }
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
    let Ok(exe) = exe_path() else { return };
    // The previous program may still be closing for a second or two, so keep trying briefly.
    std::thread::spawn(move || {
        for _ in 0..20 {
            let _ = std::fs::remove_file(exe.with_extension("new.exe"));
            let old = exe.with_extension("old.exe");
            if !old.exists() || std::fs::remove_file(&old).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

fn install_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Programs").join("Lightcast"))
}

/// A copy that was just downloaded (not installed) installs itself: it fetches this version's
/// LightcastSetup.exe from GitHub, checks its checksum, runs it silently (per-user, Start menu entry),
/// starts the installed copy and closes. The downloaded file is then deleted.
pub fn ensure_installed(state: &Shared) {
    if cfg!(debug_assertions) || std::env::var_os("LIGHTCAST_NO_INSTALL").is_some() {
        return;
    }
    let (Ok(exe), Some(dir)) = (exe_path(), install_dir()) else { return };
    let here = exe.parent().map(|p| p.to_string_lossy().to_lowercase());
    if here == Some(dir.to_string_lossy().to_lowercase()) {
        return;
    }
    let state = state.clone();
    std::thread::spawn(move || match install_self(&exe, &dir) {
        Ok(()) => *state.lock().unwrap() = State::Restarting,
        Err(e) => crate::health::note(&format!("could not install: {e}")),
    });
}

fn install_self(exe: &std::path::Path, dir: &std::path::Path) -> Result<(), String> {
    let tag = format!("v{}", crate::health::VERSION);
    let body = curl(&["--max-time", "20", "-H", "Accept: application/vnd.github+json", &format!("https://api.github.com/repos/{REPO}/releases/tags/{tag}")])?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let asset = v["assets"].as_array().and_then(|a| a.iter().find(|x| x["name"] == "LightcastSetup.exe")).ok_or("this release has no installer")?;
    let url = asset["browser_download_url"].as_str().ok_or("no installer link")?;
    let sha = asset["digest"].as_str().unwrap_or("").trim_start_matches("sha256:").to_lowercase();
    if sha.len() != 64 {
        return Err("installer has no checksum".into());
    }
    let setup = std::env::temp_dir().join(format!("LightcastSetup-{}.exe", crate::health::VERSION));
    let data = curl(&[url])?;
    std::fs::write(&setup, &data).map_err(|e| format!("cannot save installer: {e}"))?;
    if sha256_of(&setup)? != sha {
        let _ = std::fs::remove_file(&setup);
        return Err("installer did not match its checksum".into());
    }
    crate::health::tag("INSTALL", "installing Lightcast into the Start menu");
    let status = quiet(Command::new(&setup).args(["/VERYSILENT", "/NORESTART", "/SUPPRESSMSGBOXES", "/CLOSEAPPLICATIONS"])).status().map_err(|e| format!("cannot run installer: {e}"))?;
    let _ = std::fs::remove_file(&setup);
    let installed = dir.join("lightcast.exe");
    if !status.success() || !installed.exists() {
        return Err(format!("installer did not finish ({status})"));
    }
    // The installed copy waits for this one to close, then starts.
    Command::new(&installed).arg("--after-update").arg(std::process::id().to_string()).spawn().map_err(|e| format!("installed, but could not start: {e}"))?;
    // Remove the downloaded copy once this program has closed.
    let _ = quiet(Command::new("cmd.exe").args(["/C", "ping -n 6 127.0.0.1 >nul & del /f /q"]).arg(exe)).spawn();
    Ok(())
}

/// One release of the program on GitHub.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub date: String,
    pub url: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Versions {
    Idle,
    Loading,
    Ready(Vec<Release>),
    Failed(String),
}

pub type VersionsShared = Arc<Mutex<Versions>>;

pub fn new_versions() -> VersionsShared {
    Arc::new(Mutex::new(Versions::Idle))
}

/// Fetches the list of published versions (newest first), on a background thread.
pub fn load_versions(v: &VersionsShared) {
    {
        let mut s = v.lock().unwrap();
        if matches!(*s, Versions::Loading) {
            return;
        }
        *s = Versions::Loading;
    }
    let v = v.clone();
    std::thread::spawn(move || {
        let r = fetch_all();
        *v.lock().unwrap() = match r {
            Ok(list) => Versions::Ready(list),
            Err(e) => {
                crate::health::note(&format!("version list failed: {e}"));
                Versions::Failed(e)
            }
        };
    });
}

fn fetch_all() -> Result<Vec<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=30");
    let body = curl(&["--max-time", "20", "-H", "Accept: application/vnd.github+json", &url])?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    parse_releases(&v)
}

fn parse_releases(v: &serde_json::Value) -> Result<Vec<Release>, String> {
    let mut list: Vec<Release> = v
        .as_array()
        .ok_or("unexpected answer from GitHub")?
        .iter()
        .filter(|r| r["draft"] != true && r["prerelease"] != true)
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            let asset = r["assets"].as_array()?.iter().find(|x| x["name"] == ASSET)?;
            Some(Release {
                version: tag.trim_start_matches(['v', 'V']).to_string(),
                date: r["published_at"].as_str().unwrap_or("").chars().take(10).collect(),
                url: asset["browser_download_url"].as_str()?.to_string(),
                sha256: asset["digest"].as_str().unwrap_or("").trim_start_matches("sha256:").to_lowercase(),
            })
        })
        .collect();
    list.sort_by(|a, b| parse_version(&b.version).cmp(&parse_version(&a.version)));
    Ok(list)
}

/// `lightcast --install-version 0.1.1`: install a chosen version without a window (for testing).
pub fn headless_install(version: &str) -> String {
    match fetch_all() {
        Ok(list) => match list.iter().find(|r| r.version == version) {
            Some(r) => match do_install(&r.url, &r.sha256) {
                Ok(()) => format!("installed {version}"),
                Err(e) => format!("install failed: {e}"),
            },
            None => format!("version {version} not found; have: {}", list.iter().map(|r| r.version.clone()).collect::<Vec<_>>().join(", ")),
        },
        Err(e) => format!("list failed: {e}"),
    }
}

/// Installs a chosen version (newer or older). The program that was running is renamed and
/// deleted the next time Lightcast starts, so old copies never pile up.
pub fn install_version(state: &Shared, url: String, sha: String, version: String) {
    crate::health::tag("INSTALL", &format!("installing version {version} (from {})", crate::health::VERSION));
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
    // The new copy waits for this one to exit before it takes the hotkeys and reads the log.
    Command::new(&exe).arg("--after-update").arg(std::process::id().to_string()).spawn().map_err(|e| format!("updated, but could not restart: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lists_releases_newest_first_and_skips_unusable_ones() {
        let v: serde_json::Value = serde_json::from_str(
            r#"[
            {"tag_name":"v0.1.1","published_at":"2026-12-02T16:37:56Z","assets":[{"name":"lightcast.exe","browser_download_url":"https://x/1.1","digest":"sha256:AB"}]},
            {"tag_name":"v0.10.0","published_at":"2026-12-05T00:00:00Z","assets":[{"name":"lightcast.exe","browser_download_url":"https://x/10","digest":"sha256:CD"}]},
            {"tag_name":"v0.2.0","draft":true,"assets":[{"name":"lightcast.exe","browser_download_url":"https://x/2"}]},
            {"tag_name":"v0.3.0-beta","prerelease":true,"assets":[{"name":"lightcast.exe","browser_download_url":"https://x/3"}]},
            {"tag_name":"v0.0.9","assets":[{"name":"other.zip","browser_download_url":"https://x/9"}]}
        ]"#,
        )
        .unwrap();
        let list = parse_releases(&v).unwrap();
        let names: Vec<&str> = list.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(names, ["0.10.0", "0.1.1"]);
        assert_eq!(list[1].sha256, "ab");
        assert_eq!(list[1].date, "2026-12-02");
    }

    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.5"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.1.1"));
    }
}
