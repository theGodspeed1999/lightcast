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
                    k if k.starts_with("NUM") && k[3..].parse::<u32>().is_ok_and(|n| n <= 9) => {
                        0x60 + k[3..].parse::<u32>().unwrap()
                    }
                    _ => return None,
                })
            }
        }
    }
    key.map(|k| (mods | 0x4000, k)) // 0x4000: don't repeat while held
}

/// Runs a thread that registers the hotkeys and sends an action when one is pressed.
pub fn start(bindings: Arc<Mutex<(u64, Vec<(Action, String)>)>>, tx: Sender<Action>, ctx: eframe::egui::Context) {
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
                    for (i, (a, combo)) in list.iter().enumerate() {
                        if let Some((m, k)) = parse(combo) {
                            let id = i as i32 + 1;
                            if unsafe { RegisterHotKey(None, id, HOT_KEY_MODIFIERS(m), k) }.is_ok() {
                                active.push((id, *a));
                            }
                        }
                    }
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
    let _ = (bindings, tx, ctx);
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
    fn parses_combos() {
        assert_eq!(super::parse("Ctrl+Shift+F9"), Some((0x4006, 0x78)));
        assert_eq!(super::parse("Alt+R"), Some((0x4001, b'R' as u32)));
        assert_eq!(super::parse("Ctrl+"), None);
    }
}
