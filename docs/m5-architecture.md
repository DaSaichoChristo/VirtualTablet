# M5 — Real input completion: keyboard + two-finger gestures + real touch/pen

_Status: design brief for the Rust and Android teams. Orchestrator owns this file._
_Base: `docs/m4-architecture.md` (input contract) and `protocol/README.md` §"Input (M4, additive)"._

M5 completes the input story on top of M4's fake-sink-verified input subsystem:

1. **Keyboard** (new): tablet → host key events via a uinput virtual keyboard.
2. **Two-finger gestures** (new): scroll (and pinch) interpreted host-side from
   the existing multi-touch `input` messages — no protocol change.
3. **Real touch/pen** (verification only): exercise M4's real backends once
   `/dev/uinput` is writable. No new code.

Version bump `0.5.0-m5` (host `Cargo.toml`, `--version`, banner; Android
`versionName=0.5.0-m5`, `versionCode=5`). Protocol version stays `1`.

## 1. Protocol: `key` message (tablet → host, additive)

One new client → host JSON message. Sent only after auth + grant + `ready`, same
as `input`. UTF-8 JSON per line, ≤16 KiB.

```json
{"type":"key","keycode":30,"phase":"down","modifiers":["shift"],"timestamp_us":123456}
{"type":"key","keycode":30,"phase":"up","modifiers":[],"timestamp_us":123556}
```

| Field | Type | Required/default | Semantics |
|---|---|---|---|
| `type` | string | required | `"key"` |
| `keycode` | integer | required | **Linux evdev keycode** (`KEY_A`=30, `KEY_ENTER`=28, `KEY_LEFTSHIFT`=42, …). Android translates its `KeyEvent` keycode to this. |
| `phase` | string | required | `"down"`, `"up"`, or `"repeat"` |
| `modifiers` | string[] | default `[]` | active meta keys sampled with the event: subset of `shift`/`ctrl`/`alt`/`meta` |
| `timestamp_us` | integer | default `0` | client monotonic microseconds (diagnostics) |

- Capability: `hello.input` gains `"keyboard":true`; `stream_start.input` gains
  `"keyboard":true` when granted (the uinput keyboard backend is available and
  `--input` is not `off`). Old host ignores `keyboard` (no grant); old client
  never sends `key`. A client MUST NOT send `key` unless `stream_start.input.keyboard`
  is true.
- Validation: `keycode` must be a valid evdev keycode (`0..=0x2ff`, excluding
  reserved); invalid → dropped + counted, never fatal. `repeat` may be coalesced
  on Android (key-repeat is best-effort).
- Malformed/ungranted `key` never closes the video session.

## 2. Host: uinput keyboard + gesture routing

### 2.1 Keyboard backend (`UinputKeyboardBackend`)
- One ephemeral uinput keyboard per host run (name `Virtual Tablet Keyboard`),
  created when `keyboard` is granted. Same lifecycle/cleanup rules as the M4
  stylus/mouse devices (`release_all` on session end/disconnect/stop; kernel
  removes device on SIGKILL).
- Inject: apply modifier deltas (press/release Shift/Ctrl/Alt/Meta as their own
  `EV_KEY` codes), then `EV_KEY <keycode> <1|0>` + `SYN_REPORT`. Release order is
  reverse of press order.
- Reuse M4's existing uinput helper; do not create a second keyboard device
  (extend the M4 "companion keyboard" to the full key map instead of a
  duplicate).

### 2.2 Gesture interpretation (pure `InputRouter`, no new device)
- The router already tracks per-contact state. Extend the **primary-contact
  policy** to a **gesture policy**:
  - 1 contact → pointer move/click (unchanged M4 behavior).
  - 2 contacts → **two-finger scroll**: emit `scroll(dx,dy)` actions from the
    centroid/relative movement of the two contacts (vertical → `REL_WHEEL`,
    horizontal → `REL_HWHEEL` on the existing uinput mouse). No pointer button,
    no click.
  - 2 contacts with divergent motion → **pinch** (optional): emit `Ctrl`+`scroll`
    (or Hyprland zoom) as a best-effort `zoom(scale)` action; if unreliable,
    document and skip — scroll is the M5 requirement, pinch is optional.
- Gesture actions go through the same `InputBackend` trait (fake sink logs
  `scroll`/`zoom` actions deterministically). Thresholds/deadzones are pure,
  unit-testable constants (`--scroll-threshold-px` default 4, overridable).
- Palm rejection: the existing pen-priority guard applies; two-finger scroll is
  suppressed while pen is in range.

## 3. Android: keyboard capture + multi-touch

- **Hardware keyboard** (BT/USB attached to the tablet): `MainActivity` /
  `InputController` overrides `dispatchKeyEvent` (or an `OnKeyListener`), maps
  `KeyEvent.getKeyCode()` → Linux evdev keycode via a pure `KeyMapper`
  (JVM-testable), samples `getMetaState()` → modifiers, and enqueues `key`
  messages through the existing `InputSender`.
- **Soft keyboard / IME** is **deferred** (note as M6 follow-up); M5 ships
  hardware-keyboard capture plus the host path that both would share.
- Multi-touch: M4 already sends per-contact `input` messages; M5 only needs the
  two-finger gesture cases to be exercised. No Android protocol change for
  gestures (the host interprets).
- Add JVM unit tests for `KeyMapper` (Android keycode → evdev) and tilt/content
  rect math reuse.

## 4. Real touch/pen verification (no code)

Once `/dev/uinput` is writable, Verification runs the deferred M4 `touch`/`pen`
modes plus the new `keyboard` and `gesture` modes against the real device
(operator-assisted on a scratch workspace). This is the gate for M5.

## 5. CLI / flags

- Reuse M4 flags. Add `--scroll-threshold-px N` (default 4). `--input off`
  disables keyboard + gestures too. `--force-no-input` gains `keyboard` (and the
  `all` value) so capability fallback stays testable without real devices.

## 6. Log markers / stats

- Extend `input:` markers with `keyboard=on|off|unavailable` and
  `gesture=scroll|off`.
- `input stats`/`input summary` gain `keys=<n>` and `scroll_events=<n>` counters.

## 7. Acceptance (summary; full plan by Verification)

- Fake-sink: keyboard down/up → `key` actions; two-finger → `scroll` actions;
  capability matrix (keyboard grant/off/force-no-input); release_all clears
  keys/buttons/scroll state.
- Real device (post-/dev/uinput): tap/drag, stylus pressure/tilt, hardware
  keyboard typing, two-finger scroll, palm rejection, SIGKILL teardown, no stuck
  keys/buttons.

## Team ownership

- Rust team: `key` protocol, uinput keyboard backend, gesture router, CLI, tests.
- Android team: `KeyMapper`, hardware-keyboard capture, `InputSender` key path,
  JVM tests.
- Verification team: M5 plan/script; real-device acceptance after /dev/uinput.
- Orchestrator: this brief, `protocol/README.md` update, integration.
