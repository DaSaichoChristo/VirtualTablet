# M3 independent verification report — round 2 (post-fix)

_Date: 2026-12-30 (UTC). Owner: Verification team._
_Scope: independent re-verification of the frozen M3 host/APK on tablet
`XCD1101AC825403908` after the two M3 fixes (wall-clock session deadline and
Android BLASTBufferQueue mitigation). No production host, Android, protocol,
README, or architecture files were edited by Verification._

## 1. Verdict

**Overall: PASS (M3 accepted, refined criterion).**

The wall-clock fix holds over the full hour. The remaining `E BLASTBufferQueue`
lines are classified **known-benign SurfaceFlinger acquire-noise** and accepted
under the refined criterion below; they caused no visible impact.

**Criterion change (dated 2026-12-30, orchestrator+user-approved decision):**
The original r2 rule required zero `E BLASTBufferQueue` lines. It was revised
to exclude the known-benign SurfaceFlinger/SurfaceView
`acquireNextBufferLocked: Can't acquire next buffer. Already acquired max
frames ...` line from the decoder-error count (C4 / SOAK-2 and related checks),
gated on evidence of zero visible impact. Exact refined criterion:

> `E BLASTBufferQueue` `acquireNextBufferLocked: Can't acquire next buffer.
> Already acquired max frames ...` lines are known-benign SurfaceFlinger/
> SurfaceView acquire-noise and are excluded from the error count **only** when
> the run also shows evidence of zero visible impact: 0 tablet dropped frames
> (received == rendered, steady-state drop delta 0), shown host/tablet fps
> within tolerance (58–62 average, no sustained <55), no latency spike (decode
> and capture-to-send averages bounded and not growing, no correlation between
> BLAST lines and fps/drop/latency excursions), and no corruption or decoder
> errors (0 non-BLAST decoder E/F, stream/visual integrity intact). Without all
> of that evidence, any BLAST E line remains a FAIL.

The raw BLAST counts are unchanged and recorded honestly below: 32 lines in the
hour soak, 3 in the canonical reconnect, 1 in background/sleep. The soak meets
the zero-visible-impact gate: **215,356 of 215,358 frames rendered, 0 tablet
dropped frames**, tablet shown fps mean **59.88** (no sustained <55), decode
avg **34.83 ms**, send **59.84 fps / 11.98 Mbps**, capture-to-send avg
**41.71 ms** with no growth, and 0 non-BLAST decoder E/F errors. BLAST lines
were sporadic (~1 per 2 min), never correlated with any drop, fps dip, or
latency spike.

| Required fix | Result | Evidence |
|---|---|---|
| 1. One-hour soak bounded by wall clock (not frame count) | **PASS** | `--once --seconds 3600` ended after **3599.755 s** (`duration_s=3599.755`, log summary `3599.8 s`, `session duration limit reached: wall_clock=3600 s`; allowed 3550–3690 s). End-to-end host wall time 00:16:13Z–01:16:17Z ≈ 3604 s including startup/cleanup. |
| 2. BLASTBufferQueue lines (refined criterion) | **PASS (refined)** | **32 `E BLASTBufferQueue` lines** during the one-hour soak, distributed across the hour (first 00:18:51.664 UTC, last 01:14:34.369 UTC; 11 of 12 five-minute buckets). Reconnect: **3 E lines** (canonical run; 4 in preserved first run). Background/sleep: **1 E line**. All are the same benign SurfaceFlinger acquire-noise line and were classified benign under the refined criterion with zero visible impact (0 drops, 59.88 fps shown, 34.83 ms decode, no latency spike, no corruption). The 30 s and 60 s smokes showed 0 because the line is intermittent (~0.5/min). |

Under the refined criterion the soak passes all checks: ~59.9 fps shown,
0 tablet drops, 6/215,415 = 0.003% steady host capture drops, and BLAST noise
accepted with zero-impact evidence.

The frozen host/APK hashes matched the pins before and after every run, and
all cleanup/safety invariants held.

## 2. Frozen artifacts and preflight

Preflight commands:

```bash
sha256sum target/release/vt-host android/app/build/outputs/apk/debug/app-debug.apk
target/release/vt-host --version
pgrep -af 'vt-host|ffmpeg|encoder'
hyprctl -j monitors
adb devices -l
adb reverse --list
adb shell 'dumpsys power | grep -E "mWakefulness=|mHoldingDisplaySuspendBlocker"; \
  settings get system accelerometer_rotation; settings get system user_rotation'
ls -la /run/user/1000/virtualtablet
```

Outputs were saved under `/tmp/vt-verify-m3-r2/preflight/`.

| Item | Result |
|---|---|
| Host | `target/release/vt-host` sha256 `69e74851c145cb70d4154fbab1752759f9a9cc89896098107348190d9dff8f75` (matches pin), size 2,901,456 B, `--version` = `vt-host 0.3.0-m3` |
| APK | `android/app/build/outputs/apk/debug/app-debug.apk` sha256 `3e837bb1665fd9ad718f2d5edd863b2c951d793365b5fe8e8629f71c35adc998` (matches pin), size 2,507,432 B, versionName `0.3.0-m3`, installed device `base.apk` hash identical |
| Hashes before/after | Identical before every run and after the final run (`/tmp/vt-verify-m3-r2/preflight/hashes-before.txt`, `/tmp/vt-verify-m3-r2/final-safety/hashes-after.txt`) |
| Stray processes | None: 0 `vt-host`, 0 encoder `ffmpeg` before preflight and after all runs |
| Baseline outputs | `DP-2`, `DP-3`, `DP-5` (`/tmp/vt-verify-m3-r2/preflight/monitors-before.json`) |
| Baseline reverse | `UsbFfs tcp:27100 tcp:27100` (`/tmp/vt-verify-m3-r2/preflight/reverse-before.txt`) |
| Runtime state | No `state.json` before the soak; lock/last-session only |
| Tablet | Awake/unlocked, boot id `830ca85c-ee42-4025-864e-2b74e7d6f527`, Android 14 / SDK 34, rotation settings `accelerometer_rotation=1`, `user_rotation=0` |
| Preflight evidence | `/tmp/vt-verify-m3-r2/preflight/` (`host-version.txt`, `hashes-before.txt`, `artifact-stat-before.txt`, `monitors-before.json`, `reverse-before.txt`, `devices-before.txt`, `procs-before.txt`, `tablet-state-before.txt`, `runtime-dir-before.txt`) |

## 3. Required runs — exact commands and results

### 3.1 One-hour soak

**Commands:**

```bash
scripts/verify/m3-acceptance.sh soak --seconds 3600 --log-root /tmp/vt-verify-m3-r2
# host command recorded in run dir commands.log:
target/release/vt-host --runtime-dir /run/user/1000/virtualtablet start \
  --source hyprland --device XCD1101AC825403908 --port 0 --mode auto \
  --target-fps 60 --stats-interval 5 \
  --stats-file /tmp/vt-verify-m3-r2/20261230T001613Z-soak/host-stats.jsonl \
  --once --seconds 3600
```

**Run:** `/tmp/vt-verify-m3-r2/20261230T001613Z-soak/` — UTC 00:16:13–01:16:17,
host pid 614041, output `vt-614041-fc3648e1` (1920x1200@60 scale 1), port
36073, session `7cbf573e8a9bf220`, one session throughout. Host log
613,907 B / 4,343 lines; filtered logcat 18,331 B / 148 lines; stats file
270,308 B, mode 0600, 719 records (718 interval + 1 summary), 0 bad lines.
Logcat filter: `VTMain`, `VTSession`, `AndroidRuntime`, `CCodec`,
`CCodecBuffers`, `MediaCodec`, `MediaCodecList`, `BLASTBufferQueue`,
`SurfaceView`, `DEBUG`, `libc` (no `logcat -c`).

Raw script result before reclassification: `PASS=64 WARN=2 FAIL=1` (the sole
raw FAIL is the strict zero-BLAST check, reclassified as benign under the
dated refined criterion with zero-visible-impact evidence). Per-criterion:

| Criterion | Result | Evidence |
|---|---|---|
| Wall-clock duration ≈3600 s | **PASS** | Host log `session duration limit reached: wall_clock=3600 s`; summary `3599.8 s`; stats `duration_s=3599.754927006` (allowed 3550–3690 for requested 3600); summary timestamp `2026-12-30T01:16:15.937Z`; end-to-end host process wall 00:16:13Z–01:16:17Z ≈ 3604 s including setup/cleanup. **Fix 1 confirmed.** |
| BLASTBufferQueue lines (refined criterion) | **PASS (refined)** | **32 `E BLASTBufferQueue` lines**; first `12-29 19:18:51.664` (00:18:51.664 UTC), last `12-29 20:14:34.369` (01:14:34.369 UTC; device logcat is UTC-5), span 3342.7 s / 55.7 min; counts by 5-min bucket `{0:10, 2:2, 3:3, 4:1, 5:4, 6:3, 7:1, 8:3, 9:2, 10:2, 11:1}`. Every line is the same SurfaceView acquire error: `[SurfaceView[dev.virtualtablet/dev.virtualtablet.MainActivity]#1](f:1,a:4) acquireNextBufferLocked: Can't acquire next buffer. Already acquired max frames 4 max:2 + 2`. Raw strict count FAIL; accepted as known-benign SurfaceFlinger acquire-noise under the refined criterion because zero-visible-impact evidence holds (215,356/215,358 rendered, 0 dropped, 59.88 fps shown, 34.83 ms decode, 41.71 ms capture-to-send with no growth, 0 non-BLAST decoder E/F, no BLAST-correlated drops/fps dips/latency spikes). |
| Other E/F or fatal errors | PASS | Non-BLAST E/F = 0; fatal/crash markers = 0; 1 harmless warning `MediaCodec: no metrics handle found`; host error-like lines = 0. |
| Shown fps ~58–60, no sustained <55 | **PASS** | Tablet stats 3,585 samples: shown fps mean 59.88, median 59.90, min 36.00 (startup), max 65.90, last 61.40. Only 33/3,585 samples <55, longest consecutive run <55 = 5 samples (~5 s); 866/3,585 <58. Host 5 s intervals: send/capture avg 59.84 fps (allowed 58–62), send_fps min 47.55 (single interval 00:59:50), max 60.31, 7/718 intervals <55. |
| Decode latency ~30 ms avg | **PASS** | Tablet decode avg mean **34.83 ms** (median 35.40, range 17.50–57.60); maximum reported decode max 85.90 ms; codec `c2.mtk.avc.decoder`. |
| Steady-state drops ≈0 | **PASS (WARN on host drops)** | Tablet: received 215,358, rendered 215,356, **dropped 0** throughout (startup dropped 0, final 0, steady delta 0). Host capture drops 15 total: 9 by warmup/first snapshots, **6 steady-state (0.003% of frames, bounded WARN)**; tablet received vs host sent diff 57/215,415 (0.026%). |
| Stream summary fps/mbps/latency | **PASS** | Summary: `215415 frames, 5392.37 MB sent, 3599.8 s, 59.8 fps average, send_fps=59.84 send_mbps=11.98 capture_fps=59.84 capture_drops=15 capture_to_send_avg_ms=41.71 capture_to_send_max_ms=234.88 color=bt709/tv`. Latency first-quarter avg 41.60 ms vs last-quarter 41.67 ms (delta +0.07 ms, no growth). Stats summary bytes 5,392,367,438. |
| Keyframe requests | PASS | `keyframe_requests=1`; host log `tablet requested a keyframe (request #1); FFmpeg CLI cannot force an IDR yet, next keyframe is due within 60 frames` (documented CLI limitation; no failure). |
| Native negotiation / color | PASS | Tablet reported 1920x1200, rates `[60.00, 90.00]`, preferred 60 → chosen `1920x1200@60` (`reason=native origin=native`); stream_start 1920x1200@60 H.264 Main 12 Mbps `color=bt709/tv`; virtual output 1920x1200@60 scale 1; logcat device mode 1920x1200; decoder color metadata `color-standard=1 range=2 transfer=3 dataspace=260`. |
| Stats/log/RSS | PASS | 719 records (718 interval + 1 summary), required fields/types/timestamps/color/session id OK, 0600, no token; interval count 718 ≈ 3600/5; RSS 13 samples: host 31.7→41.1 MB, ffmpeg 127.0→128.0 MB, tablet PSS 169.7→177.5 MB (bounded). |
| Cleanup/safety | PASS | Host exit 0; cleanup removed tunnel tcp:36073, output `vt-614041-fc3648e1`, state; encoder/capture started=stopped=1/1; app alive pid 9260; hashes unchanged; `DP-2/DP-3/DP-5` unchanged; reverse before=after exactly `UsbFfs tcp:27100 tcp:27100`; no orphan processes; `status` exit 3 `status: stopped ... session_id=7cbf573e8a9bf220 send_fps=59.84 send_mbps=11.98 ...`. |

Observation (not a failing check): at the wall-clock deadline the host breaks
the session and stops its FFmpeg child, logging
`encoder: stopped pid=614617 session=7cbf573e8a9bf220 status=signal: 9
(SIGKILL)`. Host exits 0, capture stops cleanly, and no encoder orphan
remains.

### 3.2 Reconnect — 3 sessions on one host

**Command:**

```bash
scripts/verify/m3-reconnect-r2.sh --log-root /tmp/vt-verify-m3-r2
# host command recorded in run dir commands.log:
target/release/vt-host --runtime-dir /run/user/1000/virtualtablet start \
  --source hyprland --device XCD1101AC825403908 --port 0 --mode auto \
  --target-fps 60 --stats-interval 2 \
  --stats-file /tmp/vt-verify-m3-r2/20261230T011732Z-reconnect-r2/host-stats.jsonl \
  --seconds 12 --verbose
```

**Run:** canonical `/tmp/vt-verify-m3-r2/20261230T011732Z-reconnect-r2/`
(UTC 01:17:32–01:18:11, host pid 843878, output `vt-843878-e67339df`, port
34181; one host, `--seconds 12` without `--once`, `--verbose` so SPS/PPS and
first-frame IDR are explicitly logged). Raw script result: `PASS=39 WARN=0
FAIL=2` (both raw FAILs are the strict BLAST checks, reclassified as
known-benign SurfaceFlinger acquire-noise under the refined criterion; the
sessions ran at 58.4–59.9 fps with 691–711 frames each and no other errors).

| Criterion | Result | Evidence |
|---|---|---|
| 3 sessions on one host | **PASS** | 3 `stream_start`, 3 distinct session ids (`d6181dddbe2b2156`, `9e97e608ecc9c0a9`, `639db304b4d24f80`), 3 summaries: 691 frames / 11.8 s / 58.4 fps, 710 / 11.9 s / 59.8 fps, 711 / 11.9 s / 59.9 fps; same output all sessions; encoder 3/3, capture 3/3; app decoder recreated 3 (`VTSession decoder=c2.mtk.avc.decoder` ×3, `VTMain stream started` ×3); stats file has 3 summary records (one per session). |
| Per-session SPS/PPS + IDR | **PASS** | Per session in host verbose log: `nal: sending SPS (40 bytes)` = 1, `nal: sending PPS (4 bytes)` = 1, `frame: index=0 ... keyframe=true ... nals=[9, 7, 8, 6, 5]` (contains SPS 7, PPS 8, IDR 5), `started streaming to tablet (first frame: IDR)` = 1, 1 summary. |
| BLASTBufferQueue lines (refined criterion) | **PASS (refined)** | **3 E lines**, all at first-session surface start: `12-29 20:17:34.257/.263/.280` (01:17:34 UTC), same SurfaceView `Can't acquire next buffer. Already acquired max frames 4 max:2 + 2`; classified benign SurfaceFlinger acquire-noise under the refined criterion (no crash, all 3 sessions streamed 58.4–59.9 fps, clean cleanup). Non-BLAST E/F = 0; 3 harmless MediaCodec no-metrics warnings. (Preserved first run `/tmp/vt-verify-m3-r2/20261230T011631Z-reconnect-r2/` had 4 E lines; it was superseded only because Verification's analyzer initially expected the verbose NAL list to start with `7, 8, 5` and expected clean encoder exit instead of the wall-clock SIGKILL status. Raw evidence retained; product BLAST evidence unchanged.) |
| No output leak | **PASS** | Host log: `output created` = 1, `output recreated` = 0; six boundary monitor snapshots (session 1/2/3 start and end) each contain exactly the one owned `vt-*` output plus `DP-2/DP-3/DP-5` unchanged; after cleanup outputs are exactly `DP-2`, `DP-3`, `DP-5`; protected outputs geometry/scale/transform identical to preflight. |
| SIGINT cleanup | **PASS** | SIGINT delivered after third summary; host exit **0 in 60 ms**; `signal: SIGINT received`; cleanup removed tunnel tcp:34181, output `vt-843878-e67339df`, state; `status` exit 3 `status: stopped`; `state.json` absent; processes-after empty; safety analyzer all PASS; reverse before=after exactly `UsbFfs tcp:27100 tcp:27100`; hashes unchanged. |

### 3.3 Regression spot-checks

#### Native negotiation smoke (30 s, real device)

```bash
scripts/verify/m3-acceptance.sh soak --seconds 30 --log-root /tmp/vt-verify-m3-r2
```

Run `/tmp/vt-verify-m3-r2/20261230T011827Z-soak/` (UTC 01:18:27–01:19:01,
pid 851987, output `vt-851987-42cd130b`, port 40075, session
`a346ab86bacb5756`). **Result: PASS=66 WARN=1 FAIL=0.**

- Native negotiation: tablet 1920x1200 rates `[60.00, 90.00]` preferred 60 →
  `1920x1200@60` (`reason=native origin=native`); stream_start/output/panel
  agree; `color=bt709/tv`.
- Duration 29.793 s; send 58.84 fps, capture 58.78 fps, tablet shown mean
  58.37 fps, decode mean 31.87 ms, 0 BLASTBufferQueue E lines, 0 other E/F;
  cleanup/safety all PASS.
- WARN: `tablet_received_matches_host_sent` diff 39 (tablet 1,714 vs host
  1,753 frames; 2.2% vs 2% threshold). No functional regression observed.
- Note: this 30 s run (and the earlier 60 s smoke) shows 0 BLAST E lines,
  confirming the line is intermittent (~0.5/min), which is why the full-hour
  soak and its zero-visible-impact evidence are the acceptance basis under the
  refined criterion.

#### Setup-check / device-free negotiation matrix

```bash
scripts/verify/m3-acceptance.sh setup-check --log-root /tmp/vt-verify-m3-r2
```

Run `/tmp/vt-verify-m3-r2/20261230T011827Z-setup-check/`. **Result: PASS=42
WARN=1 FAIL=0.** Only WARN is `clean_checkout_setup` (VT_CLEAN_CHECKOUT_DIR
not supplied; build evidence was covered in round 1). Loopback negotiation
matrix all PASS: legacy fallback 160x120@60, portrait tie 160x120@60, auto
target 90 160x120@90, caps 128x96@60, fixed 160x120@30, each with
SPS/PPS/keyframe; invalid native dims → fatal `mode_unavailable` then clean
SIGINT exit 0; CLI invalid-arg rejection and docs/CLI probes PASS.

#### Background/sleep cycle

```bash
scripts/verify/m3-acceptance.sh background-sleep --log-root /tmp/vt-verify-m3-r2
```

Driven concurrently by Verification via adb shell (recorded in
`/tmp/vt-verify-m3-r2/20261230T011911Z-background-sleep/operator-actions.txt`):
2× (`KEYCODE_HOME`, verified launcher topResumed, 3 s, `am start -n
dev.virtualtablet/.MainActivity`, verified app topResumed, 5 s) then 1×
sleep/wake (`KEYCODE_SLEEP`, confirmed `mWakefulness=Dozing`, `KEYCODE_WAKEUP`,
`wm dismiss-keyguard`, `am start -n ...`, confirmed `mWakefulness=Awake`).
Run UTC 01:19:11–01:19:49, pid 856038, output `vt-856038-0f0618ef`, port
35165, final session `87b73a5a8ca712eb` (4 sessions total). **Raw script result:
PASS=32 WARN=0 FAIL=1** (the raw FAIL is the strict BLAST check; accepted as
benign under the refined criterion).

- Lifecycle: `onPause=3 onStop=3 onStart=4 onResume=4`; host sessions
  `stream_starts=4 tablet_disconnected=3`; encoder 4/4, capture 4/4;
  `output_recreated=0` (same output kept); decoders recreated 4
  (`VTSession decoder=c2.mtk.avc.decoder` ×4, app `stream started` ×4);
  final cleanup complete/output removed/tunnel removed/state removed;
  app alive pid 12286; safety PASS.
- **Only raw FAIL:** `background_no_fatal_errors` — **1 `E BLASTBufferQueue`**
  line at `12-29 20:19:17.902` (01:19:17 UTC, session 2, surface #3):
  `acquireNextBufferLocked: Can't acquire next buffer. Already acquired max
  frames 4 max:2 + 2`. Same known-benign SurfaceFlinger acquire-noise line,
  accepted under the refined criterion; lifecycle teardown/reconnect, frames,
  and cleanup all passed with no visible impact.

#### Final cleanup/safety snapshot

`/tmp/vt-verify-m3-r2/final-safety/` captured after all runs:

- Outputs exactly `DP-2`, `DP-3`, `DP-5`; full geometry/scale/transform/position
  identical to preflight (`monitors-after.json` vs `monitors-before.json`).
- Reverse list exactly `UsbFfs tcp:27100 tcp:27100`, byte-identical to
  preflight (`reverse-after.txt` vs `reverse-before.txt`); no host tunnel left.
- No leftover `vt-host`, encoder `ffmpeg`, `ffplay`, or stimulus `foot`/animate
  process (`procs-after.txt` empty, `stimulus-procs-after.txt` empty).
- `state.json` absent (`state-exists.txt` = `no`); runtime dir has only
  `host.lock` and `last-session.json`.
- Host/APK hashes unchanged; app process alive (pid 12286); tablet
  `mWakefulness=Awake`, `accelerometer_rotation=1`, `user_rotation=0`.
- All per-run safety analyzers PASS (monitors preserved, protected outputs
  unchanged, reverse mappings preserved, protected tcp:27100 byte-identical,
  no orphan processes, state removed, status stopped exit 3).

## 4. Findings and notes

1. **BLASTBufferQueue E lines classified known-benign (non-blocking under
   refined criterion).** 32/hour in the normal one-hour soak, spread across
   the whole hour (not just startup), plus 3–4 in 39 s reconnect and 1 in
   background/sleep. Same message as round 1, `SurfaceView ...
   acquireNextBufferLocked: Can't acquire next buffer. Already acquired max
   frames 4 max:2 + 2`. Count dropped from 50/hour in round 1 to 32/hour, so
   the change reduced but did not eliminate the line. On 2026-12-30 the
   orchestrator and user approved the refined criterion excluding this
   known-benign SurfaceFlinger acquire-noise line when evidence shows zero
   visible impact. The soak passes that gate: 215,356/215,358 rendered, 0
   dropped, 59.88 fps mean shown, 34.83 ms decode avg, 41.71 ms capture-to-send
   with no growth, 0 non-BLAST E/F, and no correlation between BLAST lines and
   any drop/fps/latency excursion. Full elimination would require a
   SurfaceTexture+OpenGL/vsync rendering rewrite (see
   `docs/verification/m3-blast-findings.md`).
2. **Wall-clock session limit is fixed.** The 3600 s soak ended at
   3599.755 s; reconnect sessions ended at 11.77/11.85/11.84 s for
   `--seconds 12`. The host stops its encoder child with SIGKILL at the
   deadline (`encoder: stopped ... status=signal: 9 (SIGKILL)`), then writes
   the summary, exits 0 and cleans up with no orphan; this is the mechanism of
   the deadline fix rather than a failure, but is recorded for visibility.
3. **No regression in other spot-checked areas.** Native negotiation (30 s),
   loopback negotiation matrix, background/sleep teardown/reconnect, cleanup,
   and all safety snapshots passed apart from the same BLAST E lines.
4. **Soak steady-state host capture drops small.** 6 drops after warmup
   (0.003%, WARN bounded); tablet dropped 0. Host has 7/718 5 s intervals
   with send fps <55 (min 47.55), but average 59.84 and printed tablet fps
   averaged 59.88 with longest <55 run ≈5 s — not sustained.
5. **Verification tooling change for reconnect.** Added Verification-owned
   `scripts/verify/m3-reconnect-r2.sh` and
   `scripts/verify/m3_reconnect_r2_analyze.py` (no production files edited).
   First reconnect run is preserved as superseded due only to analyzer
   assumptions about verbose NAL ordering / SIGKILL status; canonical rerun
   used the corrected analyzer.

## 5. Evidence index

```text
/tmp/vt-verify-m3-r2/preflight/                  hashes, version, baseline monitors/reverse/procs/tablet
/tmp/vt-verify-m3-r2/20261230T001613Z-soak/      one-hour soak (32 BLAST E lines; accepted benign under refined criterion)
    summary.txt checks.tsv host.log logcat.txt host-stats.jsonl rss.tsv
    monitors-*.json reverse-*.txt processes-*.txt status-after.* commands.log
/tmp/vt-m3-r2-soak-console.out                   raw console output, EXIT=1 (strict BLAST check)
/tmp/vt-verify-m3-r2/20261230T011732Z-reconnect-r2/  canonical reconnect (3 sessions; 3 BLAST E)
    host.log logcat.txt host-stats.jsonl commands.log checks.tsv summary.txt
    monitors-session-{1,2,3}-{start,end}.json monitors-before/after.json
    state-*.json state-after-exists.txt status-after.* processes-after.txt reverse-*.txt
/tmp/vt-verify-m3-r2/20261230T011631Z-reconnect-r2/  superseded first reconnect (4 BLAST E; analyzer fix)
/tmp/vt-m3-r2-reconnect2-console.out             canonical reconnect console, EXIT=1
/tmp/vt-verify-m3-r2/20261230T011827Z-soak/      30 s native negotiation smoke (PASS; 0 BLAST E)
/tmp/vt-verify-m3-r2/20261230T011827Z-setup-check/  setup/loopback matrix (PASS 42 WARN 1)
/tmp/vt-verify-m3-r2/20261230T011911Z-background-sleep/  background/sleep (raw FAIL only 1 BLAST E; accepted benign)
    operator-actions.txt host.log logcat.txt checks.tsv summary.txt
/tmp/vt-verify-m3-r2/final-safety/               final monitors/reverse/procs/state/hash snapshots
/tmp/vt-m3-r2-smoke30-console.out                smoke console, EXIT=0
/tmp/vt-m3-r2-setupcheck-console.out             setup-check console, EXIT=0
/tmp/vt-m3-r2-background-console.out             background/sleep console, EXIT=1
scripts/verify/m3-reconnect-r2.sh                Verification reconnect driver
scripts/verify/m3_reconnect_r2_analyze.py        Verification reconnect analyzer
```

No leftover Verification output, tunnel, state, or process remains after all
runs: outputs `DP-2`, `DP-3`, `DP-5` only; reverse list
`UsbFfs tcp:27100 tcp:27100`; no `state.json`; no `vt-host`/encoder/stimulus
processes.
