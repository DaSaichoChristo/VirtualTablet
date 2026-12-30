# M5 independent acceptance plan — keyboard + two-finger gestures (device-free fake-sink gate)

_Owner: Verification team. Status: plan implemented and executed for the
device-free M5 acceptance; real-device checks remain PENDING pending
`/dev/uinput` and operator access (see `docs/verification/m5-report.md`)._

References: `docs/m5-architecture.md`, `docs/m4-architecture.md` §2/§7,
`protocol/README.md` §"Input (M4, additive)" and §"Keyboard (M5, additive)",
`docs/verification/m4-plan.md`, `docs/verification/m4-report.md`.

## 1. Purpose and scope

Independently verify the M5 additions on top of M4 input without touching the
video framing/decoder path:

1. **Keyboard protocol (`key`)**: `hello.input.keyboard` request,
   `stream_start.input.keyboard` grant, `key` message validation (`keycode`,
   `phase` down/up/repeat, `modifiers`, `timestamp_us`), and non-fatal
   malformed/grant-mismatched handling.
2. **Fake-sink keyboard actions**: deterministic JSONL
   `{"action":"key","keycode":…,"phase":…,"modifiers":[…]}` records for
   down/up/repeat, canonical modifier order, invalid-key rejection, and
   `release_all` clearing held keys/buttons/scroll state.
3. **Two-finger scroll gestures**: host-side interpretation of existing
   multi-touch `input` messages; one contact stays pointer; two contacts emit
   signed `{"action":"scroll","dx":…,"dy":…}` with configured threshold/
   deadzone; pointer button released, no click; palm guard suppresses scroll
   while pen is in range/guard window.
4. **Capability fallback**: keyboard granted only when requested and
   available; keyboard-only grant still emits `stream_start.input` even when
   touch is unavailable; `--input off` omits grant; `--force-no-input
   keyboard|all` hides/omits keyboard while video still streams; old client
   (no `hello.input`) receives no keyboard grant.
5. **Log markers/counters/security**: `input:` markers carry `keyboard=`/
   `gesture=`; `input stats:`/`input summary:` carry `keys=`/`scroll_events=`;
   fake-sink logs are mode `0600`, schema-valid, and contain no secrets/tokens.
6. **Concurrency**: flood keys + touch/pen input + two-finger scroll while
   streaming video; video fps/drops stay within baseline tolerance; `keys` and
   `scroll_events` counters agree with emitted `key`/`scroll` actions.

Out of scope for this device-free pass: soft keyboard/IME, pinch/zoom,
generic shortcuts, hardware device behavior, real cursor/Hyprland injection,
and real `/dev/uinput` lifecycle. Those are explicitly PENDING in the report.

## 2. Safety invariants (non-negotiable)

1. Automated modes run only `vt-host start --source test-pattern --no-adb
   --input-sink fake --input-log <run>/<name>.actions.jsonl`. No `auto` sink
   path exists in the acceptance harness.
2. No `adb`, tablet, `sudo`, real cursor movement, `/dev/uinput` or `/dev/input`
   open, or real desktop input injection is performed. Fake `adb`/`hyprctl`
   shims are passed to the host and asserted to be invoked zero times where
   checked.
3. Only helper-spawned host processes are signalled. Pre-existing unrelated
   `vt-host`/`ffmpeg` processes from other worktrees/runtime dirs are recorded
   as WARN and never killed; a process referencing the run's exact runtime dir
   fails preflight.
4. Monitors, cursor position, input-device snapshots (`/dev/uinput`,
   `/dev/input`, `/sys/class/input`), state cleanup, status stopped, and
   leftover-process snapshots are compared before/after each mode. Protected
   outputs (`DP-2`, `DP-3`, `DP-5`) and reverse mappings are never modified;
   host-only `--no-adb` runs record reverse-mapping checks as WARN (no adb).
5. `--input-log` files are created/truncated `0600`; validators check mode,
   JSONL schema, monotonic `seq`, matching `session` IDs, and absence of
   tokens/secrets/32-hex strings.
6. No source/build files are modified by Verification. Verification owns only
   `docs/verification/**` and `scripts/verify/**` (plus build/test/run outputs
   outside tracked sources).

## 3. Entry criteria and frozen artifacts

- Host builds with `cargo build --release`; `vt-host --version` contains
  `0.5.0-m5`; `cargo test --workspace` green.
- Android debug APK built with `./scripts/build-android.sh`; `versionName`
  `0.5.0-m5`, `versionCode` 5; pinned SHA-256
  `d2d495f5f15f9e386f04704d78de64dc1b79cac6421f2db5cc7ac810ef1a1498`.
- Host `start --help` exposes `--input`, `--input-sink`, `--input-log`,
  `--palm-rejection`, `--palm-guard-ms`, `--scroll-threshold-px`,
  `--force-no-input` (touch/pen/keyboard/all).
- Protocol/README and M5 architecture docs contain the additive `key` schema,
  keyboard capability rules, gesture note, markers and counters.
- Artifact hashes/sizes/mtimes are written per mode to `artifacts.sha256`.

## 4. Harness

- `scripts/verify/m5-acceptance.sh <mode>` — runner and validator. Reuses the
  M4 safety model (`--no-adb`, fake shims, before/after snapshots, strict
  check accounting). Modes: `fake-sink`, `capability`, `gesture`,
  `concurrency`. Exit 0 = PASS (zero FAIL, zero PENDING); 1 = FAIL; 2 =
  PENDING.
- `scripts/verify/m5_loopback.py <mode>` — device-free loopback client. Imports
  the M4 harness (`m4_loopback.py`) for host launch, fake tools, media framing,
  Driver steps, stream metrics and snapshots; adds M5 `key`/`scroll` actions,
  `keys`/`scroll_events` summary parsing, and M5 scenarios.
- Action validator: extends the M4 pinned JSONL schema with
  `key {keycode 1..=0x2ff, phase down|up|repeat, modifiers subset canonical}`
  and `scroll {dx,dy int, not both zero}`; all actions keep `seq`, `session`,
  `action` plus exact per-action fields.
- Marker validator: extends M4 regexes with
  `keyboard=(on|off|unavailable)`, `gesture=(scroll|off)` on
  `input: backend`/`input: session`, and `keys=<n> scroll_events=<n>` on
  `input stats:`/`input summary:`. Every backend/session marker must include
  keyboard=/gesture=; every stats/summary marker must include keys=/scroll_events=.

## 5. Acceptance criteria and test matrix

Legend: **F** = device-free loopback fake sink; **S** = script/snapshot
validator; **P** = deferred real-device/operator check (PENDING).

### A. Keyboard fake-sink path (mode `fake-sink`)

- **K1 Key actions:** `key down`/`repeat`/`up` → ordered JSONL `key` actions
  with exact `keycode`, `phase`, and sampled `modifiers` array. Default
  `modifiers=[]`; duplicate modifiers deduped; canonical order
  `shift, ctrl, alt, meta`.
- **K2 Invalid keys:** `keycode=0` (`KEY_RESERVED`), `keycode=768` (>0x2ff),
  unknown phase, wrong field type → rejected/counted, no action, session/video
  continues.
- **K3 Modifier ordering:** key actions carry canonical sampled modifiers;
  existing touch modifier delta presses `modifiers` before `pointer_button`
  down and releases after `pointer_button` up.
- **K4 Two-finger scroll signed deltas:** two contacts down/move/up produce
  `scroll` actions with exact signed `dx`/`dy`: vertical `dy=-24` and `+24`,
  horizontal `dx=+32` and `-32` on the pinned 320×240 fake output; pointer
  button is released when the gesture activates, no extra click.
- **K5 Release-all cleanup:** `release_all` on Bye with keys/button/touch held
  is last action; abrupt disconnect with key+scroll state active emits
  `release_all reason=disconnect`, no actions afterwards; reconnect starts
  with fresh key/scroll state (fresh +24 scroll, no stale accumulation).
- **K6 Security:** every action log mode `0600`, schema-valid, no token/secret/
  32-hex; `--stats-file` remains `0600`, no `"input"` field, no secrets.

### B. Capability matrix (mode `capability`)

- **C1 Full grant:** request `{version:1,touch:true,pen:true,keyboard:true,
  max_contacts:10}` → grant includes `keyboard:true`, all tools true,
  `coordinate_space=video_content`; session marker `keyboard=on gesture=scroll`.
  Key down/repeat/up work; 4 invalid/malformed keys rejected; video framing
  unchanged and continues.
- **C2 Keyboard not requested:** M4-style `hello.input` without `keyboard` →
  grant `keyboard:false`; key line rejected; touch still granted/acts;
  session marker `keyboard=off gesture=scroll`.
- **C3 Keyboard-only grant:** request `{touch:false,pen:false,keyboard:true}`
  → `stream_start.input` present with `keyboard:true`, touch/pen/eraser false,
  `coordinate_space=video_content`; marker `touch=off pen=off eraser=off
  keyboard=on gesture=off`; keys act, touch rejected, video streams.
- **C4 Keyboard-only when touch backend unavailable:** `--force-no-input
  touch` + request `{touch:true,pen:false,keyboard:true}` → backend
  `touch=unavailable pen=uinput-tablet eraser=yes keyboard=on gesture=off
  status=ready reason=fake-sink force-no-input=touch`; grant still emitted
  with `keyboard:true` only; keys act; touch rejected; video streams.
- **C5 Old client (no `hello.input`):** no `stream_start.input`, no grant, no
  `input: session`/summary; key line non-fatal, rate-limited
  `input not granted`, no actions; video continues.
- **C6 Key before ready:** key sent after grant before `ready` → rejected/
  counted (`events=1 rejected=1 keys=0`), no actions except `release_all`.
- **C7 `--input off`:** backend `keyboard=off gesture=off status=disabled
  reason=--input off`; grant omitted; key line non-fatal rejected; empty
  `0600` action log; no session/summary/pen mapping; video streams.
- **C8 `--force-no-input keyboard`:** backend `keyboard=unavailable
  gesture=scroll status=ready reason=fake-sink force-no-input=keyboard`;
  grant `keyboard:false` with touch/pen/eraser true; key rejected; touch acts;
  video streams; summary `keys=0`.
- **C9 `--force-no-input all`:** backend `keyboard=unavailable gesture=off
  status=unavailable reason=fake-sink force-no-input=all`; grant and whole
  `input` object omitted; key+touch lines non-fatal rejected; empty `0600`
  action log; video still streams.

### C. Gesture policy (mode `gesture`)

- **G1 One contact stays pointer:** touch down/move/up produces pointer_move
  and button press/release only; zero scroll actions.
- **G2 Two-contact threshold/deadzone:** with `--scroll-threshold-px 10`,
  centroid accumulation 2/5/8.5 px emits no scroll; final 12 px emits exactly
  one `scroll {dx:0,dy:12}`; pointer button released at gesture activation.
- **G3 Palm guard suppresses scroll:** default palm policy with pen hover and
  pen down suppresses two-finger touch down/move (no pointer/scroll actions);
  pen up starts 300 ms guard, immediate touch still suppressed; after guard
  two-finger scroll works and emits `scroll {dx:0,dy:-24}`; summary
  `suppressed_touch=7`, `scroll_events=1`.

### D. Concurrency (mode `concurrency`)

- **V1 Flood vs baseline:** 30 s smoke (`--fps 60`, test-pattern): baseline
  old client vs flood client with continuous 100 keys/s (`down`/`repeat`/`up`
  + second key), 360 input events/s touch/pen pattern, two-finger scroll
  gesture every 5 ticks (120 gestures), periodic palm suppression, invalid
  key/input lines, and a 4,500-line burst. Both stream within 58–62 fps and
  `capture_drops=0`; flood fps delta from baseline ≤2 fps; no host errors.
- **V2 Counters:** `events == accepted+rejected+dropped`; rejected equals
  invalid lines (5); `suppressed_touch=28`; `dropped>0` from burst;
  `keys == emitted key actions` (and >0); `scroll_events == emitted scroll
  actions` (and >0); single session; last action `release_all reason=bye`;
  action log schema/0600/no secrets; cleanup exact; fake tools untouched.
- **V3 Latency:** `input stats`/`summary` latency finite, non-negative,
  `avg ≤ max`; report actuals against avg ≤10 ms / max ≤50 ms targets
  (WARN if above, not hidden).

### E. Deferred real-device checks (PENDING in report; no automated side effects)

- **R1 Real touch/pen accuracy, orientation, letterbox, click-drag, palm**
  (operator tablet + Hyprland scratch workspace on owned vt output).
- **R2 Real hardware keyboard typing** (BT/USB keyboard → Android `KeyMapper`
  → evdev key actions via real uinput keyboard).
- **R3 Real two-finger scroll accuracy/natural direction** on Hyprland
  (`REL_WHEEL`/`REL_HWHEEL` mapping), plus real gesture latency.
- **R4 Real uinput keyboard modifier-delta ordering** (press canonical, release
  reverse, same SYN group) and SIGKILL teardown (kernel removes devices, no
  stuck keys/buttons/pen, compositor sees release).
- **R5 Real Hyprland pointer/tablet backends** and `/dev/uinput` write access.

## 6. Evidence recorded in `docs/verification/m5-report.md`

- Exact build/test commands, artifact hashes/sizes/mtimes, host/APK versions,
  Android unit test counts.
- Per-mode run directories, PASS/WARN/FAIL/PENDING counts and exit codes.
- Per-criterion PASS/FAIL/PENDING with key metrics (key/scroll action counts,
  capability matrix rows, gesture deltas/deadzone/suppression, concurrency
  counters/fps/drops/latency).
- Marker assertions (`keyboard=/gesture=` and `keys=/scroll_events=`), `0600`
  and no-secret evidence, safety snapshot results, pre-existing process caveat.
- Explicit PENDING list for deferred real-device/operator checks and duration
  limitations of the 30 s concurrency smoke.
