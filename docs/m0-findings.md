# Milestone 0 — Feasibility Findings

_Status: **PASS** (2026-12-29)_

All four M0 risks were checked on the actual tablet and laptop. The spike code under
`spike/` is throwaway test scaffolding; the real Rust host and Android app start in M1.

## Environment

| Item | Value |
|---|---|
| Tablet | XP-Pen Magic Note Pad, model `MNP1095` |
| Tablet OS | Android 14 (API 34), `arm64-v8a` |
| Tablet SoC | MediaTek MT8781 |
| Panel | 1200×1920 native; app runs landscape at 1920×1200 |
| Display modes | 90 Hz (id 1, default) and 60 Hz (id 2); 320 dpi, density override 272 |
| H.264 decoder | `c2.mtk.avc.decoder` (hardware, Codec2) |
| Decoder advertised support | Baseline/Main/High up to level 5.1, sizes 64×64–2560×1440, performance point 1920×1088@60 |
| Laptop | Omarchy, Hyprland 0.57.2, AMD Renoir iGPU (`/dev/dri/renderD128`) |
| Host encoder | FFmpeg `h264_vaapi` (Main profile, CBR) |
| Host build tools | JDK 17, Gradle 8.9 wrapper, Android SDK at `~/Android/Sdk`, compileSdk 35 |
| ADB serial used | `XCD1101AC825403908` |

## 1. USB / ADB reverse — passed

- The tablet enumerates as USB device `1bbb:0c01` when using a data-capable cable.
- A charge-only USB-A-to-C cable produced **no USB enumeration at all**; the original
  USB-C cable worked. A data-capable cable is mandatory.
- USB debugging was authorized with "Always allow from this computer"; `adb devices`
  then shows `device`.
- `adb reverse tcp:27100 tcp:27100` successfully carried a TCP stream from the app's
  `127.0.0.1:27100` to the host's `127.0.0.1:27100`.

## 2. Android hardware decode — passed

- Harness: `spike/android-decoder/` (Kotlin, direct `MediaCodec` + `SurfaceView`),
  fed by `spike/stream_server.py`.
- Decoder config: `MediaFormat.KEY_LOW_LATENCY=1` (API 30+), `KEY_PRIORITY=0`,
  H.264 Main, no B-frames, CSD-0/CSD-1 with start codes, async input via sync
  decoder loop into a full-screen `SurfaceView`.
- Stream: 1920×1200@60, 12 Mbps VAAPI, 1-second GOP, test pattern.
- Result over 10 seconds (600 frames sent, sustained 60 fps):
  - Shown **59.8–59.9 fps**.
  - Decode+queue latency: **19.1–22.1 ms average**, **26.9 ms max** in the sampled
    windows (receipt of complete frame → `releaseOutputBuffer(..., true)`).
  - Initial burst caused **59 dropped frames** via the bounded queue → drop-to-keyframe
    policy; after that, no drops (e.g. rendered 465 at ~4 s, 525 of 525 received by ~9 s).
  - No decoder errors; `SurfaceView` buffer production settled at 60 fps.
- Caveats:
  - The tablet defaults to 90 Hz; 60 fps content therefore has uneven presentation
    unless the app selects the 60 Hz display mode. Worth trying `preferredDisplayModeId`
    during M2.
  - Latency above excludes host capture/encode/USB and display scanout, so it is not
    yet glass-to-glass latency.
  - Decoder spec advertises a performance point at 1920×1088@60; 1920×1200@60 worked,
    but long-session/thermal behavior has not been tested.
- Device quirk: calling `window.insetsController` in `onCreate` before `setContentView`
  crashes with an NPE on this ROM. Use `window.decorView.windowInsetsController` after
  `setContentView`.

## 3. Hyprland virtual output and capture — passed

Verified on Hyprland 0.57.2 (Lua config). `hyprctl keyword monitor` is **removed** and
returns `unknown request`; use `hyprctl eval` with `hl.monitor`:

```sh
hyprctl output create headless vt-m0
hyprctl eval 'hl.monitor({ output = "vt-m0", mode = "1920x1200@60", position = "auto", scale = 1 })'
hyprctl monitors -j   # confirmed vt-m0 1920x1200@60 at 2500,0 scale=1
grim -o vt-m0 /tmp/vt-m0.png   # wlr-screencopy output: 1920x1200 PNG
hyprctl output remove vt-m0
```

- Output creation, live reconfiguration, wlr-screencopy capture and removal all worked;
  the output disappeared cleanly after removal.
- Named outputs avoid having to parse `HEADLESS-N`; still track ownership so cleanup
  never removes an output the host did not create.
- Capture was proven through `grim`, which uses wlr-screencopy. The Rust wlr-screencopy
  client still needs to be written in M1/M2.

## 4. VAAPI hardware encode — passed

- `vainfo` shows H.264 Main/High encode entrypoints and H.264 decode.
- FFmpeg benchmark, 1920×1200@60 test source, Main, 15 Mbps CBR, `-bf 0`, `-g 120`:
  - **~178 fps** encode throughput (about 3× real-time) on this laptop.
- Real stream in the decode test used 12 Mbps CBR, Main, `-g 60`, `-bf 0`, `-aud 1`.
- FFmpeg output has AUD + SPS + PPS + SEI + IDR at the start of each access unit;
  AUD is a reliable access-unit delimiter with `-aud 1`.

## Spike harness (not production code)

- `spike/stream_server.py`: generates the H.264 test pattern with FFmpeg and serves
  a simple framed protocol over 127.0.0.1. Contains a tested Annex B/AUD access-unit
  parser and MPEG-TS-free packetization idea; reuse concepts, not the wire format.
- `spike/android-decoder/`: standalone Gradle app (`dev.virtualtablet.spike`).
  - Build:
    ```sh
    export ANDROID_HOME="$HOME/Android/Sdk"
    cd spike/android-decoder
    ./gradlew :app:assembleDebug
    adb install -r app/build/outputs/apk/debug/app-debug.apk
    ```
  - Run:
    ```sh
    adb reverse tcp:27100 tcp:27100
    python3 spike/stream_server.py --once --seconds 30
    adb shell am start -n dev.virtualtablet.spike/.MainActivity --ei port 27100
    ```
  - Stats appear as an on-screen overlay (fps, decode+queue avg/max, frame counts, codec).

M0 wire format (little-endian, 20-byte magic `VTM0` + width/height/fps/bitrate, then
16-byte message headers: type, flags, reserved, length, pts; SPS/PPS/frame messages).
It was sufficient to prove the pipeline and will be redesigned for the real host.

## Decisions and follow-ups for M1/M2

1. Real host in Rust: wlr-screencopy client via Wayland protocols, FFmpeg/VAAPI encode,
   Hyprland lifecycle via `hyprctl`/IPC (`hl.monitor` path), ADB setup and token auth.
2. Real Android protocol/app: use the measured MediaCodec settings; keep queue
   drop-to-keyframe; add client keyframe requests instead of relying on a 1-second GOP.
3. Consider selecting the tablet's 60 Hz mode to match the 60 fps stream.
4. Measure true glass-to-glass latency only once real capture is wired (M2).
5. Software x264 fallback was not exercised on the tablet yet; hardware VAAPI is the
   primary path and passed.
6. Input methods (M4): touch/stylus additions are independent of this decode pipeline.
