<p align="center"><img src="assets/logo.png" alt="Lightcast" width="240"></p>

# Lightcast

A lightweight screen recorder and live-streaming studio for Windows, built for PCs without a
graphics card (tuned for an Intel Core i5 9th gen with 16 GB RAM). It keeps the everyday
features of a full streaming studio and leaves out the heavy extras.

## Download and install

1. Open the [latest release](https://github.com/theGodspeed1999/lightcast/releases/latest) and download **`LightcastSetup.exe`**.
2. Run it. It installs Lightcast for your user (no administrator needed) and adds it to the Start menu, so you can just type "Lightcast" in Start. No extra runtime is needed. To remove it, use Windows Settings > Apps.
   (The plain `lightcast.exe` is also on the release page if you prefer a portable copy; the in-app updater uses it.)
3. If ffmpeg is missing, Lightcast offers to download it for you (about 120 MB, checksum-checked).
4. Later versions arrive from inside the app: **Help > Check for updates** lists every version, the newest is marked
   recommended, and you can roll back to an older one. The copy you were using is deleted automatically.

Windows 10 or 11, 64-bit. No graphics card is needed.

## Features

- **Scenes and sources** — Display Capture, Window Capture, Video Capture Device (webcam),
  Image (including animated GIF), Color Source, Text, Media Source (video/audio files),
  Audio Input Capture and Audio Output Capture. Show/hide, lock, reorder, rename, add existing.
- **Preview editing** — drag to move, corner handles to resize (hold Shift to stretch),
  snapping to edges and centre, arrow-key nudging, Fit / Stretch / Center / Reset transform.
- **Filters** — Color Correction, Chroma Key, Crop; audio Gain, Noise Gate, Compressor, Limiter.
- **Audio mixer** — Desktop Audio and Mic/Aux always available, level meters, faders, mute.
- **Recording** — Hybrid MP4 (crash-safe, default), MP4, MKV, MOV, FLV, TS; quality presets
  "Same as stream", High Quality, Indistinguishable, Lossless. **Pause/resume works in every
  mode.**
- **Streaming** — Twitch, YouTube, Facebook, Kick, Trovo or any RTMP server, with automatic
  reconnect (2 s delay, up to 25 tries).
- **Replay buffer** — keeps the last 20 seconds (up to 512 MB) in memory; save with one click.
- **Studio Mode** with Cut and Fade transitions.
- **Global hotkeys**, stats window, settings for stream, output, audio, video and more.

## Why it's light

- Scenes are drawn once, directly at the output size (1280×720 by default), on the CPU.
- Hidden sources and sources outside the live scene don't run at all.
- One x264 encode feeds streaming, the replay buffer and a "Same as stream" recording.
- Preview can be switched off; the encoder priority is adjustable.

Left out on purpose: browser source, plugins and scripting, virtual camera, graphics-card
encoders, WebRTC/SRT, and the update/telemetry machinery.

## Requirements

- Windows 10 or 11 (64-bit).
- [FFmpeg](https://ffmpeg.org/) with libx264, for recording, streaming, webcams and media
  files — for example `winget install Gyan.FFmpeg`. Lightcast finds it on the PATH, next to
  the program, or wherever you point it in Settings → Output.

## Building

```
cargo build --release
```

The program is `target/release/lightcast.exe`. `cargo test` runs the checks.
GitHub Actions builds and tests every push and attaches the program to each run
(see `.github/workflows/build.yml`).

`lightcast.exe --screenshot shot.png` opens the window without taking focus, draws about
120 frames, saves a picture of the window and exits.

## Default values

The defaults (bitrates, encoder preset, replay buffer length, output resolution rule,
quality settings, meter speed…) are listed with their sources in `MECHANICS.md` and
`mechanics.json`.

## Problems and updates

- **Help > Report a problem** opens a GitHub issue in your browser with your description and the
  last lines of the health log filled in. You read it and press Submit yourself.
- **Health log**: `%APPDATA%\Lightcast\health.log` (about 200 KB at most). One line every 10 seconds
  with CPU, memory and frame counts, plus a note on panics, native crashes, and runs that ended
  without a clean exit. It holds no names, paths or stream keys.
- **Help > Check for updates** (also checked at start-up) downloads the newest `lightcast.exe` from
  GitHub Releases, checks its SHA-256, replaces itself and restarts.

## License

MIT. Lightcast does not include ffmpeg; it uses a copy on your PC or offers to download one from gyan.dev, which has its own licence.
