# M4 independent acceptance plan — touch, stylus, and virtual pointer/tablet input

_Owner: Verification team. Status: contract-finalized plan; M4 implementation
is in progress. The additive input contract is approved in
`docs/m4-architecture.md` and `protocol/README.md` ("Input (M4, additive)").
No M4 acceptance runs have been executed; no `cargo`, Gradle, `adb`, or device
tests were run to prepare this plan or `scripts/verify/m4-acceptance.sh`
(safe skeleton with explicit PENDING placeholders). Acceptance runs start only
after M4 artifacts are frozen._

References: `docs/architecture.md`, `docs/m4-architecture.md`,
`docs/m3-architecture.md`, `docs/m2-architecture.md`, `protocol/README.md`,
`docs/verification/m2-report.md`, `docs/verification/m3-plan.md`,
`docs/verification/m3-report-r2.md`.

## 1. Purpose and scope

Independently verify that M4 adds touch and active-stylus input without
changing or destabilizing the video path:

1. **Additive protocol compatibility**: new client → host `input` messages and
   optional `hello.input` / `stream_start.input` capability fields; protocol
   version stays 1; video framing, handshake order, and decoder behavior are
   unchanged.
2. **Host routing/state correctness (device-free)**: coordinates, touch pointer
   actions, pen pressure/tilt/eraser, contact lifecycle, palm rejection,
   modifiers, queue/rate limits, and release/cleanup, verified through unit
   tests and a fake input sink on real loopback TCP.
3. **Host runtime contract**: backend availability/fallback, permissions,
   lifecycle, cleanup on disconnect/signals/SIGKILL, no stuck pointer/pen, no
   impact on M3 state/status/stop or protected outputs/tunnels.
4. **Android capture separation**: input capture does not block or alter video
   decode/streaming; normalization and logging are testable; reconnect and
   lifecycle reset input cleanly.
5. **Real tablet behavior (operator-assisted)**: touch cursor accuracy and
   dragging on the owned virtual output, stylus pressure/tilt drawing, palm
   rejection, multi-touch non-interference, no stuck input, and bounded input
   latency while video remains at native mode and 60 fps-class.
6. **Documentation/setup/package**: README/setup-host cover `/dev/uinput`,
   Hyprland IPC, capabilities, limitations; M4 version/package checks.

Out of scope: keyboard input, two-finger gestures/scroll/pinch, pen barrel
buttons, portrait rotation support, audio/clipboard, and any change to video
framing or codec.

Verification owns only `docs/verification/**` and `scripts/verify/**`. It does
not edit production code, protocol, docs owned by others, or build files. It
reports defects/gaps to the orchestrator.

**Code-freeze rule:** all acceptance runs use frozen artifacts (host binary,
APK, and scripts), with `sha256sum`, size, and mtime recorded in
`artifacts.sha256`. If any artifact changes, affected runs are invalid and must
be repeated. Verification does not build or install during acceptance except
the explicitly separated operator pre-steps (as in M3).

## 2. Safety invariants (non-negotiable)

1. **Input can control the real desktop pointer.** Automated checks MUST use
   `--input-sink fake --input-log <file>` and never enable real pointer/tablet
   injection; automated modes must never move the real cursor or create/open
   real input devices. Only an operator may run real-input device checks, on a
   dedicated scratch workspace with a test window on the owned `vt-*` output,
   after confirming the cursor lands on that output before any click. The
   automated modes snapshot cursor position, `/dev/input` + `/sys/class/input`,
   and monitors before/after and require the fake-sink action JSONL to be the
   only input effect.
2. **Never** run `adb reverse --remove-all` or remove mappings not created by
   the current run. The unrelated `tcp:27100` mapping is protected:
   snapshot it before/after every device run and require byte-identical lines.
3. **Never** remove or modify unrelated Hyprland outputs (`DP-2`, `DP-3`,
   `DP-5`, any pre-existing output) or change their workspace/window layout
   outside the owned `vt-*` scratch workspace. The host may remove/create only
   its exact owned `vt-<pid>-<hex>` output recorded in valid state. Scripts
   never issue output removal themselves.
4. **Never** kill processes not started by the current run. Preflight fails if
   a `vt-host` is already running (does not kill it). Do not kill/restart the
   operator's Hyprland session or input daemons.
5. **Never** toggle USB/ADB, reboot the tablet, force-stop the app, rotate,
   background/sleep, or clear logcat (`logcat -c`) from the acceptance script.
   Those are operator actions in physical-device tests; the script records
   read-only snapshots, timeline markers, and parsed logs.
6. **Never** build/install inside acceptance scripts. Team test evidence
   (`cargo test --workspace`, Android unit tests/build) and operator preflight
   install are separate. Scripts verify frozen hashes and that installed
   `base.apk` matches the frozen APK.
7. **No destructive input experiments on real windows**: operator input tests
   use a dedicated blank workspace/test window; no clicks on desktop panels or
   arbitrary apps. Fake-sink logs contain only test coordinates and no tokens;
   `--input-log` must be 0600.
8. Use only the reserved tablet serial (`XCD1101AC825403908` by default), a
   clean runtime dir with no pre-existing state, and one controlled environment
   (Hyprland 0.57.2, FFmpeg/VAAPI available, M4 versions).
9. No competing `vt-host`, device use, or builds during a frozen run. Input
   logs/stats are retained in the run directory; tokens are not copied into
   stats/actions/verification reports beyond the transient host setup log.
10. **`--input off` is a hard disable.** Under `--input off` the host must omit
    `stream_start.input`, open/create no real input device, perform no
    Hyprland pointer IPC, emit no pointer/tablet actions, and reject/count any
    input line sent anyway, while video behaves exactly as M3. Automated runs
    must force `--input-sink fake` (never inherit `auto`) and the script must
    never pass `--input-sink auto` in a test.
11. Input acceptance is anchored on the pinned fake-sink JSONL action schema
    (`seq`, `session`, `action` plus per-action fields) and the pinned `input:`
    text markers in `docs/m4-architecture.md` §7.5-7.6. The action log must be
    mode `0600`, line-flushed, monotonic, and free of tokens/secrets.

## 3. Entry criteria and frozen artifacts

- M4 architecture approved; `protocol/README.md` documents the exact `input`
  message schema, capability objects, compatibility matrix, and unchanged
  video framing. Host and Android implementations match the approved text.
- M4 host `target/release/vt-host` and APK
  `android/app/build/outputs/apk/debug/app-debug.apk` frozen; versions expected
  `0.4.0-m4` (host `--version`, APK `versionName=0.4.0-m4`,
  `versionCode=4`); package/dist matches if packaging checks are in scope.
- Team evidence: `cargo test --workspace` green (including input protocol,
  router, mapping, palm, geometry, fake-sink loopback tests); Android builds
  and JVM unit tests for input mapper/letterbox/tilt pass. Verification may
  inspect/rerun read-only test evidence; it does not build.
- Host has `--input auto|off`, `--input-sink auto|fake`, `--input-log PATH`,
  `--palm-rejection pen|off`, `--palm-guard-ms N` as pinned in
  `docs/m4-architecture.md`; fake sink emits the pinned JSONL action log and
  `input:` log markers.
- Tablet `XCD1101AC825403908` shows `device` in `adb devices -l`, unlocked, on
  native landscape mode; M4 APK installed and matching; `/dev/uinput` and
  Hyprland IPC available for the manual device run (permissions documented by
  `scripts/setup-host.sh`/README).
- Baseline snapshots: monitors (`DP-2`, `DP-3`, `DP-5`, no `vt-*`), reverse
  mappings (including protected `tcp:27100`), cursor position (`hyprctl
  cursorpos`), `/dev/input`/`/sys/class/input` device list, host state dir
  empty, and no relevant stray processes. Record `input` capability log on
  startup.

## 4. Environment and instrumentation

- Host: Omarchy, Hyprland 0.57.2, FFmpeg/VAAPI, `hyprctl`, `python3`, `jq`/awk;
  `/dev/uinput` writable by user in `input` group for manual runs only.
- Tablet: XP-Pen MNP1095 (`XCD1101AC825403908`, Android 14/API 34), native panel
  1920×1200-class landscape; active stylus hardware. Record actual capabilities
  (pressure/tilt support, hover) observed; do not assume values.
- Host instrumentation pinned in `docs/m4-architecture.md`:
  - logs: `input: backend ...`, `input: session ...`, `input: pen mapping=...`,
    `input: released ...`, periodic `input stats: ...` and final
    `input summary: ...` fields (`events`, `accepted`, `rejected`, `dropped`,
    `suppressed_touch`, `input_latency_avg_ms`, `input_latency_max_ms`);
  - fake sink JSONL: `seq`, `session`, `action` (`pointer_move`,
    `pointer_button`, `modifiers`, `tablet`, `release_all`) with pinned payload
    fields;
  - `stream_start` optional `input` object; video markers (`stream:`,
    `stream summary:`, `stream_start:`, encoder/capture/cleanup) unchanged.
  - latency instrumentation: `input_latency_avg_ms`/`input_latency_max_ms`
    measure **host reader-thread line receipt → backend action completion**
    (fake sink action write included), reported per interval and session in
    `input stats`/`input summary`; acceptance reports the actual values
    honestly against targets avg ≤10 ms/max ≤50 ms (outliers/WARN recorded, not
    hidden) and does not alter the video `capture_to_send` path.
- Android instrumentation: `VTInput` logcat marker for input enable/disable
  (reason, granted tools, max_contacts, content rect), content-rect changes,
  cancel/release summary, periodic counters/latency (no per-move info spam),
  and existing `VTMain`/`VTSession` markers unchanged.
- Manual tooling: `evtest` or `libinput debug-events`/sysfs to inspect
  `Virtual Tablet Stylus` capabilities and ABS values (pressure 0..8192,
  tilt ±9000), `hyprctl cursorpos`/`getcursor` or compositor pointer readout for
  cursor coordinates, a simple pressure/tilt-aware drawing app or test surface
  on the owned output for stroke evidence, and script/photos for the tablet
  screen. Record any tool unavailable honestly.

## 5. Acceptance criteria by area

### A. Protocol and compatibility

- **A1 Additive schema:** `protocol/README.md` matches host
  `ClientMessage::Input` and Android serialization for every field/default/
  range: `type`, `tool` (`touch|pen|eraser`), `phase`
  (`hover|down|move|up|cancel`), `contact`, `x`,`y` normalized 0..1, `pressure`
  0..1, `tilt_x`,`tilt_y` degrees ±90, `timestamp_us`, `modifiers`.
  Protocol version remains `1`; host → tablet binary frame types/header and
  `stream_start` required fields are unchanged (diff evidence/tests).
- **A2 Capability negotiation:** `hello.input` request and
  `stream_start.input` grant behave per contract: granted = intersection of
  client ask and available tools; absent when unsupported/`--input off`;
  `coordinate_space="video_content"`; client sends no `input` without a
  compatible grant. Loopback tests cover: client asks touch only, pen only,
  both, wrong version, missing field; host with `--input off`; fake sink
  available; unavailable-backend behavior (as observable/logged).
- **A2/A3 Pinned capability and compatibility matrix:** device-free loopback
  tests must cover every row below and record the observed `stream_start.input`
  (or its absence), accepted/rejected input behavior, and unaffected video.

  | Case | Handshake expectation | Client behavior | Host / backends / video expectation |
  |---|---|---|---|
  | New host (`--input auto`, fake sink or real ready backends) + new client | `hello.input` version 1 `{touch:true,pen:true,max_contacts:10}` → `stream_start.input` = intersection with available backends, `coordinate_space:"video_content"` | sends `input` only after `ready` and only for granted tools; never before | `input: backend status=ready`, `input: session ... touch/pen/eraser/max_contacts` and `input: pen mapping=...` before grant; video framing/M3 markers unchanged |
  | New host + new client, `--input off` | no `stream_start.input` even if client asks | sends no input; if forced, line is rejected/ignored | backend log `status=disabled`; no real uinput/Hyprland pointer opened; no actions/devices; video identical M3; rejection counted, never fatal |
  | New host + old client (M3 hello, no `hello.input`) | no `stream_start.input` | old client never sends input | streaming identical M3; no input session for stream; no injection; no input actions |
  | Old host (M3, ignores unknown `hello.input`) + new client | host returns no `stream_start.input`; protocol v1 handshake unchanged | client stays input-disabled and sends zero `input` lines | old host sees no input lines/errors; video continues |
  | New host, backend unavailable (Hyprland pointer missing, or `/dev/uinput` missing/unwritable, or fake unavailable) | `stream_start.input` granted only for available intersection; whole object omitted if nothing grantable (`touch` requires Hyprland pointer + virtual mouse; `pen`/`eraser` require uinput tablet) | sends only granted tools; no input sent for unavailable tool | `input: backend ... status=unavailable reason=...` (or partial ready), no grant for missing tool, video streams normally, unavailable tool input rejected/counted |
  | New host + new client, malformed/unknown/grant-mismatched input | after valid auth/grant/`ready` during active stream | malformed/unknown lines sent only in negative tests | dropped, `rejected` incremented, rate-limited log (≤1/5 s), session/video continues; before `hello` existing fatal protocol error; after auth before `ready` or without grant ignored/rejected/counted; unknown client message types non-fatal counted |
  | New host, fake sink available + `--input-sink fake --input-log` | grants touch+pen+eraser `max_contacts=10` unless `--input off` | sends grant-authorized events | deterministic JSONL actions only; zero real cursor/device effects |

  Client-side new-client/old-host behavior is additionally covered by Android
  mapper/unit tests or a loopback transcript where `stream_start.input` is
  omitted; the client must not send input and video must continue.
- **A4 Input flood/limits:** 4000 events/s sustained + burst boundary via
  loopback: excess counted `dropped` (token bucket), no host crash/unbounded
  memory, video stream continues; per-line >16 KiB still handled by existing
  client-line limit; `contact >= max_contacts`, duplicate/malformed/unknown
  tool/phase, non-finite/out-of-range values rejected/clamped per contract.

### B. Host routing, mapping, and state (device-free)

**Core automated safety path:** all automated action assertions go through the
pure router + `--input-sink fake --input-log <run>/actions.jsonl`; the script
never invokes a real backend in automated modes. The action log is the pinned
JSONL schema of `docs/m4-architecture.md` §7.5: monotonic `seq`, `session`,
`action` in `pointer_move|pointer_button|modifiers|tablet|release_all`, with
`pointer_move{x,y}`, `pointer_button{button:"left",pressed}`, `modifiers{keys,
pressed}`, `tablet{tool,phase,x,y,pressure,tilt_x,tilt_y,mapping}`, and
`release_all{reason}` (file mode `0600`, line-flushed). The script validates
this schema and the pinned `input: backend/session/pen/released/input stats/
input summary` markers with regexes from §7.6; malformed assertions FAIL.

- **B1 Coordinate mapping purity:** unit tests cover Android-style
  letterbox/content-rect math (same aspect, wider/taller view, offsets),
  host pointer global mapping with positive/negative multi-monitor layout
  origins, border clamping, scale/transform note, tablet output-local and
  layout-span mapping, stream/geometry mismatch warning path. No real display
  needed.
- **B2 Touch pointer actions (fake sink):** via real loopback TCP with
  `--no-adb --input-sink fake --input-log FILE`, send touch sequences and
  deterministically assert ordered action JSONL lines: `down` →
  `pointer_move` (correct global coords, exact `x`/`y` ints) then
  `pointer_button` `button="left" pressed=true` (move before press); `move` →
  `pointer_move`; `up` → `pointer_button left pressed=false`; `cancel`
  releases; duplicate down releases old then starts new; unknown move/up
  rejected; non-primary second contact tracked/counted without pointer
  actions; after primary lifts, remaining contacts do not produce pointer
  moves/clicks until all lift; no pointer action from touch hover (letterbox is
  Android-side; host always maps full output). `seq` strictly increases and
  `session` equals `stream_start.session_id`.
- **B3 Stylus actions (fake sink):** pen hover/down/move/up/cancel and eraser
  produce expected `tablet` JSONL actions: output-local/layout coordinates,
  pressure scaled 0..8192 exactly at 0/0.25/0.5/1.0 (rounded), tilt centidegrees
  clamped ±9000 with correct signs, `mapping` matches logged
  `input: pen mapping=output|layout rect=...`, tool retained/changed
  appropriately (switch lifts previous tool first), pressure 0/tool lift on
  up/cancel, `contact != 0` rejected, second pen contact impossible, pen events
  not suppressed by touch. Verify `input stats`/`input summary` markers parse
  with pinned fields/counters and latency fields are internally consistent
  (summary ≥ interval totals, accepted+rejected+dropped accounting per
  contract, `input_latency_avg_ms`/`max_ms` numeric and honest).
- **B4 Palm rejection and modifiers:** with default `--palm-rejection pen`,
  touch down/move during active pen hover/down are suppressed and counted in
  `suppressed_touch`, active touch is cancelled/released when pen starts; after
  pen up + guard (`--palm-guard-ms` e.g. 200, test with injected timing or
  sufficient wait) touch works again; with `--palm-guard-ms 0` immediate; with
  `--palm-rejection off` touch is not suppressed. `--input-sink fake` log shows
  no suppressed pointer actions. Modifier set from touch down is pressed before
  button down and released after up/cancel/session end (fake actions
  `modifiers` order/keys), including cleanup on disconnect; invalid values fail
  startup before side effects.
- **B5 Session/socket state:** input accepted only after `hello` auth + grant +
  `ready`; `Bye`/EOF/read error triggers `input: released` and `release_all`
  action, with no further actions accepted; reconnect creates a new session
  with fresh contact state (a new `down` works, stale move from previous
  connection ignored); per-session `input: session` marker matches
  `stream_start.session_id`. Input messages do not modify video FPS/drops and
  are absent from `--stats-file` (no schema change; no secrets).

### C. Host lifecycle, permissions, cleanup, security

- **C1 Backends/flags:** startup logs `input: backend` accurately for
  `--input off` (status=disabled, no grant), `--input auto` on a machine with
  `/dev/uinput` + Hyprland (ready tools), `--input-sink fake` (fake
  caps, no real devices opened). Unavailable `/dev/uinput` or Hyprland
  affects only the relevant granted tools, logs a clear reason, and streaming
  still runs (verify by permission-denied simulation overrides if supported, or
  documented environment check; no production code edits). Invalid
  `--input*`/palm flags fail startup before output/tunnel/stats-file side
  effects. `setup-host.sh`/README check `/dev/uinput`, module, group, udev rule,
  Hyprland IPC and give actionable text without sudo/network changes.
- **C2 Clean lifecycle:** for idle host, active fake-input stream, and after
  disconnect: on session end/EOF, `Bye`, disconnect, `vt-host stop`, and
  SIGINT/SIGTERM/SIGHUP, `release_all` must be emitted with the pinned reason
  (`session_end|disconnect|bye|stop|superseded`) and `input: released
  session=<id> contacts=<n> reason=<reason>` logged; held pointer button,
  modifiers, and pen/eraser tool/pressure must be released, input thread
  stopped (no leaked threads/PIDs), host-owned uinput devices destroyed
  (`/sys/class/input` entries for `Virtual Tablet Stylus`/pointer/keyboard
  gone), host exit 0, complete all M3 cleanup (`cleanup: removing
  output/tunnel/state`, `cleanup complete`) in ≤5 s, restore baseline
  monitors/reverse/status. Host-owned fake sink does not disturb real
  `/dev/input` or cursor.
- **C3 SIGKILL and restart:** SIGKILL a running host with an active fake-input
  session; no stuck button/pen after device removal and no lingering
  `/dev/uinput` device node (automated fake-sink check plus operator real-device
  probe for kernel uinput teardown); `vt-host status` reports stale exit 3 as
  M3; next `start`/`stop` exact stale cleanup works, creates fresh input
  capabilities/devices, old devices are gone, no changes to state schema,
  protected outputs/tunnels intact; app reconnects per M3.
- **C4 Security/ownership:** unauthenticated or wrong-token connections cannot
  send input or get a grant; a second connection while active is not accepted;
  `--input off` is a hard disable: no grant even if client asks, no real
  uinput/pointer device opened or cursor moved, input messages rejected/ignored
  and counted; state/status/stats files contain no tokens; `--input-log`
  created 0600 contains only action records (no tokens/secrets); host never
  invokes sudo/root; no real pointer movement occurs under fake sink (verify
  cursor position snapshot and `/dev/input`+`/sys/class/input` snapshots
  unchanged through a fake-sink run).

### D. Android capture separation and testability

- **D1 Separation/build evidence:** M4 Android code has input
  controller/sender separate from `StreamSession` decoder/queue; evidence via
  code review summary + build/logcat: no MediaCodec/queue capacity/keyframe/
  video stats changes; input writes are guarded/serialized with control JSON on
  one socket; input sender uses its own thread + bounded queue; UI thread does
  not block on socket; no input sent before `stream_start.input` or after
  disconnect; reconnect clears/cancels input state.
- **D2 Mapper tests:** JVM unit tests for Android content-rect/letterbox
  normalization (aspect fit, bars ignored/clamped), tool/pointer mapping
  (finger/stylus/eraser/palm/mouse), dense contact assignment, pressure and
  tilt/orientation conversion (including sign convention and clamping),
  modifiers mapping, JSON serialization matches host schema/defaults. Evidence
  recorded (test output from Android team/build).
- **D3 Device logs/no interference:** during manual device runs, `VTInput`
  logs enable/disable with granted tools and content rect, cancel/release on
  background/surface loss, and no per-move info spam; existing `VTMain`/
  `VTSession`/decoder markers unchanged; no Android crash, `AndroidRuntime`
  error, `VTInput`/`VTMain` error, or decoder E/F (`BLASTBufferQueue`,
  `MediaCodec`, `CCodec`, `CCodecBuffers`) attributable to input; logcat volume
  bounded. App requests no new manifest permission for input.

### E. Real tablet touch (operator-assisted, manual, PENDING in skeleton)

All E/F steps require an operator on a dedicated scratch workspace: a test
window on the owned `vt-<pid>-<hex>` output, cursor confirmed on that output
before any click, no clicks on panels/arbitrary apps, never run by automated
modes. The script `touch`/`pen` modes record guided-operator placeholders only
and never inject input themselves.

- **E1 Accuracy, coordinate edges/clamp/letterbox:** on a frozen build with the
  owned `vt-*` output focused and a known scratch test surface/window on it,
  touch the center, four corners/quadrants, edges, and letterbox bars (if
  stream aspect differs): the pointer lands within **≤2 logical pixels / 0.5%
  of output dimension** of the expected point on the owned output only
  (record expected vs observed via `hyprctl cursorpos`/test app coordinates and
  tablet photos if available). Reverse-landscape orientation maps correctly
  (no x/y swap or mirroring). Taps in letterbox bars produce no pointer action;
  an active drag into a bar clamps at the output edge (not cancel/ghost drag);
  content-rect changes are recomputed/logged on stream_start/surface change;
  touches never move the cursor onto `DP-2`/`DP-3`/`DP-5`.
- **E2 Click/drag lifecycle:** tap activates/clicks at the touched point
  (correct window/title bar button etc.); press-move-release drags a window or
  selects text smoothly from the touch point to the output edge (no drag from
  previous cursor position, no premature release); lifting/cancelling releases
  button; backgrounding app, locking tablet, client disconnect/host stop, and
  reconnect never leave a stuck button or ghost click; input works again after
  reconnect. Test two-finger contact: second finger does not click/move/scroll
  the pointer; primary-lifts behavior matches contract (no ghost drag);
  document observed behavior.
- **E3 Palm rejection:** resting the drawing hand/palm while stylus hovers or
  draws produces no pointer jump/click/scroll (`suppressed_touch` increases);
  after stylus leaves and guard expires, touch navigation works again;
  `--palm-rejection off` behavior is documented/tested if operator chooses.
  Record false positives or missed palms honestly as WARN/limitation.

### F. Real tablet stylus (operator-assisted, manual, PENDING in skeleton)

- **F1 Device contract and mapping:** host creates a uinput pen device named as
  logged (`Virtual Tablet Stylus`); sysfs/`evtest`/`libinput debug-events` shows
  `BTN_TOOL_PEN`, `BTN_TOOL_RUBBER`, `BTN_TOUCH`, `ABS_X/Y`, `ABS_PRESSURE`
  (0..8192), `ABS_TILT_X/Y` (±9000), `ABS_DISTANCE`, `INPUT_PROP_DIRECT`; host
  logs `input: pen mapping=...` mode and rect. Stylus hover moves only
  within/over the owned output (no strokes on other monitors); pen contact at
  center/corners/edges lands accurately on the owned output (≤2 logical px/0.5%,
  clamped at edges, record expected/observed); pen never affects other outputs.
- **F2 Pressure, tilt, hover, eraser:** in a pressure/tilt-aware drawing app or
  test surface on the owned output: light-to-hard press produces monotonically
  increasing pressure (`ABS_PRESSURE` readings at ~25/50/100% match expected
  0/2048/4096/8192 scaling) and visibly pressure-dependent stroke width;
  tilting stylus left/right/up/down changes `ABS_TILT_X/Y` with documented sign
  convention and centidegree scaling/clamping ±9000; hover shows pointer
  without inking; pen down/move/up produces continuous stroke with zero
  pressure and tool lift on lift; eraser tool erases if advertised/granted; no
  missed `up`/stuck pressure/stuck tool after lift, disconnect, background, or
  stop. Record any calibration/sign correction documented by implementation.
- **F3 Latency/rate and non-interference:** host `input stats`/`summary`
  report parsed `input_latency_avg_ms`/`max_ms` for manual stylus strokes and
  touch gestures; targets **avg ≤10 ms, max ≤50 ms** receive→backend-action
  (report actual values and any outliers). A high-rate pen/touch loopback test
  (fake sink at e.g. 240 Hz pen + 120 Hz touch for ≥60 s, device-free) shows
  no video degradation (host send/capture fps within steady 58–62 and no new
  sustained capture drops versus baseline), no unbounded input drops, and
  bounded input latency; during manual drawing/touch use, video remains
  native-mode 60 fps-class (58–62 avg), no decoder errors/fatal crashes, no
  stream reconnect unless intentionally triggered. Decoder/video stats and
  capture-to-send behavior remain within M3 tolerances; explicitly note M3's
  known latency/decoder baselines rather than redefining them.

### G. Combined soak, concurrency, cleanup, packaging

- **G1 Input+video concurrency flood (script `concurrency` mode):**
  `--no-adb --source test-pattern` or live Hyprland loopback,
  `--input-sink fake --input-log <run>/actions.jsonl`, frozen host: real
  protocol client streams video while flooding continuous valid touch/pen/palm/
  cancel input (mixed rates, historical moves, bursts, including 120 Hz touch +
  240 Hz pen ≈360 events/s and a separate rate-limit boundary test) for the
  configured duration (short ≥30 s smoke for path checks, ≥10 min / ≥600 s full
  run for acceptance). Pass: single session, video fps within 58–62 (synthetic
  exactly nominal tolerance), video drops/fps not degraded versus baseline
  (no sustained fps loss, capture/decoder behavior within M3 tolerances), stream
  summary valid, no host errors/panics, `input summary` counters consistent
  with sent events (accepted/rejected/dropped/suppressed accounted), latency
  avg/max parsed and reported honestly (targets avg ≤10 ms/max ≤50 ms; report
  actuals/outliers), action JSONL valid, `release_all` on stop; cleanup exact
  and protected resources untouched; fake sink leaves real cursor/input devices
  unchanged.
- **G2 Real-device combined run (operator):** with M4 APK running native
  mode, use touch for navigation and stylus drawing for ≥5 min (including
  palm contact, multi-touch attempt, background/foreground reconnect, and
  stop/restart if scheduled) while host logs/stats and filtered logcat are
  captured: video 58–62 fps, 0 decoder E/F or app fatal/AndroidRuntime/VT errors,
  input markers present, input latency stats recorded, no stuck pointer/pen,
  no unintended scroll/click outside owned output. End with `vt-host stop` or
  SIGINT: exit 0 in ≤5 s, exact output/tunnel/state cleanup, uinput device nodes
  gone, status stopped, protected `tcp:27100` and `DP-*` outputs unchanged, no
  orphan host/input threads/processes, app alive.
- **G3 Docs/package/version:** README covers touch/stylus behavior, supported
  tools/limitations (landscape only, no gestures/barrel buttons, palm caveats),
  setup-host `/dev/uinput`/module/group/udev + Hyprland IPC, flags, logs,
  troubleshooting; protocol/README matches schema/capabilities; versions
  `0.4.0-m4` consistent across host/APK/README; if packaging is in scope,
  `scripts/package.sh` includes M4 docs and passes existing M3 package checks
  (no secrets/state/build caches; SHA256SUMS verify; install-from-dist smoke).

## 6. Test matrix

Legend: **U** = host unit tests / pure logic (team evidence + optional frozen
inspection); **F** = device-free loopback with fake sink via real TCP; **S** =
scripted snapshots/parsers; **M** = operator manual on tablet; **P** =
pre-step/team evidence. Script mode map: `capability` covers PROTO-1..4, MAP-2,
SEC-1 protocol side; `fake-sink` covers MAP-1..2, TOUCH-1..4, PEN-1..3,
PALM-1..2, QUEUE-1..2, SEC-1..2, BACK-1; `lifecycle` covers LIFE-1..4, BACK-1,
SEC-2, SOAK-3; `concurrency` covers QUEUE-1..2, DEV-S3 loopback part, SOAK-1,
SOAK-3; `touch`/`pen` are PENDING operator modes covering DEV-T*/DEV-S*/SOAK-2
(and real-device LIFE-4).

| ID | Area | Mode | Procedure / stimulus | Pass criteria | Evidence |
|---|---|---|---|---|---|
| PROTO-1 | Schema/docs | U/P | Inspect protocol/README vs host/Android types; parse/serialize all fields/defaults/ranges. | Exact schema match; protocol version 1; no video framing change. | unit test output, doc excerpts |
| PROTO-2 | Capability negotiation | F/P | Loopback hello variants (touch/pen/both/wrong version/missing) + `--input off`/fake; inspect `stream_start.input`. | Intersection grant, omitted when unsupported, no input accepted unready/ungranted. | host.log, client transcript, checks |
| PROTO-3 | Compatibility/malformed | F | Old-style hello + new host; new-style client + no grant; malformed/unknown input during stream; input pre-hello/pre-ready. | Old/new behavior per matrix; malformed non-fatal counted; video continues. | metrics, checks |
| PROTO-4 | Limits/flood | F | Send >4000 events/s and oversized lines, contact out of range, non-finite values. | Excess dropped counted, no crash/leak, video unaffected; invalid rejected/clamped. | input stats, host.log |
| MAP-1 | Geometry purity | U | Unit tests for Android letterbox math + host pointer/tablet mapping across multi-monitor layout, negative origins, edges. | Expected values exact within one pixel; clamping; no display dependency. | test output |
| MAP-2 | Host geometry logging | F/P | On session prepare, inspect `input: pen mapping`/backend logs; geometry mismatch path if testable. | Logged rect/mode correct for owned output. | host.log, monitors snapshot |
| TOUCH-1 | Touch actions | F | Loopback touch down/move/up/cancel; parse fake action JSONL. | Move before button down, coords exact, button release, actions order correct. | actions.jsonl, parser output |
| TOUCH-2 | Multi-touch policy | F | Two contacts down/move/up in varied order. | Only primary drives pointer; no ghost click/drag; second tracked/counted. | actions.jsonl, input stats |
| TOUCH-3 | Duplicate/orphan state | F | Duplicate down, unknown move/up, cancel active. | Old contact released; unknown ignored/rejected; cancel releases. | actions.jsonl, counters |
| TOUCH-4 | Modifiers | F | Touch down with shift/ctrl/alt/meta combos, up/cancel/disconnect. | Modifier press before button down, release after up/cancel/release_all. | actions.jsonl |
| PEN-1 | Pen sequences | F | Hover/down/move/up/cancel; check `tablet` actions fields/ranges. | Axes/pressure/tilt mapped per contract; zero/lift on up/cancel; contact 0 only. | actions.jsonl, input stats |
| PEN-2 | Pressure/tilt scaling | U/F | Values 0, .25, .5, 1.0 pressure; tilt ±90 extremes/overflow. | 0/2048/4096/8192; ±9000 clamp; signs per convention; rejected non-finite. | test output, actions.jsonl |
| PEN-3 | Eraser/tool switch | F | Eraser hover/down/up; pen→eraser and eraser→pen switches. | `BTN_TOOL_RUBBER` actions/tool lift before other tool; eraser grant respected. | actions.jsonl, host.log |
| PALM-1 | Pen-priority palm | F | Touch down/move while pen hovers/draws; pen up + guard 0/200; `--palm-rejection off`. | Suppressed/cancelled and counted with default; touch resumes per guard; off allows. | actions.jsonl, input stats |
| PALM-2 | Tool state cleanup | F | Pen cancel/up then touch; touch active then pen down. | Touch cancelled when pen starts; no stuck button/touch; correct stats. | actions.jsonl |
| QUEUE-1 | Backpressure/coalescing | F/U | Burst moves for same contact + down/up; slow consumer simulation if exposed; flood at 240 Hz mixed. | Latest move coalesced, terminals preserved, bounded queue/drops counted, no video stall. | input stats, stream metrics |
| QUEUE-2 | Latency stats | F | Send timestamped loopback input; parse `input stats`/`summary`. | Latency avg/max present/parseable, interval+summary accounting consistent. | host.log, parser |
| BACK-1 | Backend flags | F/S | Run `--input off`, `--input-sink fake`, unavailable-backend case/override; inspect logs/grants. | Disabled/unavailable logged, no grant for missing tool, video works, invalid flags fail before side effects. | host.log, state/monitors snapshots |
| LIFE-1 | Signals/stop/fake | F/S | Fake-input stream: SIGINT/SIGTERM/SIGHUP/`vt-host stop`; wait max 5 s. | `input: released`/`release_all`, host exit 0, exact M3 cleanup, no leaks. | host.log, actions.jsonl, processes |
| LIFE-2 | Session end/disconnect | F | Bye/EOF/client disconnect during active touch+pen; reconnect. | release_all on end, no actions after, fresh state on reconnect, no stuck state. | actions.jsonl, host.log |
| LIFE-3 | SIGKILL/stale | S/M | SIGKILL active host; status/stale; next start/stop; inspect `/sys/class/input` and cursor. | No stuck input; devices gone; M3 stale cleanup works; status/state schema unchanged. | status, monitors, sysfs, logs |
| LIFE-4 | Real device cleanup | M/S | Manual run after pen/touch activity, then stop/SIGINT/F5/unplug. | uinput nodes gone, no stuck button/pen, app reconnect/cleanup, protected outputs/mappings intact. | sysfs, logs, photos/notes |
| SEC-1 | Auth/grant security | F | Wrong token/missing hello; second connection; input before timeout; `--input off` with input messages. | No grant/injection; rejection behavior; no secrets in stats/input log. | transcripts, host.log |
| SEC-2 | Fake isolation | S | Fake-sink run with cursor position snapshot before/after. | Cursor and `/dev/input` unchanged; input log 0600, action records only. | cursorpos, stat, checks |
| AND-1 | Separation/tests | P/U/M | Review Android changes; run/collect JVM mapper tests/build evidence. | Input sender/controller separate; decoder/queue/framing untouched; mapper tests cover letterbox/tilt/contacts/modifiers. | test output, code summary |
| AND-2 | Device input logs | M/S | Capture filtered logcat during manual touch/stylus/background/stop. | `VTInput` enable/geometry/cancel logs present, concise; no VT/decoder/fatal errors; no new permission. | logcat excerpt, metrics |
| DEV-T1 | Touch accuracy/orientation | M | On owned vt output scratch window: touch center/corners/quadrants, reverse landscape, letterbox bar. | Pointer lands within tolerance on vt output only; orientation correct; bars ignored. | notes/photos, cursorpos/readout |
| DEV-T2 | Click/drag/lifecycle | M | Tap, press-drag-release, background/foreground, disconnect/reconnect, stop. | Clicks/drag at touch point; no stuck/ghost input; input resumes after reconnect. | notes, host log, actions/logcat |
| DEV-T3 | Multi-touch/palm | M | Second finger during touch; palm resting while stylus hovers/draws; touch after pen. | No ghost pointer action; palm no pointer/stroke jumps; `suppressed_touch` observed; touch resumes. | notes, input stats, logcat |
| DEV-S1 | Pen mapping/device | M/S | Hover/draw at center/corners; inspect sysfs/evtest/`input: pen mapping`; move cursor outside. | Device caps match; coordinates accurate on vt output only; hover no ink. | evtest/sysfs, notes, host log |
| DEV-S2 | Pressure/tilt/eraser | M | Draw varying pressure and tilt directions; hover; erase; lift/background/stop. | Monotonic pressure mapping/stroke width, tilt signs correct, continuous pen, eraser works/if granted, no stuck pressure/tool. | evtest values, stroke sample/photo, notes |
| DEV-S3 | Real input latency/rate | M/F | Manual strokes/touch read `input stats`; separate 60 s high-rate loopback fake test. | Latency targets avg ≤10 ms/max ≤50 ms reported (targets vs actual); high-rate test no video degradation/drop bounds. | input stats/summary, stream series |
| SOAK-1 | Device-free input+video soak | F/S | ≥10 min real loopback (test-pattern or live) with fake sink, mixed valid/palm/cancel/burst input at 120/240 Hz. | One session, video 58–62 fps, no host error, input counters/latency parse, actions valid, release_all on stop. | host.log, stats.jsonl, actions.jsonl |
| SOAK-2 | Real device combined run | M/S | ≥5 min native stream with touch+stylus+palm+multi-touch attempt and reconnect; capture logs. | Video 58–62 fps, 0 decoder/fatal/VT errors, input stats present, no stuck input/unintended output clicks. | host.log, logcat, notes |
| SOAK-3 | Final cleanup/safety | S | After soak/device runs stop host; compare snapshots. | Exit 0 ≤5 s; exact output/tunnel/state cleanup; uinput nodes gone; protected mapping/outputs unchanged; status stopped; no orphan processes/threads. | snapshots, status, processes |
| DOC-1 | Docs/setup | P/S | Inspect README/setup-host/architecture/protocol/version; run read-only setup checks. | `/dev/uinput`/module/group/udev + IPC + limitations documented; setup reports actionable; versions 0.4.0-m4 agree. | doc excerpts, setup output |
| PKG-1 | Package (if in scope) | S/P | Run frozen `scripts/package.sh` per M3 contract; inspect dist. | M4 docs included; version/hash consistent; no secrets/state/caches; M3 package checks pass. | dist tree, SHA256SUMS, log |

## 7. Acceptance script and modes (safe skeleton implemented)

`scripts/verify/m4-acceptance.sh` exists as a **safe skeleton with explicit
PENDING placeholders** following the M3 script safety model: it never removes
mappings/outputs, never reboots/toggles USB, never builds/installs, never
clears logcat, invokes no `adb` in automated modes, and signals only own host
PIDs. Automated modes are hard-wired to `--input-sink fake --input-log
<run-dir>/actions.jsonl --no-adb` (the script refuses real-sink automation).
It embeds pinned JSONL action schema validation (`seq`, `session`, `action`
and per-action fields from §7.5) and pinned `input:` marker regexes from §7.6;
until the M4 host flags/version appear, modes record PENDING for host-dependent
scenario checks instead of launching or failing, and still record baseline
safety snapshots. Modes:

| Mode | Environment | Purpose |
|---|---|---|
| `fake-sink` | host, no tablet, fake sink | Core automated safety path: deterministic JSONL action assertions for touch pointer/click/drag/modifiers, pen/eraser pressure/tilt/hover/up/cancel, palm suppression/guard, contact state/duplicates/orphans, latencies/markers, action schema/0600/no-secrets, cursor/sysfs unchanged (never moves real cursor) |
| `capability` | host, no tablet, fake sink / `--input off` | Protocol schema docs checks + capability/compatibility matrix: old host+new client, new host+old client, `--input off`, unavailable backend, intersection grants, absent grant, malformed/unready/ungranted input non-fatal, pre-hello errors, loopback video continuity |
| `lifecycle` | host, no tablet, fake sink (operator for real-device probe) | `release_all` on session end/disconnect/bye/stop/SIGINT/SIGTERM/SIGHUP/SIGKILL, no stuck button/pen/modifiers, no `/dev/uinput` or device-node leak, SIGKILL stale recovery, M3 cleanup/protected resources, bounded shutdown |
| `concurrency` | host, no tablet, fake sink | Flood input while streaming: mixed 120 Hz touch + 240 Hz pen/palm/cancel/burst ≥ configured seconds (short 30 s smoke, full ≥600 s), assert video fps/drops unaffected vs baseline, input counters bounded, latency avg/max honest, single session, cleanup |
| `touch` | Hyprland + tablet, operator-assisted | **PENDING placeholder** for E1-E3 real-device touch accuracy, orientation/edges/letterbox/clamp, click/drag, two-finger non-interference, palm rejection, lifecycle; script records guide only, no input commands |
| `pen` | Hyprland + tablet, operator-assisted | **PENDING placeholder** for F1-F3 real-device stylus device contract/mapping, pressure/tilt/hover/eraser, latency; no input commands |

Device modes (`touch`, `pen`) use real input only under operator control with a
dedicated scratch workspace on the owned output; the operator places the test
window, confirms cursor placement, and the script records cursor/input-device
snapshots, host/logcat logs, and never issues input/device commands itself.
Automated modes always pass `--no-adb` and `--input-sink fake --input-log
<run-dir>/actions.jsonl`; a separate `--input off` probe is used only to assert
the hard-disable path (no grant, no device open, no actions).

Exit semantics as M3: `PASS` only with zero FAIL and zero PENDING; `PENDING`
exit 2 for unimplemented placeholders; `FAIL` exit 1; `--allow-pending` for
pre-implementation dry runs (never a pass for acceptance).

## 8. Evidence to record in `docs/verification/m4-report.md`

- Frozen artifact hashes/sizes/mtimes, versions (`0.4.0-m4`), Hyprland version,
  kernel/uinput module/group permissions, tablet properties, baseline
  monitors/reverse mappings/cursor position/input device nodes, and per-mode
  script results/PENDING lists.
- Protocol evidence: reviewed schema vs implementation, loopback transcripts,
  capability grants per session, compatibility matrix results, malformed/flood
  counts, video framing unchanged evidence (SPS/PPS/frame ordering/stats).
- Host input evidence: `input:` log markers, fake actions JSONL parsed
  summaries, input stats/summary counters and latency, palm suppression counts,
  mapping mode/rect, cleanup/release actions, sysfs/evtest capability dumps.
- Device manual evidence: operator timeline and results for touch accuracy,
  click/drag, reverse landscape, multi-touch, palm, pen mapping, pressure/tilt/
  eraser, hover, stuck-input checks, photos/drawings if available; honestly
  record any unperformed check/tool gap.
- Video/stream evidence during input use/soaks: stream summary/series, fps,
  drops, latency, logcat decoder/app error counts, APK hash unchanged; M3
  baseline caveats noted rather than redefined.
- Cleanup/safety: snapshots before/after, protected `tcp:27100` byte-identical,
  `DP-*` outputs untouched, uinput nodes gone, no stuck pointer/pen, status
  stopped, no orphan processes/threads, script audit (`forbidden_count=0`).
- Docs/setup/package evidence and comparison of all WARN/FAIL/PENDING against
  exit criteria; verdict per criterion and list of blockers/risks.

## 9. Testability blockers and implementation features still missing

Resolved by contract approval: protocol/README "Input (M4, additive)" exact
schema/ranges/defaults/capability rules/compatibility rules; pinned `--input*`
and palm CLI flags, fake-sink JSONL action schema, `input:` markers and
stats/summary fields in `docs/m4-architecture.md`; acceptance plan and safe
script skeleton/modes above.

Still missing / to resolve before M4 acceptance (verification cannot implement
these):

1. **Host M4 implementation and frozen artifacts absent** (as of this plan:
   host still `0.3.0-m3`, no `--input*`/palm flags, no current host input
   module/markers, Android has no input package or `VTInput` logs). Script
   modes correctly report PENDING until the M4 host/APK exist.
2. **Fake-sink geometry determinism without Hyprland output:** the contract
   does not pin what output rect `--source test-pattern --no-adb --input-sink
   fake` uses for pointer global/tablet output-local mapping (`input: pen
   mapping` rect, `tablet` x/y, `pointer_move` x/y). Host must define/log a
   deterministic fake geometry (e.g. logical rect `0,0,stream_w,stream_h`) so
   device-free JSONL assertions have exact expected values.
3. **Unavailable-backend test override:** no pinned way to force Hyprland
   pointer or `/dev/uinput` unavailability in an environment where both exist
   (permission simulation/env override). Need a host-supported deterministic
   simulation or documented acceptance environment manipulation that does not
   touch protected outputs/devices.
4. **Early Hyprland 0.57.2 spikes not yet pinned:** exact persistent-IPC
   absolute cursor command, pointer-button virtual mouse behavior, uinput
   tablet output-association vs layout mode, and verified no-stuck input after
   SIGKILL on real `/dev/uinput`.
5. **Android marker/testability details:** exact `VTInput` marker strings
   (enable/disable/reason/granted/content-rect/cancel/counters) are not pinned
   beyond tag+semantics; JVM mapper test evidence and confirmation that input
   sender/socket locking does not alter decoder/frame queue behavior are needed.
6. **Real-device setup/docs:** `/dev/uinput` udev/module/group docs and
   `scripts/setup-host.sh` checks, README M4 flags/limitations, M4 version and
   package alignment are still required; device modes remain PENDING.
7. **Queue/backpressure deterministic hook (optional):** no slow-sink/slow-
   consumer injection hook is pinned for coalescing/overflow tests; if absent,
   rely on high-rate flood + counters and document the limitation.
8. **Fake-sink SIGKILL uinput release check:** automated fake-sink SIGKILL can
   prove process/state cleanup and no stuck fake state but cannot prove kernel
   uinput device release; that requires an operator real-device probe (LIFE-4)
   or a non-mutating sysfs check during a real-device lifecycle run.
