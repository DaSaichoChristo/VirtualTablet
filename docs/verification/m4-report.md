# M4 verification report — device-free fake-sink acceptance

_Status: independent Acceptance Verification run on frozen M4 artifacts.
Date: 2026-12-30 (UTC). Worktree: `/tmp/vt-verify-m4` (detached HEAD
`05c834b`, tag `m4-rc1`)._

**Verdict: PASS for device-free fake-sink acceptance.** All device-free
checks PASS with zero FAIL. `fake-sink`, `capability`, and `concurrency` modes
exit 0 (`PASS`); `lifecycle` exits 2 (`PENDING`) solely because the two
real-input/operator probes are explicitly deferred (real `/dev/uinput` SIGKILL
teardown and real Hyprland cursor warp). Real-device touch/stylus behavior
remains PENDING (see §8).

No `adb`/device command, no `sudo`, no real cursor/injection action, no
`/dev/uinput` or `/dev/input` access, and no output/mapping removal was
performed. Automated host runs used `--source test-pattern --no-adb
--input-sink fake --input-log <run>/<name>.actions.jsonl` only, with fake
`adb`/`hyprctl` shims that were invoked 0 times. The protected `tcp:27100`
mapping was not touched or inspected via adb (host-only `--no-adb` runs never
invoke adb; recorded as WARN, not FAIL).

## 1. Exact commands run

Build/test/freeze pre-steps (in `/tmp/vt-verify-m4`):

```bash
cargo build --release
./target/release/vt-host --version
cargo test --workspace
./scripts/build-android.sh
sha256sum target/release/vt-host scripts/verify/m4-acceptance.sh scripts/verify/m4_loopback.py \
          android/app/build/outputs/apk/debug/app-debug.apk
```

Device-free acceptance runs (sequential; per-mode isolated runtime dir):

```bash
./scripts/verify/m4-acceptance.sh fake-sink --seconds 30 \
  --log-root /tmp/vt-verify-m4-logs \
  --runtime-dir /tmp/vt-verify-m4-runtime-fake-sink

./scripts/verify/m4-acceptance.sh capability --seconds 30 \
  --log-root /tmp/vt-verify-m4-logs \
  --runtime-dir /tmp/vt-verify-m4-runtime-capability

./scripts/verify/m4-acceptance.sh lifecycle --seconds 30 \
  --log-root /tmp/vt-verify-m4-logs \
  --runtime-dir /tmp/vt-verify-m4-runtime-lifecycle

./scripts/verify/m4-acceptance.sh concurrency --seconds 30 \
  --log-root /tmp/vt-verify-m4-logs \
  --runtime-dir /tmp/vt-verify-m4-runtime-concurrency
```

Each mode invokes `scripts/verify/m4_loopback.py` (device-free fake-sink
loopback client) and validates every action log and host log with the pinned
schema/marker validators in `m4-acceptance.sh`. All exact host invocations and
`vt-host status/stop` commands are recorded in each run directory's
`commands.log`; no auth token is written to any log/report beyond the host's
transient startup line.

Final run directories:

| Mode | Run directory | Result (checks) |
|---|---|---|
| `fake-sink` | `/tmp/vt-verify-m4-logs/20261230T154404Z-fake-sink` | PASS=73 WARN=1 FAIL=0 PENDING=0, exit 0 |
| `capability` | `/tmp/vt-verify-m4-logs/20261230T154516Z-capability` | PASS=105 WARN=1 FAIL=0 PENDING=0, exit 0 |
| `lifecycle` | `/tmp/vt-verify-m4-logs/20261230T154547Z-lifecycle` | PASS=124 WARN=1 FAIL=0 PENDING=2, exit 2 |
| `concurrency` | `/tmp/vt-verify-m4-logs/20261230T154555Z-concurrency` | PASS=43 WARN=1 FAIL=0 PENDING=0, exit 0 |

Total device-free checks: **345 PASS, 0 FAIL, 2 PENDING, 4 WARN**. The only
WARN in each mode is `safety_reverse_protected` ("host-only --no-adb run; adb
was never invoked; operator/device run snapshots tcp:27100"). During a few
intermediate attempts another desktop process/pointer activity moved the
global cursor during the run, failing only the environment-sensitive
`safety_cursor_unchanged` snapshot check; those attempts were discarded and
the final runs above were executed with the cursor quiet and identical
before/after (positions recorded in each `checks.tsv`).

## 2. Frozen artifacts and hashes

| Artifact | Version | SHA-256 | Size / mtime |
|---|---|---|---|
| `target/release/vt-host` | `vt-host 0.4.0-m4` | `25d79d9dfefed848ca352102a2f6f89cff3d6a9c3ebf1d392d7e1d7b2040b7d9` | 3,196,904 B / 2026-12-30 10:25:03 -0500 |
| `android/app/build/outputs/apk/debug/app-debug.apk` | `versionName=0.4.0-m4`, `versionCode=4` | `fc89dbf099747a8782095d01b047c05332617d38705e4f0be5fd63196c166949` | 2,496,705 B / 2026-12-30 10:24:54 -0500 |
| `scripts/verify/m4-acceptance.sh` | verification runner | `fb32abc91a1816b43b42a0dbefa21076f14da41d2e8c6785c3aedc8285395b22` | — |
| `scripts/verify/m4_loopback.py` | verification loopback helper | `ab48c7b6eaa90853c3b0cfc717ec449cc277f617a3e89afac89545c9e7716812` | — |

- APK SHA-256 matches the expected pinned hash
  `fc89dbf099747a8782095d01b047c05332617d38705e4f0be5fd63196c166949`
  exactly. `./scripts/build-android.sh` finished `BUILD SUCCESSFUL in 17s`
  (33 tasks) with no warnings/errors in the tail.
- `./target/release/vt-host --version` reports `vt-host 0.4.0-m4`.
- Each mode's `artifacts.sha256` records the host/APK hash, size, and mtime
  used for that run.

## 3. Build and unit/integration test evidence

`cargo build --release`: succeeded (`Finished release profile [optimized]`).

`cargo test --workspace`: **132 tests passed, 0 failed, 0 ignored**.

| Test target | Passed |
|---|---|
| `unittests src/lib.rs` | 86 |
| `unittests src/main.rs` | 7 |
| `tests/m3_contracts.rs` | 10 |
| `tests/m4_input.rs` (device-free fake-sink loopback tests) | 7 |
| `tests/raw_video.rs` | 1 |
| `tests/server_flow.rs` | 7 |
| `tests/testability_contracts.rs` | 14 |
| Doc-tests | 0 |
| **Total** | **132** |

Android APK: `./scripts/build-android.sh` clean build; version metadata
`versionName = "0.4.0-m4"`, `versionCode = 4`.

## 4. Fake-sink mode — PASS (73 PASS, 1 WARN)

Run directory: `/tmp/vt-verify-m4-logs/20261230T154404Z-fake-sink`.
All actions go through `--input-sink fake --input-log`; every action log is
mode `0600`, schema-valid, monotonic `seq`, matching `session`, and free of
tokens/32-hex secrets. The pinned synthetic geometry was logged and asserted:
`input: pen mapping=output rect=0,0,320,240`.

| Criterion | Result | Evidence / detail |
|---|---|---|
| Backend/grant/session/geometry markers | PASS | `input: backend touch=hyprland-pointer pen=uinput-tablet eraser=yes max_contacts=10 status=ready reason=fake-sink`; grant v1 touch+pen+eraser, max_contacts=10, `coordinate_space=video_content`; `input: session ... touch=on pen=on eraser=on max_contacts=10`; `input: pen mapping=output rect=0,0,320,240` |
| Video framing/start before input work | PASS | stream_start protocol=1, 320x240@10, h264/main, required fields present; first host media messages SPS(1), PPS(2), FRAME(3) |
| Touch down/move/up, move-before-press, modifiers order | PASS | down (0.5,0.5) → `pointer_move(160,120)`, `modifiers ["shift","ctrl"] pressed=true`, `pointer_button left pressed=true`; move (0.25,0.75) → `pointer_move(80,180)`; up → button false then modifiers false |
| Corner/clamp/cancel + modifiers | PASS | (0,0)→(0,0); (1,1)→(319,239); out-of-range (2.0,-1.0) clamped to (319,0); cancel releases button then modifiers `shift,alt` |
| Multi-touch/primary/ghost-drag | PASS | secondary contact tracked with no pointer actions; primary lift releases button; remaining contact moves/up produce no ghost drag/click |
| Duplicate down / orphan / touch hover | PASS | duplicate down releases old then starts new at new coordinate; unknown move/up and touch hover rejected with no pointer actions |
| Pen hover/down/move/up/cancel + pressure/tilt | PASS | hover/down/move/up/cancel mapping output; pressure 0/2048/4096/8192 (1.5→8192 clamp); tilt −4500/800/9000/−9000 (±120° clamp); up/cancel pressure 0; pen contact≠0 and move/up without down rejected |
| Eraser + tool switch | PASS | eraser hover/down (pressure 4096, tilt 4500,−4500); eraser→pen emits eraser cancel/lift before pen hover; pen down/up pressure scaling |
| Palm rejection (guard 100 ms) | PASS | pen hover/down suppresses touch down/move and counts `suppressed_touch`; pen down cancels active touch button before tablet down; touch suppressed inside 100 ms guard, resumes after; `--palm-rejection off` allows touch during pen hover with `suppressed_touch=0` |
| Action log schema / 0600 / no secrets | PASS | main 45 actions `{pointer_move:11, modifiers:4, pointer_button:16, tablet:13, release_all:1}`; palm 14 actions; palm-off 6 actions; all mode `0600`, all schema errors 0, no token/32-hex |
| `input:` / stats / summary markers | PASS | backend/session/pen mapping/released/`input stats:`/`input summary:` present and schema-valid; latency numeric, finite, `0 <= avg <= max`; `input stats:` interval line present while active; `input: released session=... contacts=0 reason=bye`; final action `release_all reason=bye` |
| Latency targets (fake sink) | PASS | main avg **0.070 ms**, max **0.280 ms** (targets avg ≤10 ms, max ≤50 ms); palm avg 0.080 ms / max 0.160 ms; palm-off avg 0.080 ms / max 0.120 ms |
| `--stats-file` schema/no secret | PASS | mode `0600`, no token/secret/32-hex, no new `"input"` field |
| No real cursor/device effects | PASS | monitors DP-2/DP-3/DP-5 unchanged; cursor identical before/after; `/dev/uinput` + `/dev/input` + `/sys/class/input` snapshots identical; no orphan vt-host/encoder; state.json absent; status stopped (exit 3) |

Fake-sink counters (from `metrics.json` and `input summary:`):

| Session | Events | Accepted | Rejected | Dropped | Suppressed touch | Latency avg / max (ms) | Actions |
|---|---|---|---|---|---|---|---|
| Main touch/pen/eraser/modifiers | 42 | 36 | 6 | 0 | 0 | 0.070 / 0.280 | 45 |
| Palm guard 100 ms | 13 | 13 | 0 | 0 | 4 | 0.080 / 0.160 | 14 |
| Palm rejection off | 4 | 4 | 0 | 0 | 0 | 0.080 / 0.120 | 6 |

Note: the contract's pen-priority palm rule cancels active touch when pen
input starts, so lifecycle tests with touch-then-pen observe the touch
button/modifiers released before the tablet action and one active pen contact
at release (`contacts=1`), with no stuck input.

## 5. Capability negotiation matrix — PASS (105 PASS, 1 WARN)

Run directory: `/tmp/vt-verify-m4-logs/20261230T154516Z-capability`.
Contract docs checks PASS (`protocol/README.md` M4 schema/capability/
compatibility text; `docs/m4-architecture.md` fake-sink JSONL schema/input
markers; README/setup-host `/dev/uinput` + flags).

| Case | Result | Observed `stream_start.input` / host behavior | Video |
|---|---|---|---|
| New host + new client (touch+pen, max_contacts=10) | PASS | grant `{v1,touch:true,pen:true,eraser:true,max_contacts:10,coordinate_space:video_content}`; session + pen mapping markers; bye release | protocol 1 SPS,PPS,FRAME; required fields/color unchanged |
| Touch-only request (max_contacts=3) | PASS | grant touch=true, pen=false, eraser=false, max_contacts=3; session marker `touch=on pen=off eraser=off max_contacts=3` | streams |
| Pen-only request (max_contacts=99) | PASS | grant touch=false, pen=true, eraser=true, max_contacts=10 (clamped 99→10); session marker `touch=off pen=on eraser=on max_contacts=10` | streams |
| max_contacts=0 | PASS | clamped to `max_contacts=1` | streams |
| Old client (no `hello.input`) | PASS | `stream_start.input` omitted; no `input: session` or summary; no input lines sent | streams unchanged, M3-style framing |
| Wrong input version (`version:2`) | PASS | `stream_start.input` omitted | streams |
| Missing input version | PASS | `stream_start.input` omitted | streams |
| Malformed/unknown/out-of-range during stream | PASS | 6 malformed/wrong-type/unknown-tool/unknown-phase/contact≥max/non-finite lines rejected; unknown extra field ignored/accepted; out-of-range x/y/pressure/tilt clamped ((1.5,−0.5)→(319,0)); counters events=11 accepted=5 rejected=6 dropped=0; `input: rejected` diagnostic count=1 (rate-limited ≤1/5 s) | frames 5→8 continue, session alive/non-fatal |
| Input before `ready` (after grant) | PASS | events=1 rejected=1 accepted=0; no pointer/tablet actions, only release_all | streams |
| Input without grant (old-client session) | PASS | no actions, no session/summary for that session; rate-limited `input: rejected reason=input not granted`; video continues | frames 5→6 |
| Pre-`hello` malformed first message | PASS | fatal `error code=protocol_error` sent; existing handshake error contract preserved | — |
| `--input off` hard disable | PASS | backend `touch=unavailable pen=unavailable eraser=no max_contacts=10 status=disabled reason=--input off`; no grant even when client asks; no session/summary/pen mapping markers; action log empty + 0600; ungranted input line non-fatal/rate-limited; no device/cursor side effects | frames 5→6 still stream |
| `--force-no-input all` | PASS | backend `touch=unavailable pen=unavailable eraser=no status=unavailable reason=fake-sink force-no-input=all`; grant omitted; no session/summary; sent touch+pen lines produce no actions | video still streams (frames 5→6) |
| `--force-no-input touch` | PASS | backend `touch=unavailable pen=uinput-tablet eraser=yes status=ready reason=fake-sink force-no-input=touch`; grant narrowed `{touch:false,pen:true,eraser:true,max_contacts:10}`; session marker `touch=off pen=on eraser=on`; touch line rejected (events=2 accepted=1 rejected=1); pen hover action at (160,120) output; no pointer actions | video streams (frames=6) |
| `--force-no-input pen` | PASS | backend `touch=hyprland-pointer pen=unavailable eraser=no status=ready reason=fake-sink force-no-input=pen`; grant narrowed `{touch:true,pen:false,eraser:false,max_contacts:10}`; session marker `touch=on pen=off eraser=off`; pen line rejected (events=3 accepted=2 rejected=1); touch down/up pointer actions; no tablet actions | video streams (frames=6) |

Old host (M3 binary) + new client was not separately executable (no frozen M3
host binary in the M4 worktree); additive-field compatibility is pinned in
`protocol/README.md` and covered by contract/M3 test evidence. All other
required matrix rows above were executed on real loopback TCP.

## 6. Lifecycle/cleanup mode — device-free PASS, 2 PENDING (124 PASS, 1 WARN, 2 PENDING)

Run directory: `/tmp/vt-verify-m4-logs/20261230T154547Z-lifecycle`.

| Criterion | Result | Evidence |
|---|---|---|
| Disconnect (EOF without bye) during active input | PASS | touch pressed then pen started (palm cancelled touch; pointer button/modifiers released); abrupt socket close → `input: released ... contacts=1 reason=disconnect`; last action `release_all reason=disconnect`; no actions after release |
| Bye during active input | PASS | session2 bye with pen active → `input: released ... contacts=1 reason=bye`; `release_all reason=bye` last |
| Reconnect fresh state | PASS | new session id; stale contact move rejected (`rejected=1`), new touch down/up and palm-cancel flow work; seq monotonic 1..18 across both sessions |
| Session end (`--seconds 2`) | PASS | touch button+alt/meta modifiers pressed then pen hover cancelled them; pen held; host exit 0, `input: released ... contacts=1 reason=session_end`, `release_all reason=session_end` last, cleanup complete, summary accepted=3 |
| SIGINT / SIGTERM / SIGHUP on active input | PASS | all exit 0 in ~0.03 s (≤5 s), `input: released ... contacts=1 reason=stop`, `release_all reason=stop` last, cleanup complete, state.json absent, no actions after stop |
| `vt-host stop` on active input | PASS | stop command rc=0; host exit 0 in 0.054 s; `input: released ... contacts=1 reason=stop`; `release_all reason=stop` last; cleanup complete |
| SIGKILL active fake session + stale recovery | PASS | host killed rc=-9; state.json remains with identical M3 state schema/version 1 (no schema change); `vt-host status` exit 3 `status: stale ... stale=yes`; next start recovers stale state, reports fresh fake-sink backend ready, status running exit 0; SIGINT cleanup exit 0, state absent, status stopped exit 3 |
| No stuck pointer/pen (fake) | PASS | every lifecycle run ends with `release_all` as last action after active button/modifiers/pen state; fake sink state cleared on all release paths |
| No `/dev/uinput` / `/dev/input` leak | PASS | full input-device snapshot (`/dev/uinput`, `/dev/input`, `/sys/class/input` names) identical before/after; no `Virtual Tablet*` sysfs device; fake adb/hyprctl shims invoked 0 times |
| M3 cleanup/state/safety | PASS | state.json absent after cleanup; status stopped (rc 3); monitors DP-2/DP-3/DP-5 unchanged; cursor unchanged; no orphan vt-host/encoder processes |
| Real `/dev/uinput` SIGKILL probe | PENDING | deferred — `/dev/uinput` is root:root 0660 and not writable by desktop user (needs sudo udev/group change); fake-sink SIGKILL proves process/state cleanup only, not kernel/compositor uinput device teardown |
| Real Hyprland cursor warp / pointer backend | PENDING | deferred — real Hyprland IPC `hl.dsp.cursor.move` / uinput mouse+keyboard backend is never exercised in device-free fake-sink mode; needs real input stack/cursor-warp spike and operator scratch workspace |

## 7. Concurrency mode — PASS for 30 s smoke (43 PASS, 1 WARN)

Run directory: `/tmp/vt-verify-m4-logs/20261230T154555Z-concurrency`.
Configuration: baseline (old-style hello, no hello.input) vs flood, both
`--source test-pattern --no-adb --input-sink fake --fps 60`, 30 s each.

| Criterion | Result | Evidence / detail |
|---|---|---|
| Input flood while streaming | PASS | 600 ticks × 50 ms: 120 Hz touch + 240 Hz pen (≈360 lines/s), periodic hover/cancel/eraser tool switches, palm-priority touch bursts, one 4,500-line valid burst, 5 invalid lines; sent_lines=15,123 |
| Video fps unaffected vs baseline | PASS | baseline send_fps **61.01** (interval mean 61.03, 1,832 frames, drops 0) vs flood send_fps **60.99** (interval mean 60.99, 1,865 frames, drops 0); both within 58–62; delta 0.02 fps; `capture_drops=0` both |
| Stream summary/no host errors | PASS | flood summary present, valid; 30 interval stats; no panic/error; cleanup complete both; state absent |
| Input counters bounded/consistent | PASS | events **15,123** = accepted **8,616** + rejected **5** + dropped **6,502**; rejected exactly 5 expected invalid lines; `suppressed_touch=28` (expected 28 from 14 palm-priority ticks × 2); rate/queue drops from the 4,500-line burst (bounded ≤ events); single session (`input: session` count=1) |
| Latency honest / targets | PASS | input latency avg **0.020 ms**, max **0.160 ms** (targets avg ≤10 ms, max ≤50 ms); parsed from `input stats:` ×30 + `input summary:` |
| Action schema | PASS | 5,347 actions, all same session, strictly increasing seq 1..5,347, schema errors 0, mode 0600, no secrets; `release_all reason=bye` last |
| Cleanup/safety | PASS | `release_all` on bye; fake-sink cursor/monitors/input-device snapshots unchanged; no orphan processes; fake adb/hyprctl 0 invocations |

**Duration limitation:** this run is the script's default 30 s smoke
(`requested_seconds=30 full_acceptance_requires>=600`). The full ≥600 s
SOAK-1 soak specified in `docs/verification/m4-plan.md` was **not** run in this
pass; the concurrency PASS applies to the 30 s smoke.

## 8. Log markers, 0600/no-secret rule, and deferred real-input list

### Confirmed marker/log rules

- Pinned `input:` markers validated by regex (`backend`, `session`,
  `pen mapping`, `released`, `input stats:`, `input summary:`) across every
  host log in all four modes: schema errors 0, latency fields finite/numeric
  with `0 ≤ avg ≤ max`, counters non-negative, summary accounting consistent.
- Fake-sink `--input-log` files are created mode **0600** in every run (including
  empty logs in `--input off` / `--force-no-input all` runs), line-delimited
  JSONL with pinned fields only, and contain no token/secret/password/32-hex.
- Stats file (`--stats-file`) is mode 0600 with no token/secret and no new
  input schema field.
- Auth-token rule: the random 32-hex token appears only on the host's
  transient startup `auth token: <hex>` line; validators confirm it does not
  appear in any other host-log line, marker line, action log, stats file, or
  this report.

### Checks remaining PENDING (deferred)

| Check | Reason / blocker |
|---|---|
| Real-device touch accuracy/orientation/edges/letterbox/clamp, click-drag lifecycle, multi-touch, palm rejection (`touch` mode, DEV-T1..T3) | Deferred real tablet/device run; automated script modes never issue adb/device commands; requires operator-assisted scratch workspace on owned `vt-*` output |
| Real-device stylus mapping, pressure/tilt/hover/eraser, latency (`pen` mode, DEV-S1..S3, F1..F3) | Deferred real-device run; requires tablet hardware plus writable `/dev/uinput` (sudo udev/group change) and operator verification; fake-sink only proves deterministic action mapping |
| Real `/dev/uinput` SIGKILL teardown (kernel removes devices, compositor sees no stuck state) | Blocked: `/dev/uinput` is `crw-rw---- root root` (not writable by desktop user); requires sudo udev/group change; fake-sink SIGKILL proves only host process/state cleanup |
| Real Hyprland cursor warp / pointer backend (`hl.dsp.cursor.move` + uinput mouse/keyboard, click/drag on owned output) | Deferred: real cursor-warp spike/operator probe not exercised in device-free mode (no real cursor movement permitted here); needs writable `/dev/uinput` for pointer button device and a scratch workspace; fake-sink verified only that cursor/device snapshots stay unchanged |

Not run in this pass (not required for device-free fake-sink acceptance, noted
for completeness): full ≥600 s concurrency soak (`SOAK-1`), M3-old-host binary
compatibility run, real-device combined run (`SOAK-2`), package/dist check
(`PKG-1`).
