# M2 — Real virtual desktop architecture

_Status: design brief for the Rust and Android teams. Orchestrator owns this file._

Goal: replace the M1 FFmpeg test pattern with a real Hyprland headless output
captured from the laptop and displayed on the tablet, with full lifecycle
management.

## Pinned M2 host contracts (testability freeze)

These are externally observable contracts implemented by `vt-host` and assumed
by `docs/verification/m2-plan.md`. They do not change protocol v1.

### Global flags and tool overrides

- `--runtime-dir <dir>` (or `VT_RUNTIME_DIR`) overrides only the state/lock
  directory (`state.json`, `host.lock`, temp files). It never changes
  `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY`, or Hyprland discovery. Accepted by
  `start`, `status`, `stop` (and globally).
- `--hyprctl <path>` (or `VT_HYPRCTL`) selects the `hyprctl` executable;
  `--adb <path>` already exists. No command is ever run through a shell, so
  test doubles can log exact argument vectors.
- `--adb`/Hyprland/FFmpeg paths are never required by `status`/`stop` unless
  stale state actually needs that cleanup action.

### `vt-host status`

One machine-parseable line is always printed on stdout:

```text
status: running pid=12345 output=vt-12345-1a2b3c4d mode=1920x1200@60 port=41234 serial=SERIAL started_at=1798570000 uptime_s=42 source=hyprland stale=no
status: stale pid=12345 output=vt-12345-1a2b3c4d mode=1920x1200@60 port=41234 serial=- started_at=1798570000 uptime_s=42 source=hyprland stale=yes
status: stopped pid=- output=- mode=- port=- serial=- started_at=- uptime_s=0 source=- stale=no
status: refused pid=- output=- mode=- port=- serial=- started_at=- uptime_s=0 source=- stale=yes
```

- Fields: `pid`, `output`, `mode`, `port`, `serial`, `started_at` (Unix epoch
  seconds, same value as state), `uptime_s`, `source`, `stale`. Absent values
  are `-` (stopped fields use `-` and `uptime_s=0`).
- Exit codes: `0` running; `3` stopped or valid stale state (lock free);
  `1` malformed/foreign state refusal or usage/internal error.
- `status` never mutates state, outputs, tunnels, or signals processes.

### `vt-host stop`

- Exit `0` if it stopped a verified running host, recovered valid stale state,
  or found nothing to stop (idempotent; repeated `stop` exits `0`). Exit `1` if
  it refused or cleanup failed (malformed/foreign state, state pid alive but
  not a verified `vt-host`, lock still held by another process, `hyprctl`/`adb`
  cleanup error).
- While the lock is held, signal only a state pid that matches the recorded
  boot id, `/proc/<pid>/stat` start ticks, `vt-host` cmdline, and lock-owner
  pid. Send SIGTERM, wait up to 5 s for lock release/process exit, then SIGKILL
  only if the same verified process is still alive.
- When the lock is free, treat valid state as stale and never signal the
  recorded pid. If that pid is still alive (pid reuse/foreign state), refuse
  with exit `1` and touch nothing. Otherwise clean only flagged resources:
  `stale cleanup: removing output <exact-name>` if `output_created=true` and
  the exact state output exists, `stale cleanup: removing tunnel tcp:<port>`
  if `tunnel_added=true`, then remove state.
- Never remove an output whose exact name is not in the valid state file, never
  remove `DP-*`/arbitrary outputs, and never use `adb reverse --remove-all`.
- Stale/refusal markers: `stale state: pid=... output=... ...`,
  `stale cleanup: ...`, `stale state cleared`, `stale state refused: <reason>`,
  `stop: refused: ...`, `cleanup: ...`, `cleanup complete`.

### Transactional state schema and ownership

`state.json` (version 1) fields:

```json
{
  "version": 1,
  "pid": 12345,
  "pid_start_ticks": 98765432,
  "boot_id": "…",
  "output": "vt-12345-1a2b3c4d",
  "mode": "1920x1200@60",
  "scale": 1.0,
  "port": 41234,
  "serial": "XCD1101AC825403908",
  "started_at": 1798570000,
  "source": "hyprland",
  "output_created": true,
  "tunnel_added": true
}
```

- `output` (when present) must match strictly `^vt-[0-9]+-[0-9a-f]{8,}$` and
  its pid field must equal `state.pid`; otherwise the state is refused without
  touching anything. `source` is `hyprland` or `test-pattern`; hyprland states
  require output+mode; test-pattern states have no output.
- Writes are atomic: temp file in the same dir (0600) + write + `fsync` file +
  rename + `fsync` directory. Logged as `state: <path>`.
- Ordering: write state with `output_created=false` **before**
  `hyprctl output create headless`; after success set `output_created=true` and
  persist again. Write state with `tunnel_added=false` **before** `adb reverse`;
  after success set `tunnel_added=true` and persist again. Recovery removes only
  items whose flag is true.
- Pid-reuse guard: `pid_start_ticks` is `/proc/<pid>/stat` field 22 and
  `boot_id` is `/proc/sys/kernel/random/boot_id`. Active-process validation
  requires matching boot id + start ticks + non-zombie alive pid + cmdline
  basename `vt-host` (+ lock-owner pid). Any mismatch refuses to signal/touch.
- Missing required fields, wrong version, unknown source, bad mode, foreign
  output names, or inconsistent flags are refused with no destructive action.

### Real capture verification commands

- `vt-host record --source test-pattern ...` remains the M1 synthetic
  encode-to-file path (no Hyprland output side effects).
- `vt-host record --source hyprland [--output NAME] [--cursor on|off]
  [--no-cursor] --out FILE --seconds N ...` captures the real output, encodes
  through the same rawvideo→FFmpeg H.264 path to raw Annex B `.h264`.
  - Without `--output`, it creates a temporary `vt-<pid>-<hex>` output,
    configures it, logs `output created`/`output configured`, and always
    removes that exact temp output on normal exit, spawn failure, or
    SIGINT/SIGTERM/SIGHUP (logs `cleanup: removing output ...`).
  - With `--output NAME` (must exist in `monitors`), it attaches without ever
    calling `output remove` (logs `record: attaching to existing output ...`).
    Requested `--width/--height` must match the existing output.
- `vt-host capture --output NAME --frames N --out-dir DIR [--cursor on|off]
  [--no-cursor] [--fps F]` captures N frames directly from an existing output
  (cursor overlay controlled by flag) and writes binary PPM `P6`
  `frame-0000.ppm`, `frame-0001.ppm`, ...; it never creates or removes an
  output. Frames come from the same `wlr-screencopy` shm path.

### Stable M2 logs and metrics

Lifecycle/readiness markers (stderr/stdout, preserved prefixes where M1 had
them):

```text
output created: vt-12345-1a2b3c4d
output configured: vt-12345-1a2b3c4d mode=1920x1200@60 scale=1
state: /run/user/1000/virtualtablet/state.json
listening: 127.0.0.1:41234
auth token: <hex>
encoder: started pid=<encoder-pid> session=<session-id>
capture: started pid=<host-pid> tid=<capture-thread-tid> output=<name> cursor=on|off
cleanup: removing output <name>
cleanup: removing tunnel tcp:<port> on <serial>
cleanup: removing state <path>
cleanup complete
encoder: stopped pid=<encoder-pid> session=<session-id> status=<exit-status>
capture: stopped pid=<host-pid> tid=<tid> frames=<n> status=ok|error
```

- Per-session encoder child PID and capture thread PID/TID are logged each
  session (capture is a thread of the host; TID is its Linux thread id).
- Periodic lines every 5 s (even if frames stall) and the final summary use
  these stable key=value fields:

```text
stream: 60.0 fps, 12.02 Mbps, 300 frames total, 0 keyframe request(s), send_fps=60.00 send_mbps=12.02 capture_fps=60.00 capture_drops=0 capture_drops_interval=0 capture_to_send_avg_ms=21.50 capture_to_send_max_ms=48.00
stream summary: 18000 frames, 450.00 MB sent, 300.0 s, 60.0 fps average, send_fps=60.00 send_mbps=12.01 capture_fps=60.00 capture_drops=0 capture_to_send_avg_ms=21.50 capture_to_send_max_ms=48.00
```

- Units/definitions: `send_fps` and `send_mbps` (megabits/s) over the interval
  (summary: whole session); `capture_fps` over the same interval using capture
  completed frames (summary: session capture count / session elapsed);
  `capture_drops` is cumulative dropped latest-frame overwrites (summary total),
  `capture_drops_interval` is the delta in the interval; all six required fields
  are emitted even when zero or for test-pattern (`capture_fps=0.00`,
  `capture_drops=0`, latency `0.00`).
- Latency endpoint: capture timestamp is taken when the `wlr-screencopy` frame
  `ready` event completes and the shm bytes are copied into the owned frame;
  end timestamp is completion of socket `write_all` of the corresponding
  access-unit packet. Frames dropped before encoder entry are excluded from FIFO
  mapping and counted in `capture_drops`; no B-frames keeps encoded AUs in
  order. Periodic avg/max cover the 5 s interval; summary avg/max cover the full
  session.

### `--no-adb` live behavior

`vt-host start --source hyprland --no-adb ...` is deterministic: it still
creates/configures the virtual output, writes transactional state, prints
`auth token:` and `listening: 127.0.0.1:<port>`, accepts protocol v1 clients on
localhost, and starts one encoder+capture session per authenticated client
(capture cursor on). It makes no ADB calls and no tunnel; cleanup (signal/stop)
removes the exact output and state like normal runs. `--source test-pattern
--no-adb` remains the no-Hyprland localhost path with no output side effects.

### Signals and exit behavior

- SIGINT, SIGTERM and SIGHUP are installed with `sigaction`. The handler only
  sets an atomic stop flag and writes `signal: SIGINT|SIGTERM|SIGHUP received`
  (async-signal-safe).
- All wait loops (accept, handshake, streaming stall/blocked encoder, capture
  poll) check the stop flag at least every 100 ms. On stop the active encoder
  child is killed/reaped (unblocking stdout reads and stdin writes), capture
  thread joins, then tunnel/output/state/lock cleanup runs in RAII drop order.
- Exit code `0` for SIGINT/SIGTERM/SIGHUP, including idle/no-frame paths, with
  total cleanup bounded to ≤5 s. Logs include `cleanup: ...` and
  `cleanup complete`. A failure before/after side effects returns nonzero and
  still runs cleanup of what this run created.

### ADB loss / cable unplug (M2 behavior)

On client disconnect or ADB loss during streaming, the session ends cleanly
(`tablet disconnected`/`tablet disconnected while sending: ...`), the encoder
child and capture thread are torn down, and the host keeps running with the
virtual output/state alive and waits for another client. M2 does not
automatically re-add an `adb reverse` tunnel removed by USB unplug/replug;
ending with SIGINT/SIGTERM/`vt-host stop` performs full cleanup, and the next
`start` re-creates the tunnel (or stale-recovers first). A live capture/encoder
failure (not a plain client disconnect) stops the host with a clear error after
cleanup.

## Pipeline

```text
Hyprland headless output (vt-…, 1920x1200@60, scale 1)
  → wlr-screencopy (shm XRGB8888, cursor overlay on) in Rust capture thread
  → bounded latest-frame channel (drop frames, never queue latency)
  → FFmpeg child: rawvideo stdin (bgr0) → h264_vaapi Main/CBR/no B-frames/AUD
  → Annex B access-unit parser (existing annexb.rs)
  → protocol v1 MSG_FRAME over localhost TCP → adb reverse → tablet
```

Keep the M1 test-pattern source selectable (`--source test-pattern`) for
debugging, protocol tests, and machines without Hyprland. Real capture is the
default for `vt-host start` in M2.

## Host modules

Existing `protocol.rs`, `annexb.rs`, `adb.rs`, `server.rs` stay. Add:

### `hyprland.rs`

Use `hyprctl` via `std::process::Command` (inherits `HYPRLAND_INSTANCE_SIGNATURE`).

| Operation | Command |
|---|---|
| list outputs | `hyprctl -j monitors` (do **not** use `outputs -j`; it fails on 0.57.2) |
| create output | `hyprctl output create headless <name>` |
| configure | `hyprctl eval 'hl.monitor({ output = "<name>", mode = "<W>x<H>@<fps>", position = "auto", scale = 1 })'` |
| remove output | `hyprctl output remove <name>` |

- Validate the generated output name (`[a-z0-9-]`, starts with `vt-`) and the
  mode string; never interpolate untrusted text into the `eval` command.
- Wait/poll for the output to appear in `monitors -j` after create and to reach
  the requested width/height/refresh rate after eval (e.g. up to 2–3 s).
- `output create headless` may print errors on stdout or stderr; check both
  exit status and output text.

### `state.rs` / lifecycle

Runtime dir: `$XDG_RUNTIME_DIR/virtualtablet/` (fallback `/tmp/virtualtablet-<uid>/`).

- `host.lock`: exclusive `flock` held for the life of `vt-host start`. A second
  `start` fails with a message pointing at `status`/`stop`.
- `state.json`: transactional ownership schema with phase flags, pid start
  ticks/boot id and `--runtime-dir` override; see “Transactional state schema
  and ownership” above for the pinned fields and ordering.
- **Ownership:** output name is generated strictly as `vt-<pid>-<hex>`
  (`^vt-[0-9]+-[0-9a-f]{8,}$`) and must match `state.pid`. Only remove an output
  whose exact name is in our valid state file and `output_created=true`. Never
  scan for and remove arbitrary `vt-*` or headless outputs.
- **Stale recovery:** after taking the lock on `start`, if a valid state file
  exists from a dead process, remove exactly flagged output/tunnel resources and
  delete the state file; malformed/foreign state or an alive non-matching pid is
  refused without touching anything. See pinned stop/stale markers above.
- **Cleanup:** RAII guards remove output, tunnel and state on normal exit,
  SIGINT/SIGTERM/SIGHUP, and ordinary errors. SIGKILL cannot run cleanup; next
  `start` or `stop` recovers via the state file.
- `vt-host status` / `vt-host stop`: exact fields, stale/refusal behavior and
  exit codes are pinned in “`vt-host status`” and “`vt-host stop`” above.
  Never touch `tcp:27100` unless it is the exact port in state.

### `capture.rs`

Rust Wayland client using `wayland-client` + `wayland-protocols-wlr` (client
feature):

- Connect via `Connection::connect_to_env()`; bind `wl_shm`, `wl_output`
  (version 4 for the `name` event) and `zwlr_screencopy_manager_v1` (version 3).
- Wait for the target output's `wl_output` name to appear (it may take a
  registry roundtrip or two after `hyprctl output create`).
- Allocate shm buffer(s) with `memfd_create` + `mmap` (`Xrgb8888` or `Argb8888`,
  stride = width × 4; validate the `buffer` event's format/size/stride).
- Request `capture_output(overlay_cursor=true, &output, &frame)`, call
  `frame.copy(&buffer)`, dispatch until `ready`/`failed`.
- For each ready frame, copy the bytes into a reusable `Vec<u8>` (or hand off
  safely), record `captured_at = Instant::now()`, and send it to the encoder
  writer. Request the next frame promptly so cadence can reach 60 fps.
- Cursor overlay must be on (`overlay_cursor=true`).
- Capture loop must exit cleanly when the session stops or the encoder dies;
  never leave a thread/process behind.
- Fallback: if wlr-screencopy output capture cannot work, report the blocker
  before switching to DMA-BUF or another capture path.

### Encoder input modes (`encoder.rs`)

- `TestPattern { pattern }`: existing lavfi input with `-re` (M1 behavior).
- `RawVideo { width, height, fps, pix_fmt }`: FFmpeg input
  `-f rawvideo -pix_fmt bgr0 -video_size WxH -framerate FPS -i pipe:0`
  (do **not** pass `-nostdin` for this mode; stdin is the media input).
  Keep `-vaapi_device`, `format=nv12,hwupload`, `h264_vaapi`, Main/CBR/no B-frames/
  short GOP/AUD on output. Check `-async_depth 1` / low-latency encoder options
  for VAAPI and measure; x264 fallback keeps `-tune zerolatency`.
- Encoder child must be supervised/killed and reaped on every exit path and
  when stdin gets EPIPE (tablet disconnect / session end).

### Server integration

- `ServerConfig` gains a source description (test pattern vs live capture).
- For live capture, each authenticated session starts one encoder process and
  one capture loop, and tears both down when the session ends; the virtual
  output stays alive across tablet reconnects so the desktop layout does not
  jump. Each reconnect gets SPS/PPS + IDR again.
- Bounded backpressure: capture must keep the newest frame. If the encoder
  writer is behind, drop the pending/old frame (count `capture_dropped`) instead
  of growing a queue. Never accumulate more than a frame or two of latency.
- Host stats every 5 s should include: capture fps, capture drops, encoded/sent
  fps and Mbps, capture→send latency avg/max (map input frame timestamps to
  output access units in FIFO order; no B-frames so order is preserved).
- Session/capture failure in live mode should stop the host with a clear error
  and run cleanup, rather than silently reconnecting forever. Ctrl-C must work
  even when no frames are arriving (e.g. kill the active encoder child when the
  stop flag is set so a blocking stdout read unblocks).

### CLI (`main.rs`)

```text
vt-host [--adb PATH] [--hyprctl PATH] [--runtime-dir DIR] <command>
vt-host start [--source hyprland|test-pattern] [--width --height --fps --bitrate
               --encoder --gop-seconds --device --port --once --seconds --no-adb
               --no-launch]
vt-host status
vt-host stop
vt-host record [--source test-pattern|hyprland] [--output NAME]
               [--cursor on|off|--no-cursor] --out FILE --seconds N ...
vt-host capture --output NAME --frames N --out-dir DIR
                [--cursor on|off|--no-cursor] [--fps F]
```

- Live mode requires Hyprland; `--no-adb` deterministically still creates/
  configures/captures the output and serves protocol v1 on localhost (pinned
  above). Keep `--source test-pattern` working without Hyprland or a tablet
  (`--no-adb`) for protocol tests.
- `--once`/`--seconds` remain for automated tests.

## Android notes for M2

No wire-protocol changes are required. The existing client should work with the
live stream. Android team: validate 60 Hz mode switch + logs, consider
`Surface.setFrameRate(fps, FIXED_SOURCE)` (API 30+) to hint content rate,
keep full-screen immersive behavior, stats overlay readability, reconnect,
and check for crashes during long live sessions. Report any issues instead of
changing protocol.

## Protocol timestamp semantics

No framing change. `pts_us` stays a host presentation timestamp in
microseconds. M1 test-pattern sets it from frame ordinal; M2 live capture may
set it from the host capture clock (microseconds since stream/capture epoch).
The tablet uses its own receipt time for MediaCodec PTS and ignores `pts_us`
for stats. Update `protocol/README.md` wording when M2 lands.

## Measurement and exit checks

- Host logs: capture fps, capture drops, send fps/Mbps, capture→send latency
  avg/max; tablet stats: receive→decode avg/max and fps shown.
- Glass-to-glass spot check with a camera (phone slow-motion if available):
  display a running millisecond timer or known animation on the virtual output
  and film laptop + tablet together; record the delta. If no camera is
  available, report that honestly and provide pipeline numbers only.
- Verification must test: window moved onto virtual output readable on tablet;
  cursor visible; 60 fps; no decoder errors; Ctrl-C/SIGTERM cleanup; stale state
  recovery after SIGKILL; cable unplug (ADB loss) behavior; 30-minute session
  leaves no orphan output/process/tunnel; `status`/`stop` behavior.
- Never remove existing outputs `DP-2`, `DP-3`, `DP-5` or unrelated mappings.
