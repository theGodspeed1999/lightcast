# Lightcast — guide for Claude taking over

Lightcast is a lightweight rebuild of OBS Studio 33 in Rust (eframe/egui 0.38) for a Windows PC
with an Intel i5 9th gen, 16 GB RAM and **no graphics card**. The owner doesn't code: explain
results in plain words, keep their features, keep it light on the CPU.

## Build and run

- Toolchain: Rust **GNU** (`stable-x86_64-pc-windows-gnu`), installed per user. If `cargo` isn't
  found, use `%USERPROFILE%\.cargo\bin\cargo.exe` (or `export PATH="$HOME/.cargo/bin:$PATH"`).
- `.cargo/config.toml` links with LLVM's `ld.lld` and `llvm-dlltool` from `C:\Program Files\LLVM`.
  Don't remove it: GNU ld + llvm-dlltool builds a program that crashes at start-up (DEP
  violation), and rustup's own GNU dlltool needs an assembler that isn't installed.
  No MSVC or Windows SDK is installed on this PC.
- `cargo build`, `cargo test` (6 tests; one records a real file through ffmpeg and checks that a
  pause is skipped — it's skipped automatically when ffmpeg is missing).
- `target/debug/lightcast.exe --screenshot shots/<new-name>.png` opens without focus, behind
  other windows, draws ~120 frames, saves the window picture and exits. Keep this option working.
- ffmpeg is required at runtime (recording, streaming, webcam, media). Found via Settings path,
  next to the exe, PATH, or WinGet folders (installed here: Gyan.FFmpeg).
- GitHub Actions (`.github/workflows/build.yml`) builds with MSVC on windows-latest; the
  `.cargo/config.toml` section only applies to the GNU target, so CI ignores it.

## Code map (`src/`)

| File | What it does |
|---|---|
| `main.rs` | Window setup, `--screenshot` option |
| `app.rs` | All UI: preview (drag/resize/snap), Scenes, Sources, Audio Mixer, Transitions, Controls, status bar, Settings/Properties/Filters/Transform/Stats windows, save/load |
| `config.rs` | Saved data (`%APPDATA%\Lightcast\settings.json`, `scenes.json`), defaults from the original, output-resolution and CRF rules |
| `capture.rs` | GDI display capture (BitBlt) and window capture (PrintWindow), monitors/windows lists, `Frame` (BGRA) and `FramePool` |
| `sources.rs` | One worker thread per visible source: display, window, image/GIF, colour, text (ab_glyph + Windows fonts), webcam and media via ffmpeg pipes |
| `video.rs` | Compositor thread: draws the live scene **at output size** (default 1280×720) on the CPU, bilinear scaling over up to 4 threads, colour correction/chroma key/crop, fade transitions, studio-mode preview |
| `audio.rs` | Mixer thread: cpal capture (mic, desktop loopback), media audio, filters (gain, noise gate, compressor, limiter), volume/mute, meters (23.53 dB/s decay), 48 kHz s16 to the encoder |
| `output.rs` | ffmpeg x264 encoder (raw BGRA on stdin, audio over local TCP, MPEG-TS out), TS fan-out to sinks (recording file, RTMP stream, replay buffer), reconnect, pause |
| `hotkeys.rs` | Global hotkeys (RegisterHotKey), CPU and memory readings |

Key design: one shared encode feeds streaming, the replay buffer and a "Same as stream"
recording; other recording qualities get their own encoder. Pause works in every mode: for the
shared encoder, pause/resume/stop act at picture numbers matched to encoded timestamps (the
encoder lags ~1 s) and later timestamps are shifted back; resuming waits for the next keyframe
(GOP = 2 s), so up to ~2 s after resume can be skipped in that mode.

## Rules for this project

- Change files only inside this `app/` folder; the rest of the workspace is evidence.
- Defaults come from the original program; they're listed with addresses in `MECHANICS.md` and
  `mechanics.json`. Keep both in sync when a value changes; mark guesses `"estimated": true`.
- Don't copy OBS logos, names or artwork.
- Left out on purpose (confirm with the owner before adding): browser source, plugins/scripting,
  virtual camera, GPU encoders, WebRTC/SRT.
- In Craft Anything's auto mode, `rm` in Bash is blocked; write new file names instead of deleting.

## Not yet tried for real (coded, untested)

Streaming to a live server, webcam, media files, window capture, global hotkeys, saving the
replay buffer, multi-monitor. Estimated values: stream keyframe interval 2 s, meter floor −60 dB.

## Good next steps

1. Test a real stream (needs the owner's service and key) and webcam/media sources.
2. Remember the window size/position between runs; add scene collections/profiles if asked.
3. Measure CPU use while recording at 1280×720 30 fps; if high, try preset `ultrafast` or a
   lower output resolution.
