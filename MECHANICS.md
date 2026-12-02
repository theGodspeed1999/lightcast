# Mechanics sheet — Lightcast (lightweight rebuild of OBS Studio 33.0.3)

All values below were read from `obs64.exe` (OBS Studio 33.0.3, x86_64) with the Deep
engine. Addresses are virtual addresses inside that file. Values marked *estimated* were
looked for in the code but not found there.

## Default settings (function 0x1401e7b80 — sets the basic config defaults)

| Setting | Value | Where |
|---|---|---|
| Output mode | Simple | 0x1401e7b80 |
| Recording format (`RecFormat2`) | `hybrid_mp4` | 0x1401e7b80 |
| Video bitrate (`VBitrate`) | 6000 kbps | 0x1401e7b80 |
| Audio bitrate (`ABitrate`) | 160 kbps | 0x1401e7b80 |
| Software encoder preset (`Preset`) | `veryfast` | 0x1401e7b80 |
| Recording quality (`RecQuality`) | `Stream` (same as stream) | 0x1401e7b80 |
| Replay buffer length (`RecRBTime`) | 20 s | 0x1401e7b80 |
| Replay buffer memory cap (`RecRBSize`) | 512 MB | 0x1401e7b80 |
| Common FPS (`FPSCommon`) | "30" (string at 0x140454f24) | 0x1401e7b80 |
| Downscale filter (`ScaleType`) | bicubic | 0x1401e7b80 |
| Sample rate | 48000 Hz | 0x1401e7b80 |
| Channels | Stereo | 0x1401e7b80 |
| Meter decay rate | 23.53 dB/s (f64 at 0x1404859a0) | 0x1401e7b80 |
| Peak meter type | 0 (sample peak) | 0x1401e7b80 |
| Reconnect | on | 0x1401e7b80 |
| Reconnect retry delay | 2 s | 0x1401e7b80 |
| Reconnect max retries | 25 | 0x1401e7b80 |
| Stream delay | off, 20 s, preserve cut-off point on | 0x1401e7b80 |
| Filename format | `%CCYY-%MM-%DD %hh-%mm-%ss` | 0x1401e7b80 |
| Audio track index | 1 | 0x1401e7b80 |
| Advanced FFmpeg keyframe interval (`FFVGOPSize`) | 250 frames | 0x1401e7b80 |

## Default output (scaled) resolution (0x1401e7b80, table at 0x140362390)

Starting from the base (canvas) resolution = main monitor size, divide both sides by the
next factor of this table until width × height ≤ 1280 × 720 (0xE1000 pixels):

`1.0, 1.25, 1.3333, 1.5, 1.6667, 1.75, 2.0, 2.25, 2.5, 2.75, 3.0` (0 ends the table).

So a 1920×1080 monitor gives 1280×720 (factor 1.5); 2560×1440 gives 1280×720 (factor 2.0).

## Recording quality → x264 settings (0x1401be920)

| Quality | CRF before adjustment |
|---|---|
| High Quality, Medium File Size (`Small`) | 23 |
| Indistinguishable Quality, Large File Size (`HQ`) | 16 |
| Lossless | lossless (qp 0) |
| Same as stream | shares the stream encoder (CBR at the video bitrate) |

CRF adjustment for resolution: `crf -= (1.0 - min(diagonal, 2000.0) / 2000.0) * 10.0`,
where `diagonal = sqrt(width² + height²)` of the output (constants 1.0 at 0x140485928,
2000.0 at 0x140485a30, 10.0 at 0x140485988).
Encoder preset: `ultrafast` when the low-CPU option is chosen, otherwise `veryfast`.
Recording audio bitrate: 96 kbps × channels = 192 kbps for stereo (0x1401be440).

## Recording pause

The original only allows pausing when the recording has its own encoder (not "Same as
stream"). At the person's request this rebuild pauses in every mode: a recording with its
own encoder stops receiving pictures and sound; one that shares the stream encoder skips the
paused data and, on resume, waits for the next keyframe and shifts its timestamps back by the
paused time (PTS/DTS/PCR in 90 kHz units), so the file plays without a gap.

## What this rebuild does to stay light (i5 9th gen, 16 GB RAM, no graphics card)

* Scenes are composited once, directly at the output resolution (1280×720 by default),
  instead of at canvas size and then scaled.
* Hidden sources and sources not in the live scene are not captured.
* One shared x264 encode feeds streaming, the replay buffer and a "Same as stream"
  recording; the file and the stream only copy the encoded data.
* Preview can be switched off; the meter UI refreshes at screen rate only.

## Not taken from the code (estimated)

* Scene transition: Fade (0x140240c30 creates `fade_transition` first), 300 ms (0x140244c90:
  `obs_data_set_default_int(..., "transition_duration", 300)` at 0x140244dbd). *Found, no longer estimated.*
* Keyframe interval for streaming: 2 s (*estimated*, common service requirement).
* Meter range: −60 dB to 0 dB (*estimated*).
