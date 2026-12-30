# M5 verification report — device-free fake-sink acceptance (keyboard + gestures)

_Status: independent Acceptance Verification run on M5 artifacts.
Date: 2026-12-30 (UTC). Worktree: `/tmp/vt-m5` (branch `m5`)._

**Verdict: PASS for device-free fake-sink acceptance.** All four automated
modes (`fake-sink`, `capability`, `gesture`, `concurrency`) exit 0 with zero
FAIL (294 PASS, 12 WARN, 0 FAIL, 0 PENDING in-script). Real-device touch/pen/
keyboard/gesture accuracy and real `/dev/uinput` SIGKILL/modifier-delta
teardown are **PENDING** (see §8) and were not attempted.

No `adb`/device command, no `sudo`, no real cursor/input injection, no
`/dev/uinput` or `/dev/input` open, and no output/mapping removal was
performed. Automated hosts ran only with `--source test-pattern --no-adb
--input-sink fake --input-log <run>/<name>.actions.jsonl` using isolated
runtime dirs `/tmp/vt-verify-m5-runtime-<mode>`.

## 1. Exact commands run

Build/test pre-steps (in `/tmp/vt-m5`):

```bash
cargo build --release
./target/release/vt-host --version
cargo test --workspace
./scripts/build-android.sh
sha256sum target/release/vt-host \
          android/app/build/outputs/apk/debug/app-debug.apk
ANDROID_HOME="$HOME/Android/Sdk" ANDROID_SDK_ROOT="$HOME/Android/Sdk" \
  ./android/gradlew -p android --console=plain testDebugUnitTest --rerun-tasks
```

Device-free acceptance runs (sequential; isolated runtime dirs):

```bash
./scripts/verify/m5-acceptance.sh fake-sink \
  --log-root /tmp/vt-verify-m5-logs \
  --runtime-dir /tmp/vt-verify-m5-runtime-fake-sink

./scripts/verify/m5-acceptance.sh capability \
  --log-root /tmp/vt-verify-m5-logs \
  --runtime-dir /tmp/vt-verify-m5-runtime-capability

./scripts/verify/m5-acceptance.sh gesture \
  --log-root /tmp/vt-verify-m5-logs \
  --runtime-dir /tmp/vt-verify-m5-runtime-gesture

./scripts/verify/m5-acceptance.sh concurrency --seconds 30 \
  --log-root /tmp/vt-verify-m5-logs \
  --runtime-dir /tmp/vt-verify-m5-runtime-concurrency
```

Each mode invokes `scripts/verify/m5_loopback.py` (device-free fake-sink
loopback client importing the M4 harness) and validates every action log and
host log with the pinned schema/marker validators in `m5-acceptance.sh`. All
host invocations and `vt-host status/stop` commands are in each run's
`commands.log`; no auth token is written to any log/report beyond the host's
transient startup `auth token:` line.

| Mode | Run directory | Result (checks) | Exit |
|---|---|---|---|
| `fake-sink` | `/tmp/vt-verify-m5-logs/20261230T170220Z-fake-sink` | PASS=73 WARN=3 FAIL=0 PENDING=0 | 0 |
| `capability` | `/tmp/vt-verify-m5-logs/20261230T170228Z-capability` | PASS=120 WARN=3 FAIL=0 PENDING=0 | 0 |
| `gesture` | `/tmp/vt-verify-m5-logs/20261230T170248Z-gesture` | PASS=54 WARN=3 FAIL=0 PENDING=0 | 0 |
| `concurrency` | `/tmp/vt-verify-m5-logs/20261230T170255Z-concurrency` | PASS=47 WARN=3 FAIL=0 PENDING=0 | 0 |

Total device-free checks: **294 PASS, 0 FAIL, 0 PENDING, 12 WARN**. The three
WARNs per mode are: `pre_existing_vt_host`, `pre_existing_encoder` (unrelated
pre-existing processes from other worktrees/runtime dirs, recorded and left
untouched), and `safety_reverse_protected` (host-only `--no-adb` runs never
invoke adb, so the real `tcp:27100` mapping is operator/device-run scope).
Pre-existing at run time: M4/M5 orchestrator latency soak `vt-host` PID
1365205 (runtime `/run/user/1000/virtualtablet`) + its ffmpeg, and leftover
debug `vt-host` PID 1400058 (runtime `/tmp/vt-m5-release-...`); neither was
signalled. All acceptance hosts used separate `/tmp/vt-verify-m5-runtime-*`
dirs and exited cleanly (no new processes after runs; state absent; status
stopped exit 3).

## 2. Frozen artifacts and versions

| Artifact | Version | SHA-256 | Size / mtime |
|---|---|---|---|
| `target/release/vt-host` | `vt-host 0.5.0-m5` | `79432d339ee2b813f38f8db4f9be10ee3c89ed3e6822ef6c28869edf89d73cd6` | 3,261,744 B / 2026-12-30 11:55:50 -0500 |
| `android/app/build/outputs/apk/debug/app-debug.apk` | `versionName=0.5.0-m5`, `versionCode=5` | `d2d495f5f15f9e386f04704d78de64dc1b79cac6421f2db5cc7ac810ef1a1498` | 2,518,493 B / 2026-12-30 11:49:15 -0500 |
| `scripts/verify/m5-acceptance.sh` | verification runner | `b022d28bcff07651f55ef25dfddad530ea0f2f9f006befce17d14f615370555b` | 43,434 B |
| `scripts/verify/m5_loopback.py` | verification loopback helper | `3f7770127053a5e0ac06363f2abc5a784874e9550794c3b93028fc6c893a7a49` | 81,187 B |

- APK SHA-256 matches the expected pinned hash
  `d2d495f5f15f9e386f04704d78de64dc1b79cac6421f2db5cc7ac810ef1a1498` exactly;
  `aapt2 dump badging` reports `versionCode='5' versionName='0.5.0-m5'`.
  `./scripts/build-android.sh` finished `BUILD SUCCESSFUL` (33 up-to-date
  tasks). Note: a concurrent documentation-only commit `7279022` updated
  README and rustfmt formatting; the host binary was built after it, and no
  Android source changed, so the APK matches.
- `./target/release/vt-host --version` reports `vt-host 0.5.0-m5`.
- Each mode's `artifacts.sha256` records the host/APK hash, size and mtime
  used for that run; the runner asserts the expected APK SHA-256.

## 3. Build and test evidence

`cargo build --release`: succeeded (`Finished release profile [optimized]`).

`cargo test --workspace`: **148 tests passed, 0 failed, 0 ignored** (actual
count is 148; expected 147 in the task brief — one additional passing test is
present in this branch, most likely
`protocol::tests::stream_start_keyboard_only_grant_emits_input_object`).

| Test target | Passed |
|---|---|
| `unittests src/lib.rs` | 98 |
| `unittests src/main.rs` | 7 |
| `tests/m3_contracts.rs` | 10 |
| `tests/m4_input.rs` | 7 |
| `tests/m5_input.rs` (device-free fake-sink loopback tests) | 4 |
| `tests/raw_video.rs` | 1 |
| `tests/server_flow.rs` | 7 |
| `tests/testability_contracts.rs` | 14 |
| Doc-tests | 0 |
| **Total** | **148** |

Android JVM unit tests (`testDebugUnitTest --rerun-tasks`): **14 tests, 0
failures/skipped** — `InputMapperTest` 5, `KeyMapperTest` 9 (covers Android
`KeyEvent`→evdev `KeyMapper`, modifiers, repeat phase, round-trip).

## 4. Mode `fake-sink` — PASS (73 PASS, 3 WARN)

Run directory: `/tmp/vt-verify-m5-logs/20261230T170220Z-fake-sink`. All actions
go through the fake sink; action logs are mode `0600`, schema-valid, monotonic
`seq`, matching session IDs and free of tokens/32-hex secrets. Pinned geometry
asserted: `input: pen mapping=output rect=0,0,320,240`.

Backend marker:
`input: backend touch=hyprland-pointer pen=uinput-tablet eraser=yes keyboard=on gesture=scroll max_contacts=10 status=ready reason=fake-sink`;
session marker:
`input: session session=<sid> touch=on pen=on eraser=on max_contacts=10 keyboard=on gesture=scroll`;
grant `{version:1,touch:true,pen:true,eraser:true,keyboard:true,max_contacts:10,coordinate_space:"video_content"}`.

| Criterion | Result | Evidence / detail |
|---|---|---|
| K1 Key down/up/repeat actions | PASS | `key` JSONL actions exact: keycode 30 down/repeat/up and 28/31 down/up; phases `down|up|repeat`; default modifiers `[]`; canonical order `["shift","ctrl","meta"]` from input `["meta","shift","ctrl"]`; 9 valid key actions total |
| K2 Invalid keys rejected | PASS | keycode 0 (`KEY_RESERVED`), keycode 768 (>0x2ff), unknown phase `wiggle`, non-integer keycode `"a"` all rejected/counted, zero actions emitted; session alive |
| K3 Modifier order | PASS | Touch modifiers `["ctrl","shift"]` → `modifiers ["shift","ctrl"] pressed=true` before `pointer_button left pressed=true`; up → button false then modifiers false; key actions carry canonical sampled modifiers |
| K4 Two-finger scroll signed deltas | PASS | 4 scroll actions: vertical `dy=-24` and `dy=+24`, horizontal `dx=+32` and `dx=-32`; each gesture releases the initial pointer button, no click, lifts emit no actions |
| K5 `release_all` clears keys/buttons/scroll | PASS | Bye with two keys + touch contact active → `input: released ... contacts=1 reason=bye`, last action `release_all reason=bye`; abrupt disconnect with key+scroll state active (`contacts=2`) → `release_all reason=disconnect`, no actions after; reconnect fresh scroll gives `+24` (no stale accumulator), Bye with keys+contact active → `release_all reason=bye` |
| K6 Action log 0600 / schema / no secrets | PASS | `fake-main` 34 actions `{key:9, pointer_move:6, modifiers:3, pointer_button:11, scroll:4, release_all:1}`; `fake-release` 15 actions `{key:3, pointer_move:3, pointer_button:5, scroll:2, release_all:2}` across 2 sessions; both `0600`, schema errors 0, no tokens/32-hex; `--stats-file` mode `0600`, no secret, no `"input"` field (747 B) |
| Markers `keyboard=/gesture=/keys=/scroll_events=` | PASS | `input: backend`/`input: session` all include `keyboard=` and `gesture=`; `input stats:` and `input summary:` include `keys=` and `scroll_events=` (stats interval line asserted); regex schema errors 0 |
| Latency (fake sink) | PASS | main avg **0.110 ms**, max **1.010 ms**; disconnect avg 0.070 / max 0.090; reconnect avg 0.090 / max 0.220 (targets avg ≤10 ms / max ≤50 ms) |

Fake-sink counters from `input summary:` / `metrics.json`:

| Session / scenario | Events | Accepted | Rejected | Dropped | Suppressed | keys | scroll_events | Latency avg / max (ms) | Actions |
|---|---|---|---|---|---|---|---|---|---|
| Main keyboard/scroll/modifiers | 40 | 36 | 4 | 0 | 0 | 9 | 4 | 0.110 / 1.010 | 34 |
| Release disconnect (session 1) | 5 | 5 | 0 | 0 | 0 | 1 | 1 | 0.070 / 0.090 | 6 |
| Release reconnect + Bye (session 2) | 9 | 9 | 0 | 0 | 0 | 2 | 1 | 0.090 / 0.220 | 9 (combined log 15) |

Modifier-delta ordering in the real uinput keyboard (release removed
modifiers in reverse press order, press new in canonical order, same
SYN_REPORT group) is not observable in the fake sink; it is recorded PENDING
in §8.

## 5. Mode `capability` — PASS (120 PASS, 3 WARN)

Run directory: `/tmp/vt-verify-m5-logs/20261230T170228Z-capability`. Contract
doc checks PASS (`protocol/README.md` M5 key schema/capability/gesture note;
`docs/m5-architecture.md` markers/counters/CLI; README/setup-host docs).

| Criterion | Result | Observed behavior | Video |
|---|---|---|---|
| C1 Full grant + malformed keys | PASS | grant all true incl `keyboard:true`, `coordinate_space=video_content`; session marker `keyboard=on gesture=scroll`; key down/repeat/up accepted (`keys=3`); 4 invalid/malformed key lines rejected (`rejected=4`, `events=7 accepted=3`) | framing protocol=1 320x240@10 h264/main color bt709; frames 5→9 continue |
| C2 Keyboard not requested (M4-style hello.input) | PASS | grant touch/pen/eraser true, `keyboard:false`; session marker `keyboard=off gesture=scroll`; key rejected (`rejected=1 keys=0`); touch down/up pointer actions still work; 0 key actions | streams |
| C3 Keyboard-only request | PASS | `stream_start.input` present `{touch:false,pen:false,eraser:false,keyboard:true,max_contacts:10,coordinate_space:"video_content"}`; session marker `touch=off pen=off eraser=off keyboard=on gesture=off`; key down/up actions (`keys=2`); touch rejected (`rejected=1`); no pointer/scroll/tablet actions | frames=5 continue |
| C4 Keyboard-only when touch unavailable (`--force-no-input touch`) | PASS | backend `touch=unavailable pen=uinput-tablet eraser=yes keyboard=on gesture=off status=ready reason=fake-sink force-no-input=touch`; request touch+keyboard yields keyboard-only `stream_start.input` present (`keyboard:true`); key down/up actions (`keys=2`); touch rejected (`rejected=1`) | frames=5 continue |
| C5 Old client (no `hello.input`) | PASS | `stream_start.input` absent; grant none; no `input: session`/summary for session; key line non-fatal, rate-limited `input: rejected reason=input not granted`; 0 key actions | frames 5→6 continue |
| C6 Key before `ready` | PASS | key down sent after grant before ready → `events=1 accepted=0 rejected=1 keys=0`; only `release_all`, no key action | streams |
| C7 `--input off` | PASS | backend `touch=unavailable pen=unavailable eraser=no keyboard=off gesture=off max_contacts=10 status=disabled reason=--input off`; grant/`input` omitted; key line rejected non-fatal; empty `0600` action log; no session/summary/pen mapping | frames 1→5 continue |
| C8 `--force-no-input keyboard` | PASS | backend `touch=hyprland-pointer pen=uinput-tablet eraser=yes keyboard=unavailable gesture=scroll status=ready reason=fake-sink force-no-input=keyboard`; grant `keyboard:false` with touch/pen/eraser true; session `keyboard=off gesture=scroll`; key rejected (`keys=0`); touch down/up pointer actions work; 0 key actions | frames=2 continue |
| C9 `--force-no-input all` | PASS | backend `touch=unavailable pen=unavailable eraser=no keyboard=unavailable gesture=off status=unavailable reason=fake-sink force-no-input=all`; whole `stream_start.input` omitted; key+touch lines rejected non-fatal; empty `0600` action log; no session/summary | frames 5→6 still stream |

Capability action logs: `cap-matrix` 12 actions `{key:5, release_all:4,
pointer_move:1, pointer_button:2}`; `cap-force-keyboard` 4 actions
`{pointer_move:1, pointer_button:2, release_all:1}`; `cap-kbd-only-touch-blocked`
3 actions `{key:2, release_all:1}`; `cap-input-off` and `cap-force-all` empty
`0600`; all schema/no-secret checks PASS.

## 6. Mode `gesture` — PASS (54 PASS, 3 WARN)

Run directory: `/tmp/vt-verify-m5-logs/20261230T170248Z-gesture`.

| Criterion | Result | Evidence / detail |
|---|---|---|
| G1 One contact stays pointer | PASS | one-contact down/move/up → pointer_move(160,120), button left down, pointer_move(80,180), button left up; 0 scroll actions; 4 actions total |
| G2 Two-contact scroll threshold/deadzone | PASS | `--scroll-threshold-px 10`: centroid accumulation 2 / 5 / 8.5 px produced no scroll; final 12 px emitted exactly one `scroll {dx:0,dy:12}`; pointer button released at gesture activation; `events=13 accepted=13 keys=0 scroll_events=1`, latency 0.060/0.150 ms; 9 actions total; cleanup exit 0 |
| G3 Palm guard suppresses scroll | PASS | pen hover then two-finger touch down/down/move/move → 4 suppressed, zero pointer/scroll; pen down then touch down/move → 2 suppressed; pen up + 300 ms guard immediate touch down → 1 suppressed; total `suppressed_touch=7`, 0 scroll actions before guard; after 0.45 s two-finger scroll emits exactly `scroll {dx:0,dy:-24}`; `events=16 accepted=16 rejected=0 keys=0 scroll_events=1`, latency 0.060/0.190 ms; 8 actions total; cleanup exit 0 |

Both gesture host logs include `input stats:` interval and `input summary:`
with `keys=0 scroll_events=1`; markers validated with `keyboard=`/`gesture=`.

## 7. Mode `concurrency` — PASS for 30 s smoke (47 PASS, 3 WARN)

Run directory: `/tmp/vt-verify-m5-logs/20261230T170255Z-concurrency`.
Configuration: baseline (old-style hello, no `hello.input`) vs flood, both
`--source test-pattern --no-adb --input-sink fake --fps 60`, 30 s each.

| Criterion | Result | Evidence / detail |
|---|---|---|
| Flood stimulus | PASS | 600 ticks × 50 ms: 100 keys/s (`down`/`repeat`/`up` + second key), 120 Hz touch + 240 Hz pen pattern, two-finger scroll every 5 ticks (120 gestures / 6 lines each), palm-priority phases, 5 invalid key/input lines, one 4,500-line touch-cancel burst; `sent_lines=18,843` |
| Video fps/drops vs baseline | PASS | baseline send_fps **61.01** (interval mean 61.04, 1,834 frames, drops 0, elapsed 30.10 s) vs flood send_fps **60.99** (interval mean 61.00, 1,871 frames, drops 0, elapsed 30.70 s); both within 58–62; delta 0.02 fps; both capture_drops=0 |
| Counters `keys`/`scroll_events` correct | PASS | `events=18,843` = accepted **11,126** + rejected **5** + dropped **7,712**; rejected exactly 5 invalid lines; `suppressed_touch=28` (14 palm ticks × 2); `keys=3,000` equals **3,000** emitted `key` actions; `scroll_events=120` equals **120** emitted `scroll` actions; >0 both; drops from 4,500-line burst bounded; stats intervals=30 |
| Latency honest / targets | PASS | input latency avg **0.160 ms**, max **3.760 ms** (targets avg ≤10 ms / max ≤50 ms); parsed from `input stats:` ×30 + `input summary:` |
| Action schema / session / release | PASS | 8,906 actions, single session, strictly increasing seq 1..8,906; counts `{pointer_move:1342, pointer_button:1412, scroll:120, key:3000, modifiers:212, tablet:2819, release_all:1}`; last action `release_all reason=bye`; schema errors 0; log `0600`, 1,031,292 B, no secrets |
| Cleanup/safety | PASS | state absent, cleanup complete both hosts, no host errors/panics, fake tools 0 invocations, monitors/cursor/input-device snapshots unchanged, no new processes |

**Duration limitation:** this is the script's default 30 s smoke
(`requested_seconds=30 full_acceptance_requires>=600`). The full ≥600 s soak
was **not** run; the concurrency PASS applies to the 30 s smoke.

## 8. Marker/0600 rules and deferred real-device list (PENDING)

### Confirmed marker/log rules

- Every host log passed regex validation for `input: backend`, `input:
  session`, `input: pen mapping=`, `input: released`, `input stats:` and
  `input summary:` with `keyboard=`/`gesture=` on backend/session lines and
  `keys=`/`scroll_events=` on stats/summary lines; schema/latency/counter
  errors 0.
- Every fake-sink action log (including expected-empty logs) is mode `0600`,
  line-delimited JSONL with pinned fields only, no token/secret/32-hex.
- `--stats-file` (fake-main) is `0600`, no secrets, no new `"input"` field.
- Auth token appears only on each host's transient startup line and was
  redacted/never copied into logs or this report.

### Checks remaining PENDING (deferred real-device / operator)

| ID | Check | Reason / blocker |
|---|---|---|
| R1 | Real-device touch accuracy/orientation/edges/letterbox/clamp, click-drag, multi-touch, palm rejection | PENDING: device-free fake-sink only; no adb/tablet interaction permitted; requires operator scratch workspace on owned `vt-*` output |
| R2 | Real-device stylus mapping, pressure/tilt/hover/eraser, latency | PENDING: requires tablet hardware plus writable `/dev/uinput` and operator run |
| R3 | Real hardware keyboard typing (BT/USB keyboard → Android `KeyMapper` → host uinput keyboard) | PENDING: JVM `KeyMapper` tests pass (9), but no tablet hardware/adb/hardware keyboard run performed |
| R4 | Real two-finger scroll gesture accuracy, natural/direction sign on Hyprland `REL_WHEEL`/`REL_HWHEEL`, real gesture/input latency | PENDING: fake sink confirms deterministic `scroll(dx,dy)` and threshold/deadzone; real compositor wheel mapping requires device + `/dev/uinput`/Hyprland operator run |
| R5 | Real uinput keyboard modifier-delta ordering (press canonical, release reverse, same SYN group) and `release_all` on real uinput devices | PENDING: fake sink only logs sampled `modifiers`; real `/dev/uinput` device injection not exercised |
| R6 | Real `/dev/uinput` SIGKILL teardown (kernel removes Virtual Tablet Keyboard/Pointer/Stylus, no stuck keys/buttons/pen, compositor sees release) | PENDING: `/dev/uinput` is `crw-rw---- root root` (not writable by desktop user; no sudo permitted); fake-sink SIGKILL/disconnect proves process/state cleanup only |
| R7 | Real Hyprland pointer/tablet backend (`hl.dsp.cursor.move`, uinput mouse/keyboard, owned output scratch workspace) | PENDING: device-free runs never move the real cursor; observed cursor unchanged before/after all modes |

Not run in this pass (not required for device-free M5 acceptance, noted for
completeness): full ≥600 s concurrency soak, real-device combined touch+pen+
keyboard+gesture run, old frozen M3/M4 host binary compatibility run, and
package/dist verification.
