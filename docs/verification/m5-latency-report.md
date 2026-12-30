# Latency pass verification report (MPEG-TS framing + encoder warmup gate)

_Status: independent soak verification on frozen artifacts (branch `latency`, tag
`latency-rc1`, commit `afedc60`; re-verification after the MPEG-TS demuxer fix on
commit `ea66363`, see §9). Date: 2026-12-30 (UTC). Owner: Verification team. No
`host/`, `android/`, `protocol/`, or architecture files were edited; no git
commits/merges/tags were created; no cursor movement, `adb reverse --remove-all`,
or `tcp:27100` changes were performed._

## 1. Verdict

**Overall: FAIL (strict soak criterion).**

_Re-run after MPEG-TS demuxer fix (commit `ea66363`, §9): **FAIL (strict)**._
The latency win improved further to **23.85 ms** capture→send (inside the 22–28 ms
target), host steady-state capture drops fell to **0**, and cleanup/safety held.
However the stability fix did **not** clear the strict zero-drop assertions:
**115 steady-state tablet drops** (3 bursts), **4 keyframe requests** (1 startup +
3 steady-state drop-to-keyframe events), **3 decode stalls** (max reported
574.1 ms), and **9 `E BLASTBufferQueue`** lines remain. See §9 for the full
re-run metrics and comparison against the prior failing soak below._

The **latency win itself is confirmed**: over 1,800 s the clean rerun measured
capture→send **27.67 ms avg** (25.16 ms avg in the first, load-contaminated
attempt) vs the M3 baseline **41.71 ms** — a **33.7%** (clean) / **39.7%**
(first attempt) reduction. Cleanup/safety invariants held in both runs.

However, the requested PASS condition (`latency win holds + 0 drops + 0 BLAST +
clean cleanup over the soak`) is **not** met in either 30-minute soak:

- **Drops are non-zero**: clean rerun tablet `dropped=434` (received 107,240;
  rendered 106,804; 11 keyframe requests), host capture drops `30` total with
  **11 steady-state** after the first interval; clean summary
  `capture_to_send_avg_ms=27.67` is also outside the expected 22–26 ms band.
- **BLAST E lines are non-zero**: clean rerun **12 `E BLASTBufferQueue`** lines
  (first attempt 16), all the same SurfaceView
  `acquireNextBufferLocked: Can't acquire next buffer. Already acquired max
  frames 4 max:2 + 2` line. Because this run has visible impact (drops and
  500 ms decoder stalls), the dated M3-r2 benign BLAST refinement does not
  apply either.
- **Decode latency is above the ~30 ms expectation**: clean rerun mean
  **35.53 ms** (M3 hour soak: 34.83 ms), max reported single sample **592.6 ms**,
  with 8 stall samples of 185–540 ms coinciding with tablet drop events.

The strict per-criterion results are:

| Required check | Clean rerun | Attempt 1 (contaminated) | Result |
|---|---|---|---|
| Frozen host `0.4.0-m4`, pinned APK installed | sha256 match | sha256 match | **PASS** |
| Wall clock ~1800 s | 1799.700 s session / 1802.066 s process | 1799.800 s / 1802.319 s | **PASS** |
| Capture→send avg ~22–26 ms | **27.67 ms** (max 312.63) | **25.16 ms** (max 266.02) | **FAIL** (clean band; win vs M3 holds) |
| Per-stage capture / encode / send recorded | 0.22 / 27.13 / 0.32 ms avg | 0.09 / 24.71 / 0.36 ms avg | **PASS** (recorded) |
| Shown fps ~60, no sustained <55 | avg **59.32**, min 0.00, max 67.10; 51/1792 <55, longest run 5 samples | avg 58.11; 188/1792 <55, longest run 22 samples | **PASS (clean)** / FAIL (attempt 1) |
| Startup drops 0, steady-state drops 0 | first snapshot dropped 0, but 28 drops at ~23 s; **total 434**; host capture 19 first interval + **11 steady** | first snapshot 0; total 193; host capture 8 + **23 steady** | **FAIL** |
| Decode avg ~30 ms | **35.53 ms** mean; max 592.6 ms | 35.10 ms; max 569.2 ms | **FAIL** |
| 0 `E BLASTBufferQueue` lines | **12 E**, 0 F | **16 E**, 0 F | **FAIL** |
| 0 non-BLAST decoder E/F lines | **0** (1 harmless `MediaCodec: no metrics handle found` W) | **0** (1 W) | **PASS** |
| Clean cleanup / safety | all invariants held | all invariants held | **PASS** |
| Glass-to-glass camera latency | not measured (manual) | not measured (manual) | **PENDING (manual)** |

The primary required soak is the clean rerun (§4). The first attempt (§5) is
reported transparently and excluded from the verdict because another concurrent
M5 build/test session ran on the same machine during it.

## 2. Frozen artifacts and preflight

Baseline commands:

```bash
sha256sum target/release/vt-host android/app/build/outputs/apk/debug/app-debug.apk
./target/release/vt-host --version
hyprctl -j monitors
adb -s XCD1101AC825403908 reverse --list
adb -s XCD1101AC825403908 install -r \
  android/app/build/outputs/apk/debug/app-debug.apk
adb -s XCD1101AC825403908 shell pm path dev.virtualtablet
adb -s XCD1101AC825403908 exec-out cat <device-base.apk> | sha256sum
adb -s XCD1101AC825403908 shell \
  'dumpsys power | grep -E "mWakefulness=|mHoldingDisplaySuspendBlocker"; \
   settings get system accelerometer_rotation; settings get system user_rotation; \
   getprop ro.build.version.release; cat /proc/sys/kernel/random/boot_id'
ls -la /run/user/1000/virtualtablet
```

Recorded preflight (`/tmp/vt-verify-latency/preflight/`):

| Item | Result |
|---|---|
| Host | `target/release/vt-host` sha256 `96083e7e370b8a044f4ad892a82b31a9745fc74d552203e1dde5e31505e2076c`, size 3,341,952 B, `--version` = `vt-host 0.4.0-m4` |
| APK | local sha256 `fc89dbf099747a8782095d01b047c05332617d38705e4f0be5fd63196c166949` (pinned, matched), size 2,496,705 B; `adb install -r` = `Success`; installed device `base.apk` sha256 identical; `dumpsys package` versionName `0.4.0-m4`, versionCode 4 |
| Baseline outputs | `DP-2`, `DP-3`, `DP-5` (all 1920x1080@60; `DP-3` focused) |
| Baseline reverse | **empty** (`adb reverse --list` had no mappings; `UsbFfs tcp:27100 tcp:27100` was not present on this host/device at preflight) |
| Protected `tcp:27100` | not present before or after either run; never touched/created/removed |
| Tablet | `XCD1101AC825403908`, `device`, Awake, `mHoldingDisplaySuspendBlocker=true`, Android 14 / SDK 34, boot id `830ca85c-ee42-4025-864e-2b74e7d6f527` |
| Runtime state | No `state.json`; `/run/user/1000/virtualtablet` contained only `host.lock`, `last-session.json` |
| Stray processes | No run-relevant `vt-host`/encoder at start. In the clean rerun an unrelated pre-existing `/tmp/vt-m5/target/debug/vt-host` test double (pid 1400058, `--no-adb --source test-pattern`, other runner) was present before and after and is not part of this run |
| Hashes after | Host and APK hashes identical before/after both runs |

## 3. Exact commands and runs

Harness created for this verification (owned paths only):

- `scripts/verify/latency_soak.sh` — preflight, logcat, host launch, animated
  stimulus on the host's own virtual output, wait/cleanup/snapshots, analyzer.
- `scripts/verify/latency_analyze.py` — parses host log, stats JSONL, logcat,
  monitor/reverse/process snapshots; writes `checks.tsv`, `metrics.json`,
  `summary.txt`.

Primary clean soak command:

```bash
VT_PREFLIGHT_DIR=/tmp/vt-verify-latency/preflight \
  scripts/verify/latency_soak.sh --seconds 1800 --log-root /tmp/vt-verify-latency
# host command recorded in <run>/commands.log:
/home/christo/Work/virtualtablet/target/release/vt-host \
  --runtime-dir /run/user/1000/virtualtablet start --source hyprland \
  --device XCD1101AC825403908 --port 0 --mode auto --target-fps 60 \
  --stats-interval 5 \
  --stats-file /tmp/vt-verify-latency/20261230T171513Z-soak/host-stats.jsonl \
  --once --seconds 1800
```

Filtered logcat started by the harness (no `logcat -c`, `-T 1`):

```bash
adb -s XCD1101AC825403908 logcat -v threadtime -T 1 '*:S' \
  VTSession:V VTMain:V AndroidRuntime:V CCodec:V CCodecBuffers:V MediaCodec:V \
  BLASTBufferQueue:V > <run>/logcat.txt
```

Analyzer:

```bash
python3 scripts/verify/latency_analyze.py \
  /tmp/vt-verify-latency/20261230T171513Z-soak 1800
```

Runs:

| Run | Directory | UTC window | Session / port / output | Role |
|---|---|---|---|---|
| **Clean rerun (primary)** | `/tmp/vt-verify-latency/20261230T171513Z-soak` | 17:15:14–17:45:16 | `596b29305498e10a` / 45175 / `vt-1496585-d7396962` | Basis of verdict |
| Attempt 1 | `/tmp/vt-verify-latency/20261230T164332Z-soak` | 16:43:33–17:13:36 | `3c4d3b92de482673` / 37957 / `vt-1365205-77793209` | Excluded (concurrent M5 build/test load) |

## 4. Primary clean soak results (17:15:14–17:45:16 UTC)

Run directory `/tmp/vt-verify-latency/20261230T171513Z-soak`, host pid 1496585,
one session throughout, negotiated native `1920x1200@60`, H.264 Main 12 Mbps,
GOP 60, `color=bt709/tv`, outputs `vt-1496585-d7396962` (1920x1200@60 scale 1).
Host log 2,202 lines / 351,449 B; filtered logcat 125 lines / 13,683 B; stats
file 360 records (359 interval + 1 summary), mode `0600`, 0 bad lines, no token.

Raw host summary line:

```text
stream summary: 107289 frames, 2685.52 MB sent, 1799.7 s, 59.6 fps average,
send_fps=59.62 send_mbps=11.94 capture_fps=59.62 capture_drops=30
capture_to_send_avg_ms=27.67 capture_to_send_max_ms=312.63
capture_ms_avg=0.22 capture_ms_max=23.82
encode_ms_avg=27.13 encode_ms_max=311.57
send_ms_avg=0.32 send_ms_max=7.20 color=bt709/tv
```

Wall clock: host log `session duration limit reached: wall_clock=1800 s`;
summary duration **1799.700 s**; stats summary duration 1799.672 s; end-to-end
process wall 17:15:14.244–17:45:16.310 UTC = **1802.066 s**.

| Metric | Value |
|---|---|
| Frames sent / bytes | 107,289 frames / 2,685.52 MB / 11.94 Mbps |
| Capture→send avg / max | **27.67 ms** / **312.63 ms**; interval avg mean 27.69, min 23.68, max 40.68; max median 44.65 ms |
| Per-stage avg / max | capture **0.22** / 23.82 ms; encode **27.13** / 311.57 ms; send **0.32** / 7.20 ms; avg sum 27.67 = total 27.67 |
| Latency drift | first half 27.591 ms vs second half 27.793 ms (drift **+0.20 ms**; no growth) |
| Host interval FPS | send mean 59.62 (min 46.64, max 60.18; 5/359 intervals <55); capture mean 59.63 (4/359 <55) |
| Host capture drops | 30 total: **19** in first interval + **11 steady-state** across 7 intervals with drops |
| Tablet shown FPS | 1,792 samples: mean **59.32**, min **0.00** (one zero sample at a drop event), max 67.10; 51 samples <55 (2.8%), longest run <55 = **5 samples (~5 s)** |
| Tablet counters | received **107,240**; rendered **106,804**; **dropped 434**; first snapshot dropped **0**; keyframe requests **11** |
| Tablet decode | mean **35.53 ms** (M3 baseline 34.83 ms), sample mean min 0.00 / max 540.60; max reported single **592.6 ms**; 8 stall samples 185–540 ms overlapping drop events |
| Host↔tablet frame match | host sent 107,289 vs tablet received 107,240 (diff 49, telemetry lag within 536 allowed) |
| Logcat BLAST | **12 `E BLASTBufferQueue`**, 0 F; all `[SurfaceView[dev.virtualtablet/dev.virtualtablet.MainActivity]#1] ... acquireNextBufferLocked: Can't acquire next buffer. Already acquired max frames 4 max:2 + 2`, spread 12:20:49–12:41:22 local |
| Other logcat errors | **0 non-BLAST E/F**; 1 harmless W `MediaCodec: no metrics handle found`; 0 fatal/crash markers |
| Lifecycle / refresh / color | 1 decoder (`c2.mtk.avc.decoder`), 1 `VTMain stream started`, `applyRefreshRate result=already-current`, `setFrameRate applied fps=60`, color metadata `color-standard=1 range=2 transfer=3 dataspace=260` |
| RSS checkpoints (6) | host 41.0→41.2 MB; ffmpeg 135.2→126.3 MB; tablet 153.7→165.9 MB (bounded) |
| Cleanup | host exit **0**; cleanup complete: tunnel tcp:45175 removed, output removed, state removed; encoder 1/1, capture 1/1; app alive pid 5763 |
| Safety | `DP-2/DP-3/DP-5` unchanged (same keys); focus restored to `DP-3`; reverse before `[]` after `[]` (protected `tcp:27100` absent before/after); `state.json` absent; runtime dir only `host.lock`, `last-session.json`; no leftover process from this run (unrelated pre-existing M5 pid 1400058 noted); artifact hashes unchanged |

The 11 keyframe requests and tablet drops occurred in bursts: t≈23 s (28 drops),
t≈10.8 min (19), t≈15.7–16.0 min (9+60), t≈16.8 min (55), t≈24.8–25.0 min
(45+4+64+3), t≈26.0–26.1 min (30+1+37), t≈28.8–29.0 min (47+2+29). Host
capture had no drops from 17:30:22 onward; tablet drops continued, coinciding
with decoder stalls of ~500 ms. System load during the run was already elevated
(`load.tsv`: 1.96 at start rising to 7.44 at +15 min, 5.47 at +25 min), so
environmental CPU contention is a plausible contributor; the raw run still
fails the stated zero-drop / zero-BLAST / 22–26 ms assertions.

## 5. Attempt 1 (excluded: concurrent M5 build/test load)

Run `/tmp/vt-verify-latency/20261230T164332Z-soak` (16:43:33–17:13:36 UTC) was a
complete 30-minute soak with the same frozen host/APK and harness, but another
OpenCode session was building and testing an unrelated M5 worktree
(`/tmp/vt-m5`, files modified 11:49–12:05 local; `/tmp/opencode/m5-*.log`) and
an unrelated M5 debug `vt-host` process appeared mid-run (pid 1400058,
`--no-adb --source test-pattern`). Failures clustered in that overlap:
severely degraded intervals at 16:48–16:52 UTC (send_fps min 27.21, latency
max 266 ms, capture drops 8→31) and residual slow intervals through 17:04 UTC.
It is retained as evidence and excluded from the verdict.

Raw metrics attempt 1:

```text
stream summary: 104477 frames, 2615.12 MB sent, 1799.8 s, 58.0 fps average,
send_fps=58.05 send_mbps=11.62 capture_fps=58.06 capture_drops=31
capture_to_send_avg_ms=25.16 capture_to_send_max_ms=266.02
capture_ms_avg=0.09 capture_ms_max=50.79
encode_ms_avg=24.71 encode_ms_max=240.19
send_ms_avg=0.36 send_ms_max=15.29 color=bt709/tv
```

Tablet: shown fps avg 58.11 (min 17.90, max 67.80), 188/1792 samples <55,
longest run 22 samples; received 104,417 / rendered 104,223 / **dropped 193**;
decode avg 35.10 ms, max reported 569.2 ms; keyframe requests 7. Logcat:
**16 E BLASTBufferQueue**, 0 non-BLAST E/F, 1 W. Cleanup/safety all PASS
(exit 0, DP-2/DP-3/DP-5 unchanged, reverse before/after empty, state removed,
hashes unchanged). Host capture drops: 8 first interval + **23 steady-state**.

## 6. Comparison against M3 baseline and latency improvement

M3 baseline from `docs/verification/m3-report-r2.md` (§1, §3.1): one-hour soak
with frozen M3 host/APK, capture→send avg **41.71 ms**, max 234.88 ms, decode
avg **34.83 ms**, send 59.84 fps, 0 tablet drops, 32 benign E BLAST lines
under the dated refined criterion (zero visible impact).

| Metric | M3 baseline (r2) | Attempt 1 (contaminated) | Clean rerun |
|---|---|---|---|
| Capture→send avg | 41.71 ms | 25.16 ms | 27.67 ms |
| Delta vs M3 | — | **−16.55 ms (−39.7%)** | **−14.04 ms (−33.7%)** |
| Capture→send max | 234.88 ms | 266.02 ms | 312.63 ms |
| Decode avg | 34.83 ms | 35.10 ms | 35.53 ms |
| Tablet dropped | 0 | 193 | 434 |
| E BLASTBufferQueue | 32 (benign, zero impact) | 16 | 12 (with visible drops) |
| Host capture drops | 15 (6 steady) | 31 (23 steady) | 30 (11 steady) |

The ~24 ms steady-state figure from the 60 s device smokes and the ~27.7 ms
clean-soak average both represent a large reduction from M3's 41.7 ms; the
remaining latency is overwhelmingly encoder time (clean run: capture 0.22 ms,
encode 27.13 ms, send 0.32 ms). The soak did not reproduce the 22–26 ms band in
its clean rerun, and the long-duration stability assertions failed.

## 7. Remaining manual step: glass-to-glass latency

**Not measured; not attempted.** All numbers above are internal
host/tablet telemetry (capture→send and decoder time) and exclude compositor
scanout, USB transport, tablet display scanout, and camera exposure. A
glass-to-glass measurement must still be performed manually with a high-speed
camera (e.g., filming a millisecond clock/LED event on the host display and the
corresponding mirror on the tablet, then counting frames). This remains
PENDING for the latency pass.

## 8. Evidence files

- Report: `docs/verification/m5-latency-report.md`
- Harness: `scripts/verify/latency_soak.sh`, `scripts/verify/latency_analyze.py`
- Preflight: `/tmp/vt-verify-latency/preflight/` (`hashes-before.txt`,
  `host-version.txt`, `monitors-before.json`, `reverse-before.txt`,
  `install.txt`, `installed-apk.txt`, `installed-version.txt`,
  `tablet-state-before.txt`, `runtime-dir-before.txt`)
- Clean rerun: `/tmp/vt-verify-latency/20261230T171513Z-soak/` (`host.log`,
  `host-stats.jsonl`, `logcat.txt`, `commands.log`, `checks.tsv`,
  `metrics.json`, `summary.txt`, `monitors-before/after.json`,
  `reverse-before/after.txt`, process/RSS/load snapshots,
  `hashes-before/after.txt`)
- Attempt 1: `/tmp/vt-verify-latency/20261230T164332Z-soak/` (same artifacts)

## 9. Re-verification after MPEG-TS demuxer fix (commit `ea66363`)

_Date: 2026-12-30 (UTC). Branch `latency`, commit `ea66363` (demuxer fix for
intermittent truncated large keyframes). No commits/merges/tags created; no
cursor movement, `adb reverse --remove-all`, or `tcp:27100` changes performed._

### 9.1 Verdict

**Re-run verdict: FAIL (strict stability criterion), with the latency win intact
and materially improved stability versus the prior soak.**

- **Latency PASS**: capture→send **23.85 ms avg** (max 297.44 ms) over 1,799.7 s
  — inside the 22–28 ms target and a **42.8% reduction** vs the M3 baseline
  (41.71 ms) and **13.8% lower** than the prior clean soak (27.67 ms). Drift
  +0.16 ms across the 30 minutes.
- **Host-side startup-only drops PASS**: host capture drops **18 total, all in
  the first interval**, **0 steady-state** after interval 1 (prior soak: 11
  steady-state).
- **Strict stability FAIL**: the tablet still shows **115 steady-state drops**
  (startup drop 0), **3 steady-state drop-to-keyframe requests** (4 requests
  total including 1 at startup), **3 decode-stall spikes** (350.6/535.2/506.3 ms
  avg; 564.1/574.1/531.7 ms max), and **9 `E BLASTBufferQueue`** lines. The
  requested `0 drop-to-keyframe events + 0 steady-state tablet drops + no decode
  stalls + 0 BLAST` PASS condition is not met.
- **Cleanup/safety PASS**: host exit 0, tunnel `tcp:42283`/output/state removed,
  `DP-2`/`DP-3`/`DP-5` unchanged, focus restored to `DP-2`, reverse empty
  before/after, `tcp:27100` untouched, artifacts unchanged.

Retest caveat: host load was elevated during this run (loadavg `2.42` at start
rising to `5.25` at +25 min, `3+` compiler processes, and the unrelated
pre-existing `/tmp/vt-m5` debug `vt-host` test double pid 1400058 present before
and after). This may contribute to device-side stalls, but the raw run is
reported as measured and still fails the strict criterion. A clean-host rerun
would be needed to separate environment from any remaining tablet-side issue.

### 9.2 Frozen artifacts and preflight

```bash
./target/release/vt-host --version
# vt-host 0.4.0-m4
sha256sum target/release/vt-host android/app/build/outputs/apk/debug/app-debug.apk
# host: 414c2936b1ae60da10644fd9fa09a86eb34f3a20aa669aa48cfe403d6e7c3e86 (3,357,568 B)
# APK:  fc89dbf099747a8782095d01b047c05332617d38705e4f0be5fd63196c166949 (pinned, matched)
adb -s XCD1101AC825403908 install -r android/app/build/outputs/apk/debug/app-debug.apk
# Success; installed device base.apk sha256 identical, versionName=0.4.0-m4
```

- Baselines: `DP-2`, `DP-3`, `DP-5` (all 1920x1080@60); focused before/after
  `DP-2`; reverse before/after **empty**; protected `tcp:27100` absent
  before/after and never touched.
- Tablet: `XCD1101AC825403908`, `device`, Awake,
  `mHoldingDisplaySuspendBlocker=true`, Android 14, boot id
  `830ca85c-ee42-4025-864e-2b74e7d6f527`.
- Runtime state: no `state.json`; runtime dir only `host.lock`, `last-session.json`.
- Fresh preflight directory: `/tmp/vt-verify-latency/preflight-r2/`.

### 9.3 Exact command and run

```bash
VT_PREFLIGHT_DIR=/tmp/vt-verify-latency/preflight-r2 \
  scripts/verify/latency_soak.sh --seconds 1800 --log-root /tmp/vt-verify-latency
# host command recorded in <run>/commands.log:
/home/christo/Work/virtualtablet/target/release/vt-host \
  --runtime-dir /run/user/1000/virtualtablet start --source hyprland \
  --device XCD1101AC825403908 --port 0 --mode auto --target-fps 60 \
  --stats-interval 5 \
  --stats-file /tmp/vt-verify-latency/20261230T181602Z-soak/host-stats.jsonl \
  --once --seconds 1800
```

- Run directory: `/tmp/vt-verify-latency/20261230T181602Z-soak`
- UTC window: `18:16:03.987`–`18:46:06.083`; session `6b15980749938f31`, host
  pid 1632886, port `42283`, output `vt-1632886-8a9a2d3e`.
- Negotiated native `1920x1200@60`, H.264 Main 12 Mbps, GOP 60,
  `color=bt709/tv`, source `hyprland/vt-1632886-8a9a2d3e`.
- Filtered logcat (no `logcat -c`, `-T 1`) tags: VTSession, VTMain,
  AndroidRuntime, CCodec, CCodecBuffers, MediaCodec, BLASTBufferQueue.
- Stats file: 360 records (359 intervals + 1 summary), mode `0600`, 0 bad lines,
  no token/secret.
- Analyzer: `python3 scripts/verify/latency_analyze.py <run-dir> 1800` →
  **FAIL (PASS=42 WARN=0 FAIL=5)**. Analyzer was updated in owned
  `scripts/verify/` to accept the requested 22–28 ms band and add explicit
  steady-state keyframe-request and decode-stall checks; run logs unchanged.

### 9.4 Results

Raw host summary:

```text
stream summary: 107576 frames, 2693.07 MB sent, 1799.7 s, 59.8 fps average,
send_fps=59.78 send_mbps=11.97 capture_fps=59.78 capture_drops=18
capture_to_send_avg_ms=23.85 capture_to_send_max_ms=297.44
capture_ms_avg=0.05 capture_ms_max=15.86
encode_ms_avg=23.47 encode_ms_max=296.52
send_ms_avg=0.33 send_ms_max=6.24 color=bt709/tv
```

Wall clock: session limit `wall_clock=1800 s`; summary duration **1799.700 s**;
stats summary 1799.676 s; process wall **1802.096 s**
(`18:16:03.986829Z`–`18:46:06.083040Z`).

| Metric | Re-run (ea66363) | Result vs requested check |
|---|---|---|
| Frames sent / bytes | 107,576 / 2,693.07 MB / 11.97 Mbps | — |
| Capture→send avg / max | **23.85 ms** / **297.44 ms** | **PASS** (22–28 ms) |
| Per-stage avg / max | capture 0.05 / 15.86; encode 23.47 / 296.52; send 0.33 / 6.24 ms (sum 23.85) | **PASS** (recorded) |
| Latency drift | first half 23.777 vs second half 23.941 ms (**+0.164 ms**); interval avg min 21.01 / max 32.72 | **PASS** (stable) |
| Host FPS | send mean 59.78 (min 48.51, max 60.15; 4/359 <55); capture mean 59.79 (3/359 <55) | **PASS** |
| Host capture drops | 18 total: **18 in first interval + 0 steady-state** (startup overwrites) | **PASS** (startup only) |
| Tablet shown FPS | mean **59.74**, min 17.90, max 65.90; 24/1792 <55 (1.3%), longest run 7 samples | **PASS** (~60) |
| Tablet counters | received 107,537; rendered 107,421; **dropped 115**; startup dropped **0**, **steady-state 115** | **FAIL** (0 steady-state required) |
| Keyframe requests | **4 total**: #1 at startup, **#2/#3/#4 steady-state** at drop events | **FAIL** (0 drop-to-keyframe required) |
| Tablet decode | mean **35.89 ms**, min sample 18.10, max sample 535.20, max single reported **574.1 ms**; 3 stall samples at indices 888/1443/1458 | **FAIL** (spike >150 ms; analyzer mean band 25–35 also exceeded) |
| Logcat BLAST | **9 `E BLASTBufferQueue`**, 0 F (all `acquireNextBufferLocked: Can't acquire next buffer. Already acquired max frames 4 max:2 + 2`) | **FAIL** (0 E required) |
| Other logcat E/F | **0 non-BLAST E/F**; 1 harmless W `MediaCodec: no metrics handle found`; 0 fatal | **PASS** |
| Lifecycle/refresh/color | 1 decoder `c2.mtk.avc.decoder`; 1 stream started; refresh `already-current`; `setFrameRate fps=60`; color metadata std1/range2/transfer3/dataspace260 | **PASS** |
| Cleanup/safety | host exit 0; tunnel `tcp:42283`/output/state removed; encoder 1/1, capture 1/1; app alive pid 7095; DP-2/3/5 unchanged; reverse empty; tcp:27100 untouched; no leftover own process; hashes unchanged | **PASS** |
| Glass-to-glass latency | not measured (manual) | **PENDING (manual)** |

Drop/keyframe/stall timeline (tablet stats are ~1 s samples):

- Startup: 1 keyframe request (`request #1`) at stream start, **0 tablet
  drops**, host 18 startup capture overwrites only in interval 1.
- ~sample 888 (~14.9 min): `request #2` → shown 27.6 fps, decode avg 350.6 /
  max 564.1 ms, dropped **0→39** (39 drop burst).
- ~sample 1443 (~24.1 min): `request #3` → shown 17.9 fps, decode avg 535.2 /
  max 574.1 ms, dropped **39→86** (47 drop burst).
- ~sample 1458 (~24.3 min): `request #4` → shown 18.0 fps, decode avg 506.3 /
  max 531.7 ms, dropped **86→115** (29 drop burst).
- Decode stalls were 3 isolated spike samples (no consecutive >60 ms run);
  each overlapped a drop burst. The 9 BLAST E lines span local `13:29:33`–
  `13:44:07` (UTC `18:29:33`–`18:44:07`).
- Host↔tablet frame match: sent 107,576 vs received 107,537 (diff 39, within
  end-of-session telemetry lag allowance 538).
- RSS checkpoints: host 40.7→40.9 MB; ffmpeg 126.4→127.5 MB; tablet
  153.7→160.6 MB (bounded).

### 9.5 Comparison vs prior soak and M3 baseline

| Metric | M3 baseline (r2) | Prior clean soak (afedc60) | Re-run (ea66363) | Change vs prior clean |
|---|---|---|---|---|
| Capture→send avg | 41.71 ms | 27.67 ms | **23.85 ms** | **−3.82 ms** (inside 22–28) |
| Capture→send max | 234.88 ms | 312.63 ms | 297.44 ms | −15.19 ms |
| Host capture drops | 15 (6 steady) | 30 (11 steady) | **18 (0 steady)** | **−11 steady** |
| Tablet dropped | 0 | 434 | **115** | **−319 (73.5%)** |
| Keyframe requests | — | 11 | **4** (1 startup, 3 steady) | **−7** |
| Decode stall samples | — | 8 (185–540 ms) | **3** (350–535 ms avg, max 574.1) | **−5** |
| Decode avg | 34.83 ms | 35.53 ms | 35.89 ms | +0.36 ms |
| Shown FPS avg | — | 59.32 | **59.74** | +0.42 |
| E BLASTBufferQueue | 32 (benign, zero impact) | 12 | **9** | −3 |
| Verdict (strict) | PASS (dated BLAST criterion) | FAIL | **FAIL** | still fails zero-drop/keyframe/stall/BLAST |

The MPEG-TS demuxer fix substantially reduced tablet drops (434→115),
keyframe requests (11→4), decode stalls (8→3), BLAST E lines (12→9), and host
steady-state capture drops (11→0), while bringing capture→send to 23.85 ms and
improving shown FPS to 59.74. It did not eliminate the steady-state drop,
top-up keyframe, decode-stall, and BLAST events over this 30-minute soak, so the
strict stability assertion remains FAIL.

### 9.6 Evidence files (re-run)

- Run directory: `/tmp/vt-verify-latency/20261230T181602Z-soak/` (`host.log`,
  `host-stats.jsonl`, `logcat.txt`, `commands.log`, `preflight-checks.tsv`,
  `runtime-checks.tsv`, `checks.tsv`, `metrics.json`, `summary.txt`,
  `analyzer.out`, `monitors-before/after.json`, `reverse-before/after.txt`,
  `processes-after.txt`, `rss.tsv`, `load.tsv`, `hashes-before/after.txt`).
- Preflight: `/tmp/vt-verify-latency/preflight-r2/`.
- Runner output: `/tmp/vt-verify-latency/soak-runner-r2.out` (SOAK_EXIT=1 from
  analyzer FAIL checks; host itself exited 0).
