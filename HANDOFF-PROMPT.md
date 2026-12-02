# Prompt to hand Lightcast over to Claude

Open Claude Code in this folder (`D:\neer\app`) and paste the text below.

---

You're taking over **Lightcast**, a lightweight Rust/egui rebuild of OBS Studio for my Windows
PC (Intel i5 9th gen, 16 GB RAM, no graphics card). I don't code, so explain what you do in
plain words.

First read `CLAUDE.md` (build setup, code map, rules) and `MECHANICS.md` in this folder. Then:

1. Run `cargo build` and `cargo test` and tell me if anything fails. Use the GNU Rust toolchain
   in `%USERPROFILE%\.cargo\bin` and keep `.cargo/config.toml` as it is.
2. Take a picture with `target\debug\lightcast.exe --screenshot shots\check.png` and look at it.
3. Then help me with: **[write what you want next, e.g. "test streaming to Twitch",
   "make the webcam work", "lower CPU use while recording"]**.

Rules: keep all current features, keep it light on the CPU, keep the `--screenshot` option
working, only change files in this folder, ask me before adding heavy features (browser source,
plugins, virtual camera), and never upload or push anything without asking me first.
