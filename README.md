# Virtual Tablet

Extend a Linux laptop desktop (Hyprland / Omarchy) onto an Android tablet as a
low-latency virtual second monitor over a USB-C cable.

- **Host:** Rust (`host/`, binary `vt-host`). Negotiates the tablet's physical
  panel mode/refresh rate, creates a Hyprland headless output, captures it with
  wlr-screencopy, encodes H.264 Main (VAAPI first, libx264 fallback), and serves
  it over a localhost TCP connection.
- **Tablet:** Kotlin (`android/`), direct `MediaCodec` decode into a full-screen
  `SurfaceView`; connects through `adb reverse`.
- **Protocol:** versioned framing documented in [`protocol/README.md`](protocol/README.md).
  M3 adds optional `hello.device` physical-mode/refresh capabilities without
  changing protocol v1 framing.
- **Version:** `0.5.0-m5` (host binary, Android APK, README, dist manifest).

## Status: M5 — keyboard, gestures, and touch/stylus input

M5 adds hardware-keyboard capture and host-side two-finger scroll gestures on
top of M4's touch/active-stylus/eraser input, over the existing client → host
JSON channel without changing video framing or protocol version 1. Key events
use Linux evdev keycodes and a shared host-run-scoped uinput keyboard; gestures
are interpreted host-side from existing multi-touch `input` messages (scroll on
the pointer's mouse, no new message type). Soft keyboard/IME is deferred (M6).
Touch maps to the Hyprland pointer on the owned `vt-*` output; stylus
pressure/tilt/hover maps to an ephemeral uinput tablet. Input is negotiated
through optional `hello.input` / `stream_start.input` fields and is never
required for streaming; a keyboard-only grant still emits `stream_start.input`
with `"keyboard":true` and streams video normally (see `protocol/README.md` and
`docs/m5-architecture.md`).

Host display scale flag on `start` (and `record --source hyprland` when it
creates a temporary output):

- `--scale SCALE` (default `1.0`, finite `1.0..=3.0`, fractional values such as
  `1.25`, `1.5`, `2.0` supported): configures the Hyprland headless output with
  `hl.monitor(... scale = SCALE)` so desktop content appears larger on the
  tablet as a HiDPI display. The captured video stream and `stream_start` keep
  the negotiated physical dimensions (e.g. `1920x1200`); input geometry uses
  the Hyprland logical size `floor(physical / scale)` (e.g. `1280x800` for
  `1920x1200` at `1.5`). Invalid values are rejected before any output,
  tunnel, or state side effect, and the chosen scale is recorded in
  `state.json` / `status` and recovery logs.

Host input flags on `start`:

- `--input auto|off` (default `auto`): `off` is a hard disable (no probe, no
  grant, no actions, no real input device). Probe failures degrade to
  video-only.
- `--input-sink auto|fake` and `--input-log PATH`: `fake` never opens
  `/dev/uinput` or the Hyprland IPC pointer path; it writes deterministic JSONL
  actions (`pointer_move`, `pointer_button`, `modifiers`, `tablet`, `key`,
  `scroll`, `release_all`) to `PATH` (created/truncated `0600`).
- `--palm-rejection pen|off` (default `pen`) and `--palm-guard-ms N` (default
  `150`, range `0..=2000`): pen-priority palm suppression with settling guard.
- `--scroll-threshold-px N` (default `4`, range `0..=10000`): minimum centroid
  movement before a two-finger scroll action is emitted.
- `--force-no-input touch|pen|keyboard|all` (or
  `VT_FAKE_NO_INPUT=touch|pen|keyboard|all`): deterministic backend-unavailable
  simulation, distinct from `--input off`. Logs `input: backend ...
  touch=unavailable pen=unavailable keyboard=unavailable ...`, omits or narrows
  the grant, creates no device for the forced backend, and still streams video.
  The whole `stream_start.input` object is omitted only when no capability
  (touch, pen, eraser, or keyboard) is granted.
- Fake-sink geometry for `--source test-pattern --no-adb` is pinned at virtual
  origin `0,0` with the negotiated stream `width x height` and scale `1`
  (pen mapping `output`); see `docs/m4-findings.md`. This makes
  `pointer_move`/`tablet` coordinates exact and assertable in device-free
  tests.

Input devices require `/dev/uinput` writable by the desktop user (never run
the host as root). See `scripts/setup-host.sh` for the read-only prerequisite
check and udev/module/group guidance.

### M3 daily-use hardening (base)

Working end to end on the real tablet (XP-Pen Magic Note Pad, Android 14) plus
device-free loopback/safety tests:

- **Negotiation (after `hello`, before `stream_start`):** default `--mode auto`
  selects the tablet's reported landscape-canonical physical mode and a
  supported refresh rate closest to `--target-fps` (default 60, ties prefer
  60 Hz, fallback to current `refresh_hz`). Missing/invalid tablet modes fall
  back to `1920x1200@60`. `--mode fixed` reproduces M2 exact behavior
  (`--width/--height/--fps`, ignoring tablet mode/caps/target-fps).
- **Output lifecycle:** a provisional output exists before the first hello
  (state/status show it); reconnects with the same mode reuse it; a different
  negotiated mode recreates a **new** owned `vt-<pid>-<hex>` output only
  between sessions, with atomic state updates and failure cleanup. Never during
  an active stream.
- **Lifecycle:** app reports physical mode/refresh capabilities and stops the
  decoder/session promptly on background/sleep (`onPause`/`onStop`), recreating
  decoder and reconnecting on resume; host survives client loss. Host restart
  (`vt-host start`) stale-recovers exact old resources, picks a new port/token,
  force-stops and relaunches the app. ADB unplug/replug auto-restores only the
  exact `tcp:<port>` reverse mapping and relaunches the app (never
  `--remove-all`).
- **Color:** H.264 Main with BT.709 primaries/transfer/matrix and limited (`tv`)
  range in VUI; `stream_start` JSON `color` object and `color=bt709/tv` in
  host `stream_start`/`streaming`/periodic `stream:`/`stream summary:` logs and
  `--stats-file`. Android does not override decoder color metadata.
- **Stats/logs:** periodic 5 s logs (configurable) with capture/send fps, drops,
  latency, color; `--stats-file` JSONL interval + final summary; `--verbose`
  optional per-frame/NAL tracing to stderr only; `status` includes last session
  metrics.
- **Packaging/setup:** `scripts/setup-host.sh`, `scripts/package.sh`, dist
  layout, checksums, and clean-checkout/reboot documentation.
- **Testability:** deterministic loopback negotiation/recreation/stats/ADB
  replug tests with fake `hyprctl`/`adb`; documented animated-window soak
  stimulus and chart procedure.

Pinned contracts (startup order, mode rules, output recreation, color markers,
stats JSONL schema, ADB unplug/replug, host restart, packaging, protocol) are in
[`docs/m3-architecture.md`](docs/m3-architecture.md). Touch and stylus input
are deferred to M4. Landscape-only rotation limitation: the app is locked to
`screenLandscape` (reverse landscape/180° is handled by the system; portrait is
not supported); see [docs/m3-architecture.md](docs/m3-architecture.md).

M2/M1 measurements are in [`docs/m1-findings.md`](docs/m1-findings.md) and
[`docs/m0-findings.md`](docs/m0-findings.md).

## Prerequisites

- Linux host with **Hyprland 0.57.2+**, FFmpeg (`h264_vaapi` and/or `libx264`;
  AMD VAAPI device default `/dev/dri/renderD128`), `adb` (`android-tools`), and
  `ffprobe` for verification. Developed on Omarchy with Hyprland 0.57.2, AMD
  Renoir VAAPI (`/dev/dri/renderD128`).
- Rust toolchain (`rustc`/`cargo`).
- JDK 17 and Android SDK platform 35 + build-tools 35. Set `ANDROID_HOME`
  (default in scripts is `~/Android/Sdk`).
- Android tablet (Android 11+, API 30+) with USB debugging enabled and
  authorized. Use a **data-capable** USB cable; charge-only cables do not
  enumerate.
- For real touch/stylus input: `/dev/uinput` writable by the desktop user
  (`uinput` module loaded; udev rule
  `KERNEL=="uinput", SUBSYSTEM=="misc", GROUP="input", MODE="0660"` and the
  user in that group). On systems with `brltty` installed, its udev rule adds
  an ACL that denies the group — fix by appending
  `RUN+="/usr/bin/setfacl -m g::rw /dev/$name"` to your uinput rule (or use a
  group you're already in, e.g. `GROUP="wheel"`) so a re-login isn't required.
  The host also needs the Hyprland IPC socket under
  `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/`. Do not run the host
  as root; fake-sink runs need neither.

Run the read-only prerequisite check (no sudo/apt/network/device changes):

```sh
./scripts/setup-host.sh
# exit 0 = ready, 1 = missing/incompatible prerequisite (prints guidance per tool), 2 = usage
```

## Clean-checkout setup and build

```sh
git clone <repo> virtualtablet && cd virtualtablet   # or copy a clean checkout
./scripts/setup-host.sh

# Host release binary -> target/release/vt-host
cargo build --release

# Android debug APK -> android/app/build/outputs/apk/debug/app-debug.apk
./scripts/build-android.sh

# Install APK on the connected tablet (adb required; operator step)
./scripts/install-android.sh --no-build

# Optional: package a self-contained dist/
./scripts/package.sh
```

`scripts/package.sh` builds the release host and debug APK, writes
`dist/virtualtablet-<version>/` containing `vt-host`, `virtualtablet.apk`,
`README.md`, `protocol/README.md`, `docs/`, `scripts/setup-host.sh` (plus
build/install/stimulus helpers), `manifest.txt`, and `SHA256SUMS`; prints
`package: virtualtablet-<version>` and `dist: <path>`. It never prompts, uses
sudo, or includes state/logs/secrets/caches. `--no-build` reuses existing
`target/release/vt-host` and debug APK. Exit codes: `0` success, `1`
build/package failure, `2` usage. Verify with
`cd dist/virtualtablet-<version> && sha256sum -c SHA256SUMS`.

## Run

With the tablet unlocked and authorized:

```sh
./target/release/vt-host start
```

The host prints the startup order (`startup: lock acquired`, stale recovery,
listener bound, provisional output/state), sets up `adb reverse tcp:PORT tcp:PORT`,
force-stops and relaunches `dev.virtualtablet/.MainActivity` with the new
per-session port and token, then waits for the app's `hello`. Negotiation runs
after `hello` and before `stream_start`; the negotiated mode is used for the
virtual output, encoder, and `stream_start`. Stop with Ctrl-C (`SIGINT`),
`SIGTERM`, or another terminal's `vt-host stop` (removes only this host's exact
output/tunnel/state).

Useful options:

```sh
# Default auto negotiation (native panel mode/fps, fallback 1920x1200@60)
./target/release/vt-host start --mode auto --target-fps 60
./target/release/vt-host start --mode native
./target/release/vt-host start --mode auto --max-width 1600 --max-height 1000

# M2-compatible fixed mode: exact size/fps, ignores tablet mode/caps/target-fps
./target/release/vt-host start --mode fixed --width 1920 --height 1200 --fps 60

# 10-minute engineering run, exit after the first session
./target/release/vt-host start --once --seconds 600

# Larger desktop content on the tablet (HiDPI display scaling)
./target/release/vt-host start --scale 1.5

# Stable virtual-output name (default vt-tablet) + explicit placement
./target/release/vt-host start --name vt-tablet --position 3840x0

# Show the on-tablet stats overlay (default hidden)
./target/release/vt-host start --show-stats

# Different bitrate/encoder (x264 is superfast; x264-ultrafast is an opt-in
# lower-latency software path at roughly 2x the CPU of VAAPI)
./target/release/vt-host start --bitrate 12M --encoder x264
./target/release/vt-host start --encoder x264-ultrafast

# Pick a tablet when several are attached
./target/release/vt-host start --device XCD1101AC825403908

# Listen on localhost without touching ADB (device-free loopback tests)
./target/release/vt-host start --no-adb --port 27100

# Set up ADB and tunnel but print the manual app-launch command instead
./target/release/vt-host start --no-launch
```

### Mode negotiation and flag precedence

- Default mode is **`auto`** (M3 change; M2 behaved as `fixed`). Use
  `--mode fixed --width/--height/--fps` for exact M2 behavior.
- `fixed` uses exact explicit dimensions/fps and ignores tablet mode,
  `--target-fps`, and `--max-*`. Explicit `--mode fixed` overrides the
  auto/native default. Dimensions must be even in `64..=7680 x 64..=4320`,
  fps `1..=120`.
- `native` requires valid tablet physical dimensions; otherwise the session is
  rejected with fatal `mode_unavailable`.
- `auto` uses valid native landscape dimensions, else falls back to
  capped `1920x1200@60` and logs the reason.
- Tablet physical dimensions are canonicalized to landscape
  (`max(w,h) x min(w,h)`), so a portrait `1200x1920` report selects
  `1920x1200`.
- Refresh: supported rates closest to `--target-fps` (default 60); ties prefer
  60 Hz, then `preferred_refresh_rate`, then lower rate. Empty/invalid
  supported list falls back to current `refresh_hz`, then
  `preferred_refresh_rate`, then `target_fps`.
- `--max-width`/`--max-height` are upper bounds only on auto/native and can
  never upscale; if they cap the panel, host output/stream use the capped size
  and Android letterboxes preserving aspect (no video-buffer scaling). Host
  output, `stream_start`, encoder, and stats always agree.

### Lifecycle, status, and capture-to-file (no tablet)

```sh
# Machine-parseable key=value; exit 0 running, 3 stopped/valid stale, 1 error.
./target/release/vt-host status
./target/release/vt-host stop

# Isolated state/lock dir and fake-tool overrides for safety tests.
./target/release/vt-host --runtime-dir /tmp/vt-state --hyprctl hyprctl status

# Synthetic test-pattern record (no Hyprland output side effects).
./target/release/vt-host record --out /tmp/test.h264 --seconds 5

# Real capture-to-file: creates temporary vt-<pid>-<hex>, removes on exit;
# --output NAME attaches to an existing output and never removes it.
./target/release/vt-host record --source hyprland --encoder x264 \
  --out /tmp/live.h264 --seconds 5

# Debug capture frames (binary PPM) from an existing output, cursor on/off.
./target/release/vt-host capture --output vt-12345-1a2b3c4d \
  --frames 3 --out-dir /tmp/frames --cursor on
```

`status` fields include the standard state fields (`pid`, `output`, `mode`,
`scale`, `port`, `serial`, `started_at`, `uptime_s`, `source`, `stale`) plus session
metrics: `session_id`, `send_fps`, `send_mbps`, `capture_fps`,
`capture_drops`, `capture_to_send_avg_ms`, `capture_to_send_max_ms`, and
`last_summary_at` (RFC 3339 UTC of the last metrics update, or `-`; all session
fields are `-` when no session has run). `status` never mutates state.

Inspect recordings with:

```sh
ffprobe -v error -select_streams v:0 -count_frames \
  -show_entries stream=codec_name,profile,width,height,pix_fmt,nb_read_frames,color_range,color_space,color_transfer,color_primaries \
  -of default=nw=1 FILE
```

## Stats and logs

- `--stats-interval SECONDS` (integer `1..=3600`, default `5`): period for
  `stream:` logs, `state.json` session metrics, and stats-file interval lines.
- `--stats-file PATH`: one JSONL file per host run, created/truncated at startup
  with mode `0600`; parent dirs created; unwritable path fails startup before
  output/tunnel/app side effects. Each streamed session writes one `interval`
  line every interval (even if stalled) and a final `summary` line on clean
  session end (disconnect, `--seconds`, signal/stop); multiple sessions append
  sequentially with distinct `session_id`s. Never contains the auth token.
- `--verbose`: extra per-frame/per-NAL tracing to stderr only; default logs
  stay concise and stable markers are unchanged.
- Stats JSONL schema (pinned in `docs/m3-architecture.md`):
  `type` (`interval|summary`), `timestamp` (`YYYY-MM-DDTHH:MM:SS.mmmZ` UTC),
  `session_id`, `capture_fps`, `capture_drops`, `send_fps`, `send_mbps`,
  `capture_to_send_avg_ms`, `capture_to_send_max_ms`, `color` (`bt709/tv`),
  `width`, `height`, `fps`, `source`; summary adds `frames_sent`, `bytes_sent`,
  `duration_s`, `keyframe_requests`.
- Host text logs add M3 markers: `startup:`, `tablet ready:` (with `mode_w=`,
  `mode_h=`, `reported_mode=`, `rates=`, `preferred=`), `negotiation:`,
  `output recreated:`, `device lost:`, `device returned:`,
  `tunnel restored:`, `app relaunched:`. `color=bt709/tv` appears on
  `stream_start:`, `streaming`, periodic `stream:`, and `stream summary:`.

## Keyboard, gestures, and touch/stylus input (M5)

```sh
# Deterministic device-free input test (never moves the real cursor)
./target/release/vt-host start --source test-pattern --no-adb \
  --input-sink fake --input-log /tmp/vt-actions.jsonl

# Deterministic capability fallback (video still streams; partial grants narrow)
./target/release/vt-host start --source test-pattern --no-adb \
  --input-sink fake --input-log /tmp/vt-actions.jsonl --force-no-input keyboard

# No capability at all: stream_start.input is omitted, video still streams
./target/release/vt-host start --source test-pattern --no-adb \
  --input-sink fake --input-log /tmp/vt-actions.jsonl --force-no-input all

# Hard disable (user-level; distinct from probe/forced unavailability)
./target/release/vt-host start --input off
```

Input markers on stderr: `input: backend ... keyboard=... gesture=...`,
`input: session ... keyboard=... gesture=...`, `input: pen mapping=... rect=...`,
`input: released ...`, periodic `input stats: ... keys=... scroll_events=...`,
and final `input summary: ...` (pinned in `docs/m4-architecture.md` §7.6 and
`docs/m5-architecture.md`). Accepted input/key events are only processed after
authentication, a compatible `stream_start.input` grant, and `ready`; malformed
input/key lines never close the video session. Keyboard is granted whenever the
uinput keyboard backend is available and requested; even with touch and pen
unavailable, the host still emits `stream_start.input` with `"keyboard":true`.
Real-device limits: landscape only, barrel buttons unsupported, pen-priority
palm rejection only (no size heuristics), hardware keyboard only (soft
keyboard/IME deferred), two-finger scroll only (no pinch/zoom).

## Color verification chart and soak stimulus

`scripts/stimulus.sh` displays deterministic content on an existing `vt-*`
output (`--print-command` shows the exact commands; it never creates/removes
outputs or touches ADB):

```sh
# SMPTE color bars for the color check
./scripts/stimulus.sh --mode chart --output vt-12345-1a2b3c4d

# Moving testsrc2 at 60 fps for the one-hour soak
./scripts/stimulus.sh --mode animate --output vt-12345-1a2b3c4d
```

The script runs `hyprctl dispatch focusmonitor <vt-name>` then `ffplay`
(`smptebars` or `testsrc2=960x540:rate=60`); keep the animated window running
for the full soak and verify movement on the tablet. Static pages are not used
for throughput/soak assertions: the capture loop requests frames continuously,
but static content is identical frame-to-frame and its cadence depends on the
compositor; static observation for ≥10 s must not crash/stall. Full color
procedure (chart + `vt-host capture` PPM + `vt-host record` + `ffprobe` +
tablet photo comparison) is in `docs/m3-architecture.md` §4.

## Rotation, background/sleep, tablet reboot

- **Rotation (documented limitation):** the app is locked to landscape
  (`sensorLandscape`). Reverse landscape/180° is handled by the system;
  portrait rotation is not supported and does not trigger host renegotiation.
  The app remains usable/no crash/black screen. `surfaceChanged` logs dimensions.
- **Background/sleep:** pressing Home/locking the tablet stops the session and
  releases the decoder promptly (`onPause`/`onStop`); the host logs
  `tablet disconnected`, tears down encoder/capture, and keeps the virtual
  output/state alive. Return/wake recreates the decoder, authenticates, and
  resumes with a new IDR.
- **Tablet reboot:** unlock the tablet after boot, confirm `adb devices -l`
  shows `device` (USB debugging authorization persists), optionally record
  `adb -s SERIAL shell getprop sys.boot_completed` = `1` and boot id. The app is
  not auto-started at boot; run `./target/release/vt-host start` to launch it
  and stream. Any stale host state from before reboot is handled by
  `vt-host status`/`stop` or the next `start`.

## ADB unplug/replug and host restart recovery

- **ADB unplug/replug (auto-restore exact tunnel):** unplugging during a stream
  ends that session cleanly (encoder/capture torn down; output/state/listener
  stay alive; `tablet disconnected`). While idle the host polls ADB and logs
  `device lost: <serial>`; when the same serial returns it logs
  `device returned: <serial>`, restores only its exact `tcp:<port>` reverse
  mapping (never removes other mappings, never uses `--remove-all`), logs
  `tunnel restored: tcp:<port> serial=<serial>`, and force-stops/relaunches the
  app (`app relaunched: ...`) with the same port/token. With `--no-launch`, it
  restores the tunnel only; run the printed manual command. If auto-restore
  fails, recover with `vt-host stop` then `vt-host start` (cleans exact old
  tunnel/output/state and starts fresh), or run the manual launch command.
- **Host restart:** `vt-host start` after a crash/SIGKILL stale-recovers only
  the exact flagged old output/tunnel/state (`stale state:`/`stale cleanup:`),
  creates a new output, chooses a new port/token, adds the new tunnel, and
  force-stops/relaunches the app with the new extras. While the host is down
  the app retries connection errors with backoff 400 ms..2 s; a fatal auth or
  protocol error is cleared by the relaunch. `vt-host status` on stale state
  exits `3` and mutates nothing; `vt-host stop` cleans stale state safely.
  With `--no-launch`, run the recovery command printed by `vt-host start`:
  ```sh
  adb -s <SERIAL> shell am force-stop dev.virtualtablet && \
  adb -s <SERIAL> shell am start -n dev.virtualtablet/.MainActivity \
    --ei port <PORT> --es token <TOKEN> --ez show_stats true
  ```
  The token is per-session and never written to state, stats, status, or dist.

## Troubleshooting

- `scripts/setup-host.sh` shows missing tools and install guidance; it never
  runs sudo/apt.
- `No ADB device found` / `unauthorized`: unlock tablet, accept "Allow USB
  debugging?", use a data-capable cable, check `adb devices -l`.
- `another vt-host is already running`: run `vt-host status`, then
  `vt-host stop` (idempotent; cleans only this host's exact resources).
- `mode_unavailable`: `--mode native` needs valid even physical panel fields
  from Android; use `--mode auto` (fallback) or `--mode fixed`.
- `stats file` error: choose a writable path; startup fails before output/tunnel
  side effects. Check file mode is `0600` and no auth token appears in it.
- Capture/encoder failure on live source: check `hyprctl -j monitors`,
  Hyprland 0.57.2+, `--vaapi-device` existence/permissions, or try
  `--encoder x264`.
- Host killed hard: next `vt-host start` recovers stale state; `vt-host status`
  reports `status: stale` exit 3; `vt-host stop` performs exact stale cleanup.
- Tablet app shows fatal auth error after host restart: use `vt-host start`
  (relaunches app with new token) or the `--no-launch` manual launch command.

## Tests

```sh
cargo test --workspace
```

Unit tests cover protocol headers/framing, Annex B parsing/grouping, FFmpeg
argument construction, ADB parsing, strict output-name/mode validation, state
schema/phase flags, pid identity, bitrate parsing, and pure M3 negotiation
(canonicalization, caps never upscale, refresh fallback to `refresh_hz`, 60 Hz
tie preference, fixed precedence). Integration tests run real TCP loopback
handshakes with FFmpeg libx264, plus device-free M3 contracts with fake
`hyprctl`/`adb` and isolated `--runtime-dir`: negotiation logs/stream_start
agreement, output recreation only between sessions/same-mode reuse/failure
recovery, stats JSONL schema/0600/no-token, status session metrics, legacy
hello fallback, portrait/refresh_hz negotiation, ADB unplug/replug exact tunnel
restore with protected `tcp:27100` untouched, and stale/signal cleanup.
M4 tests cover protocol validation/negotiation, pure geometry/router/palm
state machines, fake-sink JSONL schema and exact synthetic coordinates,
capability matrix/old/new client compatibility, `--input off`,
`--force-no-input` partial/all fallback with video continuing, and
release/reconnect cleanup over loopback. M5 tests cover the `key` protocol and
evdev validation, keyboard/scroll router behavior, fake-sink `key`/`scroll`
actions and counters, `--force-no-input keyboard`/`all` capability fallback,
keyboard-only grants with video continuing, release-all/reconnect cleanup, and
Android JVM `KeyMapper`/grant tests.

## Repository layout

```text
host/       Rust host crate (vt-host): protocol, ADB, encoder, negotiation, server, state
android/    Kotlin tablet app (no AndroidX dependencies)
protocol/   Wire protocol v1 specification
scripts/    Setup/package/build/install/stimulus helpers (verify/ has acceptance runners)
docs/       Architecture contracts, findings, verification plans/reports
spike/      Throwaway M0 feasibility code (not part of the product)
dist/       Optional output of scripts/package.sh (generated, not source)
```
