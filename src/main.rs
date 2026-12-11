//! Lightcast: a lightweight screen recorder and live streaming studio.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod appaudio;
mod audio;
mod capture;
mod config;
mod ffmpeg_dl;
mod health;
mod hotkeys;
mod output;
mod sources;
mod update;
mod video;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(v) = args.iter().position(|a| a == "--install-version").and_then(|i| args.get(i + 1)) {
        health::attach_quietly();
        let r = update::headless_install(v);
        health::note(&format!("install-version: {r}"));
        println!("{r}");
        return Ok(());
    }
    if args.iter().any(|a| a == "--self-update") {
        health::attach_quietly();
        let r = update::headless();
        health::note(&format!("self-update: {r}"));
        println!("{r}");
        return Ok(());
    }
    let screenshot = args
        .iter()
        .position(|a| a == "--screenshot")
        .and_then(|i| args.get(i + 1))
        .map(|p| app::Screenshot::new(p.into()));

    if screenshot.is_none() {
        // After an update the old copy is still closing: wait for it before anything else.
        let after_update = args.iter().position(|a| a == "--after-update").and_then(|i| args.get(i + 1)).and_then(|p| p.parse::<u32>().ok());
        if let Some(pid) = after_update {
            wait_for_exit(pid);
        }
        if !claim_single_instance(after_update.is_some()) {
            health::note_standalone("second copy not started: Lightcast is already running");
            rfd::MessageDialog::new()
                .set_title("Lightcast")
                .set_description("Lightcast is already running.")
                .set_level(rfd::MessageLevel::Info)
                .show();
            return Ok(());
        }
        health::init();
        update::cleanup();
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Lightcast")
        .with_inner_size(start_size())
        .with_min_inner_size([700.0, 480.0])
        .with_icon(window_icon());
    if screenshot.is_some() {
        // A check must never get in the person's way: no focus, and behind other windows.
        viewport = viewport.with_active(false);
        #[cfg(windows)]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }
    let options = eframe::NativeOptions {
        viewport,
        // Keep drawing even when not focused or covered.
        run_and_return: true,
        ..Default::default()
    };
    let r = eframe::run_native("Lightcast", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, screenshot)))));
    if let Err(e) = &r {
        // Nothing else would show this: the program has no console window.
        health::tag("ERROR", &format!("could not start the window: {e}"));
        rfd::MessageDialog::new()
            .set_title("Lightcast could not start")
            .set_description(format!("{e}

A graphics driver update may help. Details are in {}", health::log_path().display()))
            .set_level(rfd::MessageLevel::Error)
            .show();
    }
    r
}

/// Waits (at most 8 seconds) for the process that started this copy to exit.
fn wait_for_exit(pid: u32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, 8000);
            let _ = CloseHandle(h);
        }
    }
    #[cfg(not(windows))]
    let _ = pid;
}

/// Takes the "Lightcast is running" name. False when another copy already has it. A copy started by
/// the updater never refuses: the old copy is on its way out.
fn claim_single_instance(after_update: bool) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::core::w;
        use windows::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        // The handle is kept open until the program ends.
        let running = match CreateMutexW(None, false, w!(r"Local\Lightcast.SingleInstance")) {
            Ok(_) => GetLastError() == ERROR_ALREADY_EXISTS,
            // A copy running as administrator owns the name, and this one may not open it.
            Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
        };
        if running {
            return after_update;
        }
    }
    true
}

/// The window and taskbar icon, from the same picture that is built into the exe.
fn window_icon() -> egui::IconData {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png")).expect("icon.png").into_rgba8();
    let (width, height) = img.dimensions();
    egui::IconData { rgba: img.into_raw(), width, height }
}

/// 1280x800, or smaller when the screen is small, so the whole window (and every button) is visible.
fn start_size() -> [f32; 2] {
    let (w, h) = capture::primary_monitor_size();
    [(1280.0f32).min(w as f32 * 0.92), (800.0f32).min(h as f32 * 0.88)]
}
