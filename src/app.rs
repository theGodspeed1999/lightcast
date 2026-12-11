//! The main window: preview, Scenes, Sources, Audio Mixer, Scene Transitions and Controls,
//! plus the Settings, Properties, Filters and Transform windows.

use crate::audio::{AudioState, METER_MIN_DB};
use crate::config::*;
use crate::output::{Outputs, Status};
use crate::sources::Shared;
use crate::video::VideoState;
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BG: Color32 = Color32::from_rgb(0x1d, 0x1f, 0x26);
const DOCK: Color32 = Color32::from_rgb(0x27, 0x2a, 0x33);
const DOCK_TITLE: Color32 = Color32::from_rgb(0x31, 0x34, 0x3f);
const LIST: Color32 = Color32::from_rgb(0x1f, 0x21, 0x29);
const ACCENT: Color32 = Color32::from_rgb(0x28, 0x4c, 0xb8);
const RED: Color32 = Color32::from_rgb(0xd4, 0x37, 0x37);

#[derive(Clone, Copy, PartialEq)]
enum Page {
    General,
    Stream,
    Output,
    Audio,
    Video,
    Hotkeys,
    Advanced,
}

struct AddDialog {
    kind: SourceKind,
    name: String,
    existing: Option<u64>,
    visible: bool,
}

struct PropsDialog {
    source: u64,
    name: String,
    kind: SourceKind,
}

enum Rename {
    Scene(usize, String),
    Source(u64, String),
}

#[derive(Clone, Copy)]
enum Drag {
    Move { item: u64, start: Pos2, orig: Transform },
    Resize { item: u64, corner: usize, orig: Transform, aspect: f32 },
}

pub struct Screenshot {
    pub path: PathBuf,
    frames: u32,
    requested: bool,
    done: Arc<Mutex<Option<Result<(), String>>>>,
}

impl Screenshot {
    pub fn new(path: PathBuf) -> Self {
        Screenshot { path, frames: 0, requested: false, done: Arc::new(Mutex::new(None)) }
    }
}

pub struct App {
    coll: Arc<Mutex<Collection>>,
    settings: Arc<Mutex<Settings>>,
    shared: Arc<Shared>,
    video: Arc<VideoState>,
    audio: Arc<AudioState>,
    outputs: Arc<Outputs>,
    hotkeys: Arc<Mutex<(u64, Vec<(Action, String)>)>>,
    hotkey_rx: Receiver<Action>,
    hk_failed: Arc<Mutex<Vec<(Action, String)>>>,
    program_tex: Option<(egui::TextureHandle, usize)>,
    preview_tex: Option<(egui::TextureHandle, usize)>,
    selected: Option<u64>,
    drag: Option<Drag>,
    settings_edit: Option<(Settings, Page)>,
    add: Option<AddDialog>,
    props: Option<PropsDialog>,
    filters: Option<u64>,
    transform: Option<u64>,
    rename: Option<Rename>,
    confirm_stop_stream: bool,
    confirm_start_stream: bool,
    confirm_stop_record: bool,
    /// Asking whether to quit while recording, streaming or holding a replay.
    confirm_quit: bool,
    /// Closing is allowed without asking (the person said yes, or an update restarts the program).
    quit_ok: bool,
    show_stats: bool,
    show_about: bool,
    report: Option<String>,
    ff: crate::ffmpeg_dl::Shared,
    show_ffmpeg: bool,
    last_status_msg: String,
    last_notes: String,
    logo: egui::TextureHandle,
    /// Last size this program gave each media item, so only untouched items are refitted.
    fitted: std::collections::HashMap<u64, Transform>,
    show_update: bool,
    vers: crate::update::VersionsShared,
    upd: crate::update::Shared,
    windows_cache: Vec<String>,
    /// Running programs for Application Audio Capture: (exe name, process id).
    apps_cache: Vec<(String, u32)>,
    cams_cache: Option<Vec<String>>,
    cams_job: Option<Arc<Mutex<Option<Vec<String>>>>>,
    cpu: crate::hotkeys::CpuMeter,
    mem: f32,
    last_sample: Instant,
    status: Status,
    last_saved: String,
    last_save_check: Instant,
    screenshot: Option<Screenshot>,
    error: Option<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, screenshot: Option<Screenshot>) -> Self {
        style(&cc.egui_ctx);
        let mut settings: Settings = load("settings.json").unwrap_or_default();
        settings.sanitize();
        let mut coll: Collection =
            load("scenes.json").unwrap_or_else(|| Collection::new_default((settings.base_w, settings.base_h)));
        coll.clamp();
        let last_saved = save_text(&settings, &coll);
        let coll = Arc::new(Mutex::new(coll));
        let hotkeys = Arc::new(Mutex::new((0u64, settings.hotkeys.clone())));
        let settings = Arc::new(Mutex::new(settings));
        let shared = Arc::new(Shared::default());
        let outputs = Outputs::new(&settings.lock().unwrap());
        let video = crate::video::start(coll.clone(), settings.clone(), shared.clone(), outputs.clone());
        let audio = crate::audio::start(coll.clone(), shared.clone(), outputs.clone());
        let (tx, rx): (Sender<Action>, Receiver<Action>) = std::sync::mpsc::channel();
        let hk_failed = Arc::new(Mutex::new(Vec::new()));
        let ffmpeg_missing = outputs.ffmpeg().is_none();
        if screenshot.is_none() {
            crate::hotkeys::start(hotkeys.clone(), hk_failed.clone(), tx, cc.egui_ctx.clone());
            crate::health::start_sampler(video.clone(), outputs.clone());
            // Windows shutting down ends the program without closing its window: finish any
            // recording or stream first so the file is complete.
            let out = outputs.clone();
            crate::health::watch_session_end(move || {
                out.shutdown();
                std::thread::sleep(Duration::from_millis(800));
            });
            let gpu = cc.wgpu_render_state.as_ref().map(|r| {
                let i = r.adapter.get_info();
                format!("\"{}\" backend={:?} type={:?} driver=\"{} {}\"", i.name, i.backend, i.device_type, i.driver, i.driver_info)
            });
            crate::health::log_system(gpu, outputs.ffmpeg());
        }
        App {
            coll,
            settings,
            shared,
            video,
            audio,
            outputs,
            hotkeys,
            hotkey_rx: rx,
            hk_failed,
            program_tex: None,
            preview_tex: None,
            selected: None,
            drag: None,
            settings_edit: None,
            add: None,
            props: None,
            filters: None,
            transform: None,
            rename: None,
            confirm_stop_stream: false,
            confirm_start_stream: false,
            confirm_stop_record: false,
            confirm_quit: false,
            quit_ok: false,
            show_stats: false,
            show_about: false,
            report: None,
            ff: crate::ffmpeg_dl::new(),
            show_ffmpeg: screenshot.is_none() && ffmpeg_missing,
            last_status_msg: String::new(),
            last_notes: String::new(),
            logo: {
                let img = image::load_from_memory(include_bytes!("../assets/icon.png")).expect("icon.png").into_rgba8();
                let size = [img.width() as usize, img.height() as usize];
                cc.egui_ctx.load_texture("logo", egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), Default::default())
            },
            fitted: Default::default(),
            show_update: false,
            vers: crate::update::new_versions(),
            upd: {
                let u = crate::update::new();
                if screenshot.is_none() {
                    crate::update::check(&u);
                    crate::update::ensure_installed(&u);
                }
                u
            },
            windows_cache: vec![],
            apps_cache: vec![],
            cams_cache: None,
            cams_job: None,
            cpu: crate::hotkeys::CpuMeter::new(),
            mem: 0.0,
            last_sample: Instant::now() - Duration::from_secs(5),
            status: Status::default(),
            last_saved,
            last_save_check: Instant::now(),
            screenshot,
            error: None,
        }
    }

    fn s(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// The scene being edited: the preview scene in studio mode, otherwise the live one.
    /// Media sources fill the canvas (keeping their shape) as soon as their picture size is known,
    /// and again if the file changes — unless the person has moved or resized the item.
    fn auto_fit_media(&mut self, s: &Settings) {
        let sizes = self.video.sizes.lock().unwrap().clone();
        if sizes.is_empty() {
            return;
        }
        let (cw, ch) = (s.base_w as f32, s.base_h as f32);
        let mut c = self.coll.lock().unwrap();
        let media: Vec<u64> = c.sources.iter().filter(|x| matches!(x.kind, SourceKind::Media { .. })).map(|x| x.id).collect();
        if media.is_empty() {
            return;
        }
        for sc in c.scenes.iter_mut() {
            for it in sc.items.iter_mut() {
                let Some(&(w, h)) = sizes.get(&it.source).filter(|_| media.contains(&it.source)) else { continue };
                if w == 0 || h == 0 || !(it.t.w <= 0.0 || self.fitted.get(&it.id) == Some(&it.t)) {
                    continue;
                }
                let k = (cw / w as f32).min(ch / h as f32);
                let (nw, nh) = (w as f32 * k, h as f32 * k);
                let t = Transform { x: (cw - nw) / 2.0, y: (ch - nh) / 2.0, w: nw, h: nh };
                it.t = t;
                self.fitted.insert(it.id, t);
            }
        }
    }

    fn edit_scene(&self, c: &Collection, studio: bool) -> usize {
        if studio {
            c.preview
        } else {
            c.program
        }
    }

    fn switch_program(&self, to: usize) {
        let mut c = self.coll.lock().unwrap();
        if to == c.program || to >= c.scenes.len() {
            return;
        }
        let from = c.program;
        c.program = to;
        if c.transition == TransitionKind::Fade {
            *self.video.transition.lock().unwrap() = Some((from, Instant::now()));
        }
    }

    fn studio_transition(&self) {
        let p = self.coll.lock().unwrap().preview;
        self.switch_program(p);
    }

    fn report(&mut self, r: Result<(), String>) {
        if let Err(e) = r {
            crate::health::tag("ERROR", &e);
            self.error = Some(e);
        }
    }

    /// What would be lost by quitting now, e.g. "recording and live"; empty when nothing is running.
    fn busy_text(&self) -> String {
        let st = &self.status;
        let parts: Vec<&str> = [(st.recording.is_some(), "recording"), (st.streaming.is_some(), "live"), (st.replay, "holding a replay")]
            .into_iter()
            .filter_map(|(on, t)| on.then_some(t))
            .collect();
        parts.join(" and ")
    }

    fn toggle_recording(&mut self, from_hotkey: bool) {
        if self.status.recording.is_some() {
            if self.s().confirm_stop_record && !from_hotkey {
                self.confirm_stop_record = true;
            } else {
                self.outputs.stop_recording();
            }
        } else {
            let s = self.s();
            let r = self.outputs.start_recording(&s);
            self.report(r);
        }
    }

    fn toggle_streaming(&mut self, from_hotkey: bool) {
        let s = self.s();
        if self.status.streaming.is_some() {
            if s.confirm_stop_stream && !from_hotkey {
                self.confirm_stop_stream = true;
            } else {
                self.outputs.stop_streaming();
            }
        } else if s.confirm_start_stream && !from_hotkey {
            self.confirm_start_stream = true;
        } else {
            let r = self.outputs.start_streaming(&s);
            self.report(r);
        }
    }

    fn toggle_replay(&mut self) {
        if self.status.replay {
            self.outputs.stop_replay();
        } else {
            let s = self.s();
            let r = self.outputs.start_replay(&s);
            self.report(r);
        }
    }

    fn act(&mut self, a: Action) {
        crate::health::tag("HOTKEY", &format!("{a:?}"));
        match a {
            Action::ToggleRecording => self.toggle_recording(true),
            Action::ToggleStreaming => self.toggle_streaming(true),
            Action::PauseRecording => self.outputs.toggle_pause(),
            Action::ToggleReplayBuffer => self.toggle_replay(),
            Action::SaveReplay => {
                let s = self.s();
                let r = self.outputs.save_replay(&s);
                self.report(r);
            }
            Action::Transition => self.studio_transition(),
            Action::MuteMic | Action::MuteDesktop => {
                let mut c = self.coll.lock().unwrap();
                let want_out = a == Action::MuteDesktop;
                let ids = c.global_audio.clone();
                for id in ids {
                    if let Some(src) = c.source_mut(id) {
                        if matches!(src.kind, SourceKind::AudioOutput { .. }) == want_out {
                            src.muted = !src.muted;
                        }
                    }
                }
            }
        }
    }

    /// Uploads a picture only when the compositor has made a new one since the last upload (`seq` is
    /// its picture counter, read before the frame was taken), not on every screen refresh.
    fn update_texture(ctx: &egui::Context, slot: &mut Option<(egui::TextureHandle, usize)>, f: &Arc<crate::capture::Frame>, seq: u64, name: &str) {
        let key = seq as usize;
        if slot.as_ref().is_some_and(|(_, k)| *k == key) {
            return;
        }
        let pixels: Vec<Color32> =
            f.data.chunks_exact(4).map(|p| Color32::from_rgb(p[2], p[1], p[0])).collect();
        let img = egui::ColorImage::new([f.w as usize, f.h as usize], pixels);
        match slot {
            Some((t, k)) => {
                t.set(img, egui::TextureOptions::LINEAR);
                *k = key;
            }
            None => *slot = Some((ctx.load_texture(name, img, egui::TextureOptions::LINEAR), key)),
        }
    }

    // ------------------------------------------------------------ preview

    fn preview_area(&mut self, ui: &mut egui::Ui, s: &Settings) {
        let ctx = ui.ctx().clone();
        let studio = s.studio_mode;
        if !s.show_preview {
            ui.centered_and_justified(|ui| {
                ui.label(egui::RichText::new("Preview disabled").color(Color32::GRAY));
            });
            return;
        }
        let seq = self.video.frames.load(std::sync::atomic::Ordering::Acquire);
        if let Some(f) = self.video.program.lock().unwrap().clone() {
            Self::update_texture(&ctx, &mut self.program_tex, &f, seq, "program");
        }
        if studio {
            if let Some(f) = self.video.preview.lock().unwrap().clone() {
                Self::update_texture(&ctx, &mut self.preview_tex, &f, seq, "preview");
            }
            let avail = ui.available_size();
            let side = ((avail.x - 140.0) / 2.0).max(50.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label("Preview");
                    let tex = self.preview_tex.as_ref().map(|t| t.0.id());
                    self.canvas(ui, Vec2::new(side, avail.y - 24.0), tex, s, true);
                });
                ui.vertical_centered(|ui| {
                    ui.set_width(120.0);
                    ui.add_space(avail.y / 2.0 - 30.0);
                    if ui.add_sized([110.0, 30.0], egui::Button::new("Transition")).clicked() {
                        self.studio_transition();
                    }
                });
                ui.vertical(|ui| {
                    ui.label("Program");
                    let tex = self.program_tex.as_ref().map(|t| t.0.id());
                    self.canvas(ui, Vec2::new(side, avail.y - 24.0), tex, s, false);
                });
            });
        } else {
            let avail = ui.available_size();
            let tex = self.program_tex.as_ref().map(|t| t.0.id());
            self.canvas(ui, avail, tex, s, true);
        }
    }

    fn item_rect(&self, t: &Transform, source: u64) -> Rect {
        let (w, h) = if t.w > 0.0 && t.h > 0.0 {
            (t.w, t.h)
        } else {
            self.video.sizes.lock().unwrap().get(&source).map(|&(w, h)| (w as f32, h as f32)).unwrap_or((0.0, 0.0))
        };
        Rect::from_min_size(Pos2::new(t.x, t.y), Vec2::new(w, h))
    }

    fn canvas(&mut self, ui: &mut egui::Ui, space: Vec2, tex: Option<egui::TextureId>, s: &Settings, editable: bool) {
        let aspect = s.base_w as f32 / s.base_h as f32;
        let mut size = space;
        if size.x / size.y.max(1.0) > aspect {
            size.x = size.y * aspect;
        } else {
            size.y = size.x / aspect;
        }
        let (outer, resp) = ui.allocate_exact_size(space, Sense::click_and_drag());
        let rect = Rect::from_center_size(outer.center(), size);
        let p = ui.painter_at(outer);
        p.rect_filled(rect, 0.0, Color32::BLACK);
        if let Some(t) = tex {
            p.image(t, rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }
        if !editable {
            return;
        }
        let scale = rect.width() / s.base_w as f32;
        let to_screen = |c: Pos2| rect.min + c.to_vec2() * scale;
        let to_canvas = |p: Pos2| Pos2::new((p.x - rect.min.x) / scale, (p.y - rect.min.y) / scale);
        let scene = self.edit_scene(&self.coll.lock().unwrap(), s.studio_mode);
        let items: Vec<SceneItem> = self.coll.lock().unwrap().scenes.get(scene).map(|sc| sc.items.clone()).unwrap_or_default();

        // Selection box with corner handles.
        let mut handles: Vec<(usize, Rect)> = vec![];
        if let Some(it) = items.iter().find(|i| Some(i.id) == self.selected && i.visible) {
            let r = self.item_rect(&it.t, it.source);
            let sr = Rect::from_min_max(to_screen(r.min), to_screen(r.max));
            p.rect_stroke(sr, 0.0, Stroke::new(1.5, Color32::from_rgb(220, 40, 40)), StrokeKind::Middle);
            if !it.locked {
                for (i, c) in [sr.left_top(), sr.right_top(), sr.left_bottom(), sr.right_bottom()].into_iter().enumerate() {
                    let h = Rect::from_center_size(c, Vec2::splat(8.0));
                    p.rect_filled(h, 0.0, Color32::from_rgb(220, 40, 40));
                    handles.push((i, h));
                }
            }
        }

        if resp.drag_started() {
            if let Some(pos) = resp.interact_pointer_pos() {
                if let Some((corner, _)) = handles.iter().find(|(_, h)| h.expand(4.0).contains(pos)) {
                    let it = items.iter().find(|i| Some(i.id) == self.selected).unwrap();
                    let r = self.item_rect(&it.t, it.source);
                    let orig = Transform { x: r.min.x, y: r.min.y, w: r.width(), h: r.height() };
                    self.drag = Some(Drag::Resize { item: it.id, corner: *corner, orig, aspect: r.width() / r.height().max(1.0) });
                } else {
                    let c = to_canvas(pos);
                    let hit = items.iter().rev().find(|i| i.visible && self.item_rect(&i.t, i.source).contains(c));
                    self.selected = hit.map(|i| i.id);
                    if let Some(it) = hit.filter(|i| !i.locked) {
                        let r = self.item_rect(&it.t, it.source);
                        let orig = Transform { x: r.min.x, y: r.min.y, w: r.width(), h: r.height() };
                        self.drag = Some(Drag::Move { item: it.id, start: c, orig });
                    }
                }
            }
        } else if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let c = to_canvas(pos);
                self.selected = items.iter().rev().find(|i| i.visible && self.item_rect(&i.t, i.source).contains(c)).map(|i| i.id);
            }
        }
        if resp.dragged() {
            if let (Some(d), Some(pos)) = (self.drag, resp.interact_pointer_pos()) {
                let c = to_canvas(pos);
                let free = ui.input(|i| i.modifiers.shift);
                let (cw, ch) = (s.base_w as f32, s.base_h as f32);
                let snap = 10.0 / scale;
                let (id, t) = match d {
                    Drag::Move { item, start, orig } => {
                        let mut x = orig.x + c.x - start.x;
                        let mut y = orig.y + c.y - start.y;
                        // Snap to the canvas edges and centre, like the original.
                        for (v, len, total) in [(&mut x, orig.w, cw), (&mut y, orig.h, ch)] {
                            if v.abs() < snap {
                                *v = 0.0;
                            } else if (*v + len - total).abs() < snap {
                                *v = total - len;
                            } else if (*v + len / 2.0 - total / 2.0).abs() < snap {
                                *v = (total - len) / 2.0;
                            }
                        }
                        (item, Transform { x, y, ..orig })
                    }
                    Drag::Resize { item, corner, orig, aspect } => {
                        let (fx, fy) = match corner {
                            0 => (orig.x + orig.w, orig.y + orig.h),
                            1 => (orig.x, orig.y + orig.h),
                            2 => (orig.x + orig.w, orig.y),
                            _ => (orig.x, orig.y),
                        };
                        let mut w = (c.x - fx).abs().max(4.0);
                        let mut h = (c.y - fy).abs().max(4.0);
                        if !free {
                            if w / h > aspect {
                                h = w / aspect;
                            } else {
                                w = h * aspect;
                            }
                        }
                        let x = if c.x < fx { fx - w } else { fx };
                        let y = if c.y < fy { fy - h } else { fy };
                        (item, Transform { x, y, w, h })
                    }
                };
                let mut col = self.coll.lock().unwrap();
                if let Some(it) = col.scenes.get_mut(scene).and_then(|sc| sc.items.iter_mut().find(|i| i.id == id)) {
                    it.t = t;
                }
            }
        }
        if resp.drag_stopped() {
            self.drag = None;
        }
        // Arrow keys nudge the selected item.
        if self.selected.is_some() && !ui.ctx().egui_wants_keyboard_input() {
            let (dx, dy) = ui.input(|i| {
                let k = |key| i.key_pressed(key) as i32 as f32;
                (k(egui::Key::ArrowRight) - k(egui::Key::ArrowLeft), k(egui::Key::ArrowDown) - k(egui::Key::ArrowUp))
            });
            if dx != 0.0 || dy != 0.0 {
                let mut col = self.coll.lock().unwrap();
                if let Some(it) = col.scenes.get_mut(scene).and_then(|sc| sc.items.iter_mut().find(|i| Some(i.id) == self.selected && !i.locked)) {
                    it.t.x += dx;
                    it.t.y += dy;
                }
            }
        }
        resp.context_menu(|ui| {
            if let Some(id) = self.selected {
                self.item_menu(ui, scene, id, s);
            } else {
                ui.label("Nothing selected");
            }
        });
    }

    // ------------------------------------------------------------ docks

    fn dock(ui: &mut egui::Ui, title: &str, width: f32, height: f32, body: impl FnOnce(&mut egui::Ui)) {
        ui.allocate_ui(Vec2::new(width, height), |ui| {
            egui::Frame::new().fill(DOCK).corner_radius(4.0).show(ui, |ui| {
                ui.set_width(width);
                ui.set_height(height);
                ui.vertical(|ui| {
                    egui::Frame::new().fill(DOCK_TITLE).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                        ui.set_width(width - 16.0);
                        ui.label(egui::RichText::new(title).strong());
                    });
                    egui::Frame::new().inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                        ui.set_width(width - 8.0);
                        body(ui)
                    });
                });
            });
        });
    }

    fn scenes_dock(&mut self, ui: &mut egui::Ui, s: &Settings, h: f32) {
        let studio = s.studio_mode;
        let (names, current, program) = {
            let c = self.coll.lock().unwrap();
            (c.scenes.iter().map(|x| x.name.clone()).collect::<Vec<_>>(), self.edit_scene(&c, studio), c.program)
        };
        egui::Frame::new().fill(LIST).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("scenes").max_height(h - 70.0).show(ui, |ui| {
                ui.set_min_height(h - 70.0);
                ui.set_width(ui.available_width());
                for (i, n) in names.iter().enumerate() {
                    let label = if studio && i == program { format!("{n}  (live)") } else { n.clone() };
                    let r = ui.add_sized([ui.available_width(), 20.0], egui::Button::selectable(i == current, label));
                    if r.clicked() {
                        if studio {
                            self.coll.lock().unwrap().preview = i;
                        } else {
                            self.switch_program(i);
                        }
                        self.selected = None;
                    }
                    if r.double_clicked() {
                        if studio {
                            self.switch_program(i);
                        } else {
                            self.rename = Some(Rename::Scene(i, n.clone()));
                        }
                    }
                    r.context_menu(|ui| {
                        if ui.button("Rename").clicked() {
                            self.rename = Some(Rename::Scene(i, n.clone()));
                            ui.close();
                        }
                        if ui.button("Duplicate").clicked() {
                            let mut c = self.coll.lock().unwrap();
                            let mut sc = c.scenes[i].clone();
                            sc.name = c.unique_scene_name(&format!("{} copy", sc.name));
                            for it in sc.items.iter_mut() {
                                it.id = c.new_id();
                            }
                            c.scenes.insert(i + 1, sc);
                            // Keep the live and preview scenes the same scenes (they are kept by position).
                            if c.program > i {
                                c.program += 1;
                            }
                            if c.preview > i {
                                c.preview += 1;
                            }
                            *self.video.transition.lock().unwrap() = None;
                            ui.close();
                        }
                        if ui.add_enabled(names.len() > 1, egui::Button::new("Remove")).clicked() {
                            self.remove_scene(i);
                            ui.close();
                        }
                    });
                }
            });
        });
        ui.horizontal(|ui| {
            if ui.button("+").on_hover_text("Add scene").clicked() {
                let mut c = self.coll.lock().unwrap();
                let name = c.unique_scene_name("Scene");
                c.scenes.push(Scene { name, items: vec![] });
                let last = c.scenes.len() - 1;
                if studio {
                    c.preview = last;
                }
                drop(c);
                if !studio {
                    self.switch_program(last);
                }
            }
            if ui.add_enabled(names.len() > 1, egui::Button::new("-")).on_hover_text("Remove scene").clicked() {
                self.remove_scene(current);
            }
            if ui.button("Up").on_hover_text("Move up").clicked() && current > 0 {
                self.move_scene(current, current - 1);
            }
            if ui.button("Down").on_hover_text("Move down").clicked() && current + 1 < names.len() {
                self.move_scene(current, current + 1);
            }
        });
    }

    fn move_scene(&self, from: usize, to: usize) {
        let mut c = self.coll.lock().unwrap();
        c.scenes.swap(from, to);
        for which in 0..2 {
            let idx = if which == 0 { &mut c.program } else { &mut c.preview };
            if *idx == from {
                *idx = to;
            } else if *idx == to {
                *idx = from;
            }
        }
    }

    fn remove_scene(&mut self, i: usize) {
        let mut c = self.coll.lock().unwrap();
        if c.scenes.len() <= 1 {
            return;
        }
        c.scenes.remove(i);
        let n = c.scenes.len();
        for which in 0..2 {
            let idx = if which == 0 { &mut c.program } else { &mut c.preview };
            if *idx > i || *idx >= n {
                *idx = idx.saturating_sub(1);
            }
        }
        c.prune_sources();
        *self.video.transition.lock().unwrap() = None;
    }

    fn item_menu(&mut self, ui: &mut egui::Ui, scene: usize, item: u64, s: &Settings) {
        let found = self
            .coll
            .lock()
            .unwrap()
            .scenes
            .get(scene)
            .and_then(|sc| sc.items.iter().find(|i| i.id == item))
            .map(|i| (i.source, i.locked));
        let Some((src, locked)) = found else { return };
        if ui.button("Rename").clicked() {
            let name = self.coll.lock().unwrap().source(src).map(|x| x.name.clone()).unwrap_or_default();
            self.rename = Some(Rename::Source(src, name));
            ui.close();
        }
        if ui.button("Remove").clicked() {
            self.remove_item(scene, item);
            ui.close();
        }
        ui.separator();
        ui.menu_button("Order", |ui| {
            for (label, op) in [("Move Up", 0), ("Move Down", 1), ("Move to Top", 2), ("Move to Bottom", 3)] {
                if ui.button(label).clicked() {
                    self.reorder(scene, item, op);
                    ui.close();
                }
            }
        });
        ui.menu_button("Transform", |ui| {
            if ui.button("Edit Transform…").clicked() {
                self.transform = Some(item);
                ui.close();
            }
            ui.add_enabled_ui(!locked, |ui| {
                for (label, op) in [("Reset Transform", 0), ("Fit to screen", 1), ("Stretch to screen", 2), ("Center to screen", 3)] {
                    if ui.button(label).clicked() {
                        self.apply_transform_op(scene, item, op, s);
                        ui.close();
                    }
                }
            });
        });
        ui.separator();
        if ui.button("Filters").clicked() {
            self.filters = Some(src);
            ui.close();
        }
        if ui.button("Properties").clicked() {
            self.open_props(src);
            ui.close();
        }
    }

    fn apply_transform_op(&self, scene: usize, item: u64, op: u8, s: &Settings) {
        let sizes = self.video.sizes.lock().unwrap().clone();
        let mut c = self.coll.lock().unwrap();
        let Some(it) = c.scenes.get_mut(scene).and_then(|sc| sc.items.iter_mut().find(|i| i.id == item)) else { return };
        let (cw, ch) = (s.base_w as f32, s.base_h as f32);
        let nat = sizes.get(&it.source).map(|&(w, h)| (w as f32, h as f32));
        let (w, h) = if it.t.w > 0.0 { (it.t.w, it.t.h) } else { nat.unwrap_or((cw, ch)) };
        it.t = match op {
            0 => Transform { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
            1 => {
                let (nw, nh) = nat.unwrap_or((w, h));
                let k = (cw / nw).min(ch / nh);
                Transform { x: (cw - nw * k) / 2.0, y: (ch - nh * k) / 2.0, w: nw * k, h: nh * k }
            }
            2 => Transform { x: 0.0, y: 0.0, w: cw, h: ch },
            _ => Transform { x: (cw - w) / 2.0, y: (ch - h) / 2.0, w, h },
        };
    }

    fn reorder(&self, scene: usize, item: u64, op: u8) {
        let mut c = self.coll.lock().unwrap();
        let Some(sc) = c.scenes.get_mut(scene) else { return };
        let Some(i) = sc.items.iter().position(|x| x.id == item) else { return };
        let n = sc.items.len();
        // The list shows the top first; "up" means drawn later.
        match op {
            0 if i + 1 < n => sc.items.swap(i, i + 1),
            1 if i > 0 => sc.items.swap(i, i - 1),
            2 => {
                let x = sc.items.remove(i);
                sc.items.push(x);
            }
            3 => {
                let x = sc.items.remove(i);
                sc.items.insert(0, x);
            }
            _ => {}
        }
    }

    fn remove_item(&mut self, scene: usize, item: u64) {
        let mut c = self.coll.lock().unwrap();
        if let Some(sc) = c.scenes.get_mut(scene) {
            sc.items.retain(|i| i.id != item);
        }
        c.prune_sources();
        if self.selected == Some(item) {
            self.selected = None;
        }
    }

    fn open_props(&mut self, src: u64) {
        let found = self.coll.lock().unwrap().source(src).map(|x| (x.name.clone(), x.kind.clone()));
        if let Some((name, kind)) = found {
            if matches!(kind, SourceKind::Window { .. }) {
                self.windows_cache = crate::capture::windows();
            }
            if matches!(kind, SourceKind::AppAudio { .. }) {
                self.apps_cache = crate::appaudio::list_programs();
            }
            self.props = Some(PropsDialog { source: src, name, kind });
        }
    }

    fn sources_dock(&mut self, ui: &mut egui::Ui, s: &Settings, h: f32) {
        let scene = self.edit_scene(&self.coll.lock().unwrap(), s.studio_mode);
        let rows: Vec<(u64, u64, String, bool, bool, &'static str)> = {
            let c = self.coll.lock().unwrap();
            c.scenes
                .get(scene)
                .map(|sc| {
                    sc.items
                        .iter()
                        .rev()
                        .filter_map(|i| {
                            let src = c.source(i.source)?;
                            Some((i.id, i.source, src.name.clone(), i.visible, i.locked, src.kind.label()))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let notes = self.shared.notes.lock().unwrap().clone();
        egui::Frame::new().fill(LIST).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("sources").max_height(h - 70.0).show(ui, |ui| {
                ui.set_min_height(h - 70.0);
                ui.set_width(ui.available_width());
                if rows.is_empty() {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(egui::RichText::new("No sources yet.\nClick + below to add one.").color(Color32::GRAY));
                    });
                }
                for (item, src, name, visible, locked, kind) in rows {
                    ui.horizontal(|ui| {
                        let w = ui.available_width() - 100.0;
                        let mut text = egui::RichText::new(&name);
                        if !visible {
                            text = text.color(Color32::GRAY);
                        }
                        let r = ui.add_sized([w, 20.0], egui::Button::selectable(self.selected == Some(item), text));
                        let r = match notes.get(&src) {
                            Some(n) => r.on_hover_text(format!("{kind}\n! {n}")),
                            None => r.on_hover_text(kind),
                        };
                        if r.clicked() {
                            self.selected = Some(item);
                        }
                        if r.double_clicked() {
                            self.open_props(src);
                        }
                        r.context_menu(|ui| self.item_menu(ui, scene, item, s));
                        if ui.small_button(if visible { "Hide" } else { "Show" }).on_hover_text("Show / hide").clicked() {
                            let mut c = self.coll.lock().unwrap();
                            if let Some(i) = c.scenes.get_mut(scene).and_then(|sc| sc.items.iter_mut().find(|i| i.id == item)) {
                                i.visible = !i.visible;
                            }
                        }
                        if ui.small_button(if locked { "Unlock" } else { "Lock" }).on_hover_text("Lock / unlock").clicked() {
                            let mut c = self.coll.lock().unwrap();
                            if let Some(i) = c.scenes.get_mut(scene).and_then(|sc| sc.items.iter_mut().find(|i| i.id == item)) {
                                i.locked = !i.locked;
                            }
                        }
                    });
                }
            });
        });
        ui.horizontal(|ui| {
            ui.menu_button("+", |ui| {
                for k in SourceKind::templates((s.base_w, s.base_h)) {
                    if ui.button(k.label()).clicked() {
                        let name = self.coll.lock().unwrap().unique_name(k.label());
                        self.add = Some(AddDialog { kind: k, name, existing: None, visible: true });
                        ui.close();
                    }
                }
            });
            let sel = self.selected;
            if ui.add_enabled(sel.is_some(), egui::Button::new("-")).on_hover_text("Remove source").clicked() {
                self.remove_item(scene, sel.unwrap());
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("Props")).on_hover_text("Properties").clicked() {
                let src = self.coll.lock().unwrap().scenes[scene].items.iter().find(|i| Some(i.id) == sel).map(|i| i.source);
                if let Some(src) = src {
                    self.open_props(src);
                }
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("Up")).on_hover_text("Move up").clicked() {
                self.reorder(scene, sel.unwrap(), 0);
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("Down")).on_hover_text("Move down").clicked() {
                self.reorder(scene, sel.unwrap(), 1);
            }
        });
    }

    fn mixer_dock(&mut self, ui: &mut egui::Ui, h: f32) {
        let rows: Vec<(u64, String, f32, bool)> = {
            let c = self.coll.lock().unwrap();
            let mut ids = c.global_audio.clone();
            if let Some(sc) = c.scenes.get(c.program) {
                for i in sc.items.iter().filter(|i| i.visible) {
                    if !ids.contains(&i.source) {
                        ids.push(i.source);
                    }
                }
            }
            ids.iter()
                .filter_map(|id| c.source(*id))
                .filter(|x| x.kind.has_audio())
                .map(|x| (x.id, x.name.clone(), x.volume_db, x.muted))
                .collect()
        };
        let meters = self.audio.meters.lock().unwrap().clone();
        egui::ScrollArea::vertical().id_salt("mixer").max_height(h - 40.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (id, name, mut vol, muted) in rows {
                let m = meters.get(&id).copied().unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&name).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("...", |ui| {
                            if ui.button("Filters").clicked() {
                                self.filters = Some(id);
                                ui.close();
                            }
                            if ui.button("Properties").clicked() {
                                self.open_props(id);
                                ui.close();
                            }
                        });
                        ui.label(if vol <= -60.0 { "-inf dB".to_string() } else { format!("{vol:.1} dB") });
                    });
                });
                let w = ui.available_width();
                let (r, _) = ui.allocate_exact_size(Vec2::new(w, 12.0), Sense::hover());
                meter(ui.painter(), r, m.peak, m.hold, muted);
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = (w - 70.0).max(40.0);
                    let resp = ui.add(egui::Slider::new(&mut vol, -60.0..=0.0).show_value(false));
                    if resp.changed() {
                        if let Some(x) = self.coll.lock().unwrap().source_mut(id) {
                            x.volume_db = if vol <= -59.9 { -100.0 } else { vol };
                        }
                    }
                    let icon = if muted { "Muted" } else { "Mute" };
                    let b = ui.add(egui::Button::new(egui::RichText::new(icon).color(if muted { RED } else { Color32::WHITE })));
                    if b.on_hover_text("Mute").clicked() {
                        if let Some(x) = self.coll.lock().unwrap().source_mut(id) {
                            x.muted = !x.muted;
                        }
                    }
                });
                ui.add_space(4.0);
            }
        });
    }

    fn transitions_dock(&mut self, ui: &mut egui::Ui) {
        let mut c = self.coll.lock().unwrap();
        egui::ComboBox::from_id_salt("transition")
            .width(ui.available_width() - 8.0)
            .selected_text(match c.transition {
                TransitionKind::Cut => "Cut",
                TransitionKind::Fade => "Fade",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut c.transition, TransitionKind::Fade, "Fade");
                ui.selectable_value(&mut c.transition, TransitionKind::Cut, "Cut");
            });
        let fade = c.transition == TransitionKind::Fade;
        ui.add_enabled_ui(fade, |ui| {
            ui.horizontal(|ui| {
                ui.label("Duration");
                ui.add(egui::DragValue::new(&mut c.transition_ms).range(50..=20000).suffix(" ms").speed(10));
            });
        });
    }

    fn controls_dock(&mut self, ui: &mut egui::Ui, s: &Settings) {
        let w = ui.available_width();
        let st = self.status.clone();
        let full = |ui: &mut egui::Ui, text: &str, on: bool| {
            let mut b = egui::Button::new(text);
            if on {
                b = b.fill(ACCENT);
            }
            ui.add_sized([w, 24.0], b)
        };
        if full(ui, if st.streaming.is_some() { "Stop Streaming" } else { "Start Streaming" }, st.streaming.is_some()).clicked() {
            self.toggle_streaming(false);
        }
        ui.horizontal(|ui| {
            let rec = st.recording.is_some();
            let bw = if rec { w - 34.0 } else { w };
            let mut b = egui::Button::new(if rec { "Stop Recording" } else { "Start Recording" });
            if rec {
                b = b.fill(ACCENT);
            }
            if ui.add_sized([bw, 24.0], b).clicked() {
                self.toggle_recording(false);
            }
            if rec {
                let label = if st.rec_paused { "Go" } else { "||" };
                let tip = if st.rec_paused { "Resume Recording" } else { "Pause Recording" };
                if ui.add_sized([26.0, 24.0], egui::Button::new(label)).on_hover_text(tip).clicked() {
                    self.outputs.toggle_pause();
                }
            }
        });
        if s.replay_enabled || st.replay {
            ui.horizontal(|ui| {
                let bw = if st.replay { w - 48.0 } else { w };
                let mut b = egui::Button::new(if st.replay { "Stop Replay Buffer" } else { "Start Replay Buffer" });
                if st.replay {
                    b = b.fill(ACCENT);
                }
                if ui.add_sized([bw, 24.0], b).clicked() {
                    self.toggle_replay();
                }
                if st.replay && ui.add_sized([40.0, 24.0], egui::Button::new("Save")).on_hover_text("Save Replay").clicked() {
                    self.act(Action::SaveReplay);
                }
            });
        }
        if full(ui, "Studio Mode", s.studio_mode).clicked() {
            let mut st = self.settings.lock().unwrap();
            st.studio_mode = !st.studio_mode;
            let mut c = self.coll.lock().unwrap();
            c.preview = c.program;
        }
        if full(ui, "Settings", false).clicked() {
            self.settings_edit = Some((s.clone(), Page::General));
        }
        if full(ui, "Exit", false).clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui, s: &Settings) {
        let st = self.status.clone();
        ui.horizontal(|ui| {
            if let Some(e) = self.error.clone() {
                ui.label(egui::RichText::new(format!("! {e}")).color(Color32::from_rgb(255, 170, 60)));
                if ui.small_button("x").clicked() {
                    self.error = None;
                }
            } else if let Some(m) = &st.message {
                ui.label(m);
            } else if !st.ffmpeg {
                ui.label(egui::RichText::new("! ffmpeg not found — recording and streaming need it").color(Color32::from_rgb(255, 170, 60)));
                if ui.small_button("Install ffmpeg").clicked() {
                    self.show_ffmpeg = true;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let crate::update::State::Available { version, .. } = self.upd.lock().unwrap().clone() {
                    if ui.small_button(egui::RichText::new(format!("Update {version} available")).color(Color32::from_rgb(120, 200, 120))).clicked() {
                        crate::update::load_versions(&self.vers);
                        self.show_update = true;
                    }
                    ui.separator();
                }
                let fps = self.video.fps_x100.load(std::sync::atomic::Ordering::Relaxed) as f32 / 100.0;
                ui.label(format!("{fps:.2} / {:.2} FPS", s.fps as f32));
                ui.separator();
                ui.label(format!("CPU: {:.1}%", self.cpu.percent));
                ui.separator();
                let rec = st.recording.map(hms).unwrap_or_else(|| "00:00:00".into());
                let rec_col = if st.recording.is_some() { RED } else { Color32::GRAY };
                ui.label(egui::RichText::new(format!("REC {rec}{}", if st.rec_paused { " (paused)" } else { "" })).color(rec_col));
                ui.separator();
                let live = st.streaming.map(hms).unwrap_or_else(|| "00:00:00".into());
                let live_text = match st.reconnecting {
                    Some((n, _)) => format!("Reconnecting ({n}/{})", s.max_retries),
                    None => format!("LIVE {live}"),
                };
                ui.label(egui::RichText::new(live_text).color(if st.streaming.is_some() { RED } else { Color32::GRAY }));
                if st.streaming.is_some() {
                    ui.separator();
                    ui.label(format!("Dropped: {}", st.dropped));
                }
            });
        });
    }

    // ------------------------------------------------------------ windows

    fn dialogs(&mut self, ctx: &egui::Context) {
        self.rename_dialog(ctx);
        self.add_dialog(ctx);
        self.props_dialog(ctx);
        self.filters_dialog(ctx);
        self.transform_dialog(ctx);
        self.settings_dialog(ctx);
        if self.confirm_stop_stream {
            egui::Window::new("Stop streaming?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label("Are you sure you want to stop streaming?");
                ui.horizontal(|ui| {
                    if ui.button("Yes").clicked() {
                        self.outputs.stop_streaming();
                        self.confirm_stop_stream = false;
                    }
                    if ui.button("No").clicked() {
                        self.confirm_stop_stream = false;
                    }
                });
            });
        }
        if let Some(answer) = yes_no(ctx, self.confirm_start_stream, "Start streaming?", "Are you sure you want to start streaming?") {
            self.confirm_start_stream = false;
            if answer {
                let s = self.s();
                let r = self.outputs.start_streaming(&s);
                self.report(r);
            }
        }
        if let Some(answer) = yes_no(ctx, self.confirm_stop_record, "Stop recording?", "Are you sure you want to stop recording?") {
            self.confirm_stop_record = false;
            if answer {
                self.outputs.stop_recording();
            }
        }
        let busy = self.busy_text();
        if self.confirm_quit && busy.is_empty() {
            self.confirm_quit = false;
        }
        let question = format!("Lightcast is still {busy}. If you quit now, it stops. Quit anyway?");
        if let Some(answer) = yes_no(ctx, self.confirm_quit, "Quit Lightcast?", &question) {
            self.confirm_quit = false;
            if answer {
                self.quit_ok = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if self.show_stats {
            let mut open = true;
            let v = self.video.clone();
            let (cpu, mem, lagged, dropped) = (self.cpu.percent, self.mem, self.status.lagged, self.status.dropped);
            egui::Window::new("Stats").open(&mut open).show(ctx, |ui| {
                use std::sync::atomic::Ordering::Relaxed;
                egui::Grid::new("stats").striped(true).show(ui, |ui| {
                    ui.label("CPU usage (whole PC)");
                    ui.label(format!("{cpu:.1}%"));
                    ui.end_row();
                    ui.label("Memory usage");
                    ui.label(format!("{mem:.0} MB"));
                    ui.end_row();
                    ui.label("FPS");
                    ui.label(format!("{:.2}", v.fps_x100.load(Relaxed) as f32 / 100.0));
                    ui.end_row();
                    ui.label("Time to render a frame");
                    ui.label(format!("{:.1} ms", v.render_us.load(Relaxed) as f32 / 1000.0));
                    ui.end_row();
                    ui.label("Frames missed due to rendering lag");
                    ui.label(format!("{} / {}", v.late.load(Relaxed), v.frames.load(Relaxed)));
                    ui.end_row();
                    ui.label("Skipped frames due to encoding lag");
                    ui.label(lagged.to_string());
                    ui.end_row();
                    ui.label("Dropped frames (network)");
                    ui.label(dropped.to_string());
                    ui.end_row();
                });
            });
            self.show_stats = open;
        }
        self.report_dialog(ctx);
        self.ffmpeg_dialog(ctx);
        self.update_dialog(ctx);
        if self.show_about {
            let mut open = true;
            egui::Window::new("About").open(&mut open).collapsible(false).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new(&self.logo).fit_to_exact_size(Vec2::splat(48.0)).corner_radius(8.0));
                    ui.heading(format!("Lightcast {}", crate::health::VERSION));
                });
                ui.label("A lightweight recorder and streaming studio.");
                ui.label("Scenes, sources, audio mixer, recording, streaming, replay buffer and studio mode,");
                ui.label("tuned for computers without a graphics card (x264 on the CPU).");
            });
            self.show_about = open;
        }
    }

    /// Writes to the health log what the person clicked, and any new problem message.
    fn log_changes(&mut self, ctx: &egui::Context, s: &Settings) {
        if self.screenshot.is_some() {
            return;
        }
        use egui::output::OutputEvent;
        // Names that come from the person or the system: never written to the log.
        let mut private: Vec<String> = self.windows_cache.clone();
        private.extend(self.cams_cache.iter().flatten().cloned());
        private.extend(self.audio.devices_in.lock().unwrap().iter().cloned());
        private.extend(self.audio.devices_out.lock().unwrap().iter().cloned());
        {
            let c = self.coll.lock().unwrap();
            private.extend(c.scenes.iter().map(|x| x.name.clone()));
            private.extend(c.sources.iter().map(|x| x.name.clone()));
        }
        ctx.output(|o| {
            for ev in &o.events {
                if let OutputEvent::Clicked(i) | OutputEvent::DoubleClicked(i) = ev {
                    // Text boxes are skipped so nothing typed (like a stream key) can reach the log.
                    if !matches!(i.role, egui::Role::TextInput | egui::Role::MultilineTextInput) {
                        let label = loggable_label(i.role, i.selected, i.label.as_deref().unwrap_or(""), &private);
                        crate::health::click(&format!("{:?}", i.role), &label);
                    }
                }
            }
        });
        let msg = self.status.message.clone().unwrap_or_default();
        if msg != self.last_status_msg {
            if !msg.is_empty() {
                crate::health::tag("STATUS", &msg);
            }
            self.last_status_msg = msg;
        }
        let notes = {
            let n = self.shared.notes.lock().unwrap();
            let c = self.coll.lock().unwrap();
            // Only the text before the first ':' (the rest can hold file paths, window or device names).
            let mut v: Vec<String> = n
                .iter()
                .map(|(id, t)| format!("{}: {}", c.source(*id).map(|x| x.kind.label()).unwrap_or("?"), t.split(':').next().unwrap_or("").trim()))
                .collect();
            v.sort();
            v.join(" | ")
        };
        if notes != self.last_notes {
            if !notes.is_empty() {
                crate::health::tag("SOURCE", &notes);
            }
            self.last_notes = notes;
        }
        // A finished ffmpeg download: look for it again so recording works without a restart.
        if matches!(*self.ff.lock().unwrap(), crate::ffmpeg_dl::State::Done) && !self.status.ffmpeg {
            self.outputs.refresh_ffmpeg(&s.ffmpeg_path);
        }
    }

    fn ffmpeg_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_ffmpeg {
            return;
        }
        use crate::ffmpeg_dl::State;
        let st = self.ff.lock().unwrap().clone();
        let have = self.status.ffmpeg;
        let mut open = true;
        let mut go = false;
        egui::Window::new("Install ffmpeg").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            if have {
                ui.label("ffmpeg is installed. Recording and streaming are ready.");
                return;
            }
            match &st {
                State::Working(m) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(m);
                    });
                }
                State::Idle | State::Done | State::Failed(_) => {
                    ui.label("Lightcast needs ffmpeg to record and stream, and it is not on this PC.");
                    ui.label(
                        egui::RichText::new("Download it now? About 120 MB from gyan.dev. The file is checked against the checksum they publish and kept in Lightcast's own folder.")
                            .small()
                            .color(Color32::GRAY),
                    );
                    ui.label(egui::RichText::new("Or install it yourself with:  winget install Gyan.FFmpeg  and restart Lightcast.").small().color(Color32::GRAY));
                    if let State::Failed(e) = &st {
                        ui.label(egui::RichText::new(format!("! {e}")).color(Color32::from_rgb(255, 170, 60)));
                    }
                    if ui.add(egui::Button::new("Download and install").fill(ACCENT)).clicked() {
                        go = true;
                    }
                }
            }
        });
        if go {
            crate::ffmpeg_dl::start(&self.ff);
        }
        if !open {
            self.show_ffmpeg = false;
        }
    }

    fn report_dialog(&mut self, ctx: &egui::Context) {
        let Some(text) = &mut self.report else { return };
        let mut open = true;
        let mut action = 0; // 1 = open issue, 2 = log folder
        egui::Window::new("Report a problem").open(&mut open).collapsible(false).default_width(480.0).show(ctx, |ui| {
            ui.label("What happened? What were you doing when it went wrong?");
            ui.add(egui::TextEdit::multiline(text).desired_rows(6).desired_width(f32::INFINITY));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("The last lines of the health log (CPU, memory, frames, crash notes — no names or paths) are added to the report. Your browser opens a GitHub issue you can read and edit before sending.")
                    .small()
                    .color(Color32::GRAY),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new("Open GitHub issue").fill(ACCENT)).clicked() {
                    action = 1;
                }
                if ui.button("Show log file").clicked() {
                    action = 2;
                }
            });
        });
        if action == 1 {
            let url = issue_url(self.report.as_deref().unwrap_or(""));
            open_url(&url);
            crate::health::note("problem report opened");
            open = false;
        } else if action == 2 {
            let _ = std::process::Command::new("explorer").arg(format!("/select,{}", crate::health::log_path().display())).spawn();
        }
        if !open {
            self.report = None;
        }
    }

    fn update_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_update {
            return;
        }
        use crate::update::{State, Versions};
        let st = self.upd.lock().unwrap().clone();
        let versions = self.vers.lock().unwrap().clone();
        let busy = matches!(st, State::Downloading | State::Restarting);
        let current = crate::health::VERSION;
        let mut open = true;
        let mut pick: Option<crate::update::Release> = None;
        egui::Window::new("Updates and versions").open(&mut open).collapsible(false).default_width(440.0).show(ctx, |ui| {
            ui.label(format!("You have version {current}."));
            match &st {
                State::Idle | State::Checking => {
                    ui.label("Checking for a newer version…");
                }
                State::UpToDate => {
                    ui.label("You are on the newest version.");
                }
                State::Available { version, .. } => {
                    ui.label(egui::RichText::new(format!("Version {version} is available.")).color(Color32::from_rgb(120, 200, 120)));
                }
                State::Downloading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Downloading and checking the version…");
                    });
                }
                State::Restarting => {
                    ui.label("Restarting…");
                }
                State::Failed(e) => {
                    ui.label(egui::RichText::new(format!("! {e}")).color(Color32::from_rgb(255, 170, 60)));
                    if ui.button("Try again").clicked() {
                        crate::update::check(&self.upd);
                        crate::update::load_versions(&self.vers);
                    }
                }
            }
            ui.separator();
            ui.label(egui::RichText::new("All versions").strong());
            ui.label(
                egui::RichText::new("Pick any version to install it. Recording and streaming stop while it installs, the program restarts, and the copy you were using is deleted. Your settings and scenes are kept.")
                    .small()
                    .color(Color32::GRAY),
            );
            match &versions {
                Versions::Idle | Versions::Loading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading the list…");
                    });
                }
                Versions::Failed(e) => {
                    ui.label(egui::RichText::new(format!("! could not load the list: {e}")).color(Color32::from_rgb(255, 170, 60)));
                }
                Versions::Ready(list) => {
                    egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                        for (i, r) in list.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(format!("v{}", r.version)).strong());
                                ui.label(egui::RichText::new(&r.date).small().color(Color32::GRAY));
                                if i == 0 {
                                    ui.label(egui::RichText::new("recommended").small().color(Color32::from_rgb(120, 200, 120)));
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if r.version == current {
                                        ui.label(egui::RichText::new("installed").small().color(Color32::GRAY));
                                    } else {
                                        let older = crate::update::is_newer(current, &r.version);
                                        let text = if older { "Roll back to this" } else { "Install" };
                                        if ui.add_enabled(!busy, egui::Button::new(text)).clicked() {
                                            pick = Some(r.clone());
                                        }
                                    }
                                });
                            });
                        }
                    });
                }
            }
        });
        if let Some(r) = pick {
            if !self.busy_text().is_empty() {
                self.error = Some("Stop recording, streaming and the replay buffer before changing version.".into());
            } else {
                crate::update::install_version(&self.upd, r.url, r.sha256, r.version);
            }
        }
        if !open {
            self.show_update = false;
        }
    }

    fn rename_dialog(&mut self, ctx: &egui::Context) {
        let Some(r) = &mut self.rename else { return };
        let mut done = None;
        egui::Window::new("Rename").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            let text = match r {
                Rename::Scene(_, t) | Rename::Source(_, t) => t,
            };
            ui.text_edit_singleline(text).request_focus();
            ui.horizontal(|ui| {
                if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    done = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    done = Some(false);
                }
            });
        });
        let Some(ok) = done else { return };
        let r = self.rename.take().unwrap();
        if !ok {
            return;
        }
        let mut c = self.coll.lock().unwrap();
        match r {
            Rename::Scene(i, n) if !n.trim().is_empty() && !c.scenes.iter().enumerate().any(|(j, s)| j != i && s.name == n) => {
                if let Some(s) = c.scenes.get_mut(i) {
                    s.name = n;
                }
            }
            Rename::Source(id, n) if !n.trim().is_empty() && !c.sources.iter().any(|s| s.name == n && s.id != id) => {
                if let Some(s) = c.source_mut(id) {
                    s.name = n;
                }
            }
            _ => {
                drop(c);
                self.error = Some("That name is empty or already used.".into());
            }
        }
    }

    fn add_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.add else { return };
        let existing: Vec<(u64, String)> = {
            let c = self.coll.lock().unwrap();
            c.sources
                .iter()
                .filter(|s| std::mem::discriminant(&s.kind) == std::mem::discriminant(&d.kind) && !c.global_audio.contains(&s.id))
                .map(|s| (s.id, s.name.clone()))
                .collect()
        };
        let mut done = None;
        egui::Window::new(format!("Create/Select Source — {}", d.kind.label()))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.radio_value(&mut d.existing, None, "Create new");
                ui.add_enabled(d.existing.is_none(), egui::TextEdit::singleline(&mut d.name));
                if !existing.is_empty() {
                    let first = existing[0].0;
                    if ui.radio(d.existing.is_some(), "Add Existing").clicked() && d.existing.is_none() {
                        d.existing = Some(first);
                    }
                    let on = d.existing.is_some();
                    ui.add_enabled_ui(on, |ui| {
                        for (id, n) in &existing {
                            if ui.add(egui::Button::selectable(d.existing == Some(*id), n)).clicked() {
                                d.existing = Some(*id);
                            }
                        }
                    });
                }
                ui.checkbox(&mut d.visible, "Make source visible");
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() {
                        done = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        done = Some(false);
                    }
                });
            });
        let Some(ok) = done else { return };
        let d = self.add.take().unwrap();
        if !ok {
            return;
        }
        let s = self.s();
        let mut c = self.coll.lock().unwrap();
        let scene = self.edit_scene(&c, s.studio_mode);
        let (src, new) = match d.existing {
            Some(id) => (id, false),
            None => {
                let name = if d.name.trim().is_empty() || c.sources.iter().any(|x| x.name == d.name) {
                    c.unique_name(d.kind.label())
                } else {
                    d.name.clone()
                };
                (c.add_source(&name, d.kind.clone()), true)
            }
        };
        let item = c.add_item(scene, src, Transform { x: 0.0, y: 0.0, w: 0.0, h: 0.0 });
        if let Some(it) = c.scenes.get_mut(scene).and_then(|sc| sc.items.iter_mut().find(|i| i.id == item)) {
            it.visible = d.visible;
        }
        drop(c);
        self.selected = Some(item);
        if new {
            self.open_props(src);
        }
    }

    fn props_dialog(&mut self, ctx: &egui::Context) {
        if self.props.is_none() {
            return;
        }
        let mut done = None;
        let mut refresh_windows = false;
        let mut load_cams = false;
        let (ins, outs) = (self.audio.devices_in.lock().unwrap().clone(), self.audio.devices_out.lock().unwrap().clone());
        let windows_cache = self.windows_cache.clone();
        let mut refresh_apps = false;
        let apps = self.apps_cache.clone();
        let cams = self.cams_cache.clone();
        let p = self.props.as_mut().unwrap();
        let is_input = matches!(p.kind, SourceKind::AudioInput { .. });
        egui::Window::new(format!("Properties for '{}'", p.name)).collapsible(false).resizable(true).default_width(460.0).show(ctx, |ui| {
            egui::Grid::new("props").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                match &mut p.kind {
                    SourceKind::Display { monitor, cursor } => {
                        let mons = crate::capture::monitors();
                        ui.label("Display");
                        let current = mons.get(*monitor).map(|m| format!("Display {}: {}x{}", *monitor + 1, m.w, m.h)).unwrap_or("Display 1".into());
                        egui::ComboBox::from_id_salt("mon").selected_text(current).show_ui(ui, |ui| {
                            for (i, m) in mons.iter().enumerate() {
                                let label = format!("Display {}: {}x{} @ {},{}{}", i + 1, m.w, m.h, m.x, m.y, if m.primary { " (Primary)" } else { "" });
                                ui.selectable_value(monitor, i, label);
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(cursor, "Capture Cursor");
                        ui.end_row();
                    }
                    SourceKind::Window { title, cursor } => {
                        ui.label("Window");
                        ui.horizontal(|ui| {
                            let shown = if title.is_empty() { "(choose a window)".to_string() } else { title.clone() };
                            egui::ComboBox::from_id_salt("win").width(300.0).selected_text(shown).show_ui(ui, |ui| {
                                for w in &windows_cache {
                                    ui.selectable_value(title, w.clone(), w);
                                }
                            });
                            if ui.button("Refresh").on_hover_text("Refresh list").clicked() {
                                refresh_windows = true;
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(cursor, "Capture Cursor");
                        ui.end_row();
                    }
                    SourceKind::Webcam { device } => {
                        ui.label("Device");
                        ui.horizontal(|ui| {
                            let list = cams.clone().unwrap_or_default();
                            let shown = if device.is_empty() { "Default camera".to_string() } else { device.clone() };
                            egui::ComboBox::from_id_salt("cam").width(300.0).selected_text(shown).show_ui(ui, |ui| {
                                ui.selectable_value(device, String::new(), "Default camera");
                                for d in &list {
                                    ui.selectable_value(device, d.clone(), d);
                                }
                            });
                            if ui.button("Refresh").on_hover_text("Find cameras").clicked() || cams.is_none() {
                                load_cams = true;
                            }
                            if cams.is_none() {
                                ui.label(egui::RichText::new("Looking for cameras…").color(Color32::GRAY));
                            }
                        });
                        ui.end_row();
                    }
                    SourceKind::Image { path } => {
                        ui.label("Image File");
                        file_field(ui, path, &[("Images", &["png", "jpg", "jpeg", "bmp", "gif"])]);
                        ui.end_row();
                    }
                    SourceKind::Media { path, looping } => {
                        ui.label("Local File");
                        file_field(ui, path, &[("Media", &["mp4", "mkv", "mov", "avi", "webm", "flv", "ts", "mp3", "wav", "ogg", "aac", "m4a", "gif"])]);
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(looping, "Loop");
                        ui.end_row();
                    }
                    SourceKind::Color { color, width, height } => {
                        ui.label("Color");
                        let mut c = Color32::from_rgba_unmultiplied(color[0], color[1], color[2], color[3]);
                        if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::OnlyBlend).changed() {
                            *color = c.to_srgba_unmultiplied();
                        }
                        ui.end_row();
                        ui.label("Width");
                        ui.add(egui::DragValue::new(width).range(1..=8192));
                        ui.end_row();
                        ui.label("Height");
                        ui.add(egui::DragValue::new(height).range(1..=8192));
                        ui.end_row();
                    }
                    SourceKind::Text { text, font, size, color, background } => {
                        ui.label("Font");
                        egui::ComboBox::from_id_salt("font").selected_text(font.clone()).show_ui(ui, |ui| {
                            for (n, _) in crate::sources::FONTS {
                                ui.selectable_value(font, n.to_string(), n);
                            }
                        });
                        ui.end_row();
                        ui.label("Size");
                        ui.add(egui::DragValue::new(size).range(4.0..=512.0));
                        ui.end_row();
                        ui.label("Text");
                        ui.add(egui::TextEdit::multiline(text).desired_rows(3).desired_width(300.0));
                        ui.end_row();
                        ui.label("Color");
                        let mut c = Color32::from_rgba_unmultiplied(color[0], color[1], color[2], color[3]);
                        if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::OnlyBlend).changed() {
                            *color = c.to_srgba_unmultiplied();
                        }
                        ui.end_row();
                        ui.label("Background");
                        let mut b = Color32::from_rgba_unmultiplied(background[0], background[1], background[2], background[3]);
                        if egui::color_picker::color_edit_button_srgba(ui, &mut b, egui::color_picker::Alpha::OnlyBlend).changed() {
                            *background = b.to_srgba_unmultiplied();
                        }
                        ui.end_row();
                    }
                    SourceKind::AudioInput { device } | SourceKind::AudioOutput { device } => {
                        let list = if is_input { &ins } else { &outs };
                        ui.label("Device");
                        let shown = if device.is_empty() { "Default".to_string() } else { device.clone() };
                        egui::ComboBox::from_id_salt("adev").width(300.0).selected_text(shown).show_ui(ui, |ui| {
                            ui.selectable_value(device, String::new(), "Default");
                            for d in list {
                                ui.selectable_value(device, d.clone(), d);
                            }
                        });
                        ui.end_row();
                    }
                    SourceKind::AppAudio { exe } => {
                        ui.label("Program");
                        ui.horizontal(|ui| {
                            let shown = if exe.is_empty() { "(choose a program)".to_string() } else { exe.clone() };
                            egui::ComboBox::from_id_salt("app").width(300.0).selected_text(shown).show_ui(ui, |ui| {
                                for (n, pid) in &apps {
                                    ui.selectable_value(exe, n.clone(), format!("{n}  (PID {pid})"));
                                }
                            });
                            if ui.button("Refresh").on_hover_text("Refresh list").clicked() {
                                refresh_apps = true;
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        let note = if !crate::appaudio::supported() {
                            "Needs Windows 10 version 2004 (build 19041) or newer."
                        } else if !exe.is_empty() && !apps.iter().any(|(n, _)| crate::appaudio::same_exe(exe, n)) {
                            "Not running now; its sound is picked up when it starts."
                        } else {
                            "Records only this program's sound (and programs it starts)."
                        };
                        ui.label(egui::RichText::new(note).color(Color32::GRAY));
                        ui.end_row();
                    }
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("OK").clicked() {
                    done = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    done = Some(false);
                }
            });
        });
        if refresh_windows {
            self.windows_cache = crate::capture::windows();
        }
        if refresh_apps {
            self.apps_cache = crate::appaudio::list_programs();
        }
        // Asking ffmpeg for the cameras takes a moment: do it on a thread so the window keeps drawing.
        if let Some(done) = self.cams_job.as_ref().and_then(|j| j.lock().unwrap().take()) {
            self.cams_cache = Some(done);
            self.cams_job = None;
        }
        if load_cams && self.cams_job.is_none() {
            let job = Arc::new(Mutex::new(None));
            let (out, ff) = (job.clone(), self.outputs.ffmpeg());
            let repaint = ctx.clone();
            std::thread::spawn(move || {
                *out.lock().unwrap() = Some(ff.map(|f| crate::output::list_dshow_devices(&f).0).unwrap_or_default());
                repaint.request_repaint();
            });
            self.cams_job = Some(job);
        }
        if let Some(ok) = done {
            let p = self.props.take().unwrap();
            if ok {
                if let Some(s) = self.coll.lock().unwrap().source_mut(p.source) {
                    s.kind = p.kind;
                }
            }
        }
    }

    fn filters_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.filters else { return };
        let mut open = true;
        let mut c = self.coll.lock().unwrap();
        let Some(src) = c.source_mut(id) else {
            drop(c);
            self.filters = None;
            return;
        };
        let title = format!("Filters for '{}'", src.name);
        egui::Window::new(title).open(&mut open).default_width(420.0).show(ctx, |ui| {
            if src.kind.has_audio() {
                ui.heading("Audio Filters");
                let mut remove = None;
                for (i, f) in src.audio_filters.iter_mut().enumerate() {
                    egui::Frame::new().fill(LIST).inner_margin(6.0).corner_radius(3.0).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut f.enabled, egui::RichText::new(&f.name).strong());
                            if ui.small_button("x").clicked() {
                                remove = Some(i);
                            }
                        });
                        match &mut f.filter {
                            AudioFilter::Gain { db } => {
                                ui.add(egui::Slider::new(db, -30.0..=30.0).text("Gain (dB)"));
                            }
                            AudioFilter::NoiseGate { open_db, close_db, hold_ms } => {
                                ui.add(egui::Slider::new(close_db, -96.0..=0.0).text("Close Threshold (dB)"));
                                ui.add(egui::Slider::new(open_db, -96.0..=0.0).text("Open Threshold (dB)"));
                                ui.add(egui::Slider::new(hold_ms, 0.0..=1000.0).text("Hold (ms)"));
                            }
                            AudioFilter::Compressor { ratio, threshold_db, output_db } => {
                                ui.add(egui::Slider::new(ratio, 1.0..=32.0).text("Ratio (X:1)"));
                                ui.add(egui::Slider::new(threshold_db, -60.0..=0.0).text("Threshold (dB)"));
                                ui.add(egui::Slider::new(output_db, -32.0..=32.0).text("Output Gain (dB)"));
                            }
                            AudioFilter::Limiter { threshold_db } => {
                                ui.add(egui::Slider::new(threshold_db, -60.0..=0.0).text("Threshold (dB)"));
                            }
                        }
                    });
                }
                if let Some(i) = remove {
                    src.audio_filters.remove(i);
                }
                ui.menu_button("+ Add audio filter", |ui| {
                    let options = [
                        ("Gain", AudioFilter::Gain { db: 0.0 }),
                        ("Noise Gate", AudioFilter::NoiseGate { open_db: -26.0, close_db: -32.0, hold_ms: 200.0 }),
                        ("Compressor", AudioFilter::Compressor { ratio: 10.0, threshold_db: -18.0, output_db: 0.0 }),
                        ("Limiter", AudioFilter::Limiter { threshold_db: -6.0 }),
                    ];
                    for (n, f) in options {
                        if ui.button(n).clicked() {
                            src.audio_filters.push(Filter { name: n.into(), enabled: true, filter: f });
                            ui.close();
                        }
                    }
                });
                ui.add_space(8.0);
            }
            if src.kind.has_video() {
                ui.heading("Effect Filters");
                let mut remove = None;
                for (i, f) in src.video_filters.iter_mut().enumerate() {
                    egui::Frame::new().fill(LIST).inner_margin(6.0).corner_radius(3.0).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut f.enabled, egui::RichText::new(&f.name).strong());
                            if ui.small_button("x").clicked() {
                                remove = Some(i);
                            }
                        });
                        match &mut f.filter {
                            VideoFilter::ColorCorrection { gamma, contrast, brightness, saturation, opacity } => {
                                ui.add(egui::Slider::new(gamma, -3.0..=3.0).text("Gamma"));
                                ui.add(egui::Slider::new(contrast, -4.0..=4.0).text("Contrast"));
                                ui.add(egui::Slider::new(brightness, -1.0..=1.0).text("Brightness"));
                                ui.add(egui::Slider::new(saturation, -1.0..=5.0).text("Saturation"));
                                ui.add(egui::Slider::new(opacity, 0.0..=1.0).text("Opacity"));
                            }
                            VideoFilter::ChromaKey { key, similarity, smoothness } => {
                                ui.horizontal(|ui| {
                                    ui.label("Key Color");
                                    ui.color_edit_button_srgb(key);
                                });
                                ui.add(egui::Slider::new(similarity, 0.001..=1.0).text("Similarity"));
                                ui.add(egui::Slider::new(smoothness, 0.001..=1.0).text("Smoothness"));
                            }
                            VideoFilter::Crop { left, top, right, bottom } => {
                                ui.add(egui::DragValue::new(left).range(0..=16384).prefix("Left: "));
                                ui.add(egui::DragValue::new(top).range(0..=16384).prefix("Top: "));
                                ui.add(egui::DragValue::new(right).range(0..=16384).prefix("Right: "));
                                ui.add(egui::DragValue::new(bottom).range(0..=16384).prefix("Bottom: "));
                            }
                        }
                    });
                }
                if let Some(i) = remove {
                    src.video_filters.remove(i);
                }
                ui.menu_button("+ Add effect filter", |ui| {
                    let options = [
                        ("Color Correction", VideoFilter::ColorCorrection { gamma: 0.0, contrast: 0.0, brightness: 0.0, saturation: 0.0, opacity: 1.0 }),
                        ("Chroma Key", VideoFilter::ChromaKey { key: [0, 255, 0], similarity: 0.4, smoothness: 0.08 }),
                        ("Crop", VideoFilter::Crop { left: 0, top: 0, right: 0, bottom: 0 }),
                    ];
                    for (n, f) in options {
                        if ui.button(n).clicked() {
                            src.video_filters.push(Filter { name: n.into(), enabled: true, filter: f });
                            ui.close();
                        }
                    }
                });
            }
        });
        drop(c);
        if !open {
            self.filters = None;
        }
    }

    fn transform_dialog(&mut self, ctx: &egui::Context) {
        let Some(item) = self.transform else { return };
        let s = self.s();
        let sizes = self.video.sizes.lock().unwrap().clone();
        let mut open = true;
        let coll = self.coll.clone();
        let mut c = coll.lock().unwrap();
        let scene = if s.studio_mode { c.preview } else { c.program };
        let Some(it) = c.scenes.get_mut(scene).and_then(|sc| sc.items.iter_mut().find(|i| i.id == item)) else {
            drop(c);
            self.transform = None;
            return;
        };
        if it.t.w <= 0.0 {
            let (w, h) = sizes.get(&it.source).copied().unwrap_or((s.base_w, s.base_h));
            it.t.w = w as f32;
            it.t.h = h as f32;
        }
        egui::Window::new("Edit Transform").open(&mut open).collapsible(false).show(ctx, |ui| {
            egui::Grid::new("tf").num_columns(2).show(ui, |ui| {
                ui.label("Position");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut it.t.x).prefix("x "));
                    ui.add(egui::DragValue::new(&mut it.t.y).prefix("y "));
                });
                ui.end_row();
                ui.label("Size");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut it.t.w).range(1.0..=16384.0).prefix("w "));
                    ui.add(egui::DragValue::new(&mut it.t.h).range(1.0..=16384.0).prefix("h "));
                });
                ui.end_row();
            });
            ui.checkbox(&mut it.locked, "Locked");
        });
        drop(c);
        if !open {
            self.transform = None;
        }
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if self.settings_edit.is_none() {
            return;
        }
        let active = self.outputs.any_active();
        let (ins, outs) = (self.audio.devices_in.lock().unwrap().clone(), self.audio.devices_out.lock().unwrap().clone());
        let coll = self.coll.clone();
        let (edit, page) = self.settings_edit.as_mut().unwrap();
        let mut done = None;
        let failed = self.hk_failed.lock().unwrap().clone();
        ctx.data_mut(|d| d.insert_temp(hk_id("hk_failed"), failed));
        // Fit inside the Lightcast window: the buttons must always be reachable.
        let screen = ctx.content_rect().size();
        let dsize = [(screen.x - 40.0).clamp(420.0, 640.0), ((screen.y - 60.0).clamp(300.0, 440.0) * 0.6).max(200.0)];
        egui::Window::new("Settings").collapsible(false).resizable(true).default_size(dsize).min_size([420.0, 130.0]).constrain(true).show(ctx, |ui| {
            let body_h = (ui.available_height() - 52.0).max(60.0);
            // Everything above the buttons scrolls, so the window can be any height and OK stays visible.
            egui::ScrollArea::both().id_salt("settings_body").max_height(body_h).auto_shrink([false, false]).show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(130.0);
                        for (p, n) in [
                            (Page::General, "General"),
                            (Page::Stream, "Stream"),
                            (Page::Output, "Output"),
                            (Page::Audio, "Audio"),
                            (Page::Video, "Video"),
                            (Page::Hotkeys, "Hotkeys"),
                            (Page::Advanced, "Advanced"),
                        ] {
                            if ui.add_sized([125.0, 26.0], egui::Button::selectable(*page == p, n)).clicked() {
                                *page = p;
                            }
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        egui::Grid::new("settings").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                            settings_page(ui, *page, edit, active, &ins, &outs, &coll);
                        });
                    });
                });
            });
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("OK").clicked() {
                    done = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    done = Some(false);
                }
                if active {
                    ui.label(egui::RichText::new("Some video and output settings can't change while recording or streaming.").small().color(Color32::GRAY));
                }
            });
        });
        let Some(ok) = done else { return };
        let (mut new, _) = self.settings_edit.take().unwrap();
        if !ok {
            return;
        }
        new.sanitize();
        let mut cur = self.settings.lock().unwrap();
        if active {
            // Keep what a running encoder depends on.
            new.out_w = cur.out_w;
            new.out_h = cur.out_h;
            new.fps = cur.fps;
        }
        if new.base_w != cur.base_w || new.base_h != cur.base_h {
            // Keep items in the same place relative to the canvas.
            let (kx, ky) = (new.base_w as f32 / cur.base_w as f32, new.base_h as f32 / cur.base_h as f32);
            let mut c = self.coll.lock().unwrap();
            for sc in c.scenes.iter_mut() {
                for it in sc.items.iter_mut() {
                    it.t.x *= kx;
                    it.t.y *= ky;
                    it.t.w *= kx;
                    it.t.h *= ky;
                }
            }
        }
        self.outputs.refresh_ffmpeg(&new.ffmpeg_path);
        if new.hotkeys != cur.hotkeys {
            let mut h = self.hotkeys.lock().unwrap();
            h.0 += 1;
            h.1 = new.hotkeys.clone();
        }
        crate::health::tag("SETTINGS", &changed_settings(&cur, &new));
        *cur = new;
    }

    fn save_if_changed(&mut self) {
        if self.screenshot.is_some() || self.last_save_check.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_save_check = Instant::now();
        let s = self.s();
        let c = self.coll.lock().unwrap().clone();
        let text = save_text(&s, &c);
        if text != self.last_saved {
            save("settings.json", &s);
            save("scenes.json", &c);
            self.last_saved = text;
        }
    }
}

fn save_text(s: &Settings, c: &Collection) -> String {
    serde_json::to_string(s).unwrap_or_default() + &serde_json::to_string(c).unwrap_or_default()
}

fn hms(d: Duration) -> String {
    let t = d.as_secs();
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

fn file_field(ui: &mut egui::Ui, path: &mut String, filters: &[(&str, &[&str])]) {
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(path).desired_width(260.0));
        if ui.button("Browse").clicked() {
            let mut d = rfd::FileDialog::new();
            for (n, ext) in filters {
                d = d.add_filter(*n, ext);
            }
            if let Some(p) = d.pick_file() {
                *path = p.to_string_lossy().into_owned();
            }
        }
    });
}

/// A two-channel level meter: green to -20 dB, yellow to -9 dB, red above (like the original).
fn meter(p: &egui::Painter, r: Rect, peak: [f32; 2], hold: [f32; 2], muted: bool) {
    let span = -METER_MIN_DB;
    let x = |db: f32| r.min.x + ((db - METER_MIN_DB) / span).clamp(0.0, 1.0) * r.width();
    let bar_h = (r.height() - 2.0) / 2.0;
    let dim = |c: Color32| if muted { Color32::from_gray(90) } else { c };
    for ch in 0..2 {
        let y0 = r.min.y + ch as f32 * (bar_h + 2.0);
        let row = Rect::from_min_size(Pos2::new(r.min.x, y0), Vec2::new(r.width(), bar_h));
        p.rect_filled(row, 0.0, Color32::from_rgb(0x30, 0x33, 0x3b));
        let zones = [
            (-60.0, -20.0, Color32::from_rgb(0x4c, 0xc8, 0x4c)),
            (-20.0, -9.0, Color32::from_rgb(0xe0, 0xd0, 0x40)),
            (-9.0, 0.0, Color32::from_rgb(0xe0, 0x40, 0x40)),
        ];
        for (a, b, c) in zones {
            let top = peak[ch].min(b);
            if top > a {
                p.rect_filled(Rect::from_min_max(Pos2::new(x(a), y0), Pos2::new(x(top), y0 + bar_h)), 0.0, dim(c));
            }
        }
        if hold[ch] > METER_MIN_DB {
            let hx = x(hold[ch]);
            p.line_segment([Pos2::new(hx, y0), Pos2::new(hx, y0 + bar_h)], Stroke::new(1.5, Color32::WHITE));
        }
    }
}

fn combo_str(ui: &mut egui::Ui, id: &str, value: &mut String, options: &[&str]) {
    egui::ComboBox::from_id_salt(id).selected_text(value.clone()).show_ui(ui, |ui| {
        for o in options {
            ui.selectable_value(value, o.to_string(), *o);
        }
    });
}

fn settings_page(
    ui: &mut egui::Ui,
    page: Page,
    s: &mut Settings,
    active: bool,
    ins: &[String],
    outs: &[String],
    coll: &Arc<Mutex<Collection>>,
) {
    match page {
        Page::General => {
            ui.label("Output");
            ui.vertical(|ui| {
                ui.checkbox(&mut s.confirm_start_stream, "Show confirmation dialog when starting streams");
                ui.checkbox(&mut s.confirm_stop_stream, "Show confirmation dialog when stopping streams");
                ui.checkbox(&mut s.confirm_stop_record, "Show confirmation dialog when stopping recordings");
                ui.label(egui::RichText::new("Hotkeys never ask. Quitting while recording or live always asks.").small().color(Color32::GRAY));
            });
            ui.end_row();
            ui.label("Preview");
            ui.checkbox(&mut s.show_preview, "Enable preview (turn off to save CPU)");
            ui.end_row();
            ui.label("Studio Mode");
            ui.checkbox(&mut s.studio_mode, "Edit a preview scene before it goes live");
            ui.end_row();
        }
        Page::Stream => {
            ui.label("Service");
            let before = s.service.clone();
            combo_str(ui, "service", &mut s.service, &SERVICES.map(|x| x.0));
            if s.service != before {
                if let Some((_, url)) = SERVICES.iter().find(|x| x.0 == s.service) {
                    if !url.is_empty() {
                        s.server = url.to_string();
                    }
                }
            }
            ui.end_row();
            ui.label("Server");
            ui.add(egui::TextEdit::singleline(&mut s.server).desired_width(360.0));
            ui.end_row();
            ui.label("Stream Key");
            ui.add(egui::TextEdit::singleline(&mut s.stream_key).password(true).desired_width(360.0));
            ui.end_row();
        }
        Page::Output => {
            ui.label(egui::RichText::new("Streaming").strong());
            ui.end_row();
            ui.label("Video Bitrate");
            ui.add_enabled(!active, egui::DragValue::new(&mut s.video_bitrate).range(200..=100000).suffix(" Kbps").speed(50));
            ui.end_row();
            ui.label("Encoder");
            ui.label("Software (x264) — runs on the CPU");
            ui.end_row();
            ui.label("Encoder Preset");
            ui.add_enabled_ui(!active, |ui| {
                let mut p = s.preset.clone();
                combo_str(ui, "preset", &mut p, &X264_PRESETS);
                s.preset = p;
            });
            ui.end_row();
            ui.label("");
            ui.label(egui::RichText::new("ultrafast = lowest CPU use, veryfast = the original's default").small().color(Color32::GRAY));
            ui.end_row();
            ui.label("Audio Bitrate");
            egui::ComboBox::from_id_salt("abr").selected_text(s.audio_bitrate.to_string()).show_ui(ui, |ui| {
                for b in [64, 96, 128, 160, 192, 224, 256, 320] {
                    ui.selectable_value(&mut s.audio_bitrate, b, b.to_string());
                }
            });
            ui.end_row();
            ui.label(egui::RichText::new("Recording").strong());
            ui.end_row();
            ui.label("Recording Path");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut s.rec_path).desired_width(280.0));
                if ui.button("Browse").clicked() {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        s.rec_path = p.to_string_lossy().into_owned();
                    }
                }
            });
            ui.end_row();
            ui.label("Recording Quality");
            egui::ComboBox::from_id_salt("rq").selected_text(s.rec_quality.label()).show_ui(ui, |ui| {
                for q in RecQuality::ALL {
                    ui.selectable_value(&mut s.rec_quality, q, q.label());
                }
            });
            ui.end_row();
            ui.label("Recording Format");
            egui::ComboBox::from_id_salt("rf").selected_text(s.rec_format.label()).show_ui(ui, |ui| {
                for f in RecFormat::ALL {
                    ui.selectable_value(&mut s.rec_format, f, f.label());
                }
            });
            ui.end_row();
            ui.label("Filename Formatting");
            ui.text_edit_singleline(&mut s.filename_format);
            ui.end_row();
            ui.label(egui::RichText::new("Replay Buffer").strong());
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut s.replay_enabled, "Enable Replay Buffer");
            ui.end_row();
            ui.label("Maximum Replay Time");
            ui.add(egui::DragValue::new(&mut s.replay_secs).range(1..=21600).suffix(" s"));
            ui.end_row();
            ui.label("Maximum Memory");
            ui.add(egui::DragValue::new(&mut s.replay_mb).range(16..=8192).suffix(" MB"));
            ui.end_row();
            ui.label(egui::RichText::new("FFmpeg").strong());
            ui.end_row();
            ui.label("ffmpeg location");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut s.ffmpeg_path).hint_text("found automatically").desired_width(280.0));
                if ui.button("Browse").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("ffmpeg", &["exe"]).pick_file() {
                        s.ffmpeg_path = p.to_string_lossy().into_owned();
                    }
                }
            });
            ui.end_row();
            ui.label("");
            let found = crate::output::find_ffmpeg(&s.ffmpeg_path);
            ui.label(match found {
                Some(p) => format!("Using {}", p.display()),
                None => "Not found. Install ffmpeg (e.g. winget install Gyan.FFmpeg) or choose ffmpeg.exe.".into(),
            });
            ui.end_row();
        }
        Page::Audio => {
            ui.label("Sample Rate");
            ui.label("48 kHz");
            ui.end_row();
            ui.label("Channels");
            ui.label("Stereo");
            ui.end_row();
            let mut c = coll.lock().unwrap();
            let ids = c.global_audio.clone();
            for id in ids {
                let Some(src) = c.source_mut(id) else { continue };
                let (list, label) = match &src.kind {
                    SourceKind::AudioOutput { .. } => (outs, "Desktop Audio"),
                    _ => (ins, "Mic/Aux Audio"),
                };
                ui.label(label);
                if let SourceKind::AudioInput { device } | SourceKind::AudioOutput { device } = &mut src.kind {
                    let shown = if device.is_empty() { "Default".to_string() } else { device.clone() };
                    egui::ComboBox::from_id_salt(format!("g{id}")).width(320.0).selected_text(shown).show_ui(ui, |ui| {
                        ui.selectable_value(device, String::new(), "Default");
                        for d in list {
                            ui.selectable_value(device, d.clone(), d);
                        }
                    });
                }
                ui.end_row();
            }
        }
        Page::Video => {
            ui.label("Base (Canvas) Resolution");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut s.base_w).range(32..=7680));
                ui.label("x");
                ui.add(egui::DragValue::new(&mut s.base_h).range(32..=4320));
                if ui.small_button("Use monitor size").clicked() {
                    let (w, h) = crate::capture::primary_monitor_size();
                    s.base_w = w;
                    s.base_h = h;
                }
            });
            ui.end_row();
            ui.label("Output (Scaled) Resolution");
            ui.add_enabled_ui(!active, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut s.out_w).range(32..=7680));
                    ui.label("x");
                    ui.add(egui::DragValue::new(&mut s.out_h).range(32..=4320));
                    egui::ComboBox::from_id_salt("outres").selected_text("Presets").show_ui(ui, |ui| {
                        for (w, h, name) in [(1920u32, 1080u32, "1080p"), (1280, 720, "720p"), (854, 480, "480p")] {
                            if ui.button(format!("{w}x{h} ({name})")).clicked() {
                                s.out_w = w;
                                s.out_h = h;
                            }
                        }
                        ui.separator();
                        for f in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 5.0 / 3.0, 2.0, 2.5, 3.0] {
                            let (w, h) = (((s.base_w as f32 / f) as u32) & !1, ((s.base_h as f32 / f) as u32) & !1);
                            if ui.button(format!("{w}x{h}")).clicked() {
                                s.out_w = w;
                                s.out_h = h;
                            }
                        }
                    });
                });
            });
            ui.end_row();
            ui.label("");
            ui.label(egui::RichText::new("Any size up to 8K works. 1280x720 is the default because it is easy on the CPU; 1920x1080 uses about twice as much, so watch CPU in the status bar.").small().color(Color32::GRAY));
            ui.end_row();
            ui.label("Common FPS Values");
            ui.add_enabled_ui(!active, |ui| {
                egui::ComboBox::from_id_salt("fps").selected_text(s.fps.to_string()).show_ui(ui, |ui| {
                    for f in [10, 15, 20, 24, 25, 29, 30, 48, 50, 59, 60] {
                        ui.selectable_value(&mut s.fps, f, f.to_string());
                    }
                });
            });
            ui.end_row();
        }
        Page::Hotkeys => {
            ui.label(egui::RichText::new("Work even when another program is in front. Click a box, then press the keys you want.").small().color(Color32::GRAY));
            ui.end_row();
            ui.label("");
            if ui.button("Restore all to default").clicked() {
                s.reset_all_hotkeys();
                ui.ctx().data_mut(|d| d.remove::<Action>(hk_id("hk_capture")));
            }
            ui.end_row();
            let cap_id = hk_id("hk_capture");
            let failed: Vec<(Action, String)> = ui.ctx().data(|d| d.get_temp(hk_id("hk_failed"))).unwrap_or_default();
            let capturing: Option<Action> = ui.ctx().data(|d| d.get_temp(cap_id));
            for a in Action::ALL {
                ui.label(a.label());
                let k = s.hotkey(a);
                ui.horizontal(|ui| {
                    if capturing == Some(a) {
                        ui.add_sized([200.0, 22.0], egui::Button::new("Press keys… (Esc cancel, Backspace clear)").fill(ACCENT));
                        let events = ui.ctx().input(|i| i.events.clone());
                        for ev in events {
                            if let egui::Event::Key { key, pressed: true, modifiers, repeat: false, .. } = ev {
                                if key == egui::Key::Escape {
                                    ui.ctx().data_mut(|d| d.remove::<Action>(cap_id));
                                } else if key == egui::Key::Backspace && !modifiers.any() {
                                    s.set_hotkey(a, String::new());
                                    ui.ctx().data_mut(|d| d.remove::<Action>(cap_id));
                                } else if let Some(combo) = crate::hotkeys::combo_from_keys(key, modifiers) {
                                    s.set_hotkey(a, combo);
                                    ui.ctx().data_mut(|d| d.remove::<Action>(cap_id));
                                }
                            }
                        }
                    } else {
                        let shown = if k.is_empty() { "none".to_string() } else { k.clone() };
                        if ui.add_sized([200.0, 22.0], egui::Button::new(shown)).clicked() {
                            ui.ctx().data_mut(|d| d.insert_temp(cap_id, a));
                        }
                        if !k.is_empty() && ui.small_button("x").on_hover_text("Clear").clicked() {
                            s.set_hotkey(a, String::new());
                        }
                        if k != a.default_key() && ui.small_button("Restore default").on_hover_text(format!("Back to {}", a.default_key())).clicked() {
                            s.reset_hotkey(a);
                        }
                    }
                    let dup = !k.is_empty() && Action::ALL.iter().any(|b| *b != a && s.hotkey(*b) == k);
                    if dup {
                        ui.label(egui::RichText::new("same as another action").small().color(Color32::from_rgb(255, 170, 60)));
                    } else if failed.iter().any(|(fa, fk)| *fa == a && *fk == k) {
                        ui.label(egui::RichText::new("in use by another program").small().color(Color32::from_rgb(255, 120, 120)));
                    }
                });
                ui.end_row();
            }
        }
        Page::Advanced => {
            ui.label("Encoder Priority");
            let shown = match s.priority {
                Priority::Normal => "Normal",
                Priority::AboveNormal => "Above Normal",
                Priority::High => "High",
            };
            egui::ComboBox::from_id_salt("prio").selected_text(shown).show_ui(ui, |ui| {
                ui.selectable_value(&mut s.priority, Priority::Normal, "Normal");
                ui.selectable_value(&mut s.priority, Priority::AboveNormal, "Above Normal");
                ui.selectable_value(&mut s.priority, Priority::High, "High");
            });
            ui.end_row();
            ui.label(egui::RichText::new("Automatically Reconnect").strong());
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut s.reconnect, "Enable");
            ui.end_row();
            ui.label("Retry Delay");
            ui.add(egui::DragValue::new(&mut s.retry_delay).range(1..=30).suffix(" s"));
            ui.end_row();
            ui.label("Maximum Retries");
            ui.add(egui::DragValue::new(&mut s.max_retries).range(1..=10000));
            ui.end_row();
        }
    }
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = DOCK;
    v.extreme_bg_color = LIST;
    v.faint_bg_color = DOCK_TITLE;
    v.selection.bg_fill = ACCENT;
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x3c, 0x40, 0x4b);
    v.widgets.inactive.bg_fill = Color32::from_rgb(0x3c, 0x40, 0x4b);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x4a, 0x4f, 0x5c);
    v.widgets.active.weak_bg_fill = ACCENT;
    ctx.set_visuals(v);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // "Press keys..." only makes sense while the Hotkeys page is showing; clear it otherwise.
        if !matches!(&self.settings_edit, Some((_, Page::Hotkeys))) {
            ctx.data_mut(|d| d.remove::<Action>(hk_id("hk_capture")));
        }
        let capturing_hotkey = ctx.data(|d| d.get_temp::<Action>(hk_id("hk_capture"))).is_some();
        while let Ok(a) = self.hotkey_rx.try_recv() {
            // While a new hotkey is being recorded, pressing keys must not trigger actions.
            if !capturing_hotkey {
                self.act(a);
            }
        }
        let s = self.s();
        self.outputs.tick(&s);
        self.status = self.outputs.status();
        self.auto_fit_media(&s);
        self.log_changes(&ctx, &s);
        if self.last_sample.elapsed() >= Duration::from_secs(1) {
            self.cpu.sample();
            self.mem = crate::hotkeys::memory_mb();
            self.last_sample = Instant::now();
        }
        if matches!(*self.upd.lock().unwrap(), crate::update::State::Restarting) {
            self.quit_ok = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Closing the window while recording, live or holding a replay asks first.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_ok && self.screenshot.is_none() && !self.busy_text().is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_quit = true;
        }
        if !ctx.egui_wants_keyboard_input() {
            if let Some(sel) = self.selected {
                if ctx.input(|i| i.key_pressed(egui::Key::Delete)) {
                    let scene = self.edit_scene(&self.coll.lock().unwrap(), s.studio_mode);
                    self.remove_item(scene, sel);
                }
            }
        }

        egui::Panel::top("menu").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Show Recordings").clicked() {
                        let _ = std::process::Command::new("explorer").arg(&s.rec_path).spawn();
                        ui.close();
                    }
                    if ui.button("Settings").clicked() {
                        self.settings_edit = Some((s.clone(), Page::General));
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Exit").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    if ui.add_enabled(self.selected.is_some(), egui::Button::new("Transform…")).clicked() {
                        self.transform = self.selected;
                        ui.close();
                    }
                });
                ui.menu_button("View", |ui| {
                    let mut p = s.show_preview;
                    if ui.checkbox(&mut p, "Enable Preview").changed() {
                        self.settings.lock().unwrap().show_preview = p;
                    }
                    if ui.button("Stats").clicked() {
                        self.show_stats = true;
                        ui.close();
                    }
                });
                ui.menu_button("Help", |ui| {
                    if ui.button("Report a problem…").clicked() {
                        self.report = Some(String::new());
                        ui.close();
                    }
                    if ui.button("Install ffmpeg…").clicked() {
                        self.show_ffmpeg = true;
                        ui.close();
                    }
                    if ui.button("Check for updates").clicked() {
                        crate::update::check(&self.upd);
                        crate::update::load_versions(&self.vers);
                        self.show_update = true;
                        ui.close();
                    }
                    if ui.button("Show log folder").clicked() {
                        let _ = std::process::Command::new("explorer").arg(crate::config::config_dir()).spawn();
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("About").clicked() {
                        self.show_about = true;
                        ui.close();
                    }
                });
            });
        });
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui, &s));
        let dock_h = 250.0;
        egui::Panel::bottom("docks").exact_size(dock_h + 12.0).frame(egui::Frame::new().fill(BG).inner_margin(6.0)).show(ui, |ui| {
            let total = ui.available_width() - 4.0 * 6.0;
            let w = |f: f32| (total * f).floor();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                Self::dock(ui, "Scenes", w(0.16), dock_h, |ui| self.scenes_dock(ui, &s, dock_h));
                Self::dock(ui, "Sources", w(0.22), dock_h, |ui| self.sources_dock(ui, &s, dock_h));
                Self::dock(ui, "Audio Mixer", w(0.32), dock_h, |ui| self.mixer_dock(ui, dock_h));
                Self::dock(ui, "Scene Transitions", w(0.13), dock_h, |ui| self.transitions_dock(ui));
                Self::dock(ui, "Controls", w(0.17), dock_h, |ui| self.controls_dock(ui, &s));
            });
        });
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(6.0)).show(ui, |ui| {
            self.preview_area(ui, &s);
        });
        self.dialogs(&ctx);
        self.save_if_changed();

        // --screenshot: draw ~120 frames, save the window's picture, then quit.
        if let Some(shot) = &mut self.screenshot {
            shot.frames += 1;
            if shot.frames >= 120 && !shot.requested {
                shot.requested = true;
                let (path, done) = (shot.path.clone(), shot.done.clone());
                ctx.request_screenshot(move |img| {
                    let [w, h] = img.resolution();
                    let mut rgba = Vec::with_capacity(w * h * 4);
                    for p in img.pixels() {
                        rgba.extend_from_slice(&p.to_srgba_unmultiplied());
                    }
                    let r = image::RgbaImage::from_raw(w as u32, h as u32, rgba)
                        .ok_or_else(|| "bad image".to_string())
                        .and_then(|i| i.save(&path).map_err(|e| e.to_string()));
                    *done.lock().unwrap() = Some(r);
                });
            }
            let finished = shot.done.lock().unwrap().take();
            if let Some(r) = finished {
                if let Err(e) = r {
                    eprintln!("screenshot failed: {e}");
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    fn on_exit(&mut self) {
        if self.screenshot.is_none() {
            crate::health::clean_exit();
        }
        self.outputs.shutdown();
        // After an unreadable file was replaced by defaults, leave the files alone until something changed.
        let untouched = crate::config::LOAD_FAILED.load(std::sync::atomic::Ordering::Relaxed)
            && save_text(&self.s(), &self.coll.lock().unwrap()) == self.last_saved;
        if self.screenshot.is_none() && !untouched {
            save("settings.json", &self.s());
            save("scenes.json", &*self.coll.lock().unwrap());
        }
        // Give ffmpeg a moment to finish the files.
        std::thread::sleep(Duration::from_millis(800));
    }
}

/// A small centred Yes/No window, shown while `open`. Returns the answer once a button is pressed.
fn yes_no(ctx: &egui::Context, open: bool, title: &str, question: &str) -> Option<bool> {
    if !open {
        return None;
    }
    let mut answer = None;
    egui::Window::new(title).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
        ui.label(question);
        ui.horizontal(|ui| {
            if ui.button("Yes").clicked() {
                answer = Some(true);
            }
            if ui.button("No").clicked() {
                answer = Some(false);
            }
        });
    });
    answer
}

fn pct(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// A new-issue page on GitHub with the description and the end of the health log filled in.
/// (The address has a length limit, so the text is shrunk until the whole address fits.)
fn issue_url(what: &str) -> String {
    let (sys, bad) = crate::health::report_extract();
    build_issue_url(what, &sys, &bad, &crate::health::tail(25))
}

/// GitHub refuses new-issue addresses of about 8,000 characters; stay well under that.
const MAX_URL: usize = 7000;

fn build_issue_url(what: &str, sys: &str, bad: &str, log: &str) -> String {
    let cap = |t: &str, n: usize| t.chars().take(n).collect::<String>();
    let mut what = cap(what.trim(), 1500);
    let sys = cap(&sys.lines().map(|l| cap(l, 120)).collect::<Vec<_>>().join("
"), 600);
    let mut bad: Vec<String> = bad.lines().map(|l| cap(l, 200)).collect();
    let mut log: Vec<String> = log.lines().map(|l| cap(l, 200)).collect();
    loop {
        let body = format!(
            "**What happened**
{}

**Version** {}

**This PC**
```
{}
```

**Problems this session**
```
{}
```

**Health log (last lines)**
```
{}
```
",
            if what.is_empty() { "(please describe)" } else { &what },
            crate::health::VERSION,
            sys,
            if bad.is_empty() { "(none logged)".to_string() } else { bad.join("
") },
            log.join("
")
        );
        let url = format!("https://github.com/{}/issues/new?title={}&body={}", crate::update::REPO, pct("Problem report"), pct(&body));
        if url.len() <= MAX_URL {
            return url;
        }
        // Shrink in this order: the description (down to 300 characters), the problem lines, the log, then the rest.
        if what.chars().count() > 300 {
            what = cap(&what, (what.chars().count() / 2).max(300));
        } else if !bad.is_empty() {
            bad.remove(0);
        } else if !log.is_empty() {
            log.remove(0);
        } else if !what.is_empty() {
            what = cap(&what, what.chars().count() / 2);
        } else {
            return url;
        }
    }
}

fn open_url(url: &str) {
    let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
}

#[allow(deprecated)]
fn hk_id(name: &str) -> egui::Id {
    egui::Id::new(name)
}

/// The label to put in the health log for a click. Only plain buttons and menu items keep their
/// text, and only when it is not a scene, source, window or device name; everything else (lists,
/// combo boxes, check boxes) logs just its kind, because its text can come from the person or the PC.
fn loggable_label(role: egui::Role, selected: Option<bool>, label: &str, private: &[String]) -> String {
    let plain = matches!(role, egui::Role::Button | egui::Role::MenuItem) && selected.is_none();
    let named = private.iter().any(|n| {
        let n = n.trim();
        !n.is_empty() && (label == n || (n.chars().count() >= 3 && label.contains(n)))
    });
    if plain && !named { label.to_string() } else { String::new() }
}

/// Names (and, for harmless values, the new values) of the settings that changed, for the log.
fn changed_settings(old: &Settings, new: &Settings) -> String {
    let (Ok(serde_json::Value::Object(a)), Ok(serde_json::Value::Object(b))) = (serde_json::to_value(old), serde_json::to_value(new)) else {
        return "changed".into();
    };
    let secret = ["key", "url", "server", "path", "folder", "password", "user"];
    let mut out = Vec::new();
    for (k, v) in &b {
        if a.get(k) != Some(v) {
            let hide = secret.iter().any(|s| k.to_lowercase().contains(s));
            match v {
                serde_json::Value::Number(_) | serde_json::Value::Bool(_) if !hide => out.push(format!("{k}={v}")),
                serde_json::Value::String(s) if !hide && s.len() <= 24 => out.push(format!("{k}={s}")),
                _ => out.push(k.clone()),
            }
        }
    }
    if out.is_empty() { "no change".into() } else { out.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problem_report_link_always_fits() {
        let tamil: String = "த".repeat(1500);
        let long_bad = (0..12).map(|i| format!("NOTE ffmpeg stopped, last output {i}: {}", "x".repeat(900))).collect::<Vec<_>>().join("
");
        let log = (0..25).map(|i| format!("line {i} {}", "y".repeat(300))).collect::<Vec<_>>().join("
");
        let sys = (0..20).map(|_| "SYS cpu=\"something long\" ".repeat(10)).collect::<Vec<_>>().join("
");
        for (w, b, l) in [("", "", ""), (tamil.as_str(), "", log.as_str()), ("", long_bad.as_str(), log.as_str()), (tamil.as_str(), long_bad.as_str(), log.as_str())] {
            let url = build_issue_url(w, &sys, b, l);
            assert!(url.len() <= MAX_URL, "{} chars", url.len());
            assert!(url.starts_with("https://github.com/"));
        }
        // Short input is kept whole.
        assert!(build_issue_url("it broke", "", "", "").contains("it%20broke"));
    }

    #[test]
    fn click_labels_hide_names() {
        let private = vec!["Inbox - mail".to_string(), "Mic".to_string()];
        let l = |role, sel, label: &str| loggable_label(role, sel, label, &private);
        assert_eq!(l(egui::Role::Button, None, "Start Recording"), "Start Recording");
        assert_eq!(l(egui::Role::MenuItem, None, "Duplicate"), "Duplicate");
        assert_eq!(l(egui::Role::Button, None, "Inbox - mail"), "");
        assert_eq!(l(egui::Role::Button, None, "Inbox - mail  (live)"), "");
        assert_eq!(l(egui::Role::Button, None, "Mic"), "");
        assert_eq!(l(egui::Role::Button, Some(true), "Scene 1"), "");
        assert_eq!(l(egui::Role::ComboBox, None, "Ibbu's AirPods"), "");
    }

    /// The health log relies on egui reporting clicks with their label; check that it does.
    #[test]
    fn button_clicks_are_reported_with_their_label() {
        let ctx = egui::Context::default();
        let pos = Pos2::new(12.0, 12.0);
        let mut clicked = Vec::new();
        for events in [
            vec![egui::Event::PointerMoved(pos)],
            vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() }],
            vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() }],
        ] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 200.0))),
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                ui.add(egui::Button::new("Start Recording"));
            });
            let events = out.platform_output.events.clone();
            out.drop_without_applying_deltas();
            for ev in events {
                if let egui::output::OutputEvent::Clicked(i) = ev {
                    clicked.push(i.label.unwrap_or_default());
                }
            }
        }
        assert_eq!(clicked, vec!["Start Recording".to_string()]);
    }
}
