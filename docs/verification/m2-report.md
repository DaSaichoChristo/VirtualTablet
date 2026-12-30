# M2 independent verification report

_Date: 2026-12-29 (verification activity 21:30–22:25 UTC; final authoritative runs 21:52–22:24 UTC). Owner: Verification team._

_Status: **FAIL — not accepted as-is on the frozen M2 artifacts.** The 30-minute
soak completed on the frozen host/APK with steady ~59.7 fps, zero tablet drops,
clean lifecycle/cleanup and preserved outputs/tunnels, and all lifecycle/stale/status/stop/safety checks passed. However two acceptance checks failed reproducibly: (1) `BLASTBufferQueue` E lines (counted as decoder errors by
`m2-plan.md` C4/FPS-3/RC-1) occurred during the 30-minute soak (61 lines) and
reconnect (7 lines); (2) `capture --cursor off` still included the cursor in the
final output-lifecycle run. Two required manual checks were not performed
(camera glass-to-glass spot check; physical USB/ADB-loss unplug), and the
workspace/device were concurrently modified by a separate M3 effort after the
freeze (see §2 and §7)._

Verification edited only `scripts/verify/m2-acceptance.sh` and this report.
No production code, build outputs, protocol docs, or architecture docs were
edited by Verification during acceptance. No `cargo`, `gradle`, build, or
`adb install` command was run by the acceptance script; the frozen APK was
installed by Verification preflight as instructed, restored after an external
M3 overwrite, and never replaced during the 30-minute soak.

## 1. Summary of authoritative results

Six authoritative runs were executed with the final acceptance script
(`scripts/verify/m2-acceptance.sh`, sha256
`eb7789742d2e9f2517af0afb71ec48ce1a304c1aece66acd98ec88db0d3102a5`)
using the pinned frozen artifacts in `/tmp/vt-verify/frozen-artifacts/`.

| Mode | Run directory (under `/tmp/vt-verify/`) | UTC | PASS / WARN / FAIL | Result |
|---|---|---|---:|---|
| `record` | `20261229T215205Z-record` | 21:52:05–21:52:27 | 78 / 3 / 0 | PASS (3 WARN) |
| `output-lifecycle` | `20261229T215227Z-output-lifecycle` | 21:52:27–21:52:37 | 95 / 1 / 1 | FAIL (`capture_cursor_off_flag`) |
| `loopback` | `20261229T215237Z-loopback` | 21:52:37–21:52:59 | 50 / 1 / 0 | PASS (1 WARN) |
| `lifecycle` | `20261229T215259Z-lifecycle` | 21:52:59–21:53:15 | 185 / 1 / 0 | PASS (1 WARN) |
| `reconnect` | `20261229T215315Z-reconnect` | 21:53:15–21:53:48 | 52 / 1 / 1 | FAIL (`reconnect_logcat_clean`, 7 BLASTBufferQueue E) |
| `soak` (1800 s) | `20261229T215405Z-soak` | 21:54:05–22:24:19 | 57 / 4 / 1 | FAIL (`soak_logcat_clean`, 61 BLASTBufferQueue E) |

**Total: 517 PASS, 11 WARN, 3 FAIL, 0 PENDING.** The six run summaries are
preserved as `/tmp/vt-final-<mode>.out`, and every run directory retains
`summary.txt`, `checks.tsv`, `commands.log`, `artifacts.sha256`, raw host/logcat
logs, snapshots and metrics.

The WARNs are: M2 APK `versionName` still `0.1.0-m1` (expected placeholder
`0.2.0-m2`); the two live Hyprland `record` frame counts below 90% of nominal;
soak shown-fps extremes outside 50–66; isolated steady capture drops; soak
capture→send latency above the 35 ms target (max 157.39 ms in one interval,
below the 80 ms/sustained-fail thresholds); and `vt-host` version still `0.1.0`.

## 2. Frozen artifacts, baseline, and code-freeze violation

### 2.1 Pinned artifacts actually tested

| Item | Value |
|---|---|
| Workspace | `/home/christo/Work/virtualtablet` |
| Frozen host binary | `/tmp/vt-verify/frozen-artifacts/vt-host` (snapshot of `target/release/vt-host` at freeze) |
| Host sha256 / size / mtime | `07cb39d8e4298b2b9e75937c2df2892b501a168b0ec8222dedc89ae0bd881e21` / 2,720,936 bytes / 2026-12-29 15:27:38.481499733 -0500 |
| Host CLI version/help | `vt-host 0.1.0`; `start/status/stop/record/capture`, `--source`, `--runtime-dir`, `--hyprctl` present |
| Frozen APK | `/tmp/vt-verify/frozen-artifacts/app-debug.apk` (pulled from installed `base.apk`; matches specified final APK) |
| APK sha256 / size | `463833f56480a258ad0b58158e98a22dad2af6cd0e3e014d6809f43d6c26c250` / 2,470,864 bytes |
| Installed version | `versionCode=1`, `versionName=0.1.0-m1`, minSdk 30, targetSdk 35 |
| Verification script | `scripts/verify/m2-acceptance.sh`, sha256 `eb7789742d2e9f2517af0afb71ec48ce1a304c1aece66acd98ec88db0d3102a5` |
| Hyprland / FFmpeg | Hyprland 0.57.2; FFmpeg/ffprobe n9.1 |
| Tablet | `XCD1101AC825403908` — XPPen MNP1095 / MagicNotePad, Android 14 / SDK 34, physical 1200×1920, density override 272 (app landscape override 1920×1118), display mode id `2` = 1200×1920@60 Hz active at baseline |

Baseline evidence is consolidated under `/tmp/vt-verify/baseline-m2-freeze/`
(`monitors-baseline.json`, `reverse-baseline.txt`, `protected-baseline.txt`,
`device.txt`, `display-before.txt`, `host-version.txt`, `host-help.txt`,
`frozen-artifacts.sha256`, install logs).

### 2.2 Preflight baseline (recorded before acceptance)

- No stray `vt-host` or vt-style encoder at initial baseline
  (`/tmp/vt-monitors-baseline.json` captured 21:30:42 UTC; no state file at
  `/run/user/1000/virtualtablet/`).
- `hyprctl -j monitors`: exactly 3 pre-existing outputs:
  - `DP-2` id 1, 1920×1080@60.0, scale 1.2, transform 1, x=-900, y=0;
  - `DP-3` id 2, 1920×1080@60.0, scale 1.2, transform 0, x=0, y=0;
  - `DP-5` id 3, 1920×1080@60.0, scale 1.2, transform 1, x=1600, y=0.
- `adb -s XCD1101AC825403908 reverse --list`: only
  `UsbFfs tcp:27100 tcp:27100` (protected, unrelated; never modified or
  removed). Every run's `protected-before.txt`/`protected-after.txt` and
  `protected-diff.txt` confirm it byte-identical.
- Initial installed APK was the old M1 build (`base.apk` sha256
  `26b330b8b3066f433eda847aba3eb4fb0d3cfd28123df345d8994d37e12c6043`).
  Preflight install:
  ```sh
  adb -s XCD1101AC825403908 install -r android/app/build/outputs/apk/debug/app-debug.apk
  # Performing Streamed Install / Success
  ```
  Post-install on-device `base.apk` sha256 confirmed
  `463833f56480a258ad0b58158e98a22dad2af6cd0e3e014d6809f43d6c26c250`
  versionName `0.1.0-m1`, lastUpdateTime `2026-12-29 16:30:49`.

### 2.3 Code-freeze violation by concurrent M3 work (environment risk)

The freeze stated in the task was not maintained by other activity on the
machine during verification:

- Another effort modified production sources in `host/src` and added
  `host/src/mode.rs`, `host/tests/m3_contracts.rs`, etc., and rebuilt
  `target/release/vt-host` at 16:41 local (-0500; 21:41 UTC) to sha256
  `ffc1db4e20c0c7023c82a874675c0b6199d9b6a4f45def8767436dd93abf2d51`.
- The workspace APK was rebuilt to sha256
  `2da1ec8f0b49f87b7bfe6aba17a9878e43b5052a8965c17a433bc7026e8e9b1a`
  (16:36:56 local / 21:36 UTC), then later rebuilt to M3 `versionName=0.3.0-m3` /
  `versionCode=3`, sha256
  `e5f890798395420fe25fe73c00276dd24b2b042b8fa208d60d43c1861bd700d1`
  (16:45:06 local / 21:45 UTC, 2,431,059 bytes).
- The device's installed APK was overwritten by M3 at 16:47:32 local / 21:47:32 UTC
  (`versionName=0.3.0-m3`). Verification restored the frozen M2 APK at
  16:48:54 local / 21:48:54 UTC with:
  ```sh
  adb -s XCD1101AC825403908 install -r -d /tmp/vt-verify/frozen-artifacts/app-debug.apk
  # Performing Streamed Install / Success (16:48:54)
  ```
  Before every device run the script verified installed `base.apk` hash equals
  the frozen APK. During the 30-minute soak it rechecked the installed APK at
  every minute checkpoint and at the end: all 29 checkpoint hashes and the final
  hash were `463833f56480a258ad0b58158e98a22dad2af6cd0e3e014d6809f43d6c26c250`.
- Transient M3 `target/debug/vt-host`/ffmpeg tests ran in isolated `/tmp`
  runtime dirs with fake `hyprctl`/`adb` during 21:43–21:47 UTC (one orphaned
  test process PID 194935 existed briefly). The verification script classifies
  such non-conflicting fake-tool/isolated processes as an explicit
  `external_isolated_activity` WARN and leaves them untouched; all other
  preflight/stray checks require no relevant `vt-host`/encoder.
- Immediately after our soak finished (22:24:19 UTC), an external M3 soak
  (PID 323938, new `target/release/vt-host`, default runtime dir, output
  `vt-323938-6c7b4b69`, reverse mapping `tcp:43629`, device APK
  `versionName=0.3.0-m3` installed 17:24:23 local / 22:24:23 UTC) started at
  22:24:24 UTC. A manual
  static-screen probe attempted at 22:24:54 collided with that external soak
  and is preserved as `manual-static-probe-20261229T222454Z-CONTAMINATED`
  (`CONTAMINATED.txt`); its 30.7 fps reading is **not** valid M2 evidence.
  Verification did not touch or kill the external M3 soak. **The workspace and
  device at the end of this report are M3, not M2; the authoritative M2
  evidence above is on the pinned snapshots.**

## 3. Commands and validation-script update

The skeleton `scripts/verify/m2-acceptance.sh` was updated (within
`scripts/verify/**`) to exercise the pinned M2 host features and safety
contracts:

- `vt-host status`/`stop` contracts (fields, exit codes 0/3/1, stale/refused,
  idempotence); transactional state field/PID-start-tick/boot-id checks;
  second-start refusal; controlled startup-failure cleanup.
- `--source hyprland|test-pattern`, `--runtime-dir`, `--hyprctl`,
  `record --source hyprland` (temp-output vs `--output` attach vs spawn
  failure), `capture --cursor on|off` PPM differential, `--no-adb` live
  loopback protocol client (real TCP v1 handshake, SPS/PPS once, first frame
  IDR, 3 sessions), real tablet reconnect/soak with logcat, per-minute output/
  RSS/APK checkpoints, and process/log parser.
- Isolated malformed/foreign-state fixtures (`malformed-json`, missing fields,
  bad version, output `DP-2`, output `vt-m0`, alive foreign PID) proving
  refusal/no-signal/no-mutation.
- Reverse/output safety snapshots after every case; never uses broad tunnel
  removal, direct output removal, logcat clear, or broad kills; signals only
  its own started PIDs; static script audit passes (`script-audit.txt`:
  `forbidden_count=0`).

Exact invocation template (used for all six final runs):

```sh
cd /home/christo/Work/virtualtablet
VT_HOST_BIN=/tmp/vt-verify/frozen-artifacts/vt-host \
VT_APK_PATH=/tmp/vt-verify/frozen-artifacts/app-debug.apk \
scripts/verify/m2-acceptance.sh <record|output-lifecycle|loopback|lifecycle|reconnect|soak>
```

Exact underlying host/device commands (also in each run's `commands.log`):

```sh
# record
$HOST_BIN record --encoder x264 --out .../record-synthetic-x264.h264 --seconds 5
$HOST_BIN record --encoder vaapi --out .../record-synthetic-vaapi.h264 --seconds 5
$HOST_BIN record --source hyprland --encoder x264 --out .../record-live-x264.h264 --seconds 5
$HOST_BIN record --source hyprland --encoder vaapi --out .../record-live-vaapi.h264 --seconds 5
$HOST_BIN record --source hyprland --encoder x264 --ffmpeg /nonexistent/vt-no-such-ffmpeg --out .../record-live-fail.h264 --seconds 1

# output-lifecycle
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source hyprland --no-adb --port 0
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source hyprland --no-adb --port 0   # refused second start
$HOST_BIN capture --output vt-269078-e5ae2fc1 --frames 2 --out-dir ... --cursor on|off
$HOST_BIN record --source hyprland --output vt-269078-e5ae2fc1 --width 1920 --height 1200 --cursor on --out ... --seconds 3
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet stop
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source hyprland --port 0 --device VT_NO_SUCH_DEVICE
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source test-pattern --no-adb --port 0

# loopback
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source hyprland --no-adb --port 0 --seconds 6
python3 protocol_client.py <port> <token> <out.json> 12    # 3 sequential authenticated sessions

# lifecycle
$HOST_BIN --runtime-dir <isolated-or-main> status / stop
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source hyprland --no-adb --port 0 [--seconds 30]
kill -INT|-TERM|-HUP <own host pid>
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source hyprland --device XCD1101AC825403908 --port 0 --no-launch
kill -9 <own host pid>;  $HOST_BIN --runtime-dir ... stop   # and next start recovery
# malformed/foreign fixtures run with --hyprctl /nonexistent --adb /nonexistent

# reconnect
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source hyprland --port 0 --device XCD1101AC825403908 --seconds 8
kill -INT <own host pid>

# soak
$HOST_BIN --runtime-dir /run/user/1000/virtualtablet start --source hyprland --port 0 --device XCD1101AC825403908 --once --seconds 1800
```

For live runs, the script focused the virtual output via Hyprland Lua dispatch
(`hl.dispatch(hl.dsp.focus({ monitor = ... }))`) and launched its own `foot`
window (`vt-verify-window`) on the output: static text for cursor/readability
checks, and a 1 Hz updating clock for long/live runs (the 1 Hz cadence avoids
the animator itself dominating host CPU; see §7 risk on live record timing).
`adb logcat -v threadtime -T 1 -s VTSession:V VTMain:V AndroidRuntime:V CCodec:V CCodecBuffers:V MediaCodec:V BLASTBufferQueue:V '*:S'`
was started/stopped per device run without clearing the device log.

## 4. Results by acceptance area

### 4.1 Output lifecycle, state/status/lock, capture, cursor, attach, cleanup

Run `20261229T215227Z-output-lifecycle` (`summary.txt`, `checks.tsv`,
`commands.log`, `state-running.json`, `monitors-during.json`,
`status-running.txt`, `cursor-positions.txt`, `cap-cursor-*`,
`capture-cursor-on.png`):

- **Create/configure:** host became ready in 76 ms (<3 s target). Output
  `vt-269078-e5ae2fc1` appeared in `hyprctl -j monitors` as **1920×1200@60.0 Hz,
  scale 1**, placed at x=2500, y=0; exactly one new output, DP-2/DP-3/DP-5
  preserved unchanged. State (`state-running.json`) had version 1, matching
  pid/start_ticks/boot_id, output regex matching pid, mode `1920x1200@60`,
  scale 1.0, port 43031, `serial: null`, `source: hyprland`,
  `output_created: true`, `tunnel_added: false`; auth token 32 hex chars and
  `listening: 127.0.0.1:43031` matched state.
- **Status running:** exit 0,
  `status: running pid=269078 output=vt-269078-e5ae2fc1 mode=1920x1200@60 port=43031 serial=- started_at=1798581148 uptime_s=1 source=hyprland stale=no`.
- **Second start:** exit 1, error points to `status`/`stop`; state file hash and
  monitor list/config unchanged; first host still alive.
- **Cursor/capture (static window):** pointer tracked at global (3460,600) =
  output-local (960,600). `capture --cursor on` produced 2 PPM frames;
  `--cursor off` produced 2; pointer-outside capture produced 2.
  - On vs pointer-outside: **80 differing pixels**, bbox `(955,590)-(963,609)`,
    centroid `(959.0,599.5)`, localized at the tracked pointer; off-capture
    frame0/frame1 stable; white pixels 9,876, non-black content present.
    **PASS** — cursor is visible at the pointer and absent when the pointer is
    outside the output. Full 1920×1200 static window text is readable and
    target-only (`capture-cursor-on.png`).
  - **FAIL — `capture --cursor off` still contains cursor pixels:** 80 pixels
    vs pointer-outside at the same bbox `(955,590)-(963,609)`; i.e. the
    `--cursor off` capture is identical to `--cursor on` at the pointer. Host
    logged `cursor=off` and `CaptureTarget.overlay_cursor=false` path was used;
    final artifact nevertheless included the cursor. (In a non-authoritative
    earlier run with pointer movement, off-capture omitted the cursor; observed
    behavior appears intermittent/compositor-dependent — still a contract
    defect for the off flag.)
- **Attach record to existing output:** `record --source hyprland --output
  vt-269078-e5ae2fc1 ... --seconds 3` exited 0; 172 frames, Main profile,
  1920×1200, yuv420p, tv/BT.709×4; log
  `record: attaching to existing output ...` and **no output-removal marker**;
  output and state remained present/unchanged.
- **Clean removal via `vt-host stop`:** exit 0 in 63 ms; host logged
  `signal: SIGTERM received`, `cleanup: removing output vt-269078-e5ae2fc1`,
  `cleanup complete`, exit 0; state removed; `status` exit 3 `stopped`; second
  `stop` exit 0; monitors after match baseline exactly (no extras); no
  children/Vt-host/encoder left.
- **Startup failure cleanup:** `start --device VT_NO_SUCH_DEVICE` exited 1 with
  clear ADB error; log showed output created then exact cleanup; state absent;
  monitors/reverse unchanged; no process left.
- **Test-pattern regression:** `--source test-pattern --no-adb --port 0` started
  and listened; no Hyprland monitor change; state `source=test-pattern`,
  `output=null`, `output_created=false`, `tunnel_added=false`; SIGINT exit 0
  within 5 s; state removed; safety snapshots clean.
- **Safety:** all monitors/reverse/process checks pass; `tcp:27100` unchanged;
  no new outputs remain; no lingering relevant processes; script audit PASS.

### 4.2 Record (synthetic + real Hyprland capture)

Run `20261229T215205Z-record`:

| File | Frames | Size | Result |
|---|---:|---:|---|
| `record-synthetic-x264.h264` | 300 (5 s) | 7,627,343 | PASS: h264/Main/1920×1200/yuv420p/tv+bt709×3 |
| `record-synthetic-vaapi.h264` | 300 (5 s) | 7,453,016 | PASS: same metadata |
| `record-live-x264.h264` | 201 | 400,945 | Valid Main/1920×1200/yuv420p/BT.709 tv; frame count 201/300 WARN |
| `record-live-vaapi.h264` | 236 | 5,529,432 | Valid same metadata; frame count 236/300 WARN |

- All four ffprobe outputs (`ffprobe-*.txt`) show `codec_name=h264`,
  `profile=Main`, `width=1920`, `height=1200`, `pix_fmt=yuv420p`,
  `color_range=tv`, `color_space=bt709`, `color_transfer=bt709`,
  `color_primaries=bt709`.
- Real-capture temp outputs `vt-265644-e3ec2c70` (x264) and
  `vt-266804-21737794` (vaapi) appeared as 1920×1200@60 scale 1 during the run
  and were removed with exact `cleanup: removing output <name>` markers;
  post-run monitors match baseline.
- Spawn-failure path (`--ffmpeg /nonexistent/...`): exit 1, temp output created
  then exact cleanup logged, clear error; no lingering processes.
- Live-record frame counts below nominal are WARN/risk: the recording deadline
  starts at capture startup before the animated window is visible/damage
  arrives; synthetic recording is exactly 300/300. Attach record (already
  running window) reached 172/180 (≥90%, PASS).
- Script audit PASS; state absent after record; reverse/monitors unchanged.

### 4.3 Live `--no-adb` loopback

Run `20261229T215237Z-loopback`:

- One host (`vt-host --runtime-dir /run/user/1000/virtualtablet start --source
  hyprland --no-adb --port 0 --seconds 6`), output `vt-271782-d4b173e4`,
  port 37105; 1920×1200@60 scale 1; no ADB calls/tunnel.
- Three sequential authenticated local clients (real protocol v1; see
  `client-session-{1,2,3}.json`) each received:
  - `stream_start`: protocol 1, h264, main, 1920×1200@60, 12 Mbps, GOP 60,
    color `bt709/bt709/bt709/tv`, source `hyprland/vt-271782-d4b173e4`;
  - **SPS count 1, PPS count 1, both before the first frame; first frame
    keyframe flag + IDR NAL present; 360 frames** over 6.2–6.5 s (6 s session
    limit; 354 non-key frames each, ~8.6 MB per session).
- Between and after all 3 sessions: same output/state persisted; host stayed
  alive; encoder/capture started/stopped 3/3; SIGINT exit 0 in 60 ms; exact
  output cleanup; state removed; status stopped exit 3; monitors/reverse/processes
  clean. Host summary aggregate: 1,080 frames, 18.4 s, send 60.25 fps,
  11.57 Mbps, capture 59.88 fps, 6 capture drops total, capture→send avg
  39.80 ms/max 169.03 ms; all instrumentation fields present.

### 4.4 Lifecycle, signals, stale recovery, status/stop matrix, refusal

Run `20261229T215259Z-lifecycle` (185 PASS, 0 FAIL):

- Empty isolated runtime dir: `status` exit 3 `stopped`; `stop` exit 0 twice
  (idempotent), no state created.
- **Idle live host (no client), all signals:** SIGINT exit 0 in 88 ms; SIGTERM
  exit 0 in 71 ms; SIGHUP exit 0 in 74 ms; each logged `signal: SIG* received`,
  exact output cleanup, `cleanup complete`, state removed, baseline monitors
  restored, reverse mappings preserved, `status` stopped exit 3.
- **Streaming live host (local protocol client streaming), all signals:**
  SIGINT 69 ms, SIGTERM 73 ms, SIGHUP 76 ms; exit 0 each; each emitted stream
  summary, exact output cleanup, encoder/capture 1/1 stopped, logged encoder
  round-trip; client received frames before signal; state removed, monitors/
  reverse restored, status stopped. All <5 s bound.
- **`vt-host stop` running:** exit 0, host exit 0 in 74 ms, exact output
  cleanup, state removed, idempotent second stop exit 0.
- **SIGKILL → stale recovery via `vt-host stop` (device tunnel, `--no-launch`):**
  stale state retained output `vt-280324-79f81fb7` and reverse mapping
  `tcp:36343`; status exit 3 `stale ... stale=yes`; stop exit 0, log:
  ```
  stop: stale state pid=280324 output=vt-280324-79f81fb7 (host not running); cleaning up
  stale state: pid=280324 output=vt-280324-79f81fb7 mode=1920x1200@60 port=36343 serial=XCD1101AC825403908 ...
  stale cleanup: removing output vt-280324-79f81fb7
  stale cleanup: removing tunnel tcp:36343 on XCD1101AC825403908
  stale state cleared
  stop: stopped pid=280324 output=vt-280324-79f81fb7 port=36343
  ```
  State/output/tunnel gone; protected `tcp:27100` and all pre-existing mappings
  preserved; status stopped; idempotent stop exit 0; no signal sent to a dead
  pid.
- **SIGKILL → stale recovery via next start:** stale output
  `vt-281527-5d550d60`, tunnel `tcp:38133`; next `start --no-adb` logged stale
  cleanup of exact old output+tunnel, cleared state, created distinct new
  output `vt-282241-a9cfc8de`; old output/tunnel absent, new output present,
  pre-existing outputs/mappings preserved; recovered host stopped cleanly exit 0
  in <5 s; new output/state removed.
- **Malformed/foreign state refusals (isolated dirs):** `malformed-json`,
  `missing-fields`, `bad-version`, `foreign-dp2`, `foreign-vtm0` all:
  `status` exit 1 `refused`; `stop` exit 1; `start` exit 1; refusal logged;
  state bytes untouched; no tools invoked (`/nonexistent` overrides); monitors
  and reverse mappings unchanged. **Alive foreign PID fixture** (own `sleep`
  process): status exit 3 `stale` (read-only), stop/start exit 1 refusal, log
  `stop: refused... not signalling`; fixture process remained alive; state
  untouched; monitors/reverse unchanged.
- Final safety snapshots clean; script audit PASS. (ADB-loss/cable-unplug not
  run; see §7.)

### 4.5 Reconnect (tablet, 3 sessions without output removal)

Run `20261229T215315Z-reconnect` (52 PASS, 1 WARN, 1 FAIL):

- Host `start --source hyprland --port 0 --device XCD1101AC825403908 --seconds 8`;
  output `vt-284685-e766643d` created once; state and monitor snapshots at
  every session start/end (`monitors-session-*.json`, `state-session-*.json`)
  show the same output/pid across all 3 sessions; DP-2/DP-3/DP-5 unchanged.
- 3 authenticated sessions (`authenticated=3`, `streaming=3`), each first frame
  IDR (3/3), each summary exactly 480 frames (3×8 s nominal):
  ```text
  stream summary: 480 frames, 11.64 MB sent, 11.1 s, 43.3 fps average, capture_fps=43.01, capture_drops=6, latency avg 59.65 max 287.41
  stream summary: 480 frames, 11.64 MB sent, 8.1 s, 59.4 fps average, capture_fps=59.15, capture_drops=4, latency avg 38.49 max 142.52
  stream summary: 480 frames, 11.64 MB sent, 8.2 s, 58.5 fps average, capture_fps=58.42, capture_drops=6, latency avg 39.14 max 150.39
  ```
  Encoder + capture started/stopped 3/3, logged child PIDs gone; app logged 3×
  `VTSession: decoder=c2.mtk.avc.decoder stream=1920x1200@60`, 3×
  `VTMain stream started`, 3× applyRefreshRate 60 Hz `already-current` with
  0 failures; `setFrameRate` applied 3/3. Tablet stats 25 lines; decode avg
  29.04 ms average, decode max avg 38.29 / max 50.30 ms; session-3 startup
  had 60 dropped frames (app queue startup) then steady delta 0.
  - WARN/Risk: session 1 averaged 43.3 fps and took 11.1 s mostly due low
    startup/early capture fps; sessions 2/3 reached 59.4/58.5 fps.
- SIGINT exit 0 in 65 ms; exact tunnel (`tcp:45901`) and output cleanup; state
  removed; status stopped; APK hash still frozen M2; monitors/reverse/processes
  clean.
- **FAIL — `reconnect_logcat_clean`:** 7 `BLASTBufferQueue` E lines:
  ```text
  12-29 16:53:18.229 26960 27003 E BLASTBufferQueue: [SurfaceView[dev.virtualtablet/dev.virtualtablet.MainActivity]#1](f:1,a:4) acquireNextBufferLocked: Can't acquire next buffer. Already acquired max frames 4 max:2 + 2
  12-29 16:53:38.694 ... (and 5 more at 16:53:38.701,.712,.729,.746,.761)
  ```
  0 fatal crashes, 0 AndroidRuntime errors, 0 app errors, 0 MediaCodec/CCodec
  decoder errors; harmless `MediaCodec: no metrics handle found` 3 (one per
  decoder release); 60 Hz confirmed 3/3. The 7 BLASTBufferQueue E lines are
  counted as decoder errors by M2 plan C4/FPS-3/RC-1.

### 4.6 30-minute soak (default 1800 s)

Run `20261229T215405Z-soak` — **completed full duration** (wall 1,809 s;
summary 1,808.9 s; start 21:54:05, finish 22:24:19 UTC).

Raw final summary:

```text
stream summary: 108000 frames, 2703.32 MB sent, 1808.9 s, 59.7 fps average, send_fps=59.71 send_mbps=11.96 capture_fps=59.71 capture_drops=17 capture_to_send_avg_ms=42.56 capture_to_send_max_ms=157.39
```

Output/state/APK/logcat facts:

- Output `vt-295326-e1992323` was the only added output; all 29 minute
  checkpoints in `soak-checkpoints.txt` recorded `output_present=1` with
  monitors list `DP-2,DP-3,DP-5,vt-295326-e1992323`; output/state preserved
  throughout; no extra outputs.
- APK hash at all 29 checkpoints and final: `463833f56480a258...` (frozen M2
  APK intact the entire soak).
- Host RSS checkpoints (29): min 31,548 KB at first 60 s sample, avg 40,500 KB,
  max/last 40,936 KB (plateau after startup; no sustained growth).
- Cleanup: host exit 0; tunnel `tcp:40387` and output removed exact; state
  removed; status stopped exit 3; encoder stopped/reaped; capture stopped;
  monitors after match baseline; all pre-existing reverse mappings preserved;
  protected `tcp:27100` byte-identical; no lingering relevant processes; app
  process remained running (host exit only). A logcat harmless warning
  `W MediaCodec: no metrics handle found` occurred once at final release.

Throughput / pipeline / latency (`host-metrics.txt`, `stream-series.txt`):

| Metric | Value | Verdict |
|---|---|---|
| Summary frames / duration / avg fps | 108,000 / 1,808.9 s / 59.70 | **PASS** (≥0.97×60×duration; duration within 30 s of 1800 s) |
| Summary send fps / Mbps / capture fps | 59.71 / 11.96 / 59.71 | **PASS** steady 58–62 |
| Periodic lines / missing fields | 361 / 0 (358 after 15 s warmup) | **PASS** instrumentation present |
| Steady send/capture fps avg (min–max) | 59.71 (43.78–60.27) / 59.71 (43.78–60.20) | **PASS** average; isolated low interval noted |
| Summary capture drops / steady drop intervals | 17 total / 14 after warmup, max 6 per interval, rate 0.0131% | **WARN** isolated small drops (well below 2% sustained-fail) |
| Summary capture→send avg / max | 42.56 ms / 157.39 ms | **WARN** >35 ms target; <80 avg and only 1 interval >150 ms (not sustained) |
| Steady capture→send interval avg min/avg/max | 40.80 / 42.63 / 57.63 ms | **WARN** target not met |
| Early third vs late third interval avg | 43.07 → 42.53 ms | **PASS** no growth |
| Tablet stats lines / sessions | 1,799 / 1 | **PASS** instrumentation |
| Tablet shown fps min/avg/max | 35.80 / 59.74 / 65.90 | **PASS** average; **WARN** min/max extremes outside 50–66 |
| Tablet receive→decode avg min/avg/max (snapshot averages) | 19.30 / 35.33 / 40.40 ms | **PASS** recorded |
| Tablet decode max per-snapshot min/avg/max | 24.80 / 48.88 / 64.70 ms | **PASS** recorded |
| Tablet frames in/rendered/dropped (last stats) | 107,952 / 107,952 / **0** | **PASS** zero drops (startup and steady); steady drop delta 0 |
| Keyframe requests / codec | 0 / `c2.mtk.avc.decoder` | **PASS** |
| Host/tablet error lines in host log | 0 | **PASS** |

60 Hz / decoder logcat evidence (raw lines):

```text
# logcat-decoder.txt
12-29 16:54:07.341 27192 27227 I VTSession: decoder=c2.mtk.avc.decoder stream=1920x1200@60
# logcat-display.txt
12-29 16:54:07.341 27192 27192 I VTMain  : applyRefreshRate: stream=1920x1200@60
12-29 16:54:07.347 27192 27192 I VTMain  : applyRefreshRate: result=already-current mode=2 (1200x1920@60.0 Hz) prefModeIdAttr=2 prefRefreshRateAttr=60.0 currentModeAtRequest=2@60.0 Hz modeImmediatelyAfter=2@60.0 Hz (panel switch is applied asynchronously by the system)
```

Logcat scan (`logcat-metrics.txt`, 167 filtered lines; `logcat-errors.txt`,
`logcat-harmless.txt`):

- `decoder_errors=61`, `decoder_warnings=0`, `fatal_crashes=0`,
  `runtime_errors=0`, `app_errors=0`, `app_warnings=0`,
  `harmless_no_metrics_warnings=1`, `fatal_process_lines=0`,
  `vtmain_fatal_lines=0`.
- All 61 errors are the same app-surface line from `BLASTBufferQueue`:
  ```text
  E BLASTBufferQueue: [SurfaceView[dev.virtualtablet/dev.virtualtablet.MainActivity]#1](f:1,a:4) acquireNextBufferLocked: Can't acquire next buffer. Already acquired max frames 4 max:2 + 2
  ```
  First at `16:54:07.450`, last at `17:23:02.683`; 5-minute buckets:
  0–5 min=9, 5–10=6, 10–15=10, 15–20=3, 20–25=8, 25–50=0, 50–55=16,
  55–60=9. No fatal crash or AndroidRuntime error; still **FAIL** C4/FPS-3
  because BLASTBufferQueue E/F lines are decoder errors in the acceptance plan.
- Startups: 1 authenticated session, first frame IDR, no reconnects/restarts,
  single decoder create/release; 60 Hz confirmed once; no failure lines.

### 4.7 Lifecycle/status/stop contract matrix outcome

All status/stop contracts in `m2-architecture.md` verified:

- `status` running exit 0 with all fields; stopped exit 3 with `-`/0 fields;
  stale exit 3 with old pid/output/mode/port/serial/source + `stale=yes`;
  malformed/foreign exit 1 `refused`, no mutation. `status` never mutated
  state/output/tunnel/signalled processes.
- `stop` running exit 0 (SIGTERM to verified matching host, exact cleanup);
  stale exit 0 (lock free, never signals recorded pid; cleans only flagged
  exact output/tunnel and deletes state); nothing-running exit 0 idempotent;
  malformed/foreign/alive-foreign-pid exit 1 refusal with no destructive
  action; repeated stop exit 0; lock released so next start succeeds.
- Second `start` while lock held exits 1, message references `status`/`stop`;
  state/output/children untouched; startup failure cleans exact output/state.
- Ownership/PID-reuse: state validation rejects `DP-2`, `vt-m0`, mismatched
  pid in output, missing fields, bad version, empty boot id, bad scale/mode/
  flags; alive foreign PID (real sleep, real ticks/boot id) was never signalled.

## 5. M2 exit-criteria and plan pass/fail

| Criterion (source) | Evidence | Verdict |
|---|---|---|
| Virtual output created/configured 1920×1200@60 scale 1, removed cleanly (A1/A3/OL-1/OL-3) | 76 ms ready; `vt-269078-e5ae2fc1` 1920×1200@60.0 scale 1; stop 63 ms exit0; exact cleanup; 30-min soak cleanup | **PASS** |
| State/status/lock, second start refusal (A2/OL-2) | `state-running.json`; status fields; second start exit1 with status/stop guidance; untouched state/monitors | **PASS** |
| Startup/error cleanup; test-pattern regression (A4/A5/OL-4/OL-5) | invalid device exit1 + exact cleanup; record spawn fail exit1 + cleanup; test-pattern no Hyprland output; SIGINT exit0 | **PASS** |
| Live `--no-adb` deterministic (A6/OL-6) | loopback: output/listen/token, 3 local protocol sessions, cleanup | **PASS** |
| Target-only real capture + readable window (B1/B2/CAP-1/CAP-2) | `capture-cursor-on.png` shows only virtual output static window readable; 1920×1200; full 30-min tablet stream decoded 108,000 frames at 59.7 fps | **PASS** (tablet visual via decoded stream, no photo) |
| Cursor included on/off, outside hidden (B3/CAP-3) | on vs outside localized 80 px at target; outside hidden; **off still included cursor** in final run | **FAIL (cursor-off)**; on/hide PASS |
| Frame format/pixel sanity (B4/CAP-4) | record ffprobe Main/1920×1200/yuv420p/tv/BT.709×3; PPM size 9216000 (1920×1200×4 raw), 9720000-byte P6; no tearing observed; static window capture stable | **PASS** |
| Capture-only verification path (B5/CAP-5) | `record --source hyprland` temp output + cleanup; `capture` PPM on/off; attach record without removal | **PASS** (live record frame count WARN) |
| 30-min 60 fps steady-state, bounded pipeline (C1/C2/C3/FPS-2/FPS-5) | 108,000 frames/1808.9 s=59.70 fps avg; send 59.71; capture 59.71; shown 59.74; frame total pass; drops 14 steady max6 (0.0131%); tablet drops0; latency no growth; host avg latency 42.6 >35 target | **PASS fps/drops/trend; WARN latency target** |
| Zero decoder errors / fatal crashes / runtime/app errors (C4/FPS-3) | soak 61 BLASTBufferQueue E; reconnect 7 BLASTBufferQueue E; 0 fatal/runtime/app; 1 harmless soak (3 reconnect) | **FAIL** |
| 60 Hz confirmed (C4) | 3/3 reconnect + 1/1 soak `applyRefreshRate: result=already-current mode=2 ... @60.0 Hz`, 0 failures; tablet baseline already 60 Hz (no 90→60 transition exercised) | **PASS** (baseline caveat) |
| Static content behavior (C5/FPS-4) | static-window capture succeeded (2 frames in output-lifecycle); early ad-hoc clean probe ~59.3 fps summary but unpreserved; preserved 22:24 probe contaminated by external M3 soak (not used) | **PARTIAL/WARN (clean long static cadence not established)** |
| Reconnect 3×8 s, same output, SPS/PPS+IDR, teardown (C6/RC-1) | 3 sessions, 480 frames each, same output/pid all snapshots, 3 decoder/stream logs, encoder/capture 3/3; first session 43.3 fps/11.1 s; logcat 7 BLAST errors | **FAIL (logcat); reconnect mechanics PASS** |
| Host latency instrumentation parseable (D1/LAT-1) | 361 periodic lines all fields present, 0 missing; summary fields present; avg/max recorded; totals consistent | **PASS** |
| Tablet instrumentation (D2/LAT-2) | 1,799 stats lines; shown/decode/drops/codec present; 0 drops | **PASS** |
| Camera glass-to-glass spot check (D3/LAT-3) | no camera/phone clock setup used | **NOT MEASURED** (honest gap) |
| Latency stability (LAT-4) | early 43.07 → late 42.53 ms; one interval max 157.39 ms | **PASS no growth; WARN >35 avg / 1 outlier** |
| Ctrl-C/SIGTERM/SIGHUP idle+streaming, bounded ≤5 s, exit0 cleanup (E1/E2/LC-1/LC-2/LC-3) | idle 88/71/74 ms; streaming 69/73/76 ms; all exit0, markers, exact cleanup, state gone, monitors/reverse restored | **PASS** |
| SIGKILL stale recovery start+stop (E3/LC-4/LC-5) | stale status exit3; stop and next-start exact old output+tunnel cleanup, new distinct output, protected mappings preserved, exit0 <5 s | **PASS** |
| Status/stop matrix + malformed/foreign/foreign-alive-pid refusal (E4/E5/LC-6/LC-7/LC-10/SAFE-4) | empty running/stale/stopped; refusals exit1 no mutation; foreign PID not signalled; state untouched; script audit 0 forbidden | **PASS** |
| ADB loss / cable unplug contract (E6/LC-8) | script never toggles USB/ADB; no physical unplug performed; loopback client disconnect/reconnect and device reconnect only | **NOT VERIFIED (manual gap)** |
| Startup failure cleanup (E7/LC-9) | invalid device + record spawn fail cleanup PASS | **PASS** |
| 30-min session leaves no orphan output/process/tunnel (E8/LC-11) | 1808.9 s soak exit0; exact cleanup; state/tunnel/output gone; baseline monitors; no relevant lingering processes; 29/29 checkpoints | **PASS** |
| Outputs preserved, tunnels preserved, `tcp:27100` untouched (F1/F2/SAFE-1/SAFE-2) | every run: DP-2/DP-3/DP-5 unchanged; all reverse baseline lines retained; protected diff empty; host mapping removed only exact port | **PASS** |
| Processes preserved/clean, no broad kills (F3/SAFE-3) | own PIDs only; no stray relevant vt-host/encoder; logged encoder PIDs gone; pre-existing processes untouched | **PASS** |

## 6. Latency / metrics summary

- **Host capture→send (`capture_to_send_*`, soak):** summary avg **42.56 ms**,
  max **157.39 ms**; steady periodic interval averages min/avg/max
  **40.80 / 42.63 / 57.63 ms**; interval max 157.39 ms in 1 of 358 steady
  intervals (>150 ms); early third 43.07 ms vs late third 42.53 ms (no growth).
  Target ≤35 ms is **not met** (WARN); bounded-pipeline/drop behavior works
  (14 steady drops, max 6 per interval, 0.0131%, no queue growth).
- **Tablet receive→decode:** 1-s stats average of averages min/avg/max
  **19.30 / 35.33 / 40.40 ms**; per-snapshot decode max min/avg/max
  **24.80 / 48.88 / 64.70 ms**. This is socket receipt→`releaseOutputBuffer`,
  not glass-to-glass.
- **Pipeline sum of averages:** ~42.6 + 35.3 = **~77.9 ms** before USB/panel
  scanout, above the 30–60 ms glass-to-glass target. Camera spot-check was
  **not measured**; no camera/phone clock pairing was available; this is
  reported honestly as a required manual procedure not performed (WARN/gap).
- **Throughput:** host 59.71 fps avg, 11.96 Mbps; tablet shown 59.74 fps avg
  (min 35.80 / max 65.90); 108,000 frames sent, 107,952 received/rendered at
  last stats with **0 drops**, 0 keyframe requests, codec `c2.mtk.avc.decoder`.
- **Capture:** 108,000 frames, 17 total capture drops (steady 14 max 6/interval);
  output RSS plateau ~40.9 MB; no host errors/panics/warnings.

## 7. Defects, risks, and unverified items

1. **M2-blocking — BLASTBufferQueue surface/decoder errors (C4/FPS-3/RC-1).**
   The pinned M2 APK produced `E BLASTBufferQueue: acquireNextBufferLocked:
   Can't acquire next buffer. Already acquired max frames 4 max:2 + 2` from
   `MainActivity`'s SurfaceView: **61 lines in the 30-min soak** (first at
   16:54:07.450, last 17:23:02.683; bursts across minutes 0–24 and 50–59, none
   minutes 25–49) and **7 lines in reconnect** (1 at session 1 start + 6 in a
   0.07 s burst at session 3 start). No fatal crash and no MediaCodec/CCodec
   errors; harmless `MediaCodec: no metrics handle found` =1 soak, 3 reconnect.
   This fails the explicit M2 Plan C4/FPS-3/RC-1 zero BLASTBufferQueue E/F
   criterion. Needs Android/surface-pipeline investigation (buffer count/
   acquisition/render cadence or SurfaceView queue pressure).
2. **M2-blocking (contract) — `capture --cursor off` still renders cursor.**
   Final output-lifecycle run recorded `capture --cursor off` with pointer at
   local (960,600); off-capture contained the same 80 cursor pixels at bbox
   `(955,590)-(963,609)` as `--cursor on`, while pointer-outside capture lacked
   them. Host logged `cursor=off`; off flag is not reliable under Hyprland
   0.57.2/wlr-screencopy in this run (an earlier non-authoritative run with a
   tracked pointer showed off hiding cursor once, indicating intermittent/
   environment-sensitive behavior). Cursor-on and pointer-outside semantics
   pass; the off/no-cursor contract needs fixing or documenting a compositor
   limitation.
3. **Latency target not met / glass-to-glass unmeasured.** Host capture→send
   avg 42.6 ms exceeds the 35 ms target (WARN, still under 80 ms FAIL threshold;
   one 157 ms max interval, not sustained); tablet receive→decode avg 35.3 ms;
   sum of averages ~78 ms before USB/scanout. Camera spot-check required by
   M2 plan D3/LAT-3 was **not performed** (no phone/camera synchronized clock
   filming); pipeline-only numbers reported. Consider latency optimization
   (capture/encoder path or measurement endpoints) and perform camera check.
4. **Live `record` starts its deadline before content/window startup.**
   `record --source hyprland --seconds 5` produced 201 frames (x264) / 236
   (VAAPI) vs nominal 300; attach record 3 s produced 172/180; temp output
   cleanup and ffprobe metadata are correct. WARN: frame count depends on
   window startup/damage timing. Consider waiting for first frame/warmup or
   not treating `--seconds` as strict frame-count for live capture.
5. **Reconnect first session timing degraded.** Final reconnect run session 1
   took 11.1 s for 480 frames (43.3 fps avg, shown fps min 10–16 early),
   sessions 2/3 were 8.1/8.2 s (59.4/58.5 fps). Session 3 also logged 60 startup
   dropped frames (app queue startup; steady drop delta 0, below >120 WARN
   threshold). Clean 3×8 s cadence at steady 60 fps was not uniform on the
   first session; investigate startup/capture load if reconnect must be exactly
   8 s per session.
6. **Version strings.** Frozen host reports `vt-host 0.1.0`; frozen APK
   `versionName=0.1.0-m1` (script expected placeholder `0.2.0-m2`), so
   `apk_version` WARN in every device mode. Bump/align M2 version metadata if
   these artifacts are to be published as M2. Workspace later moved to M3
   `0.3.0-m3` externally.
7. **Code-freeze / environment violation (major process risk).** Concurrent
   M3 work changed production sources, rebuilt `target/release/vt-host`
   (sha `ffc1db...`), rebuilt/installed an M3 APK (`e5f890...`,
   `versionName=0.3.0-m3`), transiently ran M3 tests on the same machine
   (including an orphaned `target/debug/vt-host` PID 194935), and immediately
   after our soak started an external M3 soak (PID 323938, default state dir,
   output `vt-323938-6c7b4b69`, tunnel `tcp:43629`) which overwrote the device
   APK again at 17:24:23 local / 22:24:23 UTC. Verification pinned and verified frozen M2 artifacts
   for all accepted runs and restored the frozen APK after the first overwrite;
   it never touched/killed the external M3 process/output/tunnel. Our
   static-screen ad-hoc probe at 22:24:54 ran during that external soak and is
   marked contaminated/not used. Current workspace/device at report time are
   M3, not M2. Future freeze enforcement/single-owner coordination is required
   before re-running acceptance.
8. **Manual ADB-loss/cable-unplug not exercised.** No USB unplug or ADB
   disconnect was performed (script safety rule: never toggles USB/ADB; no
   operator available). The pinned contract (session ends cleanly, output/
   state remain, no auto tunnel re-add; SIGINT/stop then cleans up; next start
   re-creates tunnel) is implemented and unit/loopback reconnect paths were
   exercised, but physical ADB loss/replug behavior remains **unverified**.
9. **Static-screen cadence evidence incomplete.** `capture` on a static window
   produced 2 stable frames; soak used a 1 Hz clock stimulus (plus cursor
   placement/captures in output-lifecycle) and sustained 59.7 fps capture.
   A preserved clean long static-screen fps run is not available (the 22:24
   preserved probe collided with the external M3 soak and is invalid).
   Architecture does not pin static cadence beyond no freeze; recommend clean
   static repeat after isolation.
10. **60 Hz transition path not re-exercised.** Device baseline was already in
    60 Hz mode (`mActiveModeId=2`, DisplayMode id 1 1200×1920@60; override
    refresh 60), so all sessions logged `applyRefreshRate: result=already-current
    mode=2 ... 60.0 Hz`. 90→60 transition behavior remains unexercised.
11. **No tablet visual photo/camera.** Readability was verified from host
    captured PNG (real virtual output text) and decoded-frame/liveness stats
    (108,000 frames, 0 drops, 60 Hz); no tablet photograph or camera sample
    was captured by Verification.

**Recommended next step:** Fix/investigate BLASTBufferQueue surface errors and
the `capture --cursor off` flag, perform the camera spot check and physical
ADB-loss check on an isolated frozen M2 environment, then rerun the M2
acceptance suite; do not treat concurrent M3 workspace/device state as the M2
artifact.

## 8. Evidence index (authoritative runs, `/tmp/vt-verify/`)

```text
baseline-m2-freeze/
  README.txt monitors-baseline.json reverse-baseline.txt protected-baseline.txt
  device.txt display-before.txt host-version.txt host-help.txt
  frozen-artifacts.sha256 install-final-apk.log reinstall-frozen-m2-after-m3-overwrite.log
frozen-artifacts/
  vt-host (07cb39d8... 2,720,936 bytes)
  app-debug.apk (463833f5... 2,470,864 bytes)
20261229T215205Z-record/
  summary.txt checks.tsv commands.log artifacts.sha256
  host-synthetic-x264.log host-synthetic-vaapi.log host-live-x264.log host-live-vaapi.log
  host-live-fail.log record-*.h264 ffprobe-*.txt host-errors-*.txt
  monitors-before/during/after.json reverse-before/after.txt script-audit.txt
20261229T215227Z-output-lifecycle/
  summary.txt checks.tsv commands.log state-running.json status-running.txt
  stop-running.log startup-fail.log test-pattern.log
  monitors-before/during/after.json, monitors-*-after.json
  cap-cursor-on/ cap-cursor-off/ cap-cursor-outside/ capture-cursor-on.png
  cursor-positions.txt cursor-*-verdict.txt record-attach.h264 ffprobe-attach.txt
  reverse-before/after*.txt processes-*.txt script-audit.txt
20261229T215237Z-loopback/
  summary.txt checks.tsv commands.log host.log host-metrics.txt
  client-session-{1,2,3}.json/.log protocol_client.py
  monitors-before/during/after*.json state-running/after-session-*.json
  reverse-before/after.txt processes-*.txt script-audit.txt
20261229T215259Z-lifecycle/
  summary.txt checks.tsv commands.log host-idle-*.log host-stream-*.log
  stop-*.log status-*.txt state-fixtures/ (malformed/foreign/foreign-alive)
  monitors-*.json reverse-*.txt processes-*.txt script-audit.txt
20261229T215315Z-reconnect/
  summary.txt checks.tsv commands.log host.log host-metrics.txt summaries.txt
  logcat.txt logcat-metrics.txt logcat-errors.txt logcat-decoder.txt logcat-display.txt
  monitors-session-* start/end.json state-session-*.json monitors-after.json
  reverse-before/after.txt apk-preflight.txt processes-*.txt script-audit.txt
20261229T215405Z-soak/ (30-minute final run)
  summary.txt checks.tsv commands.log host.log host-metrics.txt
  stream-series.txt summaries.txt encoder-events.txt soak-checkpoints.txt
  logcat.txt logcat-metrics.txt logcat-errors.txt logcat-harmless.txt
  logcat-decoder.txt logcat-display.txt logcat-app.txt
  monitors-before/during/after.json state-running.json status-after.txt
  reverse-before/after.txt protected-*.txt protected-diff.txt
  apk-preflight.txt processes-*.txt script-audit.txt
manual-static-probe-20261229T222454Z-CONTAMINATED/
  CONTAMINATED.txt (external M3 soak overlap; not used)
```

The final summary logs for all modes are also copied at `/tmp/vt-final-<mode>.out`.
No leftover output/state/tunnel/process from any Verification run remains.
External M3 activity (PID 323938, output `vt-323938-6c7b4b69`, tunnel
`tcp:43629`, M3 APK `0.3.0-m3` installed 17:24:23 local / 22:24:23 UTC) started after our soak and is preserved untouched
as external activity.
