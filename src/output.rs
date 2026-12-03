//! Recording, streaming and the replay buffer.
//!
//! One x264 encode (run by ffmpeg, on the CPU) produces an MPEG-TS stream. Streaming, the replay
//! buffer and a "Same as stream" recording all copy from it, so the picture is only encoded once.
//! A recording with its own quality gets its own encode (and can then be paused).

use crate::capture::Frame;
use crate::config::{Priority, RecFormat, RecQuality, Settings};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn ffmpeg_command(ffmpeg: &Path) -> Command {
    let mut c = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn ffmpeg_command_prio(ffmpeg: &Path, prio: Priority) -> Command {
    let mut c = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let class = match prio {
            Priority::Normal => 0x0000_0020,
            Priority::AboveNormal => 0x0000_8000,
            Priority::High => 0x0000_0080,
        };
        c.creation_flags(CREATE_NO_WINDOW | class);
    }
    #[cfg(not(windows))]
    let _ = prio;
    c
}

/// Where ffmpeg is: the path set in Settings, beside this program, or on the system PATH.
pub fn find_ffmpeg(configured: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !configured.trim().is_empty() {
        let p = PathBuf::from(configured.trim());
        candidates.push(if p.is_dir() { p.join(exe) } else { p });
    }
    candidates.push(crate::ffmpeg_dl::dir().join(exe));
    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            candidates.push(dir.join(exe));
            candidates.push(dir.join("ffmpeg").join("bin").join(exe));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join(exe)));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let links = PathBuf::from(&local).join("Microsoft").join("WinGet").join("Links");
        candidates.push(links.join(exe));
        // winget installs that never got linked onto PATH
        let pkgs = PathBuf::from(&local).join("Microsoft").join("WinGet").join("Packages");
        if let Ok(rd) = std::fs::read_dir(&pkgs) {
            for e in rd.flatten().filter(|e| e.file_name().to_string_lossy().to_lowercase().contains("ffmpeg")) {
                if let Ok(inner) = std::fs::read_dir(e.path()) {
                    for i in inner.flatten() {
                        candidates.push(i.path().join("bin").join(exe));
                    }
                }
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Cameras and microphones DirectShow offers (video, audio).
pub fn list_dshow_devices(ffmpeg: &Path) -> (Vec<String>, Vec<String>) {
    let out = ffmpeg_command(ffmpeg)
        .args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    let Ok(out) = out else { return (vec![], vec![]) };
    let text = String::from_utf8_lossy(&out.stderr);
    let (mut video, mut audio) = (vec![], vec![]);
    let mut section = "";
    for line in text.lines() {
        if line.contains("DirectShow video devices") {
            section = "v";
        } else if line.contains("DirectShow audio devices") {
            section = "a";
        }
        if line.contains("Alternative name") {
            continue;
        }
        let Some(a) = line.find('"') else { continue };
        let Some(b) = line[a + 1..].find('"') else { continue };
        let name = line[a + 1..a + 1 + b].to_string();
        if line.contains("(video)") || (section == "v" && !line.contains("(audio)")) {
            video.push(name);
        } else if line.contains("(audio)") || section == "a" {
            audio.push(name);
        }
    }
    (video, audio)
}

pub struct MediaInfo {
    pub video: Option<(u32, u32)>,
    pub audio: bool,
}

pub fn probe_media(ffmpeg: &Path, path: &str) -> MediaInfo {
    let out = ffmpeg_command(ffmpeg)
        .args(["-hide_banner", "-i", path])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    let mut info = MediaInfo { video: None, audio: false };
    let Ok(out) = out else { return info };
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        if line.contains("Stream #") && line.contains("Video:") && info.video.is_none() {
            for tok in line.split([',', ' ']) {
                if let Some((a, b)) = tok.split_once('x') {
                    if let (Ok(w), Ok(h)) = (a.parse::<u32>(), b.parse::<u32>()) {
                        if w > 1 && h > 1 {
                            info.video = Some((w, h));
                            break;
                        }
                    }
                }
            }
        }
        if line.contains("Stream #") && line.contains("Audio:") {
            info.audio = true;
        }
    }
    info
}

// ---------------------------------------------------------------- queues

/// Raw pictures waiting for the encoder. When the encoder falls behind, the last picture is
/// repeated instead of queued, so the video keeps the right length and stays in sync.
struct VideoQueue {
    q: Mutex<(VecDeque<(Arc<Frame>, u32)>, bool)>,
    cv: Condvar,
}

const VIDEO_QUEUE_MAX: usize = 8;

impl VideoQueue {
    fn push(&self, f: &Arc<Frame>, lagged: &AtomicU64) {
        let mut g = self.q.lock().unwrap();
        if g.0.len() >= VIDEO_QUEUE_MAX {
            if let Some(last) = g.0.back_mut() {
                last.1 += 1;
            }
            lagged.fetch_add(1, Ordering::Relaxed);
        } else {
            g.0.push_back((f.clone(), 1));
        }
        self.cv.notify_one();
    }
    fn close(&self) {
        self.q.lock().unwrap().1 = true;
        self.cv.notify_all();
    }
    fn pop(&self) -> Option<(Arc<Frame>, u32)> {
        let mut g = self.q.lock().unwrap();
        loop {
            if let Some(x) = g.0.pop_front() {
                return Some(x);
            }
            if g.1 {
                return None;
            }
            g = self.cv.wait(g).unwrap();
        }
    }
}

/// Bytes waiting for a writer thread.
struct ByteQueue {
    q: Mutex<(VecDeque<Vec<u8>>, usize, bool)>,
    cv: Condvar,
}

impl ByteQueue {
    fn new() -> Arc<Self> {
        Arc::new(ByteQueue { q: Mutex::new((VecDeque::new(), 0, false)), cv: Condvar::new() })
    }
    fn push(&self, b: Vec<u8>) -> usize {
        let mut g = self.q.lock().unwrap();
        g.1 += b.len();
        g.0.push_back(b);
        self.cv.notify_one();
        g.1
    }
    fn clear(&self) {
        let mut g = self.q.lock().unwrap();
        g.0.clear();
        g.1 = 0;
    }
    fn close(&self) {
        self.q.lock().unwrap().2 = true;
        self.cv.notify_all();
    }
    fn is_closed(&self) -> bool {
        self.q.lock().unwrap().2
    }
    fn pop(&self) -> Option<Vec<u8>> {
        let mut g = self.q.lock().unwrap();
        loop {
            if let Some(b) = g.0.pop_front() {
                g.1 -= b.len();
                return Some(b);
            }
            if g.2 {
                return None;
            }
            g = self.cv.wait(g).unwrap();
        }
    }
}

// ---------------------------------------------------------------- MPEG-TS fan-out

const TS: usize = 188;

/// A place the encoded stream goes: a file, a live server.
struct Sink {
    id: u64,
    queue: Arc<ByteQueue>,
    waiting_keyframe: bool,
    alive: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    /// Drop data (and wait for the next keyframe) when this much is backed up: a slow network.
    max_backlog: usize,
    /// Paused recordings skip data; on resume their timestamps are shifted back so the file
    /// has no gap.
    paused: bool,
    ts_offset: u64,
    last_pts: Option<u64>,
    resuming: bool,
    /// Picture numbers (counted from the encoder's first picture) at which to pause, resume and
    /// stop. The encoder runs about a second behind, so these are matched against the encoded
    /// pictures' timestamps instead of acting at once.
    pause_at: Option<u64>,
    resume_at: Option<u64>,
    stop_at: Option<u64>,
}

impl Sink {
    fn new(id: u64, queue: Arc<ByteQueue>, alive: Arc<AtomicBool>, max_backlog: usize) -> Sink {
        Sink {
            id,
            queue,
            waiting_keyframe: true,
            alive,
            dropped: Arc::new(AtomicU64::new(0)),
            max_backlog,
            paused: false,
            ts_offset: 0,
            last_pts: None,
            resuming: false,
            pause_at: None,
            resume_at: None,
            stop_at: None,
        }
    }
}

const TS_MASK: u64 = (1 << 33) - 1;

fn read_ts(b: &[u8]) -> u64 {
    ((b[0] as u64 >> 1) & 7) << 30 | (b[1] as u64) << 22 | ((b[2] as u64) >> 1) << 15 | (b[3] as u64) << 7 | (b[4] as u64) >> 1
}

fn write_ts(b: &mut [u8], v: u64) {
    b[0] = (b[0] & 0xf1) | (((v >> 30) & 7) as u8) << 1;
    b[1] = (v >> 22) as u8;
    b[2] = ((((v >> 15) & 0x7f) as u8) << 1) | 1;
    b[3] = (v >> 7) as u8;
    b[4] = (((v & 0x7f) as u8) << 1) | 1;
}

/// Where the PES timestamp of a packet starting a picture/sound frame is, and its value.
fn pes_pts(pkt: &[u8]) -> Option<(usize, u64)> {
    if pkt[1] & 0x40 == 0 {
        return None;
    }
    let afc = (pkt[3] >> 4) & 3;
    let mut off = 4;
    if afc & 2 != 0 {
        off += 1 + pkt[4] as usize;
    }
    if afc & 1 == 0 || off + 14 > TS || pkt[off..off + 3] != [0, 0, 1] {
        return None;
    }
    if pkt[off + 7] & 0x80 == 0 {
        return None;
    }
    Some((off + 9, read_ts(&pkt[off + 9..off + 14])))
}

/// Shift every timestamp in a packet back by `off` (90 kHz units).
fn shift_packet(pkt: &mut [u8], off: u64) {
    let afc = (pkt[3] >> 4) & 3;
    if afc & 2 != 0 && pkt[4] >= 7 && pkt[5] & 0x10 != 0 {
        let b = &pkt[6..12];
        let base = (b[0] as u64) << 25 | (b[1] as u64) << 17 | (b[2] as u64) << 9 | (b[3] as u64) << 1 | (b[4] as u64) >> 7;
        let nb = base.wrapping_sub(off) & TS_MASK;
        pkt[6] = (nb >> 25) as u8;
        pkt[7] = (nb >> 17) as u8;
        pkt[8] = (nb >> 9) as u8;
        pkt[9] = (nb >> 1) as u8;
        pkt[10] = (pkt[10] & 0x7f) | (((nb & 1) as u8) << 7);
    }
    if let Some((at, pts)) = pes_pts(pkt) {
        let flags = pkt[at - 2];
        write_ts(&mut pkt[at..at + 5], pts.wrapping_sub(off) & TS_MASK);
        if flags & 0x40 != 0 && at + 10 <= TS {
            let dts = read_ts(&pkt[at + 5..at + 10]);
            write_ts(&mut pkt[at + 5..at + 10], dts.wrapping_sub(off) & TS_MASK);
        }
    }
}

struct Replay {
    /// Chunks starting at keyframes: (arrival time, bytes).
    chunks: VecDeque<(Instant, Vec<u8>)>,
    bytes: usize,
    max_secs: f64,
    max_bytes: usize,
}

#[derive(Default)]
struct Fanout {
    sinks: Vec<Sink>,
    replay: Option<Replay>,
    pat: Option<Vec<u8>>,
    pmt: Option<Vec<u8>>,
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    /// One picture's length in 90 kHz ticks.
    frame_ticks: u64,
    /// Timestamp of the encoder's first picture.
    first_pts: Option<u64>,
}

impl Fanout {
    fn headers(&self) -> Vec<u8> {
        let mut h = Vec::new();
        if let Some(p) = &self.pat {
            h.extend_from_slice(p);
        }
        if let Some(p) = &self.pmt {
            h.extend_from_slice(p);
        }
        h
    }

    fn parse_tables(&mut self, pkt: &[u8], pid: u16) {
        let pusi = pkt[1] & 0x40 != 0;
        let afc = (pkt[3] >> 4) & 3;
        let mut off = 4;
        if afc & 2 != 0 {
            off += 1 + pkt[4] as usize;
        }
        if afc & 1 == 0 || off >= TS || !pusi {
            return;
        }
        off += 1 + pkt[off] as usize; // pointer field
        if off + 8 >= TS {
            return;
        }
        let sec = &pkt[off..];
        let len = (((sec[1] & 0x0f) as usize) << 8 | sec[2] as usize).min(TS - off - 3);
        if pid == 0 && sec[0] == 0x00 {
            self.pat = Some(pkt.to_vec());
            let mut i = 8;
            while i + 4 <= 3 + len - 4 {
                let program = (sec[i] as u16) << 8 | sec[i + 1] as u16;
                let p = ((sec[i + 2] & 0x1f) as u16) << 8 | sec[i + 3] as u16;
                if program != 0 {
                    self.pmt_pid = Some(p);
                    break;
                }
                i += 4;
            }
        } else if Some(pid) == self.pmt_pid && sec[0] == 0x02 {
            self.pmt = Some(pkt.to_vec());
            let info_len = (((sec[10] & 0x0f) as usize) << 8) | sec[11] as usize;
            let mut i = 12 + info_len;
            while i + 5 <= 3 + len - 4 {
                let stype = sec[i];
                let epid = ((sec[i + 1] & 0x1f) as u16) << 8 | sec[i + 2] as u16;
                let es_len = (((sec[i + 3] & 0x0f) as usize) << 8) | sec[i + 4] as usize;
                if stype == 0x1b || stype == 0x24 {
                    self.video_pid = Some(epid);
                }
                i += 5 + es_len;
            }
        }
    }

    /// Feed a block of whole TS packets.
    fn feed(&mut self, data: &[u8]) {
        let mut outs: Vec<Vec<u8>> = vec![Vec::new(); self.sinks.len()];
        for pkt in data.chunks_exact(TS) {
            if pkt[0] != 0x47 {
                continue;
            }
            let pid = ((pkt[1] & 0x1f) as u16) << 8 | pkt[2] as u16;
            if pid == 0 || Some(pid) == self.pmt_pid {
                self.parse_tables(pkt, pid);
            }
            let keyframe = Some(pid) == self.video_pid
                && pkt[1] & 0x40 != 0
                && (pkt[3] >> 4) & 2 != 0
                && pkt[4] > 0
                && pkt[5] & 0x40 != 0;
            let hdr = if keyframe { self.headers() } else { vec![] };
            let video_pts = if Some(pid) == self.video_pid { pes_pts(pkt).map(|p| p.1) } else { None };
            if self.first_pts.is_none() {
                self.first_pts = video_pts;
            }
            // Which picture this is, counted from the encoder's first one.
            let picture = match (video_pts, self.first_pts) {
                (Some(p), Some(f)) => Some((p.wrapping_sub(f) & TS_MASK) / self.frame_ticks.max(1)),
                _ => None,
            };
            for (s, out) in self.sinks.iter_mut().zip(outs.iter_mut()) {
                if let Some(n) = picture {
                    if s.stop_at.is_some_and(|at| n >= at) {
                        s.queue.close();
                        s.alive.store(false, Ordering::Relaxed);
                        s.stop_at = None;
                        continue;
                    }
                    if s.pause_at.is_some_and(|at| n >= at) {
                        s.pause_at = None;
                        s.paused = true;
                    }
                    if s.paused && keyframe && s.resume_at.is_some_and(|at| n >= at) {
                        s.resume_at = None;
                        s.paused = false;
                        s.waiting_keyframe = true;
                        s.resuming = true;
                    }
                }
                if s.paused || !s.alive.load(Ordering::Relaxed) {
                    continue;
                }
                if s.waiting_keyframe {
                    if !keyframe {
                        continue;
                    }
                    s.waiting_keyframe = false;
                    if s.resuming {
                        s.resuming = false;
                        if let (Some(last), Some(k)) = (s.last_pts, video_pts) {
                            let gap = k.wrapping_sub(last) & TS_MASK;
                            s.ts_offset = (s.ts_offset + gap.saturating_sub(self.frame_ticks)) & TS_MASK;
                        }
                    }
                    out.extend_from_slice(&hdr);
                }
                if let Some(p) = video_pts {
                    // Keep the latest picture time (B-frames arrive out of order).
                    let later = s.last_pts.map_or(true, |l| (p.wrapping_sub(l) & TS_MASK) < (1 << 32));
                    if later {
                        s.last_pts = Some(p);
                    }
                }
                if s.ts_offset > 0 {
                    let mut copy = [0u8; TS];
                    copy.copy_from_slice(pkt);
                    shift_packet(&mut copy, s.ts_offset);
                    out.extend_from_slice(&copy);
                } else {
                    out.extend_from_slice(pkt);
                }
            }
            if let Some(r) = &mut self.replay {
                if keyframe {
                    let mut c = Vec::with_capacity(512 * 1024);
                    c.extend_from_slice(&hdr);
                    r.bytes += c.len();
                    r.chunks.push_back((Instant::now(), c));
                }
                if let Some((_, c)) = r.chunks.back_mut() {
                    c.extend_from_slice(pkt);
                    r.bytes += TS;
                }
            }
        }
        for (s, out) in self.sinks.iter_mut().zip(outs) {
            if out.is_empty() {
                continue;
            }
            let backlog = s.queue.push(out);
            if backlog > s.max_backlog {
                s.queue.clear();
                s.waiting_keyframe = true;
                s.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(r) = &mut self.replay {
            let now = Instant::now();
            // Keep whole keyframe groups; the oldest goes once the next one is already too old.
            while r.chunks.len() > 1 {
                let too_old = now.duration_since(r.chunks[1].0).as_secs_f64() > r.max_secs;
                if too_old || r.bytes > r.max_bytes {
                    let (_, c) = r.chunks.pop_front().unwrap();
                    r.bytes -= c.len();
                } else {
                    break;
                }
            }
        }
        self.sinks.retain(|s| s.alive.load(Ordering::Relaxed));
    }
}

// ---------------------------------------------------------------- encoder

struct Encoder {
    child: Child,
    video: Arc<VideoQueue>,
    audio: Arc<ByteQueue>,
    fanout: Arc<Mutex<Fanout>>,
    paused: bool,
    errors: Arc<Mutex<String>>,
    lagged: Arc<AtomicU64>,
    /// Pictures handed to this encoder so far.
    frames: AtomicU64,
    w: u32,
    h: u32,
}

impl Encoder {
    fn start(ffmpeg: &Path, s: &Settings, codec_args: Vec<String>, abitrate: u32) -> Result<Encoder, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let size = format!("{}x{}", s.out_w, s.out_h);
        let gop = (s.fps * 2).to_string();
        let mut args: Vec<String> = vec![
            "-hide_banner", "-loglevel", "error", "-nostats", "-thread_queue_size", "64", "-f", "rawvideo",
            "-pix_fmt", "bgra", "-s", &size, "-framerate", &s.fps.to_string(), "-i", "pipe:0",
            "-thread_queue_size", "1024", "-f", "s16le", "-ar", "48000", "-ac", "2", "-i",
            &format!("tcp://127.0.0.1:{port}"), "-map", "0:v", "-map", "1:a", "-c:v", "libx264",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        args.extend(codec_args);
        args.extend(
            ["-g", &gop, "-c:a", "aac", "-b:a", &format!("{abitrate}k"), "-f", "mpegts", "-muxdelay", "0",
                "-flush_packets", "1", "pipe:1"]
            .into_iter()
            .map(String::from),
        );
        let mut child = ffmpeg_command_prio(ffmpeg, s.priority)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Couldn't start ffmpeg: {e}"))?;

        let video = Arc::new(VideoQueue { q: Mutex::new((VecDeque::new(), false)), cv: Condvar::new() });
        let audio = ByteQueue::new();
        let fanout = Arc::new(Mutex::new(Fanout { frame_ticks: 90_000 / s.fps.max(1) as u64, ..Default::default() }));
        let errors = Arc::new(Mutex::new(String::new()));

        let mut stdin = child.stdin.take().unwrap();
        let vq = video.clone();
        std::thread::spawn(move || {
            while let Some((f, n)) = vq.pop() {
                for _ in 0..n {
                    if stdin.write_all(&f.data).is_err() {
                        return;
                    }
                }
            }
        });
        let aq = audio.clone();
        std::thread::spawn(move || {
            // Wait for ffmpeg to connect, but give up when the encoder is stopped first (for
            // example when ffmpeg failed to start), so this thread doesn't wait for ever.
            let _ = listener.set_nonblocking(true);
            let mut sock = loop {
                match listener.accept() {
                    Ok((sock, _)) => break sock,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && !aq.is_closed() => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => return,
                }
            };
            let _ = sock.set_nonblocking(false);
            let _ = sock.set_nodelay(true);
            while let Some(b) = aq.pop() {
                if sock.write_all(&b).is_err() {
                    return;
                }
            }
        });
        let mut stdout = child.stdout.take().unwrap();
        let fo = fanout.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; TS * 256];
            let mut pending: Vec<u8> = Vec::new();
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        pending.extend_from_slice(&buf[..n]);
                        let whole = pending.len() / TS * TS;
                        if whole > 0 {
                            fo.lock().unwrap().feed(&pending[..whole]);
                            pending.drain(..whole);
                        }
                    }
                }
            }
            // Encoder ended: let every sink finish its file.
            let mut f = fo.lock().unwrap();
            for s in &f.sinks {
                s.queue.close();
            }
            f.sinks.clear();
        });
        let mut stderr = child.stderr.take().unwrap();
        let er = errors.clone();
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            *er.lock().unwrap() = s;
        });
        Ok(Encoder {
            child,
            video,
            audio,
            fanout,
            paused: false,
            errors,
            lagged: Arc::new(AtomicU64::new(0)),
            frames: AtomicU64::new(0),
            w: s.out_w,
            h: s.out_h,
        })
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn error_text(&self) -> String {
        let e = self.errors.lock().unwrap().trim().to_string();
        if !e.is_empty() {
            let tail: Vec<&str> = e.lines().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect();
            crate::health::note_once(&format!("ffmpeg stopped, last output: {}", tail.join(" / ")));
        }
        if e.contains("Unknown encoder") || e.contains("libx264") {
            format!("This ffmpeg can't encode H.264 (libx264): {e}")
        } else if e.is_empty() {
            "The encoder stopped unexpectedly".into()
        } else {
            e.lines().last().unwrap_or("").to_string()
        }
    }

    fn add_sink(&self, sink: Sink) {
        self.fanout.lock().unwrap().sinks.push(sink);
    }

    fn remove_sink(&self, id: u64) {
        let mut f = self.fanout.lock().unwrap();
        for s in f.sinks.iter().filter(|s| s.id == id) {
            s.queue.close();
        }
        f.sinks.retain(|s| s.id != id);
    }

    fn has_users(&self) -> bool {
        let f = self.fanout.lock().unwrap();
        !f.sinks.is_empty() || f.replay.is_some()
    }

    fn stop(mut self) {
        self.video.close();
        self.audio.close();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = self.child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        });
    }
}

/// Start an ffmpeg that copies the TS stream into a file or to a server.
fn start_remux(ffmpeg: &Path, args: Vec<String>, id: u64, max_backlog: usize) -> Result<(Sink, Arc<Mutex<Child>>, Arc<Mutex<String>>), String> {
    let mut child = ffmpeg_command(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-f", "mpegts", "-i", "pipe:0", "-map", "0", "-c", "copy"])
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Couldn't start ffmpeg: {e}"))?;
    let stdin: ChildStdin = child.stdin.take().unwrap();
    // ffmpeg's error text, kept so a failed file or stream can say why.
    let err_text = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        let et = err_text.clone();
        std::thread::spawn(move || {
            // Keep only the latest non-empty line, as it arrives (bounded memory).
            let mut r = std::io::BufReader::new(stderr);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match std::io::BufRead::read_until(&mut r, b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let l = String::from_utf8_lossy(&buf);
                        let l = l.trim();
                        if !l.is_empty() {
                            *et.lock().unwrap() = l.chars().take(300).collect();
                        }
                    }
                }
            }
        });
    }
    let queue = ByteQueue::new();
    let alive = Arc::new(AtomicBool::new(true));
    let child = Arc::new(Mutex::new(child));
    let (q, a) = (queue.clone(), alive.clone());
    std::thread::spawn(move || {
        let mut stdin = stdin;
        while let Some(b) = q.pop() {
            if stdin.write_all(&b).is_err() {
                break;
            }
        }
        a.store(false, Ordering::Relaxed);
        drop(stdin); // ffmpeg finishes the file once its input closes
    });
    Ok((Sink::new(id, queue, alive, max_backlog), child, err_text))
}

/// The last line of ffmpeg's error text, as " (reason)" or nothing.
fn last_error_line(err: &Arc<Mutex<String>>) -> String {
    let e = err.lock().unwrap();
    match e.trim().lines().last() {
        Some(l) if !l.trim().is_empty() => format!(" ({})", redact_error(l.trim())),
        _ => String::new(),
    }
}

/// Hides URLs (stream keys) and file paths in an ffmpeg error line.
/// Every token with "://", a slash, a backslash or a drive letter becomes a placeholder.
fn redact_error(line: &str) -> String {
    line.split_whitespace()
        .map(|tok| {
            let b = tok.as_bytes();
            if tok.contains("://") {
                "<url>"
            } else if tok.contains('\\') || tok.starts_with('/') || tok.matches('/').count() >= 2 || (tok.contains('/') && tok.contains('.')) || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
                "<path>"
            } else {
                tok
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn file_args(format: RecFormat, path: &Path) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    match format {
        RecFormat::HybridMp4 => {
            a.extend(["-bsf:a", "aac_adtstoasc", "-movflags", "+frag_keyframe+empty_moov+default_base_moof"].map(String::from))
        }
        RecFormat::Mp4 | RecFormat::Mov | RecFormat::Mkv | RecFormat::Flv => {
            a.extend(["-bsf:a", "aac_adtstoasc"].map(String::from))
        }
        RecFormat::Ts => {}
    }
    a.push("-y".into());
    a.push(path.to_string_lossy().into_owned());
    a
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let p = dir.join(format!("{stem}.{ext}"));
    if !p.exists() {
        return p;
    }
    (2..).map(|n| dir.join(format!("{stem} ({n}).{ext}"))).find(|p| !p.exists()).unwrap()
}

// ---------------------------------------------------------------- the outputs the UI controls

struct Recording {
    sink: u64,
    own_encoder: bool,
    path: PathBuf,
    child: Arc<Mutex<Child>>,
    alive: Arc<AtomicBool>,
    err: Arc<Mutex<String>>,
    started: Instant,
    paused_at: Option<Instant>,
    paused_total: Duration,
}

struct Streaming {
    sink: u64,
    child: Arc<Mutex<Child>>,
    url: String,
    started: Instant,
    alive: Arc<AtomicBool>,
    err: Arc<Mutex<String>>,
    connected_at: Instant,
    dropped: Arc<AtomicU64>,
    retries: u32,
    total_fails: u32,
    reconnect_at: Option<Instant>,
    user_stopping: bool,
}

#[derive(Default)]
struct OutState {
    shared: Option<Encoder>,
    own: Option<Encoder>,
    rec: Option<Recording>,
    stream: Option<Streaming>,
    replay: bool,
    next_sink: u64,
    message: Option<(String, Instant)>,
    ffmpeg: Option<PathBuf>,
    /// A failure found after the file was already closed (set by a helper thread, shown by tick).
    late_error: Arc<Mutex<Option<String>>>,
}

pub struct Outputs {
    st: Mutex<OutState>,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub recording: Option<Duration>,
    pub rec_paused: bool,
    pub streaming: Option<Duration>,
    pub reconnecting: Option<(u32, u32)>,
    pub replay: bool,
    pub dropped: u64,
    pub lagged: u64,
    pub message: Option<String>,
    pub ffmpeg: bool,
}

impl Outputs {
    pub fn new(settings: &Settings) -> Arc<Outputs> {
        let o = Outputs { st: Mutex::new(OutState::default()) };
        o.st.lock().unwrap().ffmpeg = find_ffmpeg(&settings.ffmpeg_path);
        Arc::new(o)
    }

    pub fn ffmpeg(&self) -> Option<PathBuf> {
        self.st.lock().unwrap().ffmpeg.clone()
    }

    pub fn refresh_ffmpeg(&self, configured: &str) {
        self.st.lock().unwrap().ffmpeg = find_ffmpeg(configured);
    }

    pub fn any_active(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.rec.is_some() || st.stream.is_some() || st.replay
    }

    fn say(st: &mut OutState, text: impl Into<String>) {
        st.message = Some((text.into(), Instant::now()));
    }

    /// Called by the compositor for every output picture.
    pub fn push_video(&self, f: &Arc<Frame>) {
        let st = self.st.lock().unwrap();
        for e in [&st.shared, &st.own].into_iter().flatten() {
            if !e.paused && e.w == f.w && e.h == f.h {
                e.video.push(f, &e.lagged);
                e.frames.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Called by the mixer with 48 kHz stereo 16-bit sound.
    pub fn push_audio(&self, pcm: &[u8]) {
        let st = self.st.lock().unwrap();
        for e in [&st.shared, &st.own].into_iter().flatten() {
            if !e.paused {
                e.audio.push(pcm.to_vec());
            }
        }
    }

    fn ensure_shared(st: &mut OutState, s: &Settings) -> Result<(), String> {
        if let Some(e) = &mut st.shared {
            if e.alive() {
                return Ok(());
            }
            st.shared = None;
        }
        let ff = st.ffmpeg.clone().ok_or("ffmpeg wasn't found. Use Help > Install ffmpeg, or set its location in Settings > Output.")?;
        let v = s.video_bitrate.to_string() + "k";
        let codec = vec![
            "-preset".into(), s.preset.clone(), "-b:v".into(), v.clone(), "-minrate".into(), v.clone(),
            "-maxrate".into(), v.clone(), "-bufsize".into(), v, "-x264-params".into(), "nal-hrd=cbr".into(),
            "-pix_fmt".into(), "yuv420p".into(),
        ];
        st.shared = Some(Encoder::start(&ff, s, codec, s.audio_bitrate)?);
        Ok(())
    }

    fn drop_unused_shared(st: &mut OutState) {
        if st.shared.as_ref().is_some_and(|e| !e.has_users()) {
            st.shared.take().unwrap().stop();
        }
    }

    pub fn start_recording(&self, s: &Settings) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        if st.rec.is_some() {
            return Ok(());
        }
        let ff = st.ffmpeg.clone().ok_or("ffmpeg wasn't found. Use Help > Install ffmpeg, or set its location in Settings > Output.")?;
        let dir = PathBuf::from(&s.rec_path);
        std::fs::create_dir_all(&dir).map_err(|e| format!("Can't use the recording folder: {e}"))?;
        let path = unique_path(&dir, &crate::config::format_filename(&s.filename_format), s.rec_format.ext());
        st.next_sink += 1;
        let id = st.next_sink;
        let own = s.rec_quality != RecQuality::Stream;
        let (sink, child, err) = start_remux(&ff, file_args(s.rec_format, &path), id, 256 << 20)?;
        let alive = sink.alive.clone();
        if own {
            let codec: Vec<String> = match s.rec_quality {
                RecQuality::Lossless => ["-preset", "ultrafast", "-qp", "0", "-pix_fmt", "yuv444p"].map(String::from).to_vec(),
                q => vec![
                    "-preset".into(),
                    s.preset.clone(),
                    "-crf".into(),
                    crate::config::recording_crf(q, s.out_w, s.out_h).to_string(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ],
            };
            // 96 kbps per channel, like the original.
            let enc = match Encoder::start(&ff, s, codec, 96 * 2) {
                Ok(e) => e,
                Err(e) => {
                    // Let the file writer end instead of waiting for input for ever.
                    sink.queue.close();
                    return Err(e);
                }
            };
            enc.add_sink(sink);
            st.own = Some(enc);
        } else {
            if let Err(e) = Self::ensure_shared(&mut st, s) {
                sink.queue.close();
                return Err(e);
            }
            st.shared.as_ref().unwrap().add_sink(sink);
        }
        st.rec = Some(Recording {
            sink: id,
            own_encoder: own,
            path,
            child,
            alive,
            err,
            started: Instant::now(),
            paused_at: None,
            paused_total: Duration::ZERO,
        });
        Ok(())
    }

    pub fn stop_recording(&self) {
        let mut st = self.st.lock().unwrap();
        let Some(rec) = st.rec.take() else { return };
        if rec.own_encoder {
            if let Some(e) = st.own.take() {
                // Only stop the encoder: it still holds about a second of pictures, and when it
                // ends its reader closes the file after writing them.
                e.stop();
            }
        } else if let Some(e) = &st.shared {
            // The encoder still holds about a second of pictures: the file closes when the
            // picture shown at this moment comes out (or after 5 s, if it never does).
            let now = e.frames.load(Ordering::Relaxed);
            let (fanout, id) = (e.fanout.clone(), rec.sink);
            if let Some(s) = fanout.lock().unwrap().sinks.iter_mut().find(|s| s.id == id) {
                s.stop_at = Some(now);
            }
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(5));
                let mut f = fanout.lock().unwrap();
                for s in f.sinks.iter().filter(|s| s.id == id) {
                    s.queue.close();
                }
                f.sinks.retain(|s| s.id != id);
            });
        }
        let name = rec.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Self::say(&mut st, format!("Recording saved: {name}"));
        let (child, err, path, late) = (rec.child, rec.err, rec.path, st.late_error.clone());
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                let done = child.lock().unwrap().try_wait();
                if let Ok(Some(status)) = done {
                    std::thread::sleep(Duration::from_millis(200));
                    if !status.success() || !path.is_file() {
                        let msg = format!("Recording failed: the file could not be written{}", last_error_line(&err));
                        crate::health::tag("ERROR", &msg);
                        *late.lock().unwrap() = Some(msg);
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
    }

    pub fn toggle_pause(&self) {
        let mut st = self.st.lock().unwrap();
        let st = &mut *st;
        let Some(rec) = &mut st.rec else { return };
        let pause = rec.paused_at.is_none();
        match rec.paused_at.take() {
            Some(t) => rec.paused_total += t.elapsed(),
            None => rec.paused_at = Some(Instant::now()),
        }
        if rec.own_encoder {
            // Its own encoder simply gets no pictures or sound while paused.
            if let Some(enc) = &mut st.own {
                enc.paused = pause;
            }
        } else if let Some(enc) = &st.shared {
            // Sharing the stream's encoder: the file skips the paused part and its timestamps
            // are shifted on resume, so it plays without a gap.
            // Both take effect at the picture shown now, once it comes out of the encoder.
            let now = enc.frames.load(Ordering::Relaxed);
            let mut f = enc.fanout.lock().unwrap();
            if let Some(s) = f.sinks.iter_mut().find(|s| s.id == rec.sink) {
                if pause {
                    s.pause_at = Some(now);
                } else if s.pause_at.is_some() {
                    // Resumed before the pause point even came out: nothing to skip.
                    s.pause_at = None;
                } else {
                    s.resume_at = Some(now);
                }
            }
        }
    }

    fn stream_url(s: &Settings) -> Result<String, String> {
        let server = s.server.trim().trim_end_matches('/');
        if server.is_empty() {
            return Err("Set a server in Settings → Stream first.".into());
        }
        if s.stream_key.trim().is_empty() {
            Ok(server.to_string())
        } else {
            Ok(format!("{server}/{}", s.stream_key.trim()))
        }
    }

    fn open_stream_sink(st: &mut OutState, url: &str) -> Result<(u64, Arc<Mutex<Child>>, Arc<AtomicBool>, Arc<AtomicU64>, Arc<Mutex<String>>), String> {
        let ff = st.ffmpeg.clone().ok_or("ffmpeg wasn't found.")?;
        st.next_sink += 1;
        let id = st.next_sink;
        let args = ["-bsf:a", "aac_adtstoasc", "-f", "flv", "-flvflags", "no_duration_filesize", url].map(String::from).to_vec();
        // About 4 seconds of data may back up before frames are dropped.
        let (sink, child, err) = start_remux(&ff, args, id, 4 * 1024 * 1024)?;
        let (alive, dropped) = (sink.alive.clone(), sink.dropped.clone());
        st.shared.as_ref().ok_or("encoder not running")?.add_sink(sink);
        Ok((id, child, alive, dropped, err))
    }

    pub fn start_streaming(&self, s: &Settings) -> Result<(), String> {
        let url = Self::stream_url(s)?;
        let mut st = self.st.lock().unwrap();
        if st.stream.is_some() {
            return Ok(());
        }
        Self::ensure_shared(&mut st, s)?;
        let (sink, child, alive, dropped, err) = Self::open_stream_sink(&mut st, &url)?;
        st.stream = Some(Streaming {
            sink,
            child,
            url,
            started: Instant::now(),
            alive,
            err,
            connected_at: Instant::now(),
            dropped,
            retries: 0,
            total_fails: 0,
            reconnect_at: None,
            user_stopping: false,
        });
        Ok(())
    }

    pub fn stop_streaming(&self) {
        let mut st = self.st.lock().unwrap();
        let Some(mut s) = st.stream.take() else { return };
        s.user_stopping = true;
        if let Some(e) = &st.shared {
            e.remove_sink(s.sink);
        }
        let child = s.child.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            let _ = child.lock().unwrap().kill();
        });
        Self::drop_unused_shared(&mut st);
    }

    pub fn start_replay(&self, s: &Settings) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        if st.replay {
            return Ok(());
        }
        Self::ensure_shared(&mut st, s)?;
        st.shared.as_ref().unwrap().fanout.lock().unwrap().replay = Some(Replay {
            chunks: VecDeque::new(),
            bytes: 0,
            max_secs: s.replay_secs as f64,
            max_bytes: s.replay_mb as usize * 1024 * 1024,
        });
        st.replay = true;
        Ok(())
    }

    pub fn stop_replay(&self) {
        let mut st = self.st.lock().unwrap();
        if !st.replay {
            return;
        }
        st.replay = false;
        if let Some(e) = &st.shared {
            e.fanout.lock().unwrap().replay = None;
        }
        Self::drop_unused_shared(&mut st);
    }

    pub fn save_replay(&self, s: &Settings) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        let ff = st.ffmpeg.clone().ok_or("ffmpeg wasn't found.")?;
        let chunks: Vec<Vec<u8>> = {
            let e = st.shared.as_ref().ok_or("The replay buffer isn't running.")?;
            let f = e.fanout.lock().unwrap();
            let r = f.replay.as_ref().ok_or("The replay buffer isn't running.")?;
            r.chunks.iter().map(|(_, c)| c.clone()).collect()
        };
        if chunks.is_empty() {
            return Err("Nothing in the replay buffer yet.".into());
        }
        let dir = PathBuf::from(&s.rec_path);
        let _ = std::fs::create_dir_all(&dir);
        let stem = format!("Replay {}", crate::config::format_filename(&s.filename_format));
        let path = unique_path(&dir, &stem, s.rec_format.ext());
        let (sink, child, err) = start_remux(&ff, file_args(s.rec_format, &path), 0, usize::MAX)?;
        for c in chunks {
            sink.queue.push(c);
        }
        sink.queue.close();
        let (late, saved) = (st.late_error.clone(), path.clone());
        std::thread::spawn(move || {
            let status = child.lock().unwrap().wait();
            std::thread::sleep(Duration::from_millis(200));
            if !status.is_ok_and(|s| s.success()) || !saved.is_file() {
                let msg = format!("Replay could not be saved{}", last_error_line(&err));
                crate::health::tag("ERROR", &msg);
                *late.lock().unwrap() = Some(msg);
            }
        });
        Self::say(&mut st, format!("Replay saved: {}", path.file_name().unwrap_or_default().to_string_lossy()));
        Ok(())
    }

    /// Check on running outputs: reconnect a dropped stream, report an encoder that died.
    pub fn tick(&self, s: &Settings) {
        let mut st = self.st.lock().unwrap();
        let st = &mut *st;
        for which in 0..2 {
            let enc = if which == 0 { &mut st.shared } else { &mut st.own };
            if let Some(e) = enc {
                if !e.alive() {
                    let msg = e.error_text();
                    *enc = None;
                    st.message = Some((format!("Output stopped: {msg}"), Instant::now()));
                    if which == 0 {
                        st.stream = None;
                        st.replay = false;
                        if st.rec.as_ref().is_some_and(|r| !r.own_encoder) {
                            st.rec = None;
                        }
                    } else {
                        st.rec = None;
                    }
                }
            }
        }
        if st.rec.as_ref().is_some_and(|r| r.own_encoder) && st.own.is_none() {
            st.rec = None;
        }
        // The file writer died (disk full, folder blocked, drive removed): stop REC and say so.
        let rec_failed = st
            .rec
            .as_ref()
            .is_some_and(|r| !r.alive.load(Ordering::Relaxed) || matches!(r.child.lock().unwrap().try_wait(), Ok(Some(_))));
        if rec_failed {
            let rec = st.rec.take().unwrap();
            if rec.own_encoder {
                if let Some(e) = st.own.take() {
                    e.remove_sink(rec.sink);
                    e.stop();
                }
            } else if let Some(e) = &st.shared {
                e.remove_sink(rec.sink);
            }
            let msg = format!("Recording stopped: the file could not be written{}", last_error_line(&rec.err));
            crate::health::tag("ERROR", &msg);
            st.message = Some((msg, Instant::now()));
        }
        if let Some(msg) = st.late_error.lock().unwrap().take() {
            st.message = Some((msg, Instant::now()));
        }
        // Stream connection lost: try again after the retry delay, up to the retry limit.
        let mut reopen = None;
        if let Some(stream) = &mut st.stream {
            if !stream.alive.load(Ordering::Relaxed) && !stream.user_stopping {
                match stream.reconnect_at {
                    None if s.reconnect && stream.retries < s.max_retries && stream.total_fails < s.max_retries.saturating_mul(3) => {
                        stream.retries += 1;
                        stream.total_fails += 1;
                        stream.reconnect_at = Some(Instant::now() + Duration::from_secs(s.retry_delay as u64));
                    }
                    None => {
                        let why = last_error_line(&stream.err);
                        let msg = match stream.total_fails {
                            0 if !s.reconnect => format!("Disconnected from the streaming server (automatic reconnect is off){why}."),
                            0 => format!("Disconnected from the streaming server{why}."),
                            1 => format!("Disconnected from the streaming server after 1 try to reconnect{why}."),
                            n => format!("Disconnected from the streaming server after {n} tries to reconnect{why}."),
                        };
                        crate::health::tag("ERROR", &msg);
                        st.message = Some((msg, Instant::now()));
                        st.stream = None;
                    }
                    Some(t) if Instant::now() >= t => reopen = Some(stream.url.clone()),
                    Some(_) => {}
                }
            } else if stream.alive.load(Ordering::Relaxed) && stream.reconnect_at.is_none() && stream.connected_at.elapsed().as_secs() > 10 {
                stream.retries = 0;
                // Total only resets after a long stable connection.
                if stream.connected_at.elapsed().as_secs() > 60 {
                    stream.total_fails = 0;
                }
            }
        }
        if let Some(url) = reopen {
            match Self::open_stream_sink(st, &url) {
                Ok((sink, child, alive, dropped, err)) => {
                    if let Some(stream) = &mut st.stream {
                        stream.sink = sink;
                        stream.child = child;
                        stream.alive = alive;
                        stream.err = err;
                        stream.connected_at = Instant::now();
                        stream.dropped = dropped;
                        stream.reconnect_at = None;
                    }
                }
                Err(e) => {
                    st.message = Some((e, Instant::now()));
                    st.stream = None;
                }
            }
        }
        if st.shared.as_ref().is_some_and(|e| !e.has_users()) && st.stream.is_none() {
            st.shared.take().unwrap().stop();
        }
        if st.message.as_ref().is_some_and(|(_, t)| t.elapsed().as_secs() > 8) {
            st.message = None;
        }
    }

    pub fn status(&self) -> Status {
        let st = self.st.lock().unwrap();
        let lagged = [&st.shared, &st.own].into_iter().flatten().map(|e| e.lagged.load(Ordering::Relaxed)).sum();
        Status {
            recording: st.rec.as_ref().map(|r| {
                let paused = r.paused_at.map(|t| t.elapsed()).unwrap_or_default();
                r.started.elapsed().saturating_sub(r.paused_total + paused)
            }),
            rec_paused: st.rec.as_ref().is_some_and(|r| r.paused_at.is_some()),
            streaming: st.stream.as_ref().map(|s| s.started.elapsed()),
            reconnecting: st.stream.as_ref().and_then(|s| s.reconnect_at.map(|_| (s.retries, 0))),
            replay: st.replay,
            dropped: st.stream.as_ref().map(|s| s.dropped.load(Ordering::Relaxed)).unwrap_or(0),
            lagged,
            message: st.message.as_ref().map(|(m, _)| m.clone()),
            ffmpeg: st.ffmpeg.is_some(),
        }
    }

    pub fn shutdown(&self) {
        self.stop_recording();
        self.stop_streaming();
        self.stop_replay();
        let mut st = self.st.lock().unwrap();
        if let Some(e) = st.shared.take() {
            e.stop();
        }
        if let Some(e) = st.own.take() {
            e.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_hides_urls_and_paths() {
        let r = redact_error("rtmp://live.example.com/app/KEY123: I/O error");
        assert_eq!(r, "<url> I/O error");
        assert!(!r.contains("KEY123"));
        let r = redact_error(r"D:\Clients\Acme\take1.mkv: No space left on device");
        assert!(!r.contains("Acme") && r.ends_with("No space left on device"));
        assert_eq!(redact_error("Broken pipe"), "Broken pipe");
    }

    /// Records ~2 s of moving test pictures and silence with a pause in the middle, through the
    /// real ffmpeg pipeline. Skipped when ffmpeg isn't installed (as on the build server).
    #[test]
    fn records_and_pauses_a_file() {
        let Some(ff) = find_ffmpeg("") else { return };
        let dir = std::env::temp_dir().join(format!("lightcast-test-{}", std::process::id()));
        let s = Settings {
            out_w: 320,
            out_h: 180,
            fps: 30,
            rec_path: dir.to_string_lossy().into_owned(),
            rec_format: RecFormat::Mkv,
            ..Settings::default()
        };
        let o = Outputs::new(&s);
        o.start_recording(&s).expect("recording starts");
        let silence = vec![0u8; 1600 * 4];
        // Like the app, pictures keep coming after "stop" (the encoder runs behind).
        for i in 0..150u32 {
            if i == 30 || i == 60 {
                o.toggle_pause();
            }
            if i == 90 {
                o.stop_recording();
            }
            let mut f = Frame::new(320, 180, true);
            for (n, px) in f.data.chunks_exact_mut(4).enumerate() {
                px.copy_from_slice(&[(n as u32 + i * 4) as u8, 80, 160, 255]);
            }
            o.push_video(&Arc::new(f));
            o.push_audio(&silence);
            std::thread::sleep(Duration::from_millis(33));
        }
        std::thread::sleep(Duration::from_secs(2));
        let file = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).next().expect("a file");
        let info = probe_media(&ff, &file.to_string_lossy());
        assert_eq!(info.video, Some((320, 180)));
        assert!(info.audio);
        // 3 s recorded with 1 s paused: about 2 s long.
        let out = ffmpeg_command(&ff).args(["-hide_banner", "-i"]).arg(&file).output().unwrap();
        let text = String::from_utf8_lossy(&out.stderr).to_string();
        let d = text.split("Duration: ").nth(1).and_then(|t| t.get(..11)).unwrap_or("");
        let secs: f64 = d.rsplit(':').next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
        assert!((1.6..=2.4).contains(&secs), "duration {d}");
        o.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recording with its own encoder (High quality) keeps its last second when stopped: the
    /// file is closed only after the encoder has given out the pictures it was holding.
    #[test]
    fn own_quality_recording_keeps_its_end() {
        let Some(ff) = find_ffmpeg("") else { return };
        let dir = std::env::temp_dir().join(format!("lightcast-test-own-{}", std::process::id()));
        let s = Settings {
            out_w: 320,
            out_h: 180,
            fps: 30,
            rec_path: dir.to_string_lossy().into_owned(),
            rec_format: RecFormat::Mkv,
            rec_quality: RecQuality::HQ,
            ..Settings::default()
        };
        let o = Outputs::new(&s);
        o.start_recording(&s).expect("recording starts");
        let silence = vec![0u8; 1600 * 4];
        for i in 0..60u32 {
            let mut f = Frame::new(320, 180, true);
            for (n, px) in f.data.chunks_exact_mut(4).enumerate() {
                px.copy_from_slice(&[(n as u32 + i * 4) as u8, 80, 160, 255]);
            }
            o.push_video(&Arc::new(f));
            o.push_audio(&silence);
            std::thread::sleep(Duration::from_millis(33));
        }
        o.stop_recording();
        std::thread::sleep(Duration::from_secs(3));
        let file = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).next().expect("a file");
        let out = ffmpeg_command(&ff).args(["-hide_banner", "-i"]).arg(&file).output().unwrap();
        let text = String::from_utf8_lossy(&out.stderr).to_string();
        let d = text.split("Duration: ").nth(1).and_then(|t| t.get(..11)).unwrap_or("");
        let secs: f64 = d.rsplit(':').next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
        // 60 pictures at 30 fps: 2 s. Before the fix about 1 s went missing.
        assert!(secs >= 1.7, "duration {d}");
        o.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn fanout_waits_for_keyframe() {
        let mut f = Fanout::default();
        f.video_pid = Some(0x100);
        let q = ByteQueue::new();
        f.sinks.push(Sink::new(1, q.clone(), Arc::new(AtomicBool::new(true)), usize::MAX));
        let mut plain = [0u8; TS];
        plain[0] = 0x47;
        plain[1] = 0x41;
        plain[2] = 0x00;
        plain[3] = 0x10;
        let mut key = plain;
        key[3] = 0x30;
        key[4] = 7;
        key[5] = 0x40;
        f.feed(&plain);
        assert_eq!(q.q.lock().unwrap().1, 0);
        f.feed(&key);
        assert_eq!(q.q.lock().unwrap().1, TS);
    }
}
