//! Lightcast: a lightweight screen recorder and live streaming studio.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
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
    if args.iter().any(|a| a == "--self-update") {
        health::init();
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
        health::init();
        update::cleanup();
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Lightcast")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([900.0, 560.0])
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

/// The window and taskbar icon, from the same picture that is built into the exe.
fn window_icon() -> egui::IconData {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png")).expect("icon.png").into_rgba8();
    let (width, height) = img.dimensions();
    egui::IconData { rgba: img.into_raw(), width, height }
}
