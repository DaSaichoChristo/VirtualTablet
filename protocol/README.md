# Virtual Tablet wire protocol — version 1

Status: implemented by `host/` (Rust) and `android/` (Kotlin). M3 adds optional
`hello.device` capability fields; M4 adds touch/stylus input (new client → host
`input` messages plus two optional capability objects) — both without changing
protocol version 1 or any host → tablet framing. Host negotiation/output/color/
stats contracts are pinned in `docs/m3-architecture.md`; input contract in
`docs/m4-architecture.md`.

Version 1 carries a single H.264 video stream (no audio) from host to tablet and a
small set of JSON control messages in both directions, plus (M4) touch/stylus
input from tablet to host. Input is additive and never alters video framing.

## Transport and security

- One TCP connection per session.
- The host listens on `127.0.0.1` only; it is never bound to a LAN interface.
- The tablet reaches it through `adb reverse tcp:PORT tcp:PORT`, i.e. over USB.
- The first client message (`hello`) must carry the random per-session `token`
  printed/created by the host. A missing or wrong token gets a fatal
  `auth_failed` error and the connection is closed.
- The host accepts one authenticated tablet session at a time.

## Framing

The two directions use different, deliberately simple framings.

### Host → tablet: binary frames

Every message is a 16-byte little-endian header followed by `length` payload bytes:

| Offset | Size | Field | Notes |
|---:|---:|---|---|
| 0 | 1 | `msg_type` | see table below; `0` is invalid |
| 1 | 1 | `flags` | type-specific; bit 0 = keyframe for `MSG_FRAME` |
| 2 | 2 | `reserved` | must be `0`; receiver rejects non-zero |
| 4 | 4 | `length` | payload bytes, at most 16 MiB |
| 8 | 8 | `pts_us` | presentation timestamp, microseconds; `0` for config/control |
| 16 | `length` | payload | |

`msg_type` values:

| Value | Name | Payload |
|---:|---|---|
| 1 | `MSG_SPS` | H.264 SPS NAL unit, without Annex B start code |
| 2 | `MSG_PPS` | H.264 PPS NAL unit, without Annex B start code |
| 3 | `MSG_FRAME` | one complete H.264 access unit (Annex B, 4-byte start codes) |
| 16 | `MSG_JSON` | UTF-8 JSON control message (`stream_start`, `error`, `info`) |

`MSG_SPS` and `MSG_PPS` are sent once per connection, after the client's `ready`
and before the first `MSG_FRAME`. An access unit (`MSG_FRAME`) contains all NAL
units of one frame including the AUD, but parameter sets are stripped because
they were already delivered separately. Every keyframe is self-contained from the
decoder's point of view once SPS/PPS are configured, and the first access unit is
always a keyframe (IDR).

JSON control messages from host to tablet (inside `MSG_JSON`):

```json
{"type":"stream_start","protocol":1,"session_id":"<hex>","codec":"h264",
 "profile":"main","width":1920,"height":1200,"fps":60,"bitrate":12000000,
 "gop_frames":60,
 "color":{"primaries":"bt709","transfer":"bt709","matrix":"bt709","range":"tv"},
 "source":"hyprland/vt-12345-1a2b3c4d"}
```

```json
{"type":"error","code":"auth_failed","message":"authentication failed","fatal":true}
```

```json
{"type":"info","message":"..."}
```

`fatal` defaults to `false` if omitted. `error` closes the connection; when
`fatal` is true the client stops retrying and shows the reason. Mode negotiation
failures use `code="mode_unavailable"`, `fatal=true`. The stream is always
H.264 Main with BT.709 limited-range (`tv`) VUI metadata; `stream_start.width`,
`height`, `fps` always equal the negotiated/configured virtual output and host
encoder geometry.

### Tablet → host: newline-delimited JSON

Each client message is one UTF-8 JSON object followed by `\n`, at most 16 KiB.

```json
{"type":"hello","protocol":1,"token":"<hex>",
 "device":{"manufacturer":"XP-Pen","model":"MNP1095","android_release":"14",
           "sdk":34,"display_width":1200,"display_height":1920,"refresh_hz":90.0,
           "display_mode_width":1920,"display_mode_height":1200,
           "supported_refresh_rates":[60.0,90.0],
           "preferred_refresh_rate":60.0},
 "codecs":["h264"]}
{"type":"ready"}
{"type":"request_keyframe"}
{"type":"stats","shown_fps":59.9,"decode_avg_ms":21.0,"decode_max_ms":27.0,
 "frames_received":1200,"frames_rendered":1200,"frames_dropped":0,
 "codec":"c2.mtk.avc.decoder"}
{"type":"bye"}
```

All fields of `device` and `codecs` are optional/defaulted so older or minimal
clients still parse. `display_width`/`display_height` are app-window metrics and
are not used by the host for stream dimensions. The M3 optional physical-panel
fields sent by Android are:

| Field | Type | Semantics |
|---|---|---|
| `display_mode_width`, `display_mode_height` | integer | Physical panel mode dimensions canonicalized to **landscape**: `max(w,h) x min(w,h)`. Valid when both are even, width `64..=7680`, height `64..=4320`. Missing/0/odd/out-of-range means unknown. Android reports its largest-area supported `Display.Mode`'s `physicalWidth`/`physicalHeight` canonicalized this way (falling back to real display size), so rotation never produces a portrait stream. |
| `supported_refresh_rates` | number[] | Positive finite panel refresh rates from `Display.supportedModes`, sorted and deduplicated by Android. Host rounds each valid rate to integer Hz in `1..=120`, deduplicates/sorts, and ignores invalid entries. Missing/empty/invalid list is allowed. |
| `preferred_refresh_rate` | number | Client-preferred stream refresh rate (>0; rounded to integer Hz in `1..=120`). Android sends 60 when 60 Hz is advertised, otherwise the advertised rate closest to 60. Missing/invalid is allowed. |

Defaults preserve old-client behavior. Host negotiation (after an authenticated
`hello`, before `stream_start`; full rules in `docs/m3-architecture.md`):

- Canonicalize tablet physical dimensions to landscape; invalid/missing mode is
  unknown.
- `--mode fixed` uses exact `--width/--height/--fps` and overrides auto/native.
  `--mode native` requires a valid tablet physical mode (else fatal
  `mode_unavailable`). `--mode auto` (default since M3) uses the native mode
  when valid, otherwise falls back to `1920x1200@60`.
- `--max-width`/`--max-height` cap auto/native dimensions without upscaling.
- Choose the supported refresh rate closest to `--target-fps` (default 60);
  ties prefer 60 Hz, then `preferred_refresh_rate`, then the lower rate. An
  empty/invalid supported list falls back to current `refresh_hz`, then
  `preferred_refresh_rate`, then `target_fps`.

## Handshake sequence

1. Host listens and waits for a TCP connection. A live host has a provisional
   output and state before the first hello (`status` shows its provisional
   mode); a test-pattern host has no output.
2. Tablet connects, sends `hello` (protocol 1 + token + optional device
   capabilities) within 15 s.
3. Host validates protocol version and token.
   - Unknown protocol → `error` with `code="protocol_mismatch"`, `fatal=true`.
   - Unknown token → `error` with `code="auth_failed"`, `fatal=true`.
4. Host logs the reported capabilities (`tablet ready:`) and negotiates the
   stream mode from the optional fields **after** the authenticated `hello` and
   **before** `stream_start`, logging `negotiation:`. If the negotiated mode
   differs from the current output (or no output is created/ready), the host
   removes the exact old owned output and creates/configures a new owned
   `vt-<pid>-<hex>` output only between sessions (never during an active
   stream), logging `cleanup: removing output <old>` and `output recreated:
   ...`. A negotiation/recreation failure sends fatal `mode_unavailable` and
   ends that connection.
5. Host replies with `stream_start` (`MSG_JSON`). `width`/`height`/`fps` equal
   the negotiated mode, the configured output, the encoder geometry, and the
   stats file; `color` is `primaries=bt709`, `transfer=bt709`, `matrix=bt709`,
   `range=tv`.
6. Tablet validates the stream description and replies `ready` within 10 s.
7. Host starts the encoder and sends `MSG_SPS`, `MSG_PPS`, then `MSG_FRAMES`.
8. Either side may close the connection at any time. A new connection may carry
   a new session token only if the host was started again; within one host run
   the token is constant, so the tablet's reconnect loop works with the same
   intent extras. A reconnect reporting the same physical mode reuses the
   existing output; a different reported mode is negotiated again between
   sessions.

## Timestamps and pacing

- `pts_us` for the synthetic test source is `frame_index * 1_000_000 / fps`, so
  it is a frame ordinal in microseconds. Live capture uses the host capture
  clock (microseconds since capture epoch).
- The tablet uses its own arrival time (not `pts_us`) as the MediaCodec
  presentation timestamp, so decoder latency stats measure time from socket
  receipt to dequeued output. Host-side `pts_us` is kept for debugging.

## Loss, stalls and keyframes

- The tablet reader thread parses frames into a bounded queue of 8 frames.
- If the queue is full, the reader clears it, increments the dropped counter,
  discards all non-keyframes, and waits for the next keyframe. It sends
  `request_keyframe` at most once per second while waiting.
- The host counts keyframe requests. In v1 the FFmpeg CLI encoder cannot force
  an IDR on demand; the next IDR arrives within one GOP (60 frames / 1 s by
  default), which bounds recovery time without changing the encoder settings.
- TCP backpressure is bounded on the host by the encoder's stdout pipe: if the
  tablet cannot keep up, FFmpeg blocks briefly and drops real-time pacing rather
  than buffering an unbounded latency queue.

## Reconnect

- The tablet reconnects after any non-fatal error (host restarted, cable
  unplugged/plugged, app brought back), retrying with backoff from 400 ms up to
  2 s while keeping the Surface alive.
- Each reconnect starts from scratch: hello, negotiation, stream_start, ready,
  SPS/PPS, IDR. The decoder is stopped/released and recreated per connection.
- Fatal protocol/auth/mode/decoder-configuration errors stop the retry loop and
  are shown on screen; `vt-host start` force-stops/relaunches the app with the
  new port/token after a host restart.

## Input (M4, additive)

M4 adds touch and stylus input as new client → host JSON messages plus two
optional capability objects. Protocol version stays `1`; host → tablet framing,
message types, SPS/PPS/frame ordering, and the handshake order are unchanged.
The full backend/coordinate/lifecycle contract is `docs/m4-architecture.md`.

### Capability negotiation

`hello` adds one optional top-level `input` object (client request):

```json
{"type":"hello","protocol":1,"token":"<hex>","device":{...},"codecs":["h264"],
 "input":{"version":1,"touch":true,"pen":true,"max_contacts":10}}
```

`stream_start` adds one optional top-level `input` object only when the client
requested input and the host grants it:

```json
{"type":"stream_start", "...existing fields unchanged...",
 "input":{"version":1,"touch":true,"pen":true,"eraser":true,
          "max_contacts":10,"coordinate_space":"video_content"}}
```

Rules:

- `hello.input` is optional. `version` must be `1`; missing/invalid/wrong
  version means the host treats input as unsupported for that session.
  `touch`/`pen` are booleans; `max_contacts` is clamped to `1..=10`.
- The host grants the intersection of the client request and its available
  backends, and omits `stream_start.input` entirely only when no capability
  (touch, pen, eraser, or keyboard) is granted (or with `--input off`).
  `coordinate_space` is always `"video_content"` in input version 1.
- The client MUST NOT send any `input` message unless a compatible
  `stream_start.input` was received with that specific tool enabled.
- Old host + new client: the extra `hello.input` is ignored (serde ignores
  unknown fields), no `stream_start.input` is sent, and the client stays in
  input-disabled mode. New host + old client: no `hello.input`, so no grant and
  behavior identical to M3.

### `input` message (tablet → host)

Sent only after token auth succeeds, this session was granted input, and `ready`
was received. One UTF-8 JSON object per line, within the existing 16 KiB
client-line limit.

```json
{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5123,"y":0.4987,
 "pressure":1.0,"tilt_x":0.0,"tilt_y":0.0,"timestamp_us":123456789,"modifiers":[]}
```

| Field | Type | Required/default | Semantics |
|---|---|---|---|
| `type` | string | required | `"input"` |
| `tool` | string | required | `"touch"`, `"pen"`, or `"eraser"` |
| `phase` | string | required | `"hover"`, `"down"`, `"move"`, `"up"`, or `"cancel"` |
| `contact` | integer | required | `0..=max_contacts-1`; pen/eraser always `0` (separate namespace from touch) |
| `x` | number | required | normalized `0.0..=1.0` within the displayed video content rectangle |
| `y` | number | required | normalized `0.0..=1.0`, origin top-left |
| `pressure` | number | default `0.0` | `0.0..=1.0`; ignored for touch, mapped to tablet pressure for pen/eraser |
| `tilt_x` | number | default `0.0` | degrees `-90..=90`, positive toward screen right |
| `tilt_y` | number | default `0.0` | degrees `-90..=90`, positive toward screen bottom |
| `timestamp_us` | integer | default `0` | client monotonic microseconds (diagnostics only) |
| `modifiers` | string[] | default `[]` | subset of `"shift"`, `"ctrl"`, `"alt"`, `"meta"` |

- Coordinates are relative to the **displayed video content rectangle**
  (aspect-fit), never the raw View or letterbox bars.
- Touch phases: `down` (first contact), `move`, `up`, `cancel`; `hover` is not
  sent for touch. Pen/eraser add `hover` (in proximity, `pressure=0`).
- `cancel` always means "release this contact/tool and discard active gesture
  state" and is always safe to send at any point.
- Malformed events (missing required fields, wrong types, non-finite values,
  unknown `tool`/`phase`, `contact >= max_contacts`) are dropped and counted,
  never fatal; input never closes the video session.

## Keyboard (M5, additive)

M5 adds a `key` client → host JSON message for keyboard input. Same rules as
`input`: only after token auth + grant + `ready`, UTF-8 JSON per line, ≤16 KiB.

Capability: `hello.input` adds optional `"keyboard":true`; `stream_start.input`
adds `"keyboard":true` whenever keyboard is granted. The host MUST emit the
`stream_start.input` object with `"keyboard":true` even when touch and pen are
both unavailable (keyboard-only grant: `touch`/`pen`/`eraser` are `false`).
The whole `input` object is omitted only when no capability (touch, pen, eraser,
or keyboard) is granted, e.g. `--input off` or all backends
unavailable/forced-off. A client MUST NOT send `key` unless
`stream_start.input.keyboard` is true.

```json
{"type":"key","keycode":30,"phase":"down","modifiers":["shift"],"timestamp_us":123456}
{"type":"key","keycode":30,"phase":"up","modifiers":[],"timestamp_us":123556}
```

| Field | Type | Required/default | Semantics |
|---|---|---|---|
| `type` | string | required | `"key"` |
| `keycode` | integer | required | Linux evdev keycode (`KEY_A`=30, `KEY_ENTER`=28, `KEY_LEFTSHIFT`=42, …); Android translates its `KeyEvent` keycode |
| `phase` | string | required | `"down"`, `"up"`, or `"repeat"` |
| `modifiers` | string[] | default `[]` | subset of `shift`/`ctrl`/`alt`/`meta` |
| `timestamp_us` | integer | default `0` | client monotonic microseconds (diagnostics) |

- `keycode` must be a valid evdev keycode (`0..=0x2ff`, excluding reserved);
  invalid → dropped + counted, never fatal.
- Two-finger gestures (scroll/pinch) use the existing multi-touch `input`
  messages (`contact` 0 and 1); no new message type for gestures.

## Explicit non-goals for v1 framing

- No audio, clipboard, mirror mode, HDR, or DRM handling.
- No UDP/FEC or retransmission; TCP over USB is reliable and ordered.
- No acknowledgement of individual frames; keyframe requests are advisory.
- M4 added pointer/tablet input; M5 adds hardware-keyboard (`key`) and
  two-finger scroll gestures (host-interpreted from multi-touch `input`). Still
  out of scope: soft keyboard/IME, pinch/zoom, generic gestures/shortcuts, and
  audio/clipboard/mirror/HDR/DRM. None of this alters host → tablet video
  framing or decoder queues.
