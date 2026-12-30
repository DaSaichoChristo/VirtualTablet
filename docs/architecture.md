# Virtual Tablet — architecture and team orchestration

_Last updated: 2026-12-29_

This document is the shared contract for the human user, the orchestrator, and the
Rust / Android / Verification teams. All agents must use free models only.

## Product goal (unchanged)

Extend a Hyprland (Omarchy) Linux laptop desktop onto an Android tablet (XP-Pen
Magic Note Pad MNP1095, Android 14/API 34) as a low-latency virtual second
monitor over USB-C using `adb reverse`.

- View-only in v1; protocol must leave room for touch/stylus input later (M4).
- Host: Rust (`vt-host`). Android: Kotlin, direct `MediaCodec` + `SurfaceView`.
- Target: 1080p-class at 60 fps, 30–60 ms glass-to-glass, sharp and smooth.
- Out of scope: audio, clipboard, mirror mode, non-Hyprland, DRM/HDR.

## Current state (end of M1 implementation)

Workspace: `/home/christo/Work/virtualtablet` (not a git repo).

- `host/` — Rust host crate `vt-host`:
  - `src/protocol.rs` protocol v1 framing + messages
  - `src/annexb.rs` incremental Annex B/AUD reader
  - `src/encoder.rs` FFmpeg child process (VAAPI or libx264); M1 test pattern
  - `src/adb.rs` device discovery, reverse tunnel, app launch
  - `src/server.rs` localhost TCP server, handshake, stream pump
  - `src/main.rs` CLI: `vt-host start`, `vt-host record`
  - `tests/server_flow.rs` TCP integration tests (need first run)
- `android/` — real app `dev.virtualtablet`:
  - `MainActivity.kt`: full-screen SurfaceView, stats overlay, 60 Hz request
  - `stream/StreamSession.kt`: socket, handshake, MediaCodec decode, queue,
    keyframe requests, reconnect loop
  - `protocol/Protocol.kt`: header reader
- `protocol/README.md` — protocol v1 spec (owned by orchestrator).
- `scripts/build-android.sh`, `scripts/install-android.sh`.
- `README.md`, `docs/m0-findings.md`, `docs/m1-findings.md` (draft).

M1 evidence so far (pre-final build):
- 20 s smoke: 1920×1200@60 VAAPI 12 Mbps → `c2.mtk.avc.decoder`, ~59.9 fps,
  ~19–29 ms socket-receipt→decoder-output, 59 startup frames dropped once,
  1200 frames total.
- Reconnect: 3 consecutive 8 s sessions on one host; clean reverse tunnel
  cleanup on Ctrl-C.
- Partial soak (interrupted after 3.4 min by orchestrator to freeze code):
  12,438 frames at 60.1 fps average, 60.0 fps shown midline, 59 frames dropped
  total (all at startup), 30.1 ms average decode latency.
- Final M1 10-minute acceptance run is still **pending** on the frozen build.

Device: `XCD1101AC825403908`, model `MNP1095`; leaf `tcp:27100` mapping in
`adb reverse --list` belongs to something else — never remove it.

## Team charters and ownership

| Team | Owns (write access) | Forbidden by default |
|---|---|---|
| Orchestrator | `protocol/`, `docs/architecture.md`, plan/status, final integration | — |
| Rust team | `host/**`, `Cargo.toml`, `Cargo.lock` | `android/**`, `protocol/**`, running device tests during verification |
| Android team | `android/**` | `host/**`, `protocol/**`, using the tablet during verification |
| Verification team | `docs/verification/**`, `scripts/verify/**` | production code; reports findings instead of editing host/android |

Rules:
1. Only the verification team (or orchestrator) uses the tablet during an
   acceptance run. Other teams do not run `adb install`, launch the app, or
   start `vt-host start` against the device at that time. Build-only and
   `--no-adb` work is fine.
2. Never run `adb reverse --remove-all`; only remove the specific
   `tcp:<port>` mapping created by the current run.
3. Do not kill processes you did not start. Never edit another team's files;
   send interface requests to the orchestrator.
4. No git repository exists; do not run `git init`, commit, or push.
5. Build/test commands for each team must be runnable from the repo root.
6. All subagents use free models only (`opencode/*-free` IDs).

## Protocol contract (v1)

See `protocol/README.md` for exact wire format. Summary:
- Client → host: newline-delimited JSON (`hello`, `ready`, `request_keyframe`,
  `stats`, `bye`).
- Host → client: 16-byte LE header (`type`, `flags`, `reserved=0`, `length`,
  `pts_us`) + payload. Types: 1 SPS, 2 PPS, 3 access-unit frame, 16 JSON.
- Handshake: `hello(protocol=1, token)` → host validates → `stream_start` →
  `ready` → SPS/PPS → frames. Fatal errors close the connection.
- Any change to wire format or JSON schemas requires orchestrator approval and
  an update to `protocol/README.md` plus both implementations and tests.

## Milestone plan

### M1 — Walking skeleton (closing out)

Exit criteria: 10-minute 1080p60 test stream on final build; clean reconnect;
no decoder errors; baseline latency/timing recorded; unit + integration tests
green; APK and host build instructions working.

Closeout work packages:
- Rust: green `cargo test --workspace` (incl. `tests/server_flow.rs`), clippy/
  fmt, verify `vt-host record` output with ffprobe, fix host defects only.
- Android: finalize 60 Hz mode request/logging, remove build warnings, rebuild
  APK; no device use.
- Verification: independent plan + script, then run final 10-min soak, clean
  reconnect, logcat scan, tunnel/cleanup check; write
  `docs/verification/m1-report.md`.

### M2 — Real virtual desktop

Replace FFmpeg `testsrc2` with Hyprland virtual output + real capture:
1. Host creates a uniquely named headless output with
   `hyprctl output create headless <name>` and configures it with
   `hyprctl eval 'hl.monitor({ output="<name>", mode="1920x1200@60", position="auto", scale=1 })'`
   (old `hyprctl keyword monitor` is removed in 0.57.2).
2. Capture only that output via `wlr-screencopy` from a Rust Wayland client,
   overlay cursor included. Start with shared-memory frames (BGRA/XRGB); move to
   DMA-BUF only if measurements demand it.
3. Feed captured frames into the H.264 encoder (FFmpeg child process with
   rawvideo stdin → VAAPI `h264_vaapi` Main/CBR/no-B-frames/short GOP/AUD).
   Keep the encoder behind an internal interface so x264 fallback works.
4. Bounded pipeline: capture keeps newest frame, encoder/input queue never
   grows latency; drop frames rather than accumulate delay. Short GOP bounds
   keyframe recovery.
5. Lifecycle: `vt-host start` (foreground), `vt-host status`, `vt-host stop`.
   Track ownership in a state file (pid, output name, port); clean up output,
   tunnel and child processes on Ctrl-C/SIGTERM/errors. On startup recover only
   stale state written by this app, never remove arbitrary headless outputs.
6. Measure host capture→encode→send timings and tablet receive→decode timings;
   perform a camera spot check for glass-to-glass latency. Record numbers.

Android work for M2: keep client compatible with live stream, validate 60 Hz
mode switching and logcat, full-screen/inset polish, stats and reconnect;
no protocol changes needed.

M2 exit: real desktop window readable on tablet at 1080p-class 60 fps; latency
target measured; cleanup verified for Ctrl-C, SIGTERM, ADB loss/unplug and
30-minute session leaves no orphan output or stuck stream.

### M3 — Daily-use hardening

Resolution/fps negotiation from tablet capabilities, native mode selection,
rotation/background/sleep/reconnect robustness, BT.709/range checks, optional
stats logging, setup/packaging docs. Exit: clean-checkout setup + tablet reboot +
stable one-hour session.

### M4 — Touch and stylus (deferred)

Additive client→host JSON `input` messages (tool, phase, contact id, normalized
coordinates, pressure, tilt, timestamp). Host maps touch to Hyprland virtual
pointer and pen pressure/tilt to a uinput virtual tablet. Video framing must
not change.

## Working agreements for agent loops

- Each team returns: files changed, commands run with results, metrics,
  blockers/risks, and recommended next step.
- Orchestrator reviews every deliverable, runs integration checks, updates this
  doc/protocol/plan, and sends follow-ups in the same agent session (`sessionID`)
  to keep context.
- Verification is independent: it does not accept "should work" as evidence;
  it runs the acceptance run on the final artifacts and records exact logs.
- One variable at a time: freeze code before the 10-minute acceptance run.
