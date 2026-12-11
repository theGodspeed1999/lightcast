//! Settings and scene collection: what is saved between runs.
//! Default values come from MECHANICS.md (read from the original program).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum SourceKind {
    Display { monitor: usize, cursor: bool },
    Window { title: String, cursor: bool },
    Webcam { device: String },
    Image { path: String },
    Color { color: [u8; 4], width: u32, height: u32 },
    Text { text: String, font: String, size: f32, color: [u8; 4], background: [u8; 4] },
    Media { path: String, looping: bool },
    AudioInput { device: String },
    AudioOutput { device: String },
    /// One program's sound only, saved by exe name (e.g. "chrome.exe").
    AppAudio { exe: String },
}

impl SourceKind {
    pub fn label(&self) -> &'static str {
        match self {
            SourceKind::Display { .. } => "Display Capture",
            SourceKind::Window { .. } => "Window Capture",
            SourceKind::Webcam { .. } => "Video Capture Device",
            SourceKind::Image { .. } => "Image",
            SourceKind::Color { .. } => "Color Source",
            SourceKind::Text { .. } => "Text",
            SourceKind::Media { .. } => "Media Source",
            SourceKind::AudioInput { .. } => "Audio Input Capture",
            SourceKind::AudioOutput { .. } => "Audio Output Capture",
            SourceKind::AppAudio { .. } => "Application Audio Capture",
        }
    }
    pub fn has_video(&self) -> bool {
        !matches!(self, SourceKind::AudioInput { .. } | SourceKind::AudioOutput { .. } | SourceKind::AppAudio { .. })
    }
    pub fn has_audio(&self) -> bool {
        matches!(
            self,
            SourceKind::AudioInput { .. } | SourceKind::AudioOutput { .. } | SourceKind::AppAudio { .. } | SourceKind::Media { .. }
        )
    }
    /// Every kind the "Add source" menu offers, in the original's alphabetical order.
    pub fn templates(canvas: (u32, u32)) -> Vec<SourceKind> {
        vec![
            SourceKind::AppAudio { exe: String::new() },
            SourceKind::AudioInput { device: String::new() },
            SourceKind::AudioOutput { device: String::new() },
            SourceKind::Color { color: [209, 209, 209, 255], width: canvas.0, height: canvas.1 },
            SourceKind::Display { monitor: 0, cursor: true },
            SourceKind::Image { path: String::new() },
            SourceKind::Media { path: String::new(), looping: true },
            SourceKind::Text {
                text: "Text".into(),
                font: "Arial".into(),
                size: 64.0,
                color: [255, 255, 255, 255],
                background: [0, 0, 0, 0],
            },
            SourceKind::Webcam { device: String::new() },
            SourceKind::Window { title: String::new(), cursor: true },
        ]
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum VideoFilter {
    ColorCorrection { gamma: f32, contrast: f32, brightness: f32, saturation: f32, opacity: f32 },
    ChromaKey { key: [u8; 3], similarity: f32, smoothness: f32 },
    Crop { left: u32, top: u32, right: u32, bottom: u32 },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum AudioFilter {
    Gain { db: f32 },
    NoiseGate { open_db: f32, close_db: f32, hold_ms: f32 },
    Compressor { ratio: f32, threshold_db: f32, output_db: f32 },
    Limiter { threshold_db: f32 },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Filter<T> {
    pub name: String,
    pub enabled: bool,
    pub filter: T,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub id: u64,
    pub name: String,
    pub kind: SourceKind,
    #[serde(default)]
    pub video_filters: Vec<Filter<VideoFilter>>,
    #[serde(default)]
    pub audio_filters: Vec<Filter<AudioFilter>>,
    /// Fader position in dB (0 = unchanged, -inf shown as -100).
    #[serde(default)]
    pub volume_db: f32,
    #[serde(default)]
    pub muted: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct Transform {
    /// Position and size in canvas pixels. Size 0 means "natural size" until the first frame.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SceneItem {
    pub id: u64,
    pub source: u64,
    pub visible: bool,
    pub locked: bool,
    pub t: Transform,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scene {
    pub name: String,
    /// Bottom to top (drawn in this order; the list shows it reversed, top first).
    pub items: Vec<SceneItem>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub enum TransitionKind {
    Cut,
    Fade,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Collection {
    pub sources: Vec<Source>,
    pub scenes: Vec<Scene>,
    pub program: usize,
    pub preview: usize,
    /// Desktop Audio and Mic/Aux: always on, not in any scene.
    pub global_audio: Vec<u64>,
    pub transition: TransitionKind,
    pub transition_ms: u32,
    pub next_id: u64,
}

impl Collection {
    pub fn new_default(canvas: (u32, u32)) -> Self {
        let mut c = Collection {
            sources: vec![],
            scenes: vec![Scene { name: "Scene".into(), items: vec![] }],
            program: 0,
            preview: 0,
            global_audio: vec![],
            transition: TransitionKind::Fade,
            transition_ms: 300,
            next_id: 1,
        };
        let d = c.add_source("Desktop Audio", SourceKind::AudioOutput { device: String::new() });
        let m = c.add_source("Mic/Aux", SourceKind::AudioInput { device: String::new() });
        c.global_audio = vec![d, m];
        let s = c.add_source("Display Capture", SourceKind::Display { monitor: 0, cursor: true });
        c.add_item(0, s, Transform { x: 0.0, y: 0.0, w: canvas.0 as f32, h: canvas.1 as f32 });
        c
    }
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id - 1
    }
    pub fn add_source(&mut self, name: &str, kind: SourceKind) -> u64 {
        let id = self.new_id();
        self.sources.push(Source {
            id,
            name: name.to_string(),
            kind,
            video_filters: vec![],
            audio_filters: vec![],
            volume_db: 0.0,
            muted: false,
        });
        id
    }
    pub fn add_item(&mut self, scene: usize, source: u64, t: Transform) -> u64 {
        let id = self.new_id();
        if let Some(s) = self.scenes.get_mut(scene) {
            s.items.push(SceneItem { id, source, visible: true, locked: false, t });
        }
        id
    }
    pub fn source(&self, id: u64) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }
    pub fn source_mut(&mut self, id: u64) -> Option<&mut Source> {
        self.sources.iter_mut().find(|s| s.id == id)
    }
    pub fn unique_name(&self, base: &str) -> String {
        if !self.sources.iter().any(|s| s.name == base) {
            return base.to_string();
        }
        (2..).map(|n| format!("{base} {n}")).find(|n| !self.sources.iter().any(|s| &s.name == n)).unwrap()
    }
    pub fn unique_scene_name(&self, base: &str) -> String {
        (1..)
            .map(|n| if n == 1 { base.to_string() } else { format!("{base} {n}") })
            .find(|n| !self.scenes.iter().any(|s| &s.name == n))
            .unwrap()
    }
    /// Remove sources no scene or the mixer uses any more.
    pub fn prune_sources(&mut self) {
        let used: Vec<u64> = self
            .scenes
            .iter()
            .flat_map(|s| s.items.iter().map(|i| i.source))
            .chain(self.global_audio.iter().copied())
            .collect();
        self.sources.retain(|s| used.contains(&s.id));
    }
    pub fn clamp(&mut self) {
        if self.scenes.is_empty() {
            self.scenes.push(Scene { name: "Scene".into(), items: vec![] });
        }
        self.program = self.program.min(self.scenes.len() - 1);
        self.preview = self.preview.min(self.scenes.len() - 1);
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub enum RecFormat {
    HybridMp4,
    Mp4,
    Mkv,
    Mov,
    Flv,
    Ts,
}

impl RecFormat {
    pub const ALL: [RecFormat; 6] =
        [RecFormat::HybridMp4, RecFormat::Mp4, RecFormat::Mkv, RecFormat::Mov, RecFormat::Flv, RecFormat::Ts];
    pub fn label(self) -> &'static str {
        match self {
            RecFormat::HybridMp4 => "Hybrid MP4 (crash-safe)",
            RecFormat::Mp4 => "MPEG-4 (.mp4)",
            RecFormat::Mkv => "Matroska Video (.mkv)",
            RecFormat::Mov => "QuickTime (.mov)",
            RecFormat::Flv => "Flash Video (.flv)",
            RecFormat::Ts => "MPEG-TS (.ts)",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            RecFormat::HybridMp4 | RecFormat::Mp4 => "mp4",
            RecFormat::Mkv => "mkv",
            RecFormat::Mov => "mov",
            RecFormat::Flv => "flv",
            RecFormat::Ts => "ts",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub enum RecQuality {
    Stream,
    Small,
    HQ,
    Lossless,
}

impl RecQuality {
    pub const ALL: [RecQuality; 4] = [RecQuality::Stream, RecQuality::Small, RecQuality::HQ, RecQuality::Lossless];
    pub fn label(self) -> &'static str {
        match self {
            RecQuality::Stream => "Same as stream",
            RecQuality::Small => "High Quality, Medium File Size",
            RecQuality::HQ => "Indistinguishable Quality, Large File Size",
            RecQuality::Lossless => "Lossless Quality, Tremendously Large File Size",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub enum Priority {
    Normal,
    AboveNormal,
    High,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Action {
    ToggleRecording,
    ToggleStreaming,
    PauseRecording,
    ToggleReplayBuffer,
    SaveReplay,
    Transition,
    MuteMic,
    MuteDesktop,
}

impl Action {
    pub const ALL: [Action; 8] = [
        Action::ToggleRecording,
        Action::ToggleStreaming,
        Action::PauseRecording,
        Action::ToggleReplayBuffer,
        Action::SaveReplay,
        Action::Transition,
        Action::MuteMic,
        Action::MuteDesktop,
    ];
    /// The key combination each action starts with (and "Restore default" goes back to).
    pub fn default_key(self) -> &'static str {
        match self {
            Action::ToggleRecording => "Ctrl+Shift+F9",
            Action::ToggleStreaming => "Ctrl+Shift+F10",
            Action::PauseRecording => "Ctrl+Shift+F11",
            Action::SaveReplay => "Ctrl+Shift+F12",
            Action::ToggleReplayBuffer => "Ctrl+Shift+F7",
            Action::Transition => "Ctrl+Shift+F8",
            Action::MuteMic => "Ctrl+Shift+F5",
            Action::MuteDesktop => "Ctrl+Shift+F6",
        }
    }
    pub fn default_hotkeys() -> Vec<(Action, String)> {
        Action::ALL.iter().map(|a| (*a, a.default_key().to_string())).collect()
    }
    pub fn label(self) -> &'static str {
        match self {
            Action::ToggleRecording => "Start / Stop Recording",
            Action::ToggleStreaming => "Start / Stop Streaming",
            Action::PauseRecording => "Pause / Unpause Recording",
            Action::ToggleReplayBuffer => "Start / Stop Replay Buffer",
            Action::SaveReplay => "Save Replay",
            Action::Transition => "Studio Mode: Transition",
            Action::MuteMic => "Mute / Unmute Mic/Aux",
            Action::MuteDesktop => "Mute / Unmute Desktop Audio",
        }
    }
}

pub const SERVICES: [(&str, &str); 6] = [
    ("Custom", ""),
    ("Twitch", "rtmp://live.twitch.tv/app"),
    ("YouTube", "rtmp://a.rtmp.youtube.com/live2"),
    ("Facebook Live", "rtmps://live-api-s.facebook.com:443/rtmp"),
    ("Kick", "rtmps://fa723fc1b171.global-contribute.live-video.net/app"),
    ("Trovo", "rtmp://livepush.trovo.live/live"),
];

pub const X264_PRESETS: [&str; 6] = ["ultrafast", "superfast", "veryfast", "faster", "fast", "medium"];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // General
    pub confirm_start_stream: bool,
    pub confirm_stop_stream: bool,
    pub confirm_stop_record: bool,
    pub show_preview: bool,
    pub studio_mode: bool,
    // Stream
    pub service: String,
    pub server: String,
    pub stream_key: String,
    // Output (simple mode)
    pub video_bitrate: u32,
    pub audio_bitrate: u32,
    pub preset: String,
    pub rec_path: String,
    pub rec_format: RecFormat,
    pub rec_quality: RecQuality,
    pub replay_enabled: bool,
    pub replay_secs: u32,
    pub replay_mb: u32,
    pub filename_format: String,
    pub reconnect: bool,
    pub retry_delay: u32,
    pub max_retries: u32,
    pub ffmpeg_path: String,
    // Audio
    pub sample_rate: u32,
    // Video
    pub base_w: u32,
    pub base_h: u32,
    pub out_w: u32,
    pub out_h: u32,
    pub fps: u32,
    // Hotkeys
    pub hotkeys: Vec<(Action, String)>,
    // Advanced
    pub priority: Priority,
}

impl Default for Settings {
    fn default() -> Self {
        let (bw, bh) = crate::capture::primary_monitor_size();
        let (ow, oh) = default_output_size(bw, bh);
        Settings {
            confirm_start_stream: false,
            confirm_stop_stream: true,
            confirm_stop_record: false,
            show_preview: true,
            studio_mode: false,
            service: "Twitch".into(),
            server: SERVICES[1].1.into(),
            stream_key: String::new(),
            video_bitrate: 6000,
            audio_bitrate: 160,
            preset: "veryfast".into(),
            rec_path: default_video_folder(),
            rec_format: RecFormat::HybridMp4,
            rec_quality: RecQuality::Stream,
            replay_enabled: false,
            replay_secs: 20,
            replay_mb: 512,
            filename_format: "%CCYY-%MM-%DD %hh-%mm-%ss".into(),
            reconnect: true,
            retry_delay: 2,
            max_retries: 25,
            ffmpeg_path: String::new(),
            sample_rate: 48000,
            base_w: bw,
            base_h: bh,
            out_w: ow,
            out_h: oh,
            fps: 30,
            hotkeys: Action::default_hotkeys(),
            priority: Priority::AboveNormal,
        }
    }
}

impl Settings {
    pub fn hotkey(&self, a: Action) -> String {
        self.hotkeys.iter().find(|(x, _)| *x == a).map(|(_, k)| k.clone()).unwrap_or_default()
    }
    pub fn set_hotkey(&mut self, a: Action, k: String) {
        self.hotkeys.retain(|(x, _)| *x != a);
        if !k.trim().is_empty() {
            self.hotkeys.push((a, k));
        }
    }
    pub fn reset_hotkey(&mut self, a: Action) {
        self.set_hotkey(a, a.default_key().to_string());
    }
    pub fn reset_all_hotkeys(&mut self) {
        self.hotkeys = Action::default_hotkeys();
    }
    pub fn sanitize(&mut self) {
        // Hotkeys saved by older versions (a plain letter, or Shift + a letter) are no longer
        // allowed, so they would silently do nothing: put those actions back on their defaults.
        for i in 0..self.hotkeys.len() {
            let (a, k) = self.hotkeys[i].clone();
            if k.trim().is_empty() || crate::hotkeys::parse(&k).is_some() {
                continue;
            }
            let default = a.default_key();
            let taken = self.hotkeys.iter().any(|(x, y)| *x != a && y.eq_ignore_ascii_case(default));
            crate::health::note(&format!("hotkey for {a:?} was not usable; {}", if taken { "cleared" } else { "restored to its default" }));
            self.hotkeys[i].1 = if taken { String::new() } else { default.to_string() };
        }
        self.hotkeys.retain(|(_, k)| !k.is_empty());
        self.base_w = self.base_w.clamp(32, 7680) & !1;
        self.base_h = self.base_h.clamp(32, 4320) & !1;
        self.out_w = self.out_w.clamp(32, 7680) & !1;
        self.out_h = self.out_h.clamp(32, 4320) & !1;
        self.fps = self.fps.clamp(1, 120);
        self.video_bitrate = self.video_bitrate.clamp(200, 100_000);
        self.audio_bitrate = self.audio_bitrate.clamp(64, 320);
        self.replay_secs = self.replay_secs.clamp(1, 21600);
        self.replay_mb = self.replay_mb.clamp(16, 8192);
        self.max_retries = self.max_retries.min(10000);
        self.retry_delay = self.retry_delay.clamp(1, 30);
        if !X264_PRESETS.contains(&self.preset.as_str()) {
            self.preset = "veryfast".into();
        }
    }
}

/// The original's rule: divide the canvas by the next factor until it has no more pixels than 1280x720.
pub fn default_output_size(cx: u32, cy: u32) -> (u32, u32) {
    const FACTORS: [f64; 11] = [1.0, 1.25, 4.0 / 3.0, 1.5, 5.0 / 3.0, 1.75, 2.0, 2.25, 2.5, 2.75, 3.0];
    let (mut w, mut h) = (cx, cy);
    for f in FACTORS {
        if (w as u64) * (h as u64) <= 1280 * 720 {
            break;
        }
        w = (cx as f64 / f) as u32;
        h = (cy as f64 / f) as u32;
    }
    (w & !1, h & !1)
}

/// x264 CRF for a recording quality, adjusted for resolution like the original.
pub fn recording_crf(q: RecQuality, out_w: u32, out_h: u32) -> i32 {
    let base = match q {
        RecQuality::HQ => 16,
        _ => 23,
    };
    let diag = ((out_w as f64).powi(2) + (out_h as f64).powi(2)).sqrt();
    let reduction = (1.0 - diag.min(2000.0) / 2000.0) * 10.0;
    base - reduction as i32
}

pub fn config_dir() -> PathBuf {
    let base = std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
    base.join("Lightcast")
}

fn default_video_folder() -> String {
    std::env::var("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Videos").to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into())
}

/// Set when a settings or scenes file existed but could not be read (a copy was kept as `.bad`).
pub static LOAD_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn load<T: for<'de> Deserialize<'de>>(name: &str) -> Option<T> {
    load_from(&config_dir(), name)
}

/// Reads `dir/name`. A file that is there but unreadable (newer version, hand edit) is copied to
/// `name.bad` (or `name.bad-<time>` if that exists) so the defaults used instead never destroy it.
fn load_from<T: for<'de> Deserialize<'de>>(dir: &std::path::Path, name: &str) -> Option<T> {
    let path = dir.join(name);
    let text = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str(&text) {
        Ok(v) => Some(v),
        Err(e) => {
            LOAD_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
            let mut bad = dir.join(format!("{name}.bad"));
            if bad.exists() {
                let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                bad = dir.join(format!("{name}.bad-{t}"));
            }
            // Skip the copy when an identical .bad already exists (no pile-up).
            let same = std::fs::read(dir.join(format!("{name}.bad"))).ok().as_deref() == Some(text.as_bytes());
            let kept = same || std::fs::copy(&path, &bad).is_ok();
            let e = format!("{:?} at line {} column {}", e.classify(), e.line(), e.column());
            crate::health::tag(
                "ERROR",
                &format!("{name} could not be read ({e}); defaults are used and {}", if kept { "a copy was kept as a .bad file" } else { "the copy FAILED" }),
            );
            None
        }
    }
}

pub fn save<T: Serialize>(name: &str, value: &T) {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(text) = serde_json::to_string_pretty(value) {
        let tmp = dir.join(format!("{name}.tmp"));
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join(name));
        }
    }
}

/// Turn "%CCYY-%MM-%DD %hh-%mm-%ss" into a file name using local time.
pub fn format_filename(fmt: &str) -> String {
    let t = crate::capture::local_time();
    let out = fmt
        .replace("%CCYY", &format!("{:04}", t.0))
        .replace("%YY", &format!("{:02}", t.0 % 100))
        .replace("%MM", &format!("{:02}", t.1))
        .replace("%DD", &format!("{:02}", t.2))
        .replace("%hh", &format!("{:02}", t.3))
        .replace("%mm", &format!("{:02}", t.4))
        .replace("%ss", &format!("{:02}", t.5));
    out.chars().map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_scaling_matches_original() {
        assert_eq!(default_output_size(1920, 1080), (1280, 720));
        assert_eq!(default_output_size(2560, 1440), (1280, 720));
        assert_eq!(default_output_size(1280, 720), (1280, 720));
        assert_eq!(default_output_size(1366, 768), (1092, 614));
    }
    #[test]
    fn unreadable_file_is_kept_as_bad_copy() {
        let dir = std::env::temp_dir().join(format!("lightcast-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.json"), "{ not json").unwrap();
        assert!(load_from::<Settings>(&dir, "x.json").is_none());
        assert_eq!(std::fs::read_to_string(dir.join("x.json.bad")).unwrap(), "{ not json");
        // Same content again: no new copy.
        assert!(load_from::<Settings>(&dir, "x.json").is_none());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        // Different bad content keeps the first copy and makes a new one.
        std::fs::write(dir.join("x.json"), "{ other bad").unwrap();
        assert!(load_from::<Settings>(&dir, "x.json").is_none());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        // A missing file is not an error and makes no copy.
        assert!(load_from::<Settings>(&dir, "none.json").is_none());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn crf_adjusts_for_resolution() {
        assert_eq!(recording_crf(RecQuality::Small, 1920, 1080), 23);
        assert_eq!(recording_crf(RecQuality::HQ, 1280, 720), 16 - 2);
    }
    #[test]
    fn app_audio_source_saves_and_loads() {
        let mut c = Collection::new_default((1920, 1080));
        let old = serde_json::to_string(&c).unwrap();
        let id = c.add_source("Application Audio Capture", SourceKind::AppAudio { exe: "chrome.exe".into() });
        let back: Collection = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back.source(id).unwrap().kind, SourceKind::AppAudio { exe: "chrome.exe".into() });
        assert!(back.source(id).unwrap().kind.has_audio() && !back.source(id).unwrap().kind.has_video());
        // A file saved before this source kind existed still loads.
        assert_eq!(serde_json::from_str::<Collection>(&old).unwrap().sources.len(), 3);
    }
}
