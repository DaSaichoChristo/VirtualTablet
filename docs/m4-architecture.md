# M4 — Touch and stylus input architecture and pinned contracts

_Status: design only (pre-implementation). This file is the proposed M4 contract
for the Rust, Android, and Verification teams. No production code, protocol
implementation, script, or test exists for M4 yet. Protocol additions below are
additive and require orchestrator approval plus an update to
`protocol/README.md` (owned by the orchestrator) when M4 implementation starts._

Version (proposed): `0.4.0-m4` (host `Cargo.toml`, `--version`, banner, README;
Android `versionName=0.4.0-m4`, `versionCode=4`).

References: `docs/architecture.md`, `docs/m2-architecture.md`,
`docs/m3-architecture.md`, `protocol/README.md`,
`docs/verification/m2-report.md`, `docs/verification/m3-plan.md`, and the
current `host/src/server.rs`, `host/src/main.rs`, `host/src/hyprland.rs`,
`host/src/state.rs`, `android/.../MainActivity.kt`,
`android/.../stream/StreamSession.kt`.

## 1. Goal, scope, and invariants

Goal: extend the existing virtual second monitor with low-latency input from
the tablet's touchscreen and active stylus while keeping the video path
unchanged.

In scope:

- A new additive tablet → host JSON `input` message carrying tool, phase,
  contact id, normalized coordinates, pressure, tilt, timestamp, and
  modifiers.
- Touch/pointer mapping to the Hyprland virtual pointer (the cursor on the
  owned `vt-<pid>-<hex>` output) with mouse button press/release/drag.
- Stylus pressure, tilt, hover, pen, and eraser mapping to a host-owned
  uinput virtual tablet device.
- Coordinate normalization on Android (video content rectangle, not the raw
  View), host mapping to the owned output's logical layout rectangle, contact
  bookkeeping, palm rejection, lifecycle/cleanup, permissions, compatibility,
  and testability.

Out of scope for M4: keyboard capture/typing, generic shortcuts/gestures,
two-finger scroll/pinch/zoom, pen barrel buttons, clipboard, audio, mirror
mode, portrait rotation support (M3 remains landscape-only), and any change to
video codec/framing/decoder queues.

Non-negotiable invariants:

1. **Video framing is byte-for-byte unchanged.** No new `MSG_*` types, no
   header changes, no change to SPS/PPS/frame ordering, `pts_us`, GOP, color,
   or decoder behavior. Input uses the existing client → host newline-delimited
   JSON channel only.
2. **Input never breaks video.** Missing `/dev/uinput`, missing Hyprland IPC,
   malformed input messages, input queue overflow, palm suppression, or a
   touch/pen bug must not close the stream, stall the encoder/capture thread,
   or increase video latency. Worst case is logged input disablement/rejection.
3. **Input is authenticated and session-scoped.** Input is accepted only from
   the single authenticated connection, only after the capability grant and
   stream start, and never before `hello`/token validation. No input state
   survives a session.
4. **M3 lifecycle/state contracts stay intact.** `state.json` schema/version,
   `vt-host status`, `vt-host stop`, stale recovery, exact owned output/tunnel
   cleanup, and the protected-output/tunnel rules are unchanged. Input devices
   are ephemeral per-host-run objects that the kernel removes when the host
   exits (including SIGKILL).
5. **No root, no persistent daemons, no extra Android permissions.** The host
   runs as the desktop user. Android captures input only on its own view (no
   accessibility service).
6. **Input can be disabled explicitly** (`--input off`) and is never a
   prerequisite for streaming.

## 2. Protocol extension (additive, protocol v1)

Protocol version stays `1`. The 16-byte host → tablet media framing, message
types, and handshake order (`hello` → negotiation → `stream_start` → `ready` →
SPS/PPS/frames) do not change. Two optional JSON capability objects and one new
client → host JSON message type are added. Old hosts ignore unknown fields in
`hello`; old clients ignore unknown fields in `stream_start`.

### 2.1 `input` message (tablet → host, newline JSON)

Sent only when the host granted input in `stream_start`. One UTF-8 JSON object
per line (`\n`), within the existing 16 KiB client-line limit.

```json
{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5123,"y":0.4987,"pressure":1.0,"tilt_x":0.0,"tilt_y":0.0,"timestamp_us":123456789,"modifiers":[]}
{"type":"input","tool":"pen","phase":"hover","contact":0,"x":0.2500,"y":0.7500,"pressure":0.0,"tilt_x":-12.5,"tilt_y":8.0,"timestamp_us":123456900,"modifiers":[]}
{"type":"input","tool":"pen","phase":"down","contact":0,"x":0.2500,"y":0.7500,"pressure":0.42,"tilt_x":-12.5,"tilt_y":8.0,"timestamp_us":123457000,"modifiers":["shift"]}
```

| Field | Type | Required/default | Semantics |
|---|---|---|---|
| `type` | string | required | `"input"` |
| `tool` | string | required | `"touch"`, `"pen"`, or `"eraser"` |
| `phase` | string | required | `"hover"`, `"down"`, `"move"`, `"up"`, or `"cancel"` |
| `contact` | integer | required | Contact id `0..=max_contacts-1`. Touch pointers have distinct ids; pen/eraser use `0` (separate namespace from touch). |
| `x` | number | required | Normalized horizontal position `0.0..=1.0` within the displayed video content rectangle, origin left, increasing right. |
| `y` | number | required | Normalized vertical position `0.0..=1.0` within the displayed video content rectangle, origin top, increasing down. |
| `pressure` | number | default `0.0` | `0.0..=1.0`; ignored by the pointer mapping for touch, mapped to tablet pressure for pen/eraser. |
| `tilt_x` | number | default `0.0` | Degrees `-90.0..=90.0`, positive tilting toward the right of the screen. |
| `tilt_y` | number | default `0.0` | Degrees `-90.0..=90.0`, positive tilting toward the bottom of the screen. |
| `timestamp_us` | integer | default `0` | Client monotonic microseconds (Android `SystemClock.elapsedRealtimeNanos()/1000`). Ordering/diagnostics only; host does not use it for scheduling or clock synchronization. |
| `modifiers` | string[] | default `[]` | Active meta keys when the event was sampled: subset of `"shift"`, `"ctrl"`, `"alt"`, `"meta"`. Unknown entries are ignored; duplicates deduplicated. |

Phase semantics:

- Touch: `down` on first contact, `move` while down, `up` when lifted,
  `cancel` when the gesture is cancelled (system/action cancel, view focus loss,
  app pause, tool change). `hover` is not sent for touch and is ignored by the
  host for `tool=touch`.
- Pen/eraser: `hover` while in proximity without contact (`pressure=0`),
  `down` on contact, `move` while in contact (and historical samples may be
  sent as extra `move` events with their own timestamps), `up` when contact
  ends, `cancel` when the tool leaves proximity or state is invalidated.
- `cancel` is always treated as "release this contact/tool; discard active
  gesture state" and is always safe to send/receive at any point.

Validation and limits:

- Coordinates, pressure, tilt are clamped to their declared ranges after
  rejecting non-finite numbers. Missing required fields, wrong types, unknown
  `tool`/`phase`, non-finite values, or `contact >= max_contacts` are
  malformed: the host drops the event, increments `rejected`, and emits a
  rate-limited log (at most one per 5 s). It never closes the session for this.
- Unknown extra JSON fields are ignored (forward compatibility).
- Pen/eraser `contact != 0` is rejected. Duplicate id ranges are allowed
  between touch and pen because the namespaces are separate.
- Sender rate guidance: touch up to panel rate (typically 60–120 Hz); pen up to
  the digitizer rate (up to ~240 Hz) including historical samples. Host
  token-bucket limit: 4000 events/s sustained, burst 4000; excess counted as
  `dropped`, not fatal. A compliant client never approaches this limit
  (360 events/s for simultaneous 120 Hz touch + 240 Hz pen is ~9% of budget).
- A client batches queued events into as few writes as practical, but each
  JSON object remains one newline-terminated line ≤ 16 KiB.

### 2.2 Capability negotiation

New Android `hello` adds one optional top-level field:

```json
{"type":"hello","protocol":1,"token":"<hex>","device":{...},"codecs":["h264"],
 "input":{"version":1,"touch":true,"pen":true,"max_contacts":10}}
```

New host `stream_start` adds one optional top-level field only when the client
asked for input and the host can grant it:

```json
{"type":"stream_start", ...existing fields unchanged...,
 "input":{"version":1,"touch":true,"pen":true,"eraser":true,
          "max_contacts":10,"coordinate_space":"video_content"}}
```

Negotiation rules:

- `hello.input` is optional. Version must be `1`; missing/invalid/wrong
  version means the host treats input as unsupported for that session and
  omits `stream_start.input`. `touch`/`pen` are booleans; `max_contacts` is
  clamped to `1..=10` (invalid → 10 or ignored).
- The host grants the intersection of client request and available backends:
  `touch` requires the Hyprland pointer backend; `pen`/`eraser` require the
  uinput tablet backend. `eraser=false` if the backend cannot represent
  `BTN_TOOL_RUBBER`. `max_contacts` is the minimum of client request and host
  limit. `coordinate_space` is always `"video_content"` in input version 1.
- If no capability can be granted (or `--input off` / fake unavailable), the
  `input` field is omitted entirely from `stream_start`. The client MUST NOT
  send any `input` message unless a compatible `stream_start.input` was
  received with the specific tool enabled.
- Host accepts `input` messages only after `hello` auth succeeds, this session
  was granted input, and `ready` has been received. Anything else is rejected
  and counted (before `hello`: existing fatal `protocol_error` behavior;
  during handshake before `ready`: ignored/counted; when not granted:
  rejected/counted).
- Old host + new client: old host ignores the extra `hello.input` field
  (serde ignores unknown fields), returns no `stream_start.input`, and the new
  client stays in input-disabled mode. No input lines are sent, so the old
  host never logs per-event invalid messages.
- New host + old client: no `hello.input`, so no `stream_start.input` and no
  input capture; streaming behavior is identical to M3.
- Malformed/unsupported input lines during streaming never kill the video
  session. (New host also treats unknown client message types during an active
  stream as non-fatal and counts/logs them rate-limited.)
- Future incompatible input changes bump `input.version` (or add a new field),
  not the protocol version. `protocol/README.md` must add the exact schema,
  fields, ranges, defaults, capability negotiation, and compatibility matrix
  above when M4 is approved; both implementations and tests update together.

## 3. Coordinate model

### 3.1 Android → normalized content coordinates

The stream is rendered aspect-fit into the SurfaceView (no video-buffer
scaling; M3 letterboxing applies when the capped stream aspect differs from the
view aspect). Input coordinates are relative to the displayed video content
rectangle, never the raw View or letterbox bars:

```text
scale = min(viewW / streamW, viewH / streamH)
contentW = streamW * scale; contentH = streamH * scale
contentLeft = (viewW - contentW) / 2; contentTop = (viewH - contentH) / 2
nx = (viewX - contentLeft) / contentW
ny = (viewY - contentTop) / contentH
```

- Motion events whose `(viewX, viewY)` is outside the content rectangle
  (letterbox bars) are ignored (counted as `ignored_letterbox`); an active
  contact moving into a bar is clamped to `[0,1]` or sent as `move` clamped at
  the edge (clamped, not cancelled) so drags to the screen edge work.
- `contentLeft/Top/W/H` is recomputed on `stream_start`, `surfaceChanged`, and
  view size/layout changes, and logged when input becomes active.
- Orientation: M3 locks the app to `sensorLandscape`; the system rotates the
  window for reverse landscape and delivers touch coordinates in current view
  coordinates. Since the stream and view are both landscape, x/y map directly
  with no extra rotation. Portrait is unsupported per M3 and does not have an
  M4 mapping.
- Stream geometry (`width x height` from `stream_start`) is the geometry used;
  the host never infer coordinates from the tablet's physical panel mode.

### 3.2 Host mapping to the owned output and pointer/tablet

Host queries the owned `vt-<pid>-<hex>` monitor's logical layout geometry
using the same Hyprland source used for lifecycle (`hyprctl -j monitors` /
Hyprland IPC; fields `name`, `x`, `y`, `width`, `height`, `scale`,
`transform`). M3 creates outputs at `scale=1`, `transform=0`, mode
`WxH@F`; the logical rect is `[x, x+width) × [y, y+height)` in Hyprland's
global layout coordinates (which may be negative and multi-monitor).

Pure mapping functions (unit-tested):

```text
// pointer (global logical coordinates, integer)
gx = clamp(floor(out.x + nx * out.width),  out.x, out.x + out.width  - 1)
gy = clamp(floor(out.y + ny * out.height), out.y, out.y + out.height - 1)

// tablet output-local (if tablet is mapped to the owned output)
tx = clamp(floor(nx * stream.width),  0, stream.width  - 1)
ty = clamp(floor(ny * stream.height), 0, stream.height - 1)
```

- The mapping uses the monitor's **logical** rect (`x,y,width,height`) so it
  remains correct with output scale; M3 owns only unrotated scale-1 outputs.
  If the monitor reports logical size different from stream dimensions or a
  non-zero transform, log `input: geometry mismatch output=...` and use the
  reported logical rect for pointer mapping (the captured image is still the
  whole output). Pen mapping in that case uses the output-local logical rect.
- Geometry is resolved during `prepare_session`/before advertising
  `stream_start.input` (after any output recreation), stored for the session,
  and refreshed on reconnect and on Hyprland monitor change events where
  available. A monitor layout change during an active stream is a known risk
  (§9): the next event batch may use stale geometry until refresh; the refresh
  interval/capability is pinned in implementation notes.
- Letterboxing is handled on Android, so host `(nx, ny)` spans the entire owned
  output, including its edges. The host clamps defensively again.

## 4. Touch mapping to the Hyprland virtual pointer

Touch drives the existing Hyprland cursor/pointer on the owned output; no
touchscreen uinput device is created (avoiding compositor touch gestures and
independent touchscreen calibration).

Backend actions (backend-neutral, produced by the pure router and consumed by
real or fake backends):

1. `pointer_move_absolute(gx, gy)` — move the Hyprland cursor to the global
   logical coordinate. Real backend uses the Hyprland command socket
   (`$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock`, not a
   spawned `hyprctl` per motion) issuing the absolute cursor move dispatcher
   `dispatch hl.dsp.cursor.move({ x = X, y = Y })` (the legacy `dispatch
   movecursor X Y` fails on 0.57.2 with a Lua syntax error). **The command
   socket handles one request per connection** (a second request on the same
   connection raises `BrokenPipeError`), so the backend opens a fresh
   connection per command; "persistent" here means no per-event `hyprctl`
   subprocess, not a long-lived socket. The dispatcher is capability-probed
   (`repl return type(hl.dsp.cursor.move)`) at startup without warping the
   cursor. One request is sent per move, coalescing to the latest position if
   the queue backs up.
2. `pointer_button(button="left", pressed=bool)` — delivered by a host-owned
   uinput virtual mouse (`Virtual Tablet Pointer`; `EV_KEY BTN_LEFT`, `EV_REL`
   axes declared, zero relative motion) because clicking/dragging works
   reliably with the compositor cursor regardless of which output is under it.
3. `modifiers(keys, pressed)` — optional companion uinput virtual keyboard
   (`Virtual Tablet Keyboard`) emitting only Shift/Ctrl/Alt/Meta keys. The
   modifier set sampled on a touch `down` is pressed before `pointer_button
   down` and released after the matching `up`/`cancel`/release-all. Pen
   modifiers are parsed/logged but not injected in M4 baseline.

Touch state machine (deterministic, unit-tested):

- `down` on first active touch contact: move cursor to `(gx,gy)`, wait for the
  IPC acknowledgement, then press left button. (Move before press ensures the
  click lands at the touch location, not the old cursor position.)
- `move` on the primary contact: update cursor position with
  `pointer_move_absolute`; button stays pressed (drag).
- `up`: release left button (and any held modifiers).
- `cancel`, session end, disconnect, stop: release button/modifiers and clear
  all touch state (`release_all`), never leave a stuck button.
- Duplicate `down` for an already-active contact: cancel/release the old
  contact first, then process the new `down`. `move`/`up` for an unknown
  contact: ignore and count as `rejected`.
- Primary-contact policy for multi-touch: the first contact that goes `down`
  when no pointer contact is active becomes the primary and drives the
  pointer. Additional touch contacts are tracked in state (and counted) but do
  not move/click until the primary lifts; the pointer button is released on
  the primary's `up`, and remaining contacts are ignored until all have lifted
  (they never become a ghost drag/click). Future two-finger gesture support
  can use the already-carried contacts without protocol change.
- Touch pressure/tilt do not affect pointer behavior.
- Touch `hover` is invalid/ignored.

If the real pointer backend cannot be created (Hyprland IPC missing or
`movecursor` unsupported), the host logs `input: ... touch=unavailable` and
does not advertise `touch`; pen is unaffected. If only the virtual mouse
device is unavailable, touch is likewise not advertised (pointer cannot click).

## 5. Stylus mapping to a uinput virtual tablet

### 5.1 Device contract

Host creates one ephemeral uinput tablet per host run when pen is granted
(logged name `Virtual Tablet Stylus`, udev name stable for tests; tests should
match prefix/name via sysfs and the host log). Capabilities:

| Axis/key | Range / effect |
|---|---|
| `EV_KEY BTN_TOOL_PEN` | pen in proximity |
| `EV_KEY BTN_TOOL_RUBBER` | eraser in proximity (`tool=eraser`) |
| `EV_KEY BTN_TOUCH` | tip in contact (`down`/`move` true, `up`/`hover` false) |
| `EV_KEY BTN_STYLUS`, `BTN_STYLUS2` | declared for compatibility, not driven by M4 (barrel buttons deferred) |
| `EV_ABS ABS_X`, `ABS_Y` | output-local pixels `0..=mode_w-1`, `0..=mode_h-1` (mapping mode `output`), or layout-span coordinates (fallback mode `layout`, see below) |
| `EV_ABS ABS_PRESSURE` | `0..=8192`; `round(clamp(pressure,0,1) * 8192)` |
| `EV_ABS ABS_TILT_X`, `ABS_TILT_Y` | centidegrees `-9000..=9000`; `round(clamp(tilt_deg,-90,90) * 100)` |
| `EV_ABS ABS_DISTANCE` | `0..=63`; hover sets a small non-zero value (e.g. 10), contact sets `0` |
| `EV_SYN SYN_REPORT` | terminates every event group |
| `INPUT_PROP_DIRECT` | direct-mapped tablet semantics (together with single-touch tablet keys, not `ABS_MT_*`) |

Pressure/tilt mapping preserves 0 and full scale exactly
(`pressure=0.25 → 2048`, `0.5 → 4096`, `1.0 → 8192`; `tilt=-45° → -4500`).
Out-of-range values are clamped; NaN/inf events are rejected earlier.

### 5.2 Event sequences

- Hover (`phase=hover`): `BTN_TOOL_PEN` 1 (first hover), `BTN_TOUCH` 0,
  `ABS_X/Y` target, (`ABS_TILT_X/Y` if changed), `ABS_DISTANCE` 10,
  `ABS_PRESSURE` 0, `SYN_REPORT`.
- Down: `BTN_TOOL_PEN` 1 (if not already), `ABS_X/Y`, `ABS_TILT_X/Y`,
  `ABS_DISTANCE` 0, `ABS_PRESSURE` mapped, `BTN_TOUCH` 1, `SYN_REPORT`
  (ordering: set axes before contact in the same SYN group so apps see the
  correct position/pressure on the first contact sample).
- Move: changed axes (`ABS_X/Y`, pressure, tilt as applicable) + `SYN_REPORT`;
  send pressure even when unchanged if needed by the app? No — send changed
  values plus `ABS_X/Y`; keep a cached last value per axis to avoid redundant
  traffic while always emitting legal transitions.
- Up: `ABS_PRESSURE` 0, `ABS_DISTANCE` 0, `BTN_TOUCH` 0, `SYN_REPORT`, then
  `BTN_TOOL_PEN` 0 (or keep proximity if the next event is hover? Protocol has
  no separate "leave proximity" for pen except `cancel`). Contract: `up` ends
  contact and lifts the tool (`BTN_TOOL_PEN 0`), so a new `hover` re-enters
  proximity. `cancel` always lifts tool/contact and zeroes pressure.
- Eraser: same as pen with `BTN_TOOL_RUBBER` in place of `BTN_TOOL_PEN`; if
  the host advertises `eraser=true`, `tool=eraser` uses that sequence;
  switching tool cancels/lifts the previous tool first.
- Multi-contact is not used for pen/eraser; `contact` must be 0.
- On every session end/disconnect/stop: synthesize release (`BTN_TOUCH` 0,
  pressure 0, tool 0, SYN_REPORT) before any device destruction. On host
  SIGKILL the kernel removes the uinput device, which makes the compositor
  release it; this is verified in acceptance, not assumed silently.

### 5.3 Output mapping mode

Hyprland/libinput maps a uinput tablet to a compositor region; the exact
mechanism/version behavior is an implementation spike item. The host supports
two mapping modes behind the same pure action interface and logs the chosen
mode:

- `output` (preferred): ABS_X/ABS_Y ranges are the negotiated stream pixel
  dimensions and the tablet is associated with the owned `vt-<pid>-<hex>`
  output through Hyprland's runtime device configuration where available, so
  coordinates are output-local and only the virtual tablet output is covered.
- `layout` (fallback when output association is unavailable): ABS ranges span
  the full desktop layout bounding box (`min_x..=max_x` shifted to start at 0,
  same for y), and for normalized `(nx, ny)` the value emitted is
  `(out.x - layout_min_x) + nx*out.width` (and y analog), placing the pen
  exactly over the owned output's region of the full desktop tablet area.

Both formulas are pure, unit-tested functions; the backend logs
`input: pen mapping=<output|layout> rect=<x>,<y>,<w>,<h>` before advertising
pen input. Acceptance requires the stylus to land on the owned output and not
affect the physical monitors regardless of which mode the host chose. No
persistent compositor configuration is modified; if output-associated config is
used it is runtime-only (or removed with the owned output cleanup) and never
touches `DP-2`/`DP-3`/`DP-5`.

## 6. Palm rejection and contact policy

- Android MUST drop `MotionEvent`s/tools classified as palm where the platform
  exposes it (`TOOL_TYPE_PALM`) and drop `ACTION_CANCEL`/`FLAG_CANCELED`
  events (reporting them as `cancel` for active contacts as appropriate). It
  MUST NOT invent finger contacts for non-touch tools.
- Host is authoritative for pen-priority palm rejection, default
  `--palm-rejection pen` with a settling guard `--palm-guard-ms N` (default
  150, allowed `0..=2000`):
  - While a pen/eraser is in range (hover or down) or within the guard window
    after its last `up`/`cancel`, touch `down`/`move` events are suppressed.
    Any active touch contact is cancelled (pointer button released) when pen
    input becomes active. Suppressed touch events are counted in
    `suppressed_touch` and never reach the pointer backend.
  - Pen events are never suppressed by touch.
  - `--palm-rejection off` disables this policy (useful for diagnostics and
    deterministic tests); `--palm-guard-ms 0` is valid for tests.
- Guard timing is measured on the host's receipt monotonic clock and the pure
  router accepts an injected `now` for unit tests.
- Known limitation: true palm detection quality depends on the tablet
  digitizer/driver; host pen-priority is the safety net. No palm-size
  heuristics are required beyond the above in M4.

## 7. Host architecture

### 7.1 Modules

Add an input subsystem under `host/src/input/` (exact file layout is Rust
team's choice) with:

- `protocol`/types: `InputMessage` (serde), tool/phase enums, validation and
  clamping; embedded in `ClientMessage::Input`, `DeviceInfo`/hello
  capabilities, `HostMessage::StreamStart` optional input grant. Protocol types
  stay unit-testable without OS facilities.
- Pure `InputRouter`: consumes validated events + session context (geometry,
  enabled capabilities, palm policy, clock) and produces backend actions;
  tracks per-contact state, primary touch, pen/eraser state, modifiers,
  rejection/suppression counters. No syscalls, ioctls, sockets, or threads.
- Geometry module: pure mapping functions for pointer global coords, tablet
  output-local and layout-span coords, Android content-rect math (mirrored in
  Android unit tests).
- Backend trait: `InputBackend { pointer_move, pointer_button, modifiers,
  tablet_*, release_all }` plus `capabilities()`. Real backends:
  `HyprlandPointerBackend` (persistent IPC + uinput mouse/keyboard) and
  `UinputTabletBackend`; both share a small uinput device helper (libc ioctl
  wrapper or a small evdev/uinput crate approved by the Rust team; dependency
  choice is implementation detail but must not require root or a daemon).
  Fake backend: deterministic JSONL action log for tests (see §7.5).

### 7.2 Threading and backpressure in `server.rs`

The existing reader thread (`client_reader_loop`) sends every JSON line to an
unbounded control channel consumed by the video loop (50 ms poll). Input must
not inherit that latency or flood risk:

- Reader thread classifies each `ClientEvent::Line` (parse once): `input`
  messages are validated/routed to a **bounded input queue** (capacity 256),
  while control messages (`stats`, `request_keyframe`, `bye`, ...) go to the
  existing control channel. A dedicated `vt-input` thread owns the pure router
  and backend, waking immediately on the queue (condvar/channel) — it never
  waits for the video loop's 50 ms tick.
- The video loop is unchanged in its media path; it only continues handling
  control messages/stats and never performs input injection or geometry IPC.
- Queue overflow/coalescing: pending `move`/`hover` events are coalesced per
  `(tool, contact)` to the newest sample; `down`/`up`/`cancel` are never
  coalesced or dropped unless the queue is completely full, in which case
  oldest non-terminal moves are dropped first and `dropped` is incremented.
  A dropped `down` is not applied; subsequent moves/up for that unknown
  contact are ignored/rejected. No unbounded buffering.
- Rate limiting (token bucket 4000/s burst 4000) and malformed-event
  rejection happen before enqueue; both are counted.
- Input latency is measured from reader-thread line receipt (`Instant`) to
  backend action completion, recorded by the input thread, and reported via a
  shared atomic/histogram to the video loop for periodic input stats. Video's
  `capture_to_send` latency path is untouched.
- Session lifecycle integration in `handle_connection`/`stream_frames`:
  start the input pump only when `ready` is received and input was granted;
  on session end/EOF/error/`Bye`/stop, set the pump stop flag, wake/join the
  input thread within a bounded time (≤250 ms target), call `release_all`
  immediately on exit (and once more from backend drop), then continue the
  existing video teardown. No input thread/device outlives its session/host.
- Session context (output geometry, granted tools, palm settings) is computed
  in the controller/session plan and passed to the input pump; it is never
  shared unsafely across sessions.

### 7.3 Startup, device lifecycle, and cleanup

- CLI (accepted by `start`; other commands ignore/reject per normal clap):
  - `--input auto|off` (default `auto`): `auto` enables backends that probe
    successfully; `off` disables all input and omits capability grants.
  - `--input-sink auto|fake` (default `auto`): `fake` uses no `/dev/uinput`
    and no Hyprland pointer/mouse device; applies the same pure router and
    writes actions to `--input-log`. Intended only for deterministic tests and
    diagnostics.
  - `--input-log PATH`: required with `--input-sink fake`; created/truncated
    with mode `0600` at startup and line-flushed. Invalid combinations fail
    before any output/tunnel/ADB side effects.
  - `--palm-rejection pen|off` (default `pen`); `--palm-guard-ms N`
    (default `150`, range `0..=2000`). Invalid values fail startup before side
    effects.
- Startup ordering: validate input flags with the other CLI validation; after
  lock/stale recovery and stats-file preparation, probe/initialize input (if
  `--input auto`). Probe failure logs `input: ... status=unavailable` and
  continues video-only; it never aborts `start` unless the flags themselves are
  invalid. The resulting capabilities feed `ServerConfig` and each
  `stream_start`. Input devices are host-run-scoped, not per-session, so
  reconnects do not leak/recreate devices.
- `state.json`, `vt-host status`, `vt-host stop`: no schema or field changes.
  Ephemeral input devices are not recorded; a crashed host leaves no device
  node behind (kernel removes it on fd close) and the next `start` after stale
  recovery starts clean. `status`/`stop` never touch `/dev/uinput` or Hyprland
  cursor state.
- Host shutdown (SIGINT/SIGTERM/SIGHUP/`stop`): the server exits its loop,
  active session teardown releases all contacts/buttons/modifiers and stops
  the input thread, then the input backend guard releases all + destroys uinput
  devices (`UI_DEV_DESTROY`) and closes Hyprland IPC fds, then the existing M3
  output/tunnel/state cleanup runs. Bounded total cleanup ≤5 s (input portion
  ≤300 ms typical). Order is pinned so no device is destroyed while still
  pressed and no contact is released after the stream dies unnoticed.

### 7.4 Permissions and security

- `/dev/uinput` must be writable by the desktop user. Document and check (not
  modify) in `scripts/setup-host.sh` and README:
  - `uinput` kernel module loaded (e.g. `/etc/modules-load.d/uinput.conf`),
  - udev rule example: `KERNEL=="uinput", SUBSYSTEM=="misc", GROUP="input",
    MODE="0660"`,
  - user in the `input` group (re-login required).
  The host never invokes `sudo` and must not be run as root to access
  `/dev/uinput` (root would break the user's Wayland/Hyprland session access).
- Hyprland IPC socket lives under the user's `$XDG_RUNTIME_DIR`; same-user
  access only, no extra setup. If the host lacks the Hyprland environment or
  socket, touch is unavailable while video capture (already requiring
  Wayland) reports its own error as today.
- Input is a privileged desktop capability: only the single token-authenticated
  loopback connection can send it, only after capability grant + `ready`, and
  with rate/contact limits. `--input off` is a hard off switch. The auth token
  is never logged in stats/actions. No input data is persisted; only counters
  and the fake-sink test log (which contains coordinates, no secrets and is
  0600) are written.
- Fake sink must never open real uinput/Hyprland pointer devices, so automated
  tests and scripted soak runs cannot move/click the operator's real cursor.

### 7.5 Fake sink action log (testability contract)

`--input-sink fake --input-log PATH` writes one JSON object per line
(flushed), for example:

```json
{"seq":1,"session":"1a2b3c4d5e6f7788","action":"pointer_move","x":2500,"y":600}
{"seq":2,"session":"1a2b3c4d5e6f7788","action":"pointer_button","button":"left","pressed":true}
{"seq":3,"session":"1a2b3c4d5e6f7788","action":"modifiers","keys":["shift"],"pressed":true}
{"seq":4,"session":"1a2b3c4d5e6f7788","action":"tablet","tool":"pen","phase":"down","x":960,"y":600,"pressure":4096,"tilt_x":1500,"tilt_y":-800,"mapping":"output"}
{"seq":5,"session":"1a2b3c4d5e6f7788","action":"release_all","reason":"session_end"}
```

Pinned fields: `seq` (monotonic per host run), `session`, `action`; actions
`pointer_move` (`x`,`y`), `pointer_button` (`button`,`pressed`),
`modifiers` (`keys`,`pressed`), `tablet` (`tool`,`phase`,`x`,`y`,`pressure`,
`tilt_x`,`tilt_y`,`mapping`), `release_all` (`reason`). Backend-neutral
capability differences are logged through the `input:` markers below; the fake
sink advertises touch+pen+eraser with `max_contacts=10` (unless `--input off`).

### 7.6 Stable log markers (new; video lines unchanged)

Existing `stream:`/`stream summary:`/`stream_start:` lines keep their M3
fields and format. New input lines:

```text
input: backend touch=hyprland-pointer|unavailable pen=uinput-tablet|unavailable eraser=yes|no max_contacts=10 status=ready|unavailable|disabled reason=<text>
input: session session=<session-id> touch=on|off pen=on|off eraser=on|off max_contacts=<n>
input: pen mapping=<output|layout> rect=<x>,<y>,<w>,<h>
input: released session=<session-id> contacts=<n> reason=<session_end|disconnect|bye|stop|superseded>
input stats: session=<session-id> events=<n> accepted=<n> rejected=<n> dropped=<n> suppressed_touch=<n> input_latency_avg_ms=<x> input_latency_max_ms=<y>
input summary: session=<session-id> events=<n> accepted=<n> rejected=<n> dropped=<n> suppressed_touch=<n> input_latency_avg_ms=<x> input_latency_max_ms=<y>
```

- `input: backend` printed once at startup/relevant session setup;
  `input: session` printed for each session when input is granted (before
  frames start, after `stream_start` is sent); `input stats` at every M3 stats
  interval while input is granted (even if zero events) and at session end
  final summary. Units: latency avg/max in milliseconds over interval/session
  (receive→action complete); counters are integers.
- `input: rejected`/reason details are rate-limited, optional diagnostic
  lines; counts are authoritative in `input stats`/`summary`.
- Fake sink logs only actions to `--input-log`; it does not alter these text
  markers.

## 8. Android architecture: capture separated from video/decoder

New package/classes under `android/app/src/main/java/dev/virtualtablet/input/`
(names implementation detail; behavior pinned):

- `InputCapture`/`InputController` (owned by `MainActivity`, independent of
  `StreamSession`'s decoder): attaches an `OnTouchListener`/custom view to the
  video view, derives the content rectangle from the last granted
  `stream_start` geometry and current view dimensions, maps `MotionEvent`s to
  input events, and never touches MediaCodec, the frame queue, or the decoder
  loop.
- `InputSender` (dedicated thread + bounded queue): owns serialization and
  socket writes for input. It shares the active connection's output stream/lock
  with `StreamSession`'s JSON control writes (`hello`, `ready`, `stats`,
  `request_keyframe`) so lines cannot interleave; it writes from its own thread
  so neither the UI thread nor the decoder/reader thread blocks on the socket.
  It uses the existing `TCP_NODELAY` socket. Queue capacity ~256 events; moves
  are coalesced per contact, control/input events are never written while
  disconnected. On reconnect the queue is cleared and capture waits for fresh
  `stream_start.input` plus content rect before sending.
- StreamSession changes are minimal: parse optional `input` in `stream_start`
  and expose granted capabilities/content geometry via the listener/callback;
  add optional `input` to `buildHello()` from a fixed client capability request
  (`version=1, touch=true, pen=true, max_contacts=10`); expose a thread-safe
  connection writer handle to the input sender; clear/cancel input state on
  connection end. Decoder logic, frame queue capacity, keyframe logic, stats,
  and video framing remain untouched.

Capture details:

- Pointer/tool classification per `pointerIndex` via
  `event.getToolType(i)`: `TOOL_TYPE_STYLUS → pen`, `TOOL_TYPE_ERASER →
  eraser`, `TOOL_TYPE_FINGER → touch`; mouse/unknown tools ignored. Pointer ids
  map to stable dense contact ids `0..max_contacts-1` for touch; pen/eraser use
  contact `0`. Historical samples (`getHistoricalEventTime`/`...X/Y/Pressure/
  Tilt/Orientation`) are emitted as additional `move` events with their sample
  timestamps, capped to e.g. 16 per MotionEvent.
- Pressure: `clamp(event.getPressure(i), 0, 1)`. Tilt: from `AXIS_TILT`
  (radians) and `AXIS_ORIENTATION` (radians); degrees from screen normal, with
  `tilt_x = deg * sin(orientation)` and `tilt_y = -deg * cos(orientation)`
  (orientation 0 points toward the top of the screen, π/2 right, π down), then
  clamp to `[-90, 90]`; if orientation is unavailable use 0 and tilt_x=0.
  Values/constants are isolated in a pure `InputMapper` with JVM unit tests and
  can be sign-calibrated during device acceptance without protocol change
  (document any correction).
- Modifiers: `event.getMetaState()` masks (`META_SHIFT_ON`, `META_CTRL_ON`,
  `META_ALT_ON`, `META_META_ON`) → allowed strings; sampled per event and sent
  in the message.
- Phases: `ACTION_DOWN`/`POINTER_DOWN` → `down` for new pointer;
  `ACTION_MOVE` → `move` per active pointer; `ACTION_UP`/`POINTER_UP` → `up`
  for lifted pointer; `ACTION_CANCEL`/focus loss/window pause/surface destroy
  → `cancel` for all active contacts. Stylus `ACTION_HOVER_ENTER/MOVE` →
  `hover`; `ACTION_HOVER_EXIT` → `cancel`.
- `requestUnbufferedDispatch` on touch/stylus down for lower-latency dispatch;
  stats overlay and any UI chrome are non-touchable so they never steal input.
- System edge gestures/3-button navigation may still intercept swipes from
  screen edges; document as platform limitation (immersive sticky mode hides
  bars, edges remain a caveat).
- Input is enabled only while `session != null`, stream active, input granted,
  content rect valid, and `resumed`; otherwise `InputCapture` rejects/cancels.
  `onPause`/`onStop`/`surfaceDestroyed` cancel active contacts; host also
  releases on socket EOF. Reconnect resumes capture only after the new
  `stream_start.input`.
- Android logging (tag `VTInput`, concise): enable/disable with reason and
  granted tools/max_contacts/content rect; content-rect changes; cancel/release
  summaries; periodic no-spam counters (at most one summary per stats interval
  or reconnect), errors. Never log per-move at info level. No change to existing
  `VTMain`/`VTSession` markers used by M3 verification.

## 9. Risks, fallbacks, and implementation prerequisites

| Risk | Mitigation / fallback |
|---|---|
| Hyprland version/IPC syntax differs (`hl.dsp.cursor.move` dispatcher, Lua eval, output-associated tablet mapping). | Implemented spike on Hyprland 0.57.2: `dispatch hl.dsp.cursor.move({ x=…, y=… })` is the correct dispatcher (legacy `movecursor` fails); command socket is one-request-per-connection, so the backend opens a fresh connection per command (no `hyprctl` subprocess). Dispatcher is capability-probed at startup. If absolute cursor dispatch proves unreliable at runtime, fall back to uinput relative mouse with cursor-position closed loop; otherwise disable touch only and advertise `touch=false`. Pen backend can still run independently. |
| `/dev/uinput` missing/unwritable or `uinput` module not loaded. | Host logs `input: ... status=unavailable reason=...`, advertises no pen (and no touch if virtual mouse cannot be created), video continues unchanged. `setup-host.sh`/README document udev rule/module/group; tests use fake sink so CI never needs `/dev/uinput`. |
| libinput/Hyprland tablet mapping covers wrong monitor or all monitors. | Two-mode pure mapping (`output` preferred, `layout` fallback) logged before grant; refresh geometry per session; acceptance requires pen to affect only owned output. If neither mapping is reliable on 0.57.2, pen is disabled rather than injecting wrong-monitor strokes; document limitation. |
| Monitor layout/geometry changes mid-stream (new monitor, output move). | Geometry resolved at `prepare_session` after any output recreation; refresh on monitor-change events or a bounded poll; stale geometry only misplaces input until refresh, never affects video. Document mid-stream layout change limitation if refresh is unavailable. |
| Input queue/backpressure or event flood delays video. | Separate input thread + bounded queue + coalescing/rate-limit; video loop touches neither input injection nor geometry IPC; tests measure video fps/drops while flooding input. Worst case drops counted input, video unaffected. |
| Stuck button/pen after crash, disconnect, or cancel. | `release_all` on session end/disconnect/stop; release-before-destroy; kernel removes uinput devices on SIGKILL; certified by cleanup acceptance checks including SIGKILL. |
| Android touch interception / coordinate mismatch (letterbox, reverse landscape, edge gestures). | Content-rect math and orientation documented/tested; overlay non-touchable; clamp edges; document system-gesture edge limitation. |
| Palm/touch conflicts while drawing. | Android drops known palm types; host pen-priority suppression with guard plus `--palm-rejection off` fallback; limit is digitizer-dependent, documented. |
| Protocol/driver compatibility (old host/client, malformed input). | Capability gate prevents new client sending input to old host; old client/new host unaffected; malformed input non-fatal and counted; no video framing change. |
| Extra latency from IPC + uinput + USB. | Measure host receive→inject latency in stats; coalesce to latest move; no 50 ms video-loop dependency; accept/report measured latency honestly against targets in `m4-plan.md`. |
| Security surface: authenticated tablet can control laptop pointer. | Loopback + per-run token auth; input only after auth+grant+ready; rate/contact limits; `--input off`; fake sink for automation; no root; tokens never logged. |
| M4 contract churn in protocol/README and implementation files. | This document is design only; orchestrator approval and `protocol/README.md` update precede implementation; both host and Android tests pin the schema and compatibility matrix. |

Implementation prerequisites (to resolve before freezing M4):

1. Orchestrator approval of exact JSON schema/capability fields and
   `protocol/README.md` update.
2. Hyprland 0.57.2 spike: exact persistent-IPC cursor move command and tablet
   output-association capability/mapping behavior; record results in an
   implementation note or M4 findings doc.
3. Rust/Android agreement on the pure router/action interface and fake-sink
   JSONL schema for tests.
4. Pinned `--input*` CLI flags and log markers above, plus README/setup-host
   `/dev/uinput` documentation.
5. M4 acceptance plan (`docs/verification/m4-plan.md`) and any verification
   script skeleton prepared independently; no production code changed by
   verification.
