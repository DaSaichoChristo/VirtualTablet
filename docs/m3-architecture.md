# M3 — Daily-use hardening architecture and pinned contracts

_Status: M3 implementation contract (Rust, Android, Verification). This file is
the testability freeze for M3; externally observable behavior below is what
acceptance tests assert._

Goal: make Virtual Tablet usable day-to-day: negotiate resolution/frame rate
from the tablet's physical panel mode, recreate the virtual output only between
sessions, survive background/sleep/reconnect/host restart/ADB unplug, verify
BT.709 limited-range color end to end, emit compact stats/logs, and ship
setup/packaging scripts. Exit: clean-checkout setup plus tablet reboot, followed
by a stable one-hour session at native resolution.

Version: `0.3.0-m3` (host `Cargo.toml`, Android `versionName`/`versionCode=3`,
README, `--version`, and startup banner all agree).

## 1. Startup order, negotiation timing, and state/status

`vt-host start` follows this order (stable `startup:` markers on stderr):

1. Parse/validate CLI values (`--mode`, `--target-fps`, `--max-width/height`,
   bitrate, dimensions, `--stats-interval` integer `1..=3600`). Invalid values
   fail before any state/output/tunnel side effect.
2. Install signal handlers and acquire `host.lock` (exclusive `flock`). Log
   `startup: lock acquired`.
3. Recover valid stale state from a dead host (`stale state:` / `stale
   cleanup:` / `stale state cleared`). Log `startup: stale recovery complete`.
4. If `--stats-file PATH` is set, create/truncate it with mode 0600 and fail
   start-up clearly if it cannot be opened. No output/tunnel/app side effects
   happen before this check.
5. Bind the localhost listener (`127.0.0.1:PORT`). Log
   `startup: listener bound 127.0.0.1:PORT`.
6. Resolve the provisional mode and write initial state atomically (0600,
   temp+fsync+rename+fsync dir):
   - `fixed`: the exact `--width x --height @ --fps` request.
   - `auto`/`native`: capped fallback `1920x1200@60` (caps are upper bounds).
7. For `--source hyprland`, create/configure the provisional owned output
   `vt-<pid>-<hex>` (`output created:`, `output configured:`), updating
   `state.output_created` transactionally (`false` before create, `true` after).
   For `--source test-pattern`, write state with no output. Log
   `startup: provisional state ready mode=<WxH@F> source=<source>`.
8. For ADB runs: select the device, add only this host's exact
   `tcp:<port>` reverse mapping (`tunnel added:`), and either launch the app
   (`launched:`) or with `--no-launch` print the exact manual command. For
   `--no-adb`: print `auth token:` and `listening:`. Log
   `startup: ready (waiting for hello; negotiation happens after hello and
   before stream_start)`.
9. Accept one TCP client at a time. After `hello` validates protocol+token,
   log `tablet ready:` (including `mode_w=`, `mode_h=`, `reported_mode=`,
   `rates=[...]`, `preferred=`), generate `session_id`, run negotiation and
   log `negotiation:`, recreate the virtual output only if needed (between
   sessions), then send `stream_start` and log `stream_start: ... color=bt709/tv`.
10. After `ready`, start encoder/capture for the session, stream, and on
    session end tear down encoder/capture, write final summary/state metrics,
    and keep the output/tunnel/state alive while the host keeps listening.
11. On SIGINT/SIGTERM/SIGHUP/`vt-host stop`, clean up in reverse order:
    exact owned tunnel (`cleanup: removing tunnel tcp:<port>`), exact owned
    output (`cleanup: removing output <name>`), state
    (`cleanup: removing state <path>`), then release the lock
    (`cleanup complete`).

### State/status behavior at each stage

- **Before the first `hello` (live source):** the provisional virtual output
  exists and is configured; `state.json` has `output_created=true`,
  `mode=<provisional WxH@F>`; `vt-host status` exits `0`, prints
  `status: running` with the provisional `mode`/`output`, and `-` for session
  metrics. Monitors show the provisional `vt-*` output. For test-pattern there
  is no output and `mode` is the provisional encode mode.
- **Negotiation (after authenticated `hello`, before `stream_start`):** the
  `negotiation:` line is emitted before `stream_start:`. If the chosen mode
  differs from state mode (or `output_created=false`), the old exact output is
  removed and a new owned output is created/configured; state is updated
  atomically before each side effect and logs show `cleanup: removing output
  <old>` and `output recreated: old=<old> new=<new> old_mode=<oldm>
  new_mode=<newm>`. After success `state.mode=<chosen>` and `status` reflects
  the negotiated mode. `stream_start.width/height/fps`, the virtual output
  mode, encoder geometry, and stats `width/height/fps` are identical.
- **During a session:** status stays `running` with negotiated mode; state
  `session` metrics are updated at every stats interval and at session end;
  status appends session metrics fields (section 5).
- **After a session ends / while reconnecting:** encoder/capture/state metrics
  settle; virtual output and tunnel remain; status still running with the last
  session metrics; a reconnect with the same negotiated mode reuses the output
  and only logs a fresh `negotiation:`/`stream_start:`.
- **After stop:** resources/state removed; `vt-host status` exits `3` with
  `status: stopped`.

Negotiation runs only in the server's `prepare_session`, which is called after
an authenticated `hello` and before `stream_start`. The server handles one
connection at a time, so output removal/recreation can never occur during an
active stream. Failure to negotiate/recreate ends that connection with a fatal
`mode_unavailable` error and does not affect unrelated outputs; the host keeps
listening and can recover on the next hello (including retrying if
`output_created=false`).

## 2. Pinned resolution and refresh-rate negotiation

Protocol extension (still protocol v1, optional fields): see
`protocol/README.md` and `host/src/protocol.rs`. Android sends:
`display_mode_width`, `display_mode_height`, `supported_refresh_rates`,
`preferred_refresh_rate`. `display_width`/`display_height` remain app-window
metrics and are never used as stream dimensions.

### Canonicalization and validity

- Host canonicalizes reported tablet physical dimensions to landscape:
  `(max(reported_w, reported_h), min(reported_w, reported_h))`. Android also
  reports them landscape-canonical (largest-area supported `Display.Mode`
  physical dimensions, `max x min`).
- Valid physical mode: both even, width `64..=7680`, height `64..=4320` after
  canonicalization. Missing/0/odd/out-of-range values are treated as unknown
  (not usable). Portraits such as `1200x1920` become `1920x1200`.
- `supported_refresh_rates`: finite positive values, rounded to nearest integer
  Hz in `1..=120`, deduplicated and sorted. Invalid entries are ignored.
- `preferred_refresh_rate`: positive finite value; rounded and validated the
  same way, otherwise ignored.
- `refresh_hz`: current display refresh rate (positive finite); validated the
  same way.

### Mode selection algorithm (pure, unit-tested in `host/src/mode.rs`)

- `fixed` (`--mode fixed`): use exactly `--width x --height @ --fps`. Validates
  even dimensions in range and fps `1..=120`. Ignores tablet mode, refresh
  lists, `--target-fps`, and `--max-*` caps. This reproduces M2 behavior.
- `native` (`--mode native`): requires valid canonical tablet physical
  dimensions; otherwise negotiation fails with fatal `mode_unavailable`
  (`native mode requires valid tablet physical dimensions ...`). Dims are
  capped by `--max-*` (never upscaled). Refresh is chosen by the refresh rule.
- `auto` (default): if valid tablet physical dimensions exist, same as native;
  otherwise fall back to `1920x1200@60` (dimensions still capped by `--max-*`;
  fallback refresh is 60), log `mode: fallback ...` and `negotiation: ...
  reason=fallback`.
- Explicit `--mode fixed` takes precedence over `auto`/`native` defaults:
  `--target-fps`/`--max-*` do not affect fixed mode, and `--width/--height/--fps`
  only affect fixed mode (their defaults are `1920x1200@60`). Invalid values
  fail clearly at startup.
- Default mode changed in M3: M2 always behaved as `fixed`; M3 defaults to
  `--mode auto`. Use `--mode fixed --width W --height H --fps N` for exact M2
  behavior.
- `--max-width`/`--max-height` are upper bounds only: `chosen = min(panel or
  fallback, cap)` per axis. They can downsize a panel (host output/stream use
  the capped size; Android fills/letterboxes preserving aspect and does not
  scale the video buffer). They can never upscale above the panel/fallback.
- Refresh choice for `auto`/`native`: among valid `supported_refresh_rates`,
  choose the rate closest to `--target-fps` (default 60). Ties prefer **60 Hz**,
  then `preferred_refresh_rate`, then the lower rate. If the supported list is
  empty or contains no valid rate, fall back to the current `refresh_hz`, then
  `preferred_refresh_rate`, then `target_fps` clamped to `1..=120`.

### Negotiation log marker

```text
negotiation: requested_mode=<auto|native|fixed> tablet_mode=<WxH> rates=[<r1>,<r2>] preferred=<p> target_fps=<t> caps=<mw|none>x<mh|none> -> chosen=<WxH@F> requested_fps=<f> reason=<native|fixed|fallback|cap> origin=<native|fixed|fallback|provisional>
```

`requested_fps` is `--fps` for fixed and `--target-fps` for auto/native.
`reason=cap` when the native dimensions were reduced by `--max-*`.
`tablet_mode` is the landscape-canonical reported mode (or the raw reported
values if invalid, e.g. `0x0`). `tablet ready:` also carries `mode_w=`,
`mode_h=`, `reported_mode=`, `rates=[...]` and `preferred=`.

## 3. Output recreation contract

- Host always uses **new** owned names `vt-<pid>-<hex>` for each recreate; it
  never reuses the previous name. Names must match
  `^vt-[0-9]+-[0-9a-f]{8,}$` with the host pid, and cleanup only touches names
  validated in state.
- Recreation runs only between sessions (inside `prepare_session`, before
  `stream_start`); it is never invoked while streaming. Same-mode reconnects
  keep the existing output alive (no desktop jump).
- Order (in `HostLifecycle::replace_output`):
  1. Remove the exact old owned output if `output_created=true`; log
     `cleanup: removing output <old>`. A removal failure aborts recreation
     leaving state untouched (old output still owned).
  2. Generate the new owned name, atomically write state with the new
     `output`/`mode` and `output_created=false` (0600 temp+fsync+rename+fsync
     dir).
  3. Create the output (`output created: <new>`), persist
     `output_created=true`, configure mode/scale (`hyprctl eval hl.monitor`),
     wait for `hyprctl -j monitors` to report `WxH@F` (`output configured:`).
  4. Log `output recreated: old=<old|none> new=<new> old_mode=<oldm>
     new_mode=<newm>`.
- Failure cleanup: if creation, state write, configure, or mode wait fails,
  remove only the exact new output if it was created, restore
  `output_created=false` in state, log a `cleanup:` marker/warning, and return
  an error (the session gets fatal `mode_unavailable`). Unrelated outputs are
  never touched. Because `output_created=false`, the next hello (even with the
  same mode) retries recreation and stale recovery will not remove a nonexistent
  or unconfirmed output.
- `--source hyprland` initial/provisional output creation uses the same
  transactional state flags; `record --source hyprland` temp output cleanup and
  `record --output NAME`/`capture --output NAME` attachment behavior remain as
  pinned in `docs/m2-architecture.md`.

## 4. Color handling and observability

- Encoder keeps H.264 Main, no B-frames, AUD, BT.709 VUI on both VAAPI and
  libx264: `range=tv`, `color_primaries=bt709`, `color_trc=bt709`,
  `colorspace=bt709`. `stream_start` JSON carries
  `color={"primaries":"bt709","transfer":"bt709","matrix":"bt709","range":"tv"}`.
- Host logs `color=bt709/tv` on the `stream_start:` line, the
  `streaming ...` line, every periodic `stream:` line, and every
  `stream summary:` line. `--stats-file` records carry `"color":"bt709/tv"`.
- Android does not set decoder `KEY_COLOR_*` overrides; the decoder applies
  SPS VUI metadata. Logcat shows the stream/decoder color description
  (`VTSession decoder=... color=bt709/bt709/bt709/tv`).

### Verification chart/stimulus procedure (documented, repeatable)

1. Start the host (`vt-host start --mode auto ...`) and identify its owned
   output name from `output configured:`/`vt-host status` (e.g.
   `vt-12345-1a2b3c4d`).
2. Display a deterministic chart on that output with
   `scripts/stimulus.sh --mode chart --output <vt-name>` (runs
   `hyprctl dispatch focusmonitor <vt-name>` then an ffplay `smptebars`
   window). For animated soak content use
   `scripts/stimulus.sh --mode animate --output <vt-name>`
   (`testsrc2` at 60 fps; moving bars/counter guarantee damage).
3. Capture host-side evidence from the same output:
   - still frames: `vt-host capture --output <vt-name> --frames 3 --out-dir
     /tmp/vt-chart --cursor off` (binary PPM `frame-0000.ppm`...);
   - bitstream: `vt-host record --source hyprland --output <vt-name> --cursor
     off --out /tmp/vt-chart.h264 --seconds 5` (attaches; never removes the
     output) and inspect with
     `ffprobe -v error -select_streams v:0 -count_frames -show_entries
     stream=codec_name,profile,width,height,pix_fmt,nb_read_frames,color_range,color_space,color_transfer,color_primaries
     -of default=nw=1 /tmp/vt-chart.h264`; expect `h264`, Main, native mode
     dimensions, `yuv420p`, `tv`, `bt709`, `bt709`, `bt709`.
4. Photograph the tablet showing the same chart. Compare representative
   patches (white, black, primaries, mid-gray) between host PPM/record frames
   and the tablet photo for gross BT.709/limited-range errors (crushed blacks,
   swapped chroma, washed-out primaries). If no camera is available, record
   that honestly and rely on ffprobe/logcat/pipeline evidence. Document any OEM
   decoder quirk in the verification report/README; do not add Android color
   overrides without a concrete documented defect.

## 5. Stats and logging contract

### CLI and files

- `--stats-interval SECONDS`: integer `1..=3600`, default `5`. Invalid values
  fail startup before side effects.
- `--stats-file PATH`: optional. Created/truncated once per host run at
  startup (never appended across runs), parent directories created if needed,
  permissions forced to `0600`. An unwritable path fails startup before
  output/tunnel/ADB side effects; no orphan resources remain. All lines are
  flushed immediately; the summary line is `fsync`ed.
- `--verbose`: off by default. When set, emits extra `nal:`/`frame:` tracing to
  stderr only; it never changes stable log markers, never goes to the stats
  file, and is never required for normal logging.
- Concise default logs keep the M1/M2 prefixes (`output created/configured`,
  `state:`, `listening:`, `auth token:` for `--no-adb`, `encoder:
  started/stopped`, `capture: started/stopped`, `stream:`/`stream summary:`,
  `cleanup*`) and add M3 markers (`startup:`, `tablet ready:` extended,
  `negotiation:`, `output recreated:`, `device lost:`, `device returned:`,
  `tunnel restored:`, `app relaunched:`).

### JSONL schema (`--stats-file`)

One JSON object per line. Exactly these fields are emitted (optional fields
omitted when not applicable):

| Field | Type | Meaning |
|---|---|---|
| `type` | string | `"interval"` or `"summary"` |
| `timestamp` | string | RFC 3339 UTC with milliseconds: `YYYY-MM-DDTHH:MM:SS.mmmZ` |
| `session_id` | string | Per-session random hex id (matches `stream_start`/logs) |
| `capture_fps` | number | Capture-completed frames / interval (0 for test-pattern) |
| `capture_drops` | integer | Cumulative latest-frame overwrites (host-side) |
| `send_fps` | number | Frames sent over the interval (summary: whole session) |
| `send_mbps` | number | Megabits/s sent over the interval (summary: whole session) |
| `capture_to_send_avg_ms` | number | Average capture→socket-write latency in interval/session |
| `capture_to_send_max_ms` | number | Max capture→socket-write latency in interval/session |
| `color` | string | Always `"bt709/tv"` |
| `width`, `height`, `fps` | integer | Negotiated/actual stream mode |
| `source` | string | `test-pattern/<pattern>` or `hyprland/<output>` |
| `frames_sent` | integer | summary only |
| `bytes_sent` | integer | summary only |
| `duration_s` | number | summary only; session streamed duration |
| `keyframe_requests` | integer | summary only; count of client keyframe requests |

Example interval line:

```json
{"type":"interval","timestamp":"2026-12-29T20:15:05.000Z","session_id":"1a2b3c4d5e6f7788","capture_fps":60.0,"capture_drops":0,"send_fps":60.0,"send_mbps":12.01,"capture_to_send_avg_ms":21.5,"capture_to_send_max_ms":48.0,"color":"bt709/tv","width":1920,"height":1200,"fps":60,"source":"hyprland/vt-12345-1a2b3c4d"}
```

Example summary line adds `frames_sent`, `bytes_sent`, `duration_s`,
`keyframe_requests`. One interval record is written every `--stats-interval`
while streaming (including stalled/zero-frame intervals); one final `summary`
record is written on clean session end (client disconnect/Bye, `--seconds`
limit, SIGINT/SIGTERM stop, or host stop). Multiple sessions in one host run
append their records in order to the same truncated file with distinct
`session_id`s. Abnormal live capture/encoder errors may end before a summary
and are logged. The file never contains the per-session auth token, state
secrets, or verbose traces. Redaction rule: tokens appear only in the host's
stdout `--no-adb`/`--no-launch` setup lines or ADB launch arguments, never in
stats/log files, `state.json`, `status`, or `dist/`.

### `vt-host status` session metrics

`status` remains one machine-parseable line and never mutates state. After the
standard fields it always emits:

```text
session_id=<hex|-> send_fps=<n|-> send_mbps=<n|-> capture_fps=<n|-> capture_drops=<n|-> capture_to_send_avg_ms=<n|-> capture_to_send_max_ms=<n|-> last_summary_at=<RFC3339 UTC|----->
```

Fields are `-` when no session metrics exist. Numbers use two decimals.
`last_summary_at` is the RFC 3339 UTC timestamp of the most recent session
metrics state write (interval or final summary). Exit codes remain `0`
running, `3` stopped/valid stale, `1` malformed/foreign refusal.

## 6. Packaging and setup

- `scripts/setup-host.sh` (read-only check; no sudo/apt/network/ADB): checks
  rustc/cargo, ffmpeg with `h264_vaapi` and/or `libx264`, ffprobe (warn only),
  hyprctl/Hyprland `>= 0.57.2`, adb, JDK 17, Android SDK platform 35 and
  build-tools 35 (`ANDROID_HOME`/`ANDROID_SDK_ROOT`, default
  `~/Android/Sdk`). Prints `[ OK ]`/`[WARN]`/`[FAIL]` plus per-tool guidance.
  Exit `0` all required ready, `1` missing/incompatible prerequisite, `2` usage
  error. Runs from any cwd.
- `scripts/package.sh [--no-build] [--help]`: from any cwd, builds release host
  (`cargo build --release`) and debug APK (`scripts/build-android.sh`) unless
  `--no-build`; fails nonzero on missing prerequisite/build failure/version
  mismatch; never prompts or uses sudo. Writes
  `dist/virtualtablet-<version>/` containing:
  `vt-host` (executable), `virtualtablet.apk` (debug APK), `README.md`,
  `protocol/README.md`, `docs/` (M3/M2 architecture, architecture, findings),
  `scripts/setup-host.sh`, `scripts/build-android.sh`,
  `scripts/install-android.sh`, `scripts/stimulus.sh`, `manifest.txt`, and
  `SHA256SUMS`. `SHA256SUMS` covers every staged file except itself including
  `manifest.txt` and verifies with `cd dist/virtualtablet-<version> &&
  sha256sum -c SHA256SUMS`. Manifest records `package`, `version`, `built_at`
  (UTC), `host_binary`, `apk`, `apk_build=debug`, `source`.
- Dist excludes `.git`, `target`, `.gradle`, `build`, `state.json`,
  `host.lock`, logs, `.h264`, `.env`, keys, token/secret-named files, and any
  build caches. Prints `package: virtualtablet-<version>` and `dist: <path>`;
  exit `0` success, `1` error, `2` usage.
- M3 version bump: `0.3.0-m3` (from M2 `0.1.0-m1`), banner/about updated.

## 7. ADB unplug / replug contract

M3 chooses **automatic exact tunnel restoration** after replug, with operator
recovery documented for failures:

- During an active stream, USB unplug makes the client connection end; the
  session encoder/capture are torn down (`tablet disconnected` / connection
  error), while the virtual output/state/host listener stay alive unchanged
  (no output recreation during/for a dropped stream).
- Once idle, the host polls `adb devices -l` about once per second. Transition
  to missing/not-ready logs `device lost: <serial>` once (keeps output/state,
  no spin, no tunnel/output removal).
- When the same recorded serial returns in state `device`, the host logs
  `device returned: <serial>`, checks `adb reverse --list` for its own exact
  `tcp:<port>`. If missing it adds only `adb reverse tcp:<port> tcp:<port>`
  (never removes other mappings, never uses `--remove-all`); if already present
  it reuses it. It logs `tunnel restored: tcp:<port> serial=<serial>`.
- Unless started with `--no-launch`, it then force-stops and starts
  `dev.virtualtablet/.MainActivity` with the same port/token (`app relaunched:
  ...`, or `app relaunch failed: ...`); the tablet reconnects with a new
  decoder and IDR within the bounded retry window (~15 s target). With
  `--no-launch`, no app is launched; the operator runs the printed manual
  command (or the `--no-launch` recovery command in section 8) to reconnect.
- Restore failures log `tunnel restore failed: ...` (throttled) and retry about
  once per second while the device is present.
- Operator recovery if automatic restoration does not recover: run
  `vt-host stop` (stops the host and cleans only its exact tunnel/output/state)
  then `vt-host start` (fresh tunnel/app launch), or with `--no-launch` run the
  printed `adb -s SERIAL shell am force-stop dev.virtualtablet && adb -s SERIAL
  shell am start ...` command. Never run `adb reverse --remove-all` or remove
  unrelated mappings/outputs.

## 8. Host restart recovery and `--no-launch`

- `vt-host start` is the supported recovery path after host crash/restart: if
  the process died (including SIGKILL), the next `start` acquires the lock,
  logs `stale state:` and cleans only exact flagged output/tunnel/state
  (`stale cleanup:`), creates a new output/state, picks a new port and new
  random token, adds a new exact `tcp:<port>` tunnel, and force-stops/launches
  the app with the new port/token (`launched:`). The old app process is
  force-stopped first, clearing stale state. `vt-host status` on stale state
  exits `3` and mutates nothing; `vt-host stop` cleans stale state without
  signalling dead/reused pids.
- While the host is down/connection refused, the tablet app retries (TCP
  connect errors, EOF) with backoff 400 ms doubling to 2 s, keeping the surface
  and showing waiting state with port/last error. Fatal auth/protocol errors
  stop that retry loop until the app is relaunched by `vt-host start` (or
  manually).
- `--no-launch` recovery command: `vt-host start --no-launch ...` sets up the
  exact tunnel and prints (with the actual serial/port/token):
  ```sh
  adb -s <SERIAL> shell am force-stop dev.virtualtablet && adb -s <SERIAL> shell am start -n dev.virtualtablet/.MainActivity --ei port <PORT> --es token <TOKEN> --ez show_stats true
  ```
  Run that printed command after each host start/restart to launch/relaunch the
  app with the new port/token. `vt-host status`/logs never include the token;
  the command is the operator's recovery secret path.

## 9. Android lifecycle, rotation limitation, and testability

- Rotation contract: **landscape-only limitation** (`android:screenOrientation
  ="sensorLandscape"`). Reverse landscape/180° is handled by the system without
  Activity recreation; portrait use is not supported and the app stays
  landscape. Rotation does not crash or black-screen; it does not trigger
  portrait host negotiation. `surfaceChanged` logs new dimensions and requests
  a keyframe if the surface was recreated; `onPause`/`onStop` stop the session
  and release the decoder, `onResume` recreates decoder/session; logs use
  `VTMain lifecycle: ...`, `surfaceCreated/Changed/Destroyed`, `VTMain
  stream started: ...`, `VTSession decoder=...`, `applyRefreshRate:`,
  `setFrameRate:`, and waiting text includes port/session id/last error.
- Background/sleep: stopping promptly on `onPause`/`onStop` tears down socket/
  decoder; foreground resumes with a new connection/decoder/IDR (retry backoff
  400 ms..2 s). Tablet reboot: unlock tablet, confirm `adb devices -l` shows
  `device` (authorization persists), optionally record `sys.boot_completed=1`
  and boot id; then `vt-host start` launches the app (no auto-start on boot).
- Static capture cadence: the host capture loop issues the next
  `wlr-screencopy` request immediately after each completed frame (it does not
  filter for damage or synthesize frames). On a static desktop, content is
  identical frame-to-frame and frame production may be bounded by compositor
  behavior; do not use static content to assert 60 fps. The host does not
  crash/stall for ≥10 s static observation; the one-hour soak must use an
  animated window (`scripts/stimulus.sh --mode animate --output <vt-name>`)
  so there is guaranteed damage. Keep that window running for the full soak
  session and note how it was placed (the script focuses the vt monitor, opens
  an ffplay `testsrc2=960x540:rate=60` window; verify movement on the tablet).
- Device-free deterministic tests: `cargo test --workspace` includes pure
  negotiation unit tests (`host/src/mode.rs`: canonicalization, caps never
  upscale, refresh fallback to `refresh_hz`, 60 Hz tie preference, fixed
  precedence) and loopback integration tests (`host/tests/m3_contracts.rs`,
  `host/tests/server_flow.rs`) using fake `hyprctl`/ADB scripts, real TCP
  loopback clients, synthetic `hello` variants, output recreation/same-mode
  reuse/failure recovery, stats JSONL schema/permissions/redaction, status
  metrics, and ADB unplug/replug exact tunnel restore with a protected
  `tcp:27100` mapping never touched. No tablet or real ADB is used.

## 10. Protocol documentation

`protocol/README.md` documents the optional `DeviceInfo` fields sent by Android
(`display_mode_width`, `display_mode_height`, `supported_refresh_rates`,
`preferred_refresh_rate`), their landscape canonicalization/validity/defaults,
the hello→negotiation→stream_start handshake order, and unchanged protocol v1
framing. `host/src/protocol.rs` and Android `buildHello()` match it.
