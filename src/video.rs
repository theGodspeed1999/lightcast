//! The compositor: draws the live scene at the output size, on the CPU, at a fixed frame rate.
//! Drawing straight at the output size (not the bigger canvas) is the main saving on a PC with
//! no graphics card.

use crate::capture::{Frame, FramePool};
use crate::config::{Collection, Settings, SourceKind, Transform, TransitionKind, VideoFilter};
use crate::sources::{Shared, WorkerEnv, WorkerSet};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct VideoState {
    pub program: Mutex<Option<Arc<Frame>>>,
    pub preview: Mutex<Option<Arc<Frame>>>,
    /// Latest picture size of each source, used for "natural size".
    pub sizes: Mutex<HashMap<u64, (u32, u32)>>,
    pub transition: Mutex<Option<(usize, Instant)>>,
    pub frames: AtomicU64,
    pub late: AtomicU64,
    pub render_us: AtomicU64,
    pub fps_x100: AtomicU64,
}

struct Item {
    source: u64,
    t: Transform,
    filters: Vec<VideoFilter>,
}

fn scene_items(c: &Collection, scene: usize) -> Vec<Item> {
    let Some(s) = c.scenes.get(scene) else { return vec![] };
    s.items
        .iter()
        .filter(|i| i.visible)
        .filter_map(|i| {
            let src = c.source(i.source)?;
            if !src.kind.has_video() {
                return None;
            }
            Some(Item {
                source: i.source,
                t: i.t,
                filters: src.video_filters.iter().filter(|f| f.enabled).map(|f| f.filter.clone()).collect(),
            })
        })
        .collect()
}

pub fn start(
    coll: Arc<Mutex<Collection>>,
    settings: Arc<Mutex<Settings>>,
    shared: Arc<Shared>,
    outputs: Arc<crate::output::Outputs>,
) -> Arc<VideoState> {
    let state = Arc::new(VideoState {
        program: Mutex::new(None),
        preview: Mutex::new(None),
        sizes: Mutex::new(HashMap::new()),
        transition: Mutex::new(None),
        frames: AtomicU64::new(0),
        late: AtomicU64::new(0),
        render_us: AtomicU64::new(0),
        fps_x100: AtomicU64::new(0),
    });
    let st = state.clone();
    std::thread::Builder::new()
        .name("compositor".into())
        .spawn(move || run(coll, settings, shared, outputs, st))
        .expect("compositor thread");
    state
}

fn run(
    coll: Arc<Mutex<Collection>>,
    settings: Arc<Mutex<Settings>>,
    shared: Arc<Shared>,
    outputs: Arc<crate::output::Outputs>,
    state: Arc<VideoState>,
) {
    let mut workers = WorkerSet::new();
    let mut pool = FramePool::new();
    let mut preview_pool = FramePool::new();
    let mut scratch: Vec<u8> = Vec::new();
    let mut fade_a: Vec<u8> = Vec::new();
    let start = Instant::now();
    let mut ticks: u64 = 0;
    let mut fps_window = (Instant::now(), 0u32);
    let mut last_fps = 0;
    loop {
        let s = settings.lock().unwrap().clone();
        if s.fps != last_fps {
            last_fps = s.fps;
            ticks = (start.elapsed().as_secs_f64() * s.fps as f64) as u64;
        }
        let period = 1.0 / s.fps.max(1) as f64;
        let target = start + Duration::from_secs_f64(ticks as f64 * period);
        let now = Instant::now();
        if target > now {
            std::thread::sleep(target - now);
        }
        ticks += 1;

        let t0 = Instant::now();
        let (cw, ch) = (s.base_w as f32, s.base_h as f32);
        let (ow, oh) = (s.out_w, s.out_h);
        let (program_items, preview_items, prev_items, fade, wanted) = {
            let c = coll.lock().unwrap();
            let program_items = scene_items(&c, c.program);
            let preview_items =
                if s.studio_mode && s.show_preview { Some(scene_items(&c, c.preview)) } else { None };
            let mut tr = state.transition.lock().unwrap();
            let mut prev_items = None;
            let mut fade = 1.0f32;
            if let Some((from, t)) = *tr {
                let p = t.elapsed().as_secs_f32() * 1000.0 / c.transition_ms.max(1) as f32;
                if p >= 1.0 || c.transition == TransitionKind::Cut || from == c.program {
                    *tr = None;
                } else {
                    prev_items = Some(scene_items(&c, from));
                    fade = p;
                }
            }
            drop(tr);
            // Sources to keep running: everything we are about to draw, plus media in the live scene.
            let mut wanted: Vec<(u64, SourceKind)> = Vec::new();
            let lists = [Some(&program_items), preview_items.as_ref(), prev_items.as_ref()];
            for list in lists.into_iter().flatten() {
                for it in list {
                    if !wanted.iter().any(|(i, _)| *i == it.source) {
                        if let Some(src) = c.source(it.source) {
                            wanted.push((it.source, src.kind.clone()));
                        }
                    }
                }
            }
            (program_items, preview_items, prev_items, fade, wanted)
        };
        let env = WorkerEnv { fps: s.fps, out_w: ow, out_h: oh, ffmpeg: outputs.ffmpeg() };
        workers.sync(&wanted, &shared, &env);

        let frames = shared.frames.lock().unwrap().clone();
        {
            let mut sizes = state.sizes.lock().unwrap();
            sizes.clear();
            sizes.extend(frames.iter().map(|(k, f)| (*k, (f.w, f.h))));
        }
        let sx = ow as f32 / cw;
        let sy = oh as f32 / ch;

        let mut out = pool.get(ow, oh, true);
        {
            let f = Arc::get_mut(&mut out).expect("unshared");
            draw_scene(&mut f.data, ow, oh, &program_items, &frames, sx, sy, &mut scratch);
            if let Some(prev) = &prev_items {
                fade_a.resize(f.data.len(), 0);
                draw_scene(&mut fade_a, ow, oh, prev, &frames, sx, sy, &mut scratch);
                crossfade(&mut f.data, &fade_a, fade);
            }
        }
        outputs.push_video(&out);
        *state.program.lock().unwrap() = Some(out.clone());
        pool.give_back(out);

        if let Some(items) = preview_items {
            let mut p = preview_pool.get(ow, oh, true);
            let f = Arc::get_mut(&mut p).expect("unshared");
            draw_scene(&mut f.data, ow, oh, &items, &frames, sx, sy, &mut scratch);
            *state.preview.lock().unwrap() = Some(p.clone());
            preview_pool.give_back(p);
        } else {
            *state.preview.lock().unwrap() = None;
        }

        let used = t0.elapsed();
        state.render_us.store(used.as_micros() as u64, Ordering::Relaxed);
        state.frames.fetch_add(1, Ordering::Relaxed);
        if used.as_secs_f64() > period {
            state.late.fetch_add(1, Ordering::Relaxed);
        }
        fps_window.1 += 1;
        if fps_window.0.elapsed() >= Duration::from_secs(1) {
            let fps = fps_window.1 as f64 / fps_window.0.elapsed().as_secs_f64();
            state.fps_x100.store((fps * 100.0) as u64, Ordering::Relaxed);
            fps_window = (Instant::now(), 0);
        }
        // If we fell far behind (PC asleep, debugger), don't try to catch up all at once.
        let behind = start.elapsed().as_secs_f64() * s.fps as f64 - ticks as f64;
        if behind > s.fps as f64 {
            ticks = (start.elapsed().as_secs_f64() * s.fps as f64) as u64;
        }
    }
}

fn crossfade(dst: &mut [u8], from: &[u8], t: f32) {
    let b = (t.clamp(0.0, 1.0) * 256.0) as u32;
    let a = 256 - b;
    for (d, s) in dst.iter_mut().zip(from) {
        *d = ((*d as u32 * b + *s as u32 * a) >> 8) as u8;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_scene(
    canvas: &mut [u8],
    w: u32,
    h: u32,
    items: &[Item],
    frames: &HashMap<u64, Arc<Frame>>,
    sx: f32,
    sy: f32,
    scratch: &mut Vec<u8>,
) {
    // Black background.
    for px in canvas.chunks_exact_mut(4) {
        px.copy_from_slice(&[0, 0, 0, 255]);
    }
    for it in items {
        let Some(f) = frames.get(&it.source) else { continue };
        let (iw, ih) = if it.t.w <= 0.0 || it.t.h <= 0.0 { (f.w as f32, f.h as f32) } else { (it.t.w, it.t.h) };
        let dst = (it.t.x * sx, it.t.y * sy, iw * sx, ih * sy);
        draw_item(canvas, w, h, f, dst, &it.filters, scratch);
    }
}

/// A destination rectangle clipped to the canvas, with how it maps back onto the source.
struct Mapping {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    /// Source position (16.16 fixed point) for each destination column / row.
    xs: Vec<(u32, u32)>,
    ys: Vec<(u32, u32)>,
}

fn mapping(cw: u32, ch: u32, src: (f32, f32, f32, f32), sw: u32, sh: u32, dst: (f32, f32, f32, f32)) -> Option<Mapping> {
    let (dx, dy, dw, dh) = dst;
    if dw < 0.5 || dh < 0.5 {
        return None;
    }
    let x0 = dx.max(0.0).round() as i64;
    let y0 = dy.max(0.0).round() as i64;
    let x1 = ((dx + dw).round() as i64).min(cw as i64);
    let y1 = ((dy + dh).round() as i64).min(ch as i64);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (srcx, srcy, srcw, srch) = src;
    let axis = |from: i64, to: i64, d0: f32, dlen: f32, s0: f32, slen: f32, smax: u32| -> Vec<(u32, u32)> {
        let step = slen / dlen;
        (from..to)
            .map(|p| {
                let u = (s0 + (p as f32 + 0.5 - d0) * step - 0.5).clamp(0.0, smax as f32 - 1.0);
                let i = u.floor() as u32;
                let frac = ((u - i as f32) * 256.0) as u32;
                (i, frac)
            })
            .collect()
    };
    Some(Mapping {
        x0: x0 as u32,
        y0: y0 as u32,
        x1: x1 as u32,
        y1: y1 as u32,
        xs: axis(x0, x1, dx, dw, srcx, srcw, sw),
        ys: axis(y0, y1, dy, dh, srcy, srch, sh),
    })
}

/// Bilinear-scale the source into `out` rows (each `stride` bytes, starting at the mapping's x0).
fn scale_rows(f: &Frame, m: &Mapping, out: &mut [u8], stride: usize, row_from: usize) {
    let sw = f.w as usize;
    let sh = f.h as usize;
    let data = &f.data;
    let rows = out.len() / stride;
    for r in 0..rows {
        let (y, fy) = m.ys[row_from + r];
        let y = y as usize;
        let y2 = (y + 1).min(sh - 1);
        let row_a = &data[y * sw * 4..(y + 1) * sw * 4];
        let row_b = &data[y2 * sw * 4..(y2 + 1) * sw * 4];
        let o = &mut out[r * stride..r * stride + m.xs.len() * 4];
        for (c, &(x, fx)) in m.xs.iter().enumerate() {
            let x = x as usize;
            let x2 = (x + 1).min(sw - 1);
            let (ia, ib) = (x * 4, x2 * 4);
            for k in 0..4 {
                let top = row_a[ia + k] as u32 * (256 - fx) + row_a[ib + k] as u32 * fx;
                let bot = row_b[ia + k] as u32 * (256 - fx) + row_b[ib + k] as u32 * fx;
                o[c * 4 + k] = ((top * (256 - fy) + bot * fy) >> 16) as u8;
            }
        }
    }
}

/// Split the work over a few CPU cores (the i5 has six).
fn parallel_rows(buf: &mut [u8], stride: usize, job: impl Fn(&mut [u8], usize) + Sync) {
    let rows = buf.len() / stride.max(1);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 4);
    if rows < 64 || threads == 1 {
        job(buf, 0);
        return;
    }
    let per = rows.div_ceil(threads);
    std::thread::scope(|s| {
        for (i, chunk) in buf.chunks_mut(per * stride).enumerate() {
            let job = &job;
            s.spawn(move || job(chunk, i * per));
        }
    });
}

fn draw_item(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    f: &Frame,
    dst: (f32, f32, f32, f32),
    filters: &[VideoFilter],
    scratch: &mut Vec<u8>,
) {
    // Crop filters cut the source before it's scaled.
    let (mut l, mut t, mut r, mut b) = (0u32, 0u32, 0u32, 0u32);
    for fl in filters {
        if let VideoFilter::Crop { left, top, right, bottom } = fl {
            l = l.saturating_add(*left);
            t = t.saturating_add(*top);
            r = r.saturating_add(*right);
            b = b.saturating_add(*bottom);
        }
    }
    if l.saturating_add(r) >= f.w || t.saturating_add(b) >= f.h {
        return;
    }
    let (cropw, croph) = ((f.w - l - r) as f32, (f.h - t - b) as f32);
    // The item rectangle keeps its size; crop shows less of the source in it, like the original.
    let (dx, dy, dw, dh) = dst;
    let sxr = dw / f.w as f32;
    let syr = dh / f.h as f32;
    let dst = (dx + l as f32 * sxr, dy + t as f32 * syr, cropw * sxr, croph * syr);
    let colour_filters: Vec<&VideoFilter> = filters.iter().filter(|f| !matches!(f, VideoFilter::Crop { .. })).collect();

    if let Some(c) = f.solid {
        let Some(m) = mapping(cw, ch, (0.0, 0.0, 1.0, 1.0), 1, 1, dst) else { return };
        let mut px = [c[0], c[1], c[2], c[3]];
        apply_colour(&mut px, &colour_filters);
        for y in m.y0..m.y1 {
            let row = &mut canvas[((y * cw + m.x0) * 4) as usize..((y * cw + m.x1) * 4) as usize];
            for d in row.chunks_exact_mut(4) {
                blend_px(d, &px);
            }
        }
        return;
    }
    let Some(m) = mapping(cw, ch, (l as f32, t as f32, cropw, croph), f.w, f.h, dst) else { return };
    let stride_canvas = (cw * 4) as usize;
    let width = (m.x1 - m.x0) as usize;
    let height = (m.y1 - m.y0) as usize;

    if f.opaque && colour_filters.is_empty() {
        // Fast path: scale straight into the canvas.
        let start = m.y0 as usize * stride_canvas;
        let end = m.y1 as usize * stride_canvas;
        let x_off = m.x0 as usize * 4;
        let region = &mut canvas[start..end];
        parallel_rows(region, stride_canvas, |chunk, row_from| {
            let rows = chunk.len() / stride_canvas;
            for r in 0..rows {
                let line = &mut chunk[r * stride_canvas + x_off..r * stride_canvas + x_off + width * 4];
                scale_rows(f, &m, line, width * 4, row_from + r);
            }
        });
        return;
    }

    // Scale into a scratch picture, apply filters, then blend.
    scratch.resize(width * height * 4, 0);
    let stride = width * 4;
    parallel_rows(&mut scratch[..], stride, |chunk, row_from| {
        scale_rows(f, &m, chunk, stride, row_from);
        if !colour_filters.is_empty() {
            for px in chunk.chunks_exact_mut(4) {
                apply_colour(px, &colour_filters);
            }
        }
    });
    let opaque = f.opaque && colour_filters.iter().all(|f| matches!(f, VideoFilter::ColorCorrection { opacity, .. } if *opacity >= 1.0));
    for y in 0..height {
        let crow = (m.y0 as usize + y) * stride_canvas + m.x0 as usize * 4;
        let dst = &mut canvas[crow..crow + stride];
        let src = &scratch[y * stride..(y + 1) * stride];
        if opaque {
            dst.copy_from_slice(src);
        } else {
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                blend_px(d, s);
            }
        }
    }
}

#[inline]
fn blend_px(d: &mut [u8], s: &[u8]) {
    let a = s[3] as u32;
    if a == 255 {
        d[..3].copy_from_slice(&s[..3]);
    } else if a > 0 {
        for k in 0..3 {
            d[k] = ((s[k] as u32 * a + d[k] as u32 * (255 - a)) / 255) as u8;
        }
    }
}

fn apply_colour(px: &mut [u8], filters: &[&VideoFilter]) {
    for f in filters {
        match **f {
            VideoFilter::ColorCorrection { gamma, contrast, brightness, saturation, opacity } => {
                let mut c = [px[2] as f32 / 255.0, px[1] as f32 / 255.0, px[0] as f32 / 255.0];
                let g = if gamma >= 0.0 { 1.0 / (1.0 + gamma) } else { 1.0 - gamma };
                for v in c.iter_mut() {
                    *v = v.powf(g);
                    *v = (*v - 0.5) * (1.0 + contrast) + 0.5 + brightness;
                }
                let luma = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
                for v in c.iter_mut() {
                    *v = luma + (*v - luma) * (1.0 + saturation);
                }
                px[2] = (c[0].clamp(0.0, 1.0) * 255.0) as u8;
                px[1] = (c[1].clamp(0.0, 1.0) * 255.0) as u8;
                px[0] = (c[2].clamp(0.0, 1.0) * 255.0) as u8;
                px[3] = (px[3] as f32 * opacity.clamp(0.0, 1.0)) as u8;
            }
            VideoFilter::ChromaKey { key, similarity, smoothness } => {
                let cbcr = |r: f32, g: f32, b: f32| (-0.1687 * r - 0.3313 * g + 0.5 * b, 0.5 * r - 0.4187 * g - 0.0813 * b);
                let (kb, kr) = cbcr(key[0] as f32 / 255.0, key[1] as f32 / 255.0, key[2] as f32 / 255.0);
                let (pb, pr) = cbcr(px[2] as f32 / 255.0, px[1] as f32 / 255.0, px[0] as f32 / 255.0);
                let dist = ((pb - kb).powi(2) + (pr - kr).powi(2)).sqrt();
                let (lo, hi) = (similarity, similarity + smoothness.max(0.001));
                let a = ((dist - lo) / (hi - lo)).clamp(0.0, 1.0);
                px[3] = (px[3] as f32 * a) as u8;
            }
            VideoFilter::Crop { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scales_a_frame_into_the_canvas() {
        let mut f = Frame::new(4, 4, true);
        for px in f.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[10, 20, 30, 255]);
        }
        let mut canvas = vec![0u8; 8 * 8 * 4];
        let mut scratch = vec![];
        draw_item(&mut canvas, 8, 8, &f, (0.0, 0.0, 8.0, 8.0), &[], &mut scratch);
        assert!(canvas.chunks_exact(4).all(|p| p == [10, 20, 30, 255]));
    }
}
