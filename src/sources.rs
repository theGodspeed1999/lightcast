//! Background workers that keep each visible source's latest picture up to date.
//! Only sources in the live scene (and the studio-mode preview) run, so hidden ones cost nothing.

use crate::audio::AudioBuf;
use crate::capture::{DisplayCapturer, Frame, FramePool, WindowCapturer};
use crate::config::SourceKind;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What every worker and the compositor share.
#[derive(Default)]
pub struct Shared {
    pub frames: Mutex<HashMap<u64, Arc<Frame>>>,
    pub audio: Mutex<HashMap<u64, Arc<AudioBuf>>>,
    /// A short problem note per source ("Window not found"), shown in the sources list.
    pub notes: Mutex<HashMap<u64, String>>,
}

impl Shared {
    fn set_frame(&self, id: u64, f: Arc<Frame>) {
        self.frames.lock().unwrap().insert(id, f);
    }
    fn clear_frame(&self, id: u64) {
        self.frames.lock().unwrap().remove(&id);
    }
    fn note(&self, id: u64, text: Option<String>) {
        let mut n = self.notes.lock().unwrap();
        match text {
            Some(t) => {
                n.insert(id, t);
            }
            None => {
                n.remove(&id);
            }
        }
    }
}

#[derive(Clone)]
pub struct WorkerEnv {
    pub fps: u32,
    pub out_w: u32,
    pub out_h: u32,
    pub ffmpeg: Option<PathBuf>,
}

pub struct Worker {
    pub kind: SourceKind,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Don't wait: a worker may be blocked on a pipe; it notices the flag on its own.
        self.handle.take();
    }
}

/// Starts and stops workers so exactly the wanted sources run.
pub struct WorkerSet {
    workers: HashMap<u64, Worker>,
}

impl WorkerSet {
    pub fn new() -> Self {
        WorkerSet { workers: HashMap::new() }
    }
    pub fn sync(&mut self, wanted: &[(u64, SourceKind)], shared: &Arc<Shared>, env: &WorkerEnv) {
        self.workers.retain(|id, w| {
            let keep = wanted.iter().any(|(i, k)| i == id && *k == w.kind);
            if !keep {
                shared.clear_frame(*id);
                shared.note(*id, None);
                shared.audio.lock().unwrap().remove(id);
            }
            keep
        });
        for (id, kind) in wanted {
            if !self.workers.contains_key(id) {
                if let Some(w) = spawn(*id, kind.clone(), shared.clone(), env.clone()) {
                    self.workers.insert(*id, w);
                }
            }
        }
    }
}

fn spawn(id: u64, kind: SourceKind, shared: Arc<Shared>, env: WorkerEnv) -> Option<Worker> {
    if matches!(kind, SourceKind::AudioInput { .. } | SourceKind::AudioOutput { .. } | SourceKind::AppAudio { .. }) {
        return None; // the audio mixer opens these itself
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (k, s) = (kind.clone(), stop.clone());
    let handle = std::thread::Builder::new()
        .name(format!("source-{id}"))
        .spawn(move || run(id, k, shared, env, s))
        .ok()?;
    Some(Worker { kind, stop, handle: Some(handle) })
}

fn sleep_until(next: &mut Instant, period: Duration) {
    *next += period;
    let now = Instant::now();
    if *next > now {
        std::thread::sleep(*next - now);
    } else {
        *next = now;
    }
}

fn run(id: u64, kind: SourceKind, shared: Arc<Shared>, env: WorkerEnv, stop: Arc<AtomicBool>) {
    let period = Duration::from_secs_f64(1.0 / env.fps.max(1) as f64);
    match kind {
        SourceKind::Display { monitor, cursor } => {
            let mut cap = DisplayCapturer::new();
            let mut next = Instant::now();
            let mut failed = false;
            while !stop.load(Ordering::Relaxed) {
                match cap.grab(monitor, cursor) {
                    Some(f) => {
                        if failed {
                            shared.note(id, None);
                            failed = false;
                        }
                        shared.set_frame(id, f);
                    }
                    None => {
                        shared.note(id, Some("Display can't be captured".into()));
                        failed = true;
                    }
                }
                sleep_until(&mut next, period);
            }
        }
        SourceKind::Window { title, cursor } => {
            let mut cap = WindowCapturer::new();
            let mut next = Instant::now();
            let mut missing = false;
            while !stop.load(Ordering::Relaxed) {
                match cap.grab(&title, cursor) {
                    Some(f) => {
                        if missing {
                            shared.note(id, None);
                            missing = false;
                        }
                        shared.set_frame(id, f);
                    }
                    None => {
                        if !missing {
                            shared.note(id, Some("Window not found or minimised".into()));
                            shared.clear_frame(id);
                            missing = true;
                        }
                    }
                }
                sleep_until(&mut next, period);
            }
        }
        SourceKind::Color { color, width, height } => {
            let bgra = [color[2], color[1], color[0], color[3]];
            shared.set_frame(id, Arc::new(Frame::solid(width.max(1), height.max(1), bgra)));
        }
        SourceKind::Text { text, font, size, color, background } => {
            let f = render_text(&text, &font, size, color, background);
            shared.set_frame(id, Arc::new(f));
        }
        SourceKind::Image { path } => run_image(id, &path, &shared, &stop),
        SourceKind::Webcam { device } => run_webcam(id, &device, &shared, &env, &stop),
        SourceKind::Media { path, looping } => run_media(id, &path, looping, &shared, &env, &stop),
        SourceKind::AudioInput { .. } | SourceKind::AudioOutput { .. } | SourceKind::AppAudio { .. } => {}
    }
}

fn rgba_to_frame(img: &image::RgbaImage) -> Frame {
    let (w, h) = img.dimensions();
    let mut f = Frame::new(w, h, false);
    let mut opaque = true;
    for (d, s) in f.data.chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
        opaque &= s[3] == 255;
    }
    f.opaque = opaque;
    f
}

fn run_image(id: u64, path: &str, shared: &Shared, stop: &AtomicBool) {
    if path.is_empty() {
        shared.note(id, Some("No image file chosen".into()));
        return;
    }
    let is_gif = path.to_ascii_lowercase().ends_with(".gif");
    if is_gif {
        use image::AnimationDecoder;
        let frames = std::fs::File::open(path)
            .ok()
            .and_then(|f| image::codecs::gif::GifDecoder::new(std::io::BufReader::new(f)).ok())
            .and_then(|d| d.into_frames().collect_frames().ok());
        if let Some(frames) = frames.filter(|f| f.len() > 1) {
            let list: Vec<(Arc<Frame>, Duration)> = frames
                .iter()
                .map(|fr| {
                    let (n, d) = fr.delay().numer_denom_ms();
                    let ms = if d == 0 { 100 } else { (n / d).max(20) };
                    (Arc::new(rgba_to_frame(fr.buffer())), Duration::from_millis(ms as u64))
                })
                .collect();
            while !stop.load(Ordering::Relaxed) {
                for (f, d) in &list {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    shared.set_frame(id, f.clone());
                    std::thread::sleep(*d);
                }
            }
            return;
        }
    }
    match image::open(path) {
        Ok(img) => {
            shared.note(id, None);
            shared.set_frame(id, Arc::new(rgba_to_frame(&img.to_rgba8())));
        }
        Err(e) => shared.note(id, Some(format!("Can't open image: {e}"))),
    }
}

fn spawn_ffmpeg(ffmpeg: &PathBuf, args: &[String]) -> std::io::Result<Child> {
    crate::output::ffmpeg_command(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

/// Read raw BGRA frames of a fixed size from an ffmpeg process until it ends or we stop.
fn pump_frames(id: u64, child: &mut Child, w: u32, h: u32, shared: &Shared, stop: &AtomicBool) -> bool {
    let Some(mut out) = child.stdout.take() else { return false };
    let mut pool = FramePool::new();
    let mut got_any = false;
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return got_any;
        }
        let mut f = pool.get(w, h, true);
        let frame = Arc::get_mut(&mut f).expect("unshared");
        if out.read_exact(&mut frame.data).is_err() {
            let _ = child.wait();
            return got_any;
        }
        got_any = true;
        shared.set_frame(id, f.clone());
        pool.give_back(f);
    }
}

fn run_webcam(id: u64, device: &str, shared: &Shared, env: &WorkerEnv, stop: &AtomicBool) {
    let Some(ffmpeg) = env.ffmpeg.clone() else {
        shared.note(id, Some("Needs ffmpeg (see Settings > Output)".into()));
        return;
    };
    let device = if device.is_empty() {
        match crate::output::list_dshow_devices(&ffmpeg).0.into_iter().next() {
            Some(d) => d,
            None => {
                shared.note(id, Some("No camera found".into()));
                return;
            }
        }
    } else {
        device.to_string()
    };
    let (w, h) = (1280u32, 720u32);
    let vf = format!("scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2");
    let args: Vec<String> = [
        "-hide_banner", "-loglevel", "error", "-f", "dshow", "-rtbufsize", "64M",
        "-i", &format!("video={device}"), "-an", "-vf", &vf, "-r", &env.fps.to_string(),
        "-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    while !stop.load(Ordering::Relaxed) {
        match spawn_ffmpeg(&ffmpeg, &args) {
            Ok(mut child) => {
                shared.note(id, None);
                if !pump_frames(id, &mut child, w, h, shared, stop) {
                    shared.note(id, Some("Camera busy or unavailable".into()));
                }
            }
            Err(e) => shared.note(id, Some(format!("Can't start camera: {e}"))),
        }
        for _ in 0..20 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn run_media(id: u64, path: &str, looping: bool, shared: &Arc<Shared>, env: &WorkerEnv, stop: &Arc<AtomicBool>) {
    let Some(ffmpeg) = env.ffmpeg.clone() else {
        shared.note(id, Some("Needs ffmpeg (see Settings > Output)".into()));
        return;
    };
    if path.is_empty() {
        shared.note(id, Some("No media file chosen".into()));
        return;
    }
    let info = crate::output::probe_media(&ffmpeg, path);
    let (sw, sh) = info.video.unwrap_or((env.out_w, env.out_h));
    // Never decode bigger than the output picture: saves CPU.
    let scale = (env.out_w as f64 / sw as f64).min(env.out_h as f64 / sh as f64).min(1.0);
    let w = ((sw as f64 * scale) as u32).max(2) & !1;
    let h = ((sh as f64 * scale) as u32).max(2) & !1;
    let mut input: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into(), "-re".into()];
    if looping {
        input.extend(["-stream_loop".into(), "-1".into()]);
    }
    input.extend(["-i".into(), path.to_string()]);

    // Sound plays from its own small process into the mixer.
    if info.audio {
        let buf = Arc::new(AudioBuf::default());
        shared.audio.lock().unwrap().insert(id, buf.clone());
        let mut args = input.clone();
        args.extend(
            ["-vn", "-f", "s16le", "-ar", "48000", "-ac", "2", "pipe:1"].iter().map(|s| s.to_string()),
        );
        let (ff, st) = (ffmpeg.clone(), stop.clone());
        std::thread::spawn(move || {
            if let Ok(mut child) = spawn_ffmpeg(&ff, &args) {
                if let Some(mut out) = child.stdout.take() {
                    let mut bytes = vec![0u8; 3840];
                    let mut samples = vec![0f32; 1920];
                    while !st.load(Ordering::Relaxed) {
                        if out.read_exact(&mut bytes).is_err() {
                            break;
                        }
                        for (s, b) in samples.iter_mut().zip(bytes.chunks_exact(2)) {
                            *s = i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0;
                        }
                        buf.push(&samples);
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
        });
    }
    if info.video.is_none() {
        // Audio-only file: nothing to draw.
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
        }
        return;
    }
    let mut args = input;
    args.extend(
        [
            "-an".to_string(),
            "-vf".into(),
            format!("scale={w}:{h}"),
            "-r".into(),
            env.fps.to_string(),
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "bgra".into(),
            "pipe:1".into(),
        ]
        .into_iter(),
    );
    match spawn_ffmpeg(&ffmpeg, &args) {
        Ok(mut child) => {
            shared.note(id, None);
            if !pump_frames(id, &mut child, w, h, shared, stop) {
                shared.note(id, Some("Can't play this file".into()));
            }
            // Playback ended (not looping): show nothing, like the original.
            if !stop.load(Ordering::Relaxed) {
                shared.clear_frame(id);
            }
        }
        Err(e) => shared.note(id, Some(format!("Can't play: {e}"))),
    }
}

pub const FONTS: [(&str, &str); 11] = [
    ("Arial", "arial.ttf"),
    ("Calibri", "calibri.ttf"),
    ("Comic Sans MS", "comic.ttf"),
    ("Consolas", "consola.ttf"),
    ("Courier New", "cour.ttf"),
    ("Georgia", "georgia.ttf"),
    ("Impact", "impact.ttf"),
    ("Segoe UI", "segoeui.ttf"),
    ("Tahoma", "tahoma.ttf"),
    ("Times New Roman", "times.ttf"),
    ("Verdana", "verdana.ttf"),
];

fn load_font(name: &str) -> Option<ab_glyph::FontVec> {
    let dir = std::env::var("WINDIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("C:\\Windows")).join("Fonts");
    let file = FONTS.iter().find(|(n, _)| *n == name).map(|(_, f)| *f).unwrap_or("arial.ttf");
    [file, "arial.ttf", "segoeui.ttf", "tahoma.ttf"]
        .iter()
        .find_map(|f| std::fs::read(dir.join(f)).ok().and_then(|b| ab_glyph::FontVec::try_from_vec(b).ok()))
}

/// Draw text into a picture (straight alpha, BGRA).
pub fn render_text(text: &str, font: &str, size: f32, color: [u8; 4], bg: [u8; 4]) -> Frame {
    use ab_glyph::{Font, ScaleFont};
    let Some(font) = load_font(font) else {
        return Frame::solid(8, 8, [0, 0, 0, 0]);
    };
    let size = size.clamp(4.0, 512.0);
    let sf = font.as_scaled(size);
    let line_h = (sf.ascent() - sf.descent() + sf.line_gap()).ceil();
    let pad = (size * 0.1).ceil();
    let lines: Vec<&str> = if text.is_empty() { vec![" "] } else { text.lines().collect() };
    let widths: Vec<f32> = lines
        .iter()
        .map(|l| {
            let mut x = 0.0;
            let mut prev = None;
            for c in l.chars() {
                let g = font.glyph_id(c);
                if let Some(p) = prev {
                    x += sf.kern(p, g);
                }
                x += sf.h_advance(g);
                prev = Some(g);
            }
            x
        })
        .collect();
    let w = (widths.iter().cloned().fold(1.0, f32::max) + pad * 2.0).ceil() as u32;
    let h = (line_h * lines.len() as f32 + pad * 2.0).ceil() as u32;
    let (w, h) = (w.clamp(2, 8192), h.clamp(2, 8192));
    let mut f = Frame::new(w, h, bg[3] == 255);
    let bgra_bg = [bg[2], bg[1], bg[0], bg[3]];
    for px in f.data.chunks_exact_mut(4) {
        px.copy_from_slice(&bgra_bg);
    }
    for (li, l) in lines.iter().enumerate() {
        let mut x = pad;
        let baseline = pad + li as f32 * line_h + sf.ascent();
        let mut prev = None;
        for c in l.chars() {
            let gid = font.glyph_id(c);
            if let Some(p) = prev {
                x += sf.kern(p, gid);
            }
            let glyph = gid.with_scale_and_position(size, ab_glyph::point(x, baseline));
            x += sf.h_advance(gid);
            prev = Some(gid);
            if let Some(og) = font.outline_glyph(glyph) {
                let b = og.px_bounds();
                og.draw(|gx, gy, cov| {
                    let px = b.min.x as i32 + gx as i32;
                    let py = b.min.y as i32 + gy as i32;
                    if px < 0 || py < 0 || px >= w as i32 || py >= h as i32 {
                        return;
                    }
                    let i = ((py as u32 * w + px as u32) * 4) as usize;
                    let a = cov.clamp(0.0, 1.0) * color[3] as f32 / 255.0;
                    let d = &mut f.data[i..i + 4];
                    let da = d[3] as f32 / 255.0;
                    let oa = a + da * (1.0 - a);
                    let src = [color[2], color[1], color[0]];
                    for ch in 0..3 {
                        let v = if oa > 0.0 { (src[ch] as f32 * a + d[ch] as f32 * da * (1.0 - a)) / oa } else { 0.0 };
                        d[ch] = v.round().clamp(0.0, 255.0) as u8;
                    }
                    d[3] = (oa * 255.0).round() as u8;
                });
            }
        }
    }
    f
}
