//! Audio: captures microphones and desktop sound, applies filters and volume, measures levels
//! and mixes everything to 48 kHz stereo for the encoder.

use crate::config::{AudioFilter, Collection, SourceKind};
use crate::sources::Shared;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const RATE: u32 = 48000;
/// Meter falls by this many dB per second (read from the original, see MECHANICS.md).
pub const METER_DECAY_DB_PER_SEC: f32 = 23.53;
pub const METER_MIN_DB: f32 = -60.0;

/// Interleaved stereo samples at 48 kHz waiting to be mixed.
#[derive(Default)]
pub struct AudioBuf {
    q: Mutex<VecDeque<f32>>,
}

impl AudioBuf {
    pub fn push(&self, samples: &[f32]) {
        let mut q = self.q.lock().unwrap();
        q.extend(samples.iter().copied());
        // Device clocks drift a little against ours: never keep more than half a second.
        let max = (RATE as usize) * 2 / 2;
        if q.len() > max {
            let drop = q.len() - (RATE as usize * 2) / 10;
            q.drain(..drop & !1);
        }
    }
    pub(crate) fn pull(&self, out: &mut [f32]) {
        let mut q = self.q.lock().unwrap();
        let n = out.len().min(q.len()) & !1;
        for (o, s) in out.iter_mut().zip(q.drain(..n)) {
            *o = s;
        }
        for o in out[n..].iter_mut() {
            *o = 0.0;
        }
    }
}

#[derive(Clone, Copy)]
pub struct Meter {
    /// Displayed peak per channel in dB (falls slowly).
    pub peak: [f32; 2],
    /// Highest peak in the last few seconds.
    pub hold: [f32; 2],
    hold_time: [f32; 2],
}

impl Default for Meter {
    /// Silent: a new meter starts empty instead of full and falling.
    fn default() -> Self {
        let silent = METER_MIN_DB - 1.0;
        Meter { peak: [silent; 2], hold: [silent; 2], hold_time: [0.0; 2] }
    }
}

pub struct AudioState {
    pub meters: Mutex<HashMap<u64, Meter>>,
    pub devices_in: Mutex<Vec<String>>,
    pub devices_out: Mutex<Vec<String>>,
}

pub fn to_db(v: f32) -> f32 {
    if v <= 1e-6 {
        -120.0
    } else {
        20.0 * v.log10()
    }
}

pub fn from_db(db: f32) -> f32 {
    if db <= -99.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

/// Simple linear resampler from a device rate to 48 kHz, stereo in and out.
struct Resampler {
    ratio: f64,
    pos: f64,
    last: [f32; 2],
}

impl Resampler {
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if (self.ratio - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
            return;
        }
        let frames = input.len() / 2;
        let get = |i: isize, c: usize, last: &[f32; 2]| if i < 0 { last[c] } else { input[i as usize * 2 + c] };
        while self.pos < frames as f64 {
            let i = self.pos.floor() as isize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..2 {
                let a = get(i - 1, c, &self.last);
                let b = get(i, c, &self.last);
                out.push(a + (b - a) * t);
            }
            self.pos += self.ratio;
        }
        self.pos -= frames as f64;
        if frames > 0 {
            self.last = [input[(frames - 1) * 2], input[(frames - 1) * 2 + 1]];
        }
    }
}

fn find_device(host: &cpal::Host, name: &str, output: bool) -> Option<cpal::Device> {
    if name.is_empty() {
        return if output { host.default_output_device() } else { host.default_input_device() };
    }
    let list = if output { host.output_devices().ok()?.collect::<Vec<_>>() } else { host.input_devices().ok()?.collect() };
    list.into_iter()
        .find(|d| d.description().map(|x| x.name() == name).unwrap_or(false))
        .or_else(|| if output { host.default_output_device() } else { host.default_input_device() })
}

/// Open a capture stream. For an output device this records what it plays (loopback).
/// Whether a stream error means the stream has stopped. A glitch (Xrun, which Windows reports
/// right after a stream starts and now and then while running), a refused real-time boost or a
/// followed default-device change leave the stream running; closing it for those lost up to 3 s
/// of sound each time.
fn stream_must_reopen(kind: cpal::ErrorKind) -> bool {
    !matches!(kind, cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied | cpal::ErrorKind::DeviceChanged)
}

fn open_stream(host: &cpal::Host, name: &str, output: bool, buf: Arc<AudioBuf>, failed: Arc<std::sync::atomic::AtomicBool>) -> Option<cpal::Stream> {
    let dev = find_device(host, name, output)?;
    let cfg = if output { dev.default_output_config().ok()? } else { dev.default_input_config().ok()? };
    let channels = cfg.channels() as usize;
    let rate = cfg.sample_rate();
    let mut rs = Resampler { ratio: rate as f64 / RATE as f64, pos: 0.0, last: [0.0; 2] };
    let mut stereo: Vec<f32> = Vec::new();
    let mut out: Vec<f32> = Vec::new();
    let mut feed = move |frames: &mut dyn Iterator<Item = (f32, f32)>| {
        stereo.clear();
        for (l, r) in frames {
            stereo.push(l);
            stereo.push(r);
        }
        out.clear();
        rs.process(&stereo, &mut out);
        buf.push(&out);
    };
    // A stream error that means the device is gone (unplugged, invalidated) lets the mixer reopen it.
    let err = move |e: cpal::Error| {
        if std::env::var_os("LIGHTCAST_AUDIO_DEBUG").is_some() {
            eprintln!("audio stream error (output={output}): {e:?}");
        }
        if stream_must_reopen(e.kind()) {
            failed.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let config = cfg.config();
    let stream = match cfg.sample_format() {
        cpal::SampleFormat::F32 => dev
            .build_input_stream::<f32, _, _>(
                config,
                move |data: &[f32], _| {
                    let mut it = data.chunks_exact(channels).map(|c| (c[0], if channels > 1 { c[1] } else { c[0] }));
                    feed(&mut it)
                },
                err,
                None,
            )
            .ok()?,
        cpal::SampleFormat::I16 => dev
            .build_input_stream::<i16, _, _>(
                config,
                move |data: &[i16], _| {
                    let s = |v: i16| v as f32 / 32768.0;
                    let mut it =
                        data.chunks_exact(channels).map(|c| (s(c[0]), if channels > 1 { s(c[1]) } else { s(c[0]) }));
                    feed(&mut it)
                },
                err,
                None,
            )
            .ok()?,
        cpal::SampleFormat::I32 => dev
            .build_input_stream::<i32, _, _>(
                config,
                move |data: &[i32], _| {
                    let s = |v: i32| v as f32 / 2147483648.0;
                    let mut it =
                        data.chunks_exact(channels).map(|c| (s(c[0]), if channels > 1 { s(c[1]) } else { s(c[0]) }));
                    feed(&mut it)
                },
                err,
                None,
            )
            .ok()?,
        _ => return None,
    };
    stream.play().ok()?;
    Some(stream)
}

pub fn list_devices() -> (Vec<String>, Vec<String>) {
    let host = cpal::default_host();
    let names = |it: Option<Vec<cpal::Device>>| -> Vec<String> {
        it.unwrap_or_default().iter().filter_map(|d| d.description().ok().map(|x| x.name().to_string())).collect()
    };
    let ins = names(host.input_devices().ok().map(|d| d.collect()));
    let outs = names(host.output_devices().ok().map(|d| d.collect()));
    (ins, outs)
}

/// Per-source filter memory (noise gate and compressor envelopes).
#[derive(Default, Clone)]
struct FilterState {
    gate_open: bool,
    gate_gain: f32,
    gate_hold: f32,
    env: f32,
    /// The compressor's own level reading (the gate has `env`), so the two don't disturb each other.
    comp_env: f32,
}

fn apply_filters(filters: &[AudioFilter], st: &mut FilterState, buf: &mut [f32]) {
    let dt = 1.0 / RATE as f32;
    for f in filters {
        match *f {
            AudioFilter::Gain { db } => {
                let g = from_db(db);
                buf.iter_mut().for_each(|s| *s *= g);
            }
            AudioFilter::NoiseGate { open_db, close_db, hold_ms } => {
                let (open, close) = (from_db(open_db), from_db(close_db));
                for fr in buf.chunks_exact_mut(2) {
                    let level = fr[0].abs().max(fr[1].abs());
                    st.env = level.max(st.env * (1.0 - dt / 0.01));
                    if st.env >= open {
                        st.gate_open = true;
                        st.gate_hold = hold_ms / 1000.0;
                    } else if st.env < close && st.gate_open {
                        st.gate_hold -= dt;
                        if st.gate_hold <= 0.0 {
                            st.gate_open = false;
                        }
                    }
                    // 25 ms attack, 150 ms release.
                    let target = if st.gate_open { 1.0 } else { 0.0 };
                    let speed = if st.gate_open { dt / 0.025 } else { dt / 0.15 };
                    st.gate_gain += (target - st.gate_gain).clamp(-speed, speed);
                    fr[0] *= st.gate_gain;
                    fr[1] *= st.gate_gain;
                }
            }
            AudioFilter::Compressor { ratio, threshold_db, output_db } => {
                let makeup = from_db(output_db);
                let ratio = ratio.max(1.0);
                for fr in buf.chunks_exact_mut(2) {
                    let level = fr[0].abs().max(fr[1].abs());
                    let coef = if level > st.comp_env { dt / 0.006 } else { dt / 0.06 };
                    st.comp_env += (level - st.comp_env) * coef.min(1.0);
                    let over = to_db(st.comp_env) - threshold_db;
                    let gain = if over > 0.0 { from_db(-over * (1.0 - 1.0 / ratio)) } else { 1.0 } * makeup;
                    fr[0] *= gain;
                    fr[1] *= gain;
                }
            }
            AudioFilter::Limiter { threshold_db } => {
                let t = from_db(threshold_db);
                for s in buf.iter_mut() {
                    *s = s.clamp(-t, t);
                }
            }
        }
    }
}

/// Which sources should be heard: Desktop Audio and Mic/Aux, plus audio sources visible in the live scene.
fn active_audio(c: &Collection) -> Vec<(u64, SourceKind, Vec<AudioFilter>, f32, bool)> {
    let mut ids: Vec<u64> = c.global_audio.clone();
    if let Some(s) = c.scenes.get(c.program) {
        for it in s.items.iter().filter(|i| i.visible) {
            if !ids.contains(&it.source) {
                ids.push(it.source);
            }
        }
    }
    ids.iter()
        .filter_map(|id| c.source(*id))
        .filter(|s| s.kind.has_audio())
        .map(|s| {
            let filters = s.audio_filters.iter().filter(|f| f.enabled).map(|f| f.filter.clone()).collect();
            (s.id, s.kind.clone(), filters, s.volume_db, s.muted)
        })
        .collect()
}

pub fn start(
    coll: Arc<Mutex<Collection>>,
    shared: Arc<Shared>,
    outputs: Arc<crate::output::Outputs>,
) -> Arc<AudioState> {
    let (ins, outs) = list_devices();
    let state = Arc::new(AudioState {
        meters: Mutex::new(HashMap::new()),
        devices_in: Mutex::new(ins),
        devices_out: Mutex::new(outs),
    });
    let st = state.clone();
    std::thread::Builder::new()
        .name("audio-mixer".into())
        .spawn(move || mixer(coll, shared, outputs, st))
        .expect("audio thread");
    state
}

fn mixer(
    coll: Arc<Mutex<Collection>>,
    shared: Arc<Shared>,
    outputs: Arc<crate::output::Outputs>,
    state: Arc<AudioState>,
) {
    let host = cpal::default_host();
    // id -> (device key, stream). Streams live on this thread; a cpal stream or an app capture,
    // kept only so it runs until dropped.
    let mut streams: HashMap<u64, (SourceKind, Option<Box<dyn std::any::Any>>, Arc<std::sync::atomic::AtomicBool>, Instant)> =
        HashMap::new();
    let mut lost: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut fstate: HashMap<u64, FilterState> = HashMap::new();
    let start = Instant::now();
    let mut produced: u64 = 0;
    let mut mix: Vec<f32> = Vec::new();
    let mut tmp: Vec<f32> = Vec::new();
    let mut pcm: Vec<u8> = Vec::new();
    let mut last_tick = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(10));
        let active = active_audio(&coll.lock().unwrap());

        // Open and close device streams to match.
        streams.retain(|id, (k, ..)| active.iter().any(|(i, kk, ..)| i == id && kk == k));
        for (id, kind, ..) in &active {
            let (name, output) = match kind {
                SourceKind::AudioInput { device } => (device.clone(), false),
                SourceKind::AudioOutput { device } => (device.clone(), true),
                SourceKind::AppAudio { exe } => (exe.clone(), false),
                _ => continue,
            };
            let app = matches!(kind, SourceKind::AppAudio { .. });
            // Not open yet, or it failed to open or its device went away: try again every 3 s.
            let retry = streams
                .get(id)
                .map_or(true, |(_, s, f, t)| (s.is_none() || f.load(std::sync::atomic::Ordering::Relaxed)) && t.elapsed().as_secs() >= 3);
            if retry {
                let replacing = streams.contains_key(id);
                let buf = Arc::new(AudioBuf::default());
                shared.audio.lock().unwrap().insert(*id, buf.clone());
                let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                if app && streams.get(id).is_some_and(|(_, s, ..)| s.is_some()) {
                    crate::health::note("app audio stopped");
                }
                // App audio: why it failed (generic text, never the program's name).
                let mut why = None;
                let s: Option<Box<dyn std::any::Any>> = if app {
                    match crate::appaudio::open(&name, buf, failed.clone()) {
                        Ok(c) => Some(Box::new(c)),
                        Err(e) => {
                            why = Some(e);
                            None
                        }
                    }
                } else {
                    open_stream(&host, &name, output, buf, failed.clone()).map(|s| Box::new(s) as Box<dyn std::any::Any>)
                };
                let ok = s.is_some();
                streams.insert(*id, (kind.clone(), s, failed, Instant::now()));
                let what = if app { "app audio" } else if output { "desktop audio" } else { "microphone" };
                if std::env::var_os("LIGHTCAST_AUDIO_DEBUG").is_some() {
                    eprintln!("audio: {what} {} ({})", if replacing { "reopened" } else { "opened" }, if ok { "ok" } else { "failed" });
                }
                if !ok {
                    if lost.insert(*id) {
                        match why {
                            Some(w) => crate::health::note(w),
                            None => crate::health::note(&format!("{what} device not available; trying again every 3 s")),
                        }
                    }
                } else if app {
                    lost.remove(id);
                    crate::health::note("app audio started");
                } else if lost.remove(id) {
                    crate::health::note(&format!("{what} device opened again"));
                } else if replacing {
                    crate::health::note_once(&format!("{what} device error; reopening"));
                }
            }
        }

        // How many samples are due by the wall clock (keeps sound in step with the picture).
        let due = (start.elapsed().as_secs_f64() * RATE as f64) as u64;
        let frames = (due - produced).min(RATE as u64 / 5) as usize;
        produced = due;
        if frames == 0 {
            continue;
        }
        let dt = last_tick.elapsed().as_secs_f32();
        last_tick = Instant::now();
        mix.clear();
        mix.resize(frames * 2, 0.0);
        tmp.resize(frames * 2, 0.0);
        let bufs = shared.audio.lock().unwrap().clone();
        let mut meters = state.meters.lock().unwrap();
        for (id, _, filters, vol_db, muted) in &active {
            match bufs.get(id) {
                Some(b) => b.pull(&mut tmp),
                None => tmp.iter_mut().for_each(|s| *s = 0.0),
            }
            apply_filters(filters, fstate.entry(*id).or_default(), &mut tmp);
            let gain = if *muted { 0.0 } else { from_db(*vol_db) };
            let mut peak = [0f32; 2];
            for (m, fr) in mix.chunks_exact_mut(2).zip(tmp.chunks_exact(2)) {
                let (l, r) = (fr[0] * gain, fr[1] * gain);
                peak[0] = peak[0].max(l.abs());
                peak[1] = peak[1].max(r.abs());
                m[0] += l;
                m[1] += r;
            }
            let m = meters.entry(*id).or_default();
            for c in 0..2 {
                let db = to_db(peak[c]).max(METER_MIN_DB - 1.0);
                m.peak[c] = db.max(m.peak[c] - METER_DECAY_DB_PER_SEC * dt);
                if db >= m.hold[c] || m.hold_time[c] <= 0.0 {
                    m.hold[c] = db;
                    m.hold_time[c] = 3.0;
                } else {
                    m.hold_time[c] -= dt;
                }
            }
        }
        meters.retain(|id, _| active.iter().any(|(i, ..)| i == id));
        drop(meters);

        pcm.clear();
        for s in &mix {
            pcm.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        outputs.push_audio(&pcm);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn glitches_do_not_close_a_device() {
        use cpal::ErrorKind::*;
        for k in [Xrun, RealtimeDenied, DeviceChanged] {
            assert!(!super::stream_must_reopen(k), "{k:?}");
        }
        for k in [DeviceNotAvailable, StreamInvalidated, HostUnavailable] {
            assert!(super::stream_must_reopen(k), "{k:?}");
        }
    }

    #[test]
    fn new_meters_start_silent() {
        let m = super::Meter::default();
        assert!(m.peak.iter().chain(m.hold.iter()).all(|&db| db < super::METER_MIN_DB));
    }
}
