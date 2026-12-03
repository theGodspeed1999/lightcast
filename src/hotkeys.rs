//! System-wide hotkeys (work while another program is in front), and CPU / memory readings.

use crate::config::Action;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// Parse "Ctrl+Shift+F9" into (modifier flags, virtual key).
pub fn parse(combo: &str) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    let mut key = None;
    for part in combo.split('+').map(|p| p.trim().to_ascii_uppercase()) {
        match part.as_str() {
            "CTRL" | "CONTROL" => mods |= 0x2,
            "ALT" => mods |= 0x1,
            "SHIFT" => mods |= 0x4,
            "WIN" => mods |= 0x8,
            "" => {}
            k => {
                key = Some(match k {
                    _ if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => k.as_bytes()[0] as u32,
                    _ if k.starts_with('F') && k[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
                        0x70 + k[1..].parse::<u32>().unwrap() - 1
                    }
                    "SPACE" => 0x20,
                    "HOME" => 0x24,
                    "END" => 0x23,
                    "INSERT" => 0x2D,
                    "DELETE" => 0x2E,
                    "PAGEUP" => 0x21,
                    "PAGEDOWN" => 0x22,
                    "PAUSE" => 0x13,
                    "UP" => 0x26,
                    "DOWN" => 0x28,
                    "LEFT" => 0x25,
                    "RIGHT" => 0x27,
                    "TAB" => 0x09,
                    "ENTER" => 0x0D,
                    "COMMA" => 0xBC,
                    "PERIOD" => 0xBE,
                    "MINUS" => 0xBD,
                    "EQUALS" => 0xBB,
                    "SEMICOLON" => 0xBA,
                    "QUOTE" => 0xDE,
                    "SLASH" => 0xBF,
                    "BACKSLASH" => 0xDC,
                    "OPENBRACKET" => 0xDB,
                    "CLOSEBRACKET" => 0xDD,
                    "BACKQUOTE" => 0xC0,
                    k if k.starts_with("NUM") && k[3..].parse::<u32>().is_ok_and(|n| n <= 9) => {
                        0x60 + k[3..].parse::<u32>().unwrap()
                    }
                    _ => return None,
                })
            }
        }
    }
    // Shift alone is not enough (Shift+A would steal every capital A): needs Ctrl, Alt or Win, unless it is an F-key.
    key.filter(|k| mods & 0xB != 0 || (0x70..=0x87).contains(k)).map(|k| (mods | 0x4000, k)) // 0x4000: don't repeat while held
}

/// Turns a key press into text like "Ctrl+Shift+F9". F-keys may stand alone; other keys need a
/// modifier so that ordinary typing is never hijacked.
pub fn combo_from_keys(key: eframe::egui::Key, m: eframe::egui::Modifiers) -> Option<String> {
    use eframe::egui::Key;
    let name: String = match key {
        Key::ArrowUp => "Up".into(),
        Key::ArrowDown => "Down".into(),
        Key::ArrowLeft => "Left".into(),
        Key::ArrowRight => "Right".into(),
        Key::Space => "Space".into(),
        Key::Insert => "Insert".into(),
        Key::Delete => "Delete".into(),
        Key::Home => "Home".into(),
        Key::End => "End".into(),
        Key::PageUp => "PageUp".into(),
        Key::PageDown => "PageDown".into(),
        Key::Tab => "Tab".into(),
        Key::Enter => "Enter".into(),
        Key::Comma => "Comma".into(),
        Key::Period => "Period".into(),
        Key::Minus => "Minus".into(),
        Key::Equals => "Equals".into(),
        Key::Semicolon => "Semicolon".into(),
        Key::Quote => "Quote".into(),
        Key::Slash => "Slash".into(),
        Key::Backslash => "Backslash".into(),
        Key::OpenBracket => "OpenBracket".into(),
        Key::CloseBracket => "CloseBracket".into(),
        Key::Backtick => "BackQuote".into(),
        k => {
            let n = k.name();
            let letter_or_digit = n.len() == 1 && n.chars().all(|c| c.is_ascii_alphanumeric());
            let f_key = n.starts_with('F') && n[1..].parse::<u32>().is_ok();
            if !(letter_or_digit || f_key) {
                return None;
            }
            n.to_string()
        }
    };
    let is_f = name.starts_with('F') && name[1..].parse::<u32>().is_ok();
    if !m.ctrl && !m.alt && !is_f {
        return None;
    }
    let mut out = String::new();
    if m.ctrl {
        out.push_str("Ctrl+");
    }
    if m.alt {
        out.push_str("Alt+");
    }
    if m.shift {
        out.push_str("Shift+");
    }
    out.push_str(&name);
    parse(&out).map(|_| out)
}

/// Runs a thread that registers the hotkeys and sends an action when one is pressed.
pub fn start(
    bindings: Arc<Mutex<(u64, Vec<(Action, String)>)>>,
    failed: Arc<Mutex<Vec<(Action, String)>>>,
    tx: Sender<Action>,
    ctx: eframe::egui::Context,
) {
    #[cfg(windows)]
    std::thread::Builder::new()
        .name("hotkeys".into())
        .spawn(move || {
            use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS};
            use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE, WM_HOTKEY};
            let mut version = u64::MAX;
            let mut active: Vec<(i32, Action)> = Vec::new();
            loop {
                let (v, list) = bindings.lock().unwrap().clone();
                if v != version {
                    version = v;
                    for (id, _) in active.drain(..) {
                        unsafe {
                            let _ = UnregisterHotKey(None, id);
                        }
                    }
                    let mut bad = Vec::new();
                    for (i, (a, combo)) in list.iter().enumerate() {
                        if let Some((m, k)) = parse(combo) {
                            let id = i as i32 + 1;
                            if unsafe { RegisterHotKey(None, id, HOT_KEY_MODIFIERS(m), k) }.is_ok() {
                                active.push((id, *a));
                            } else {
                                crate::health::note(&format!("hotkey {combo} could not be registered (in use by another program?)"));
                                bad.push((*a, combo.clone()));
                            }
                        }
                    }
                    *failed.lock().unwrap() = bad;
                }
                let mut msg = MSG::default();
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if msg.message == WM_HOTKEY {
                        if let Some((_, a)) = active.iter().find(|(id, _)| *id as usize == msg.wParam.0) {
                            let _ = tx.send(*a);
                            ctx.request_repaint();
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        })
        .ok();
    #[cfg(not(windows))]
    let _ = (bindings, failed, tx, ctx);
}

/// Whole-PC CPU use, worked out between two readings.
pub struct CpuMeter {
    last: Option<(u64, u64)>,
    pub percent: f32,
}

impl CpuMeter {
    pub fn new() -> Self {
        CpuMeter { last: None, percent: 0.0 }
    }
    #[cfg(windows)]
    pub fn sample(&mut self) {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::GetSystemTimes;
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return;
        }
        let v = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        let total = v(kernel) + v(user);
        let idle = v(idle);
        if let Some((lt, li)) = self.last {
            let dt = total.saturating_sub(lt);
            if dt > 0 {
                self.percent = (1.0 - idle.saturating_sub(li) as f32 / dt as f32).clamp(0.0, 1.0) * 100.0;
            }
        }
        self.last = Some((total, idle));
    }
    #[cfg(not(windows))]
    pub fn sample(&mut self) {}
}

/// This program's memory use in MB.
pub fn memory_mb() -> f32 {
    #[cfg(windows)]
    {
        use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut c = PROCESS_MEMORY_COUNTERS::default();
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) }.as_bool() {
            return c.WorkingSetSize as f32 / 1048576.0;
        }
    }
    0.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_hotkeys_are_valid_and_unique() {
        let keys: Vec<&str> = crate::config::Action::ALL.iter().map(|a| a.default_key()).collect();
        for k in &keys {
            assert!(super::parse(k).is_some(), "default {k} must parse");
        }
        let mut u = keys.clone();
        u.sort();
        u.dedup();
        assert_eq!(u.len(), keys.len());
    }

    #[test]
    fn captures_keys_as_text() {
        use super::{combo_from_keys, parse};
        use eframe::egui::{Key, Modifiers};
        let ctrl_shift = Modifiers { ctrl: true, shift: true, ..Default::default() };
        assert_eq!(combo_from_keys(Key::F9, ctrl_shift).as_deref(), Some("Ctrl+Shift+F9"));
        assert_eq!(combo_from_keys(Key::F9, Modifiers::NONE).as_deref(), Some("F9"));
        assert_eq!(combo_from_keys(Key::R, Modifiers::NONE), None); // plain letters would hijack typing
        assert_eq!(combo_from_keys(Key::R, Modifiers { alt: true, ..Default::default() }).as_deref(), Some("Alt+R"));
        assert_eq!(combo_from_keys(Key::ArrowUp, Modifiers { ctrl: true, ..Default::default() }).as_deref(), Some("Ctrl+Up"));
        let shift = Modifiers { shift: true, ..Default::default() };
        assert_eq!(combo_from_keys(Key::A, shift), None); // Shift+letter would steal every capital letter
        assert_eq!(combo_from_keys(Key::Num1, shift), None);
        assert_eq!(combo_from_keys(Key::Comma, shift), None);
        assert_eq!(combo_from_keys(Key::F9, shift).as_deref(), Some("Shift+F9"));
        assert!(parse("Shift+A").is_none() && parse("A").is_none() && parse("Shift+F9").is_some() && parse("Win+A").is_some());
        assert!(parse("Ctrl+Comma").is_some() && parse("Ctrl+Backquote").is_some());
    }

    #[test]
    fn parses_combos() {
        assert_eq!(super::parse("Ctrl+Shift+F9"), Some((0x4006, 0x78)));
        assert_eq!(super::parse("Alt+R"), Some((0x4001, b'R' as u32)));
        assert_eq!(super::parse("Ctrl+"), None);
    }
}
