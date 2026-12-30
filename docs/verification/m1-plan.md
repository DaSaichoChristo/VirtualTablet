# M1 independent acceptance plan

_Owner: Verification team. Status: final plan, being executed on the frozen M1
artifacts (`target/release/vt-host` sha256
`bc197c0b1610e8dd379039520a4d3f9453dfeef1aafa14868090ac592ed9c7da`, APK sha256
`26b330b8b3066f433eda847aba3eb4fb0d3cfd28123df345d8994d37e12c6043`)._

References: `docs/architecture.md`, `protocol/README.md`, `README.md`,
`docs/m0-findings.md`, `docs/m1-findings.md`, and the earlier partial 3.4-minute
logs `/tmp/vt-10min.log` and `/tmp/vt-10min-logcat.txt`.

## 1. Purpose and independence

Produce independent evidence that the frozen M1 build meets the M1 exit criteria:

- 10-minute 1920x1200@60 H.264 Main test stream at 12 Mbps via VAAPI
  (`testsrc2`; see §8 on the "1080p-class" wording).
- Clean reconnect: multiple consecutive sessions on one host process with the
  decoder recreated per session.
- No decoder errors and no fatal crashes.
- Baseline latency/timing recorded.
- `vt-host record` output for both libx264 and VAAPI validated with `ffprobe`
  (Main profile, dimensions, color metadata).
- Clean reverse-tunnel and child-process cleanup on the documented Ctrl-C path.

Verification owns only `docs/verification/**` and `scripts/verify/**`. It does
not edit production code. Any defect found is reported to the orchestrator.

**Code freeze rule:** the 10-minute soak is the final variable. The script
records `sha256sum`, size, and mtime of `target/release/vt-host` and
`android/app/build/outputs/apk/debug/app-debug.apk` in every run directory
(`artifacts.sha256`). If either artifact changes, the soak must be rerun on the
new frozen artifacts. No cargo/gradle builds are run during acceptance.

## 2. Safety invariants (non-negotiable)

1. **Never** run `adb reverse --remove-all`.
2. **Never** remove, recreate, or modify the pre-existing unrelated `tcp:27100`
   mapping in `adb reverse --list`. Snapshot its lines before and after every
   device run (`protected-before.txt`, `protected-after.txt`) and require them
   to be identical. The script always passes `--port 0` and refuses a chosen
   port equal to 27100.
3. The host process removes its own random `tcp:<port>` mapping on exit via its
   `TunnelGuard`. Only if the host fails to clean up does the script remove the
   exact random mapping parsed from this run's host log (never 27100), and it
   records a FAIL for missing host cleanup.
4. Never kill processes not started by the current run. Pre-existing `vt-host`
   or `ffmpeg ... testsrc2 ... pipe:1` processes cause a preflight failure, not
   a kill. The script tracks only its own `vt-host` and `adb logcat` PIDs.
5. Stop `vt-host` in reconnect mode with SIGINT (`kill -INT`, the Ctrl-C path).
   Timeouts escalate to SIGTERM/SIGKILL only for the script's own host PID and
   record a FAIL.
6. The acceptance script never builds or installs. Before the device runs, the
   verification operator performs the one-time preflight install
   `adb -s XCD1101AC825403908 install -r android/app/build/outputs/apk/debug/app-debug.apk`
   and records the result in `docs/verification/m1-report.md`. The script then
   fails preflight if the on-device `base.apk` hash does not match the local
   frozen APK.
7. Use only the reserved serial `XCD1101AC825403908` during the run. Do not run
   `logcat -c`; use `-T 1` so the device-wide log buffer is not cleared.

## 3. Entry criteria (checked at preflight)

- Code frozen; no edits to `host/` or `android/` during acceptance.
- `cargo test --workspace` green (39/39 supplied by Rust team); release binary
  present at `target/release/vt-host`.
- Android M1 closeout complete; final APK present at
  `android/app/build/outputs/apk/debug/app-debug.apk` and installed with
  `adb install -r`; package `dev.virtualtablet`, versionName `0.1.0-m1`;
  installed `base.apk` sha256 equals the local APK sha256.
- Tablet `XCD1101AC825403908` shows `device` in `adb devices -l` and is unlocked.
- No competing `vt-host`, encoder, logcat, or other team device activity.
- `adb reverse --list` contains only the unrelated protected `tcp:27100` mapping
  (or, if present, that mapping is snapshotted and left untouched).

## 4. Preflight (script, every device mode)

1. Record artifact hashes/size/mtime (`artifacts.sha256`).
2. Verify ADB device state `device`; record manufacturer/model/Android/SDK/
   `wm size`/`wm density` (`device.txt`).
3. Verify `dev.virtualtablet` is installed; record `pm path`, `versionName`, and
   compare on-device `base.apk` sha256 with the local APK (`apk-preflight.txt`).
4. Fail if any `vt-host` or `ffmpeg ... testsrc2 ... pipe:1` process is running.
5. Snapshot `adb reverse --list` (`reverse-before.txt`), extract protected
   `tcp:27100` lines (`protected-before.txt`), and record display mode baseline
   (`display-before.txt`).
6. Start filtered logcat before launching the host/app:
   `adb -s SERIAL logcat -v threadtime -T 1 -s VTSession:V VTMain:V AndroidRuntime:V CCodec:V CCodecBuffers:V MediaCodec:V BLASTBufferQueue:V '*:S'`
   into `logcat.txt` (stderr to `logcat-adb.err`).

## 5. Acceptance runs

Run from the repo root on the frozen artifacts, each mode into a timestamped
directory under `/tmp/vt-verify` (`/tmp/vt-verify/<UTC>-<mode>/`):

```sh
# 1. 30 s smoke on the final build
scripts/verify/m1-acceptance.sh smoke

# 2. 600 s soak on the final build (full 10 minutes, no abbreviation)
scripts/verify/m1-acceptance.sh soak

# 3. Reconnect: one non-once host, 3 x 8 s sessions, then SIGINT
scripts/verify/m1-acceptance.sh reconnect

# 4. Device-free record checks: libx264 and VAAPI, 5 s each, ffprobe
scripts/verify/m1-acceptance.sh record
```

Options: `--seconds N` overrides smoke/soak duration, `--sessions N`,
`--session-seconds N` override reconnect, `--serial SERIAL`, `--log-root DIR`.
`all` runs record, smoke, reconnect, soak sequentially. Each run writes
`summary.txt`, `checks.tsv`, host/logcat/ffprobe evidence, and exits non-zero if
any check FAILs.

### 5.1 Smoke (30 s)

- Command: `./target/release/vt-host start --port 0 --device XCD1101AC825403908 --once --seconds 30 > host.log 2>&1`
  with filtered logcat running. Timeout: seconds + 90 s; on timeout SIGINT then
  FAIL.
- Checks: host exit 0; exactly 1 authenticated session (`tablet ready:`), 1
  `started streaming to tablet (first frame: IDR)`, 1 `stream summary:`;
  summary duration 27..60 s and average fps 58..62; summary frames >= 0.97 × 60
  × 27; at least 5 tablet stats snapshots; last `frames in` within 120 frames of
  summary frames; zero steady-state drop growth after the first 5 stats
  snapshots; at most 1 keyframe request; shown fps snapshot average 58..62;
  decode latency snapshot min/avg/max recorded; zero host error lines; zero
  decoder errors/fatal crashes/runtime errors/app errors; decoder created and
  stream-started logcat lines present; `applyRefreshRate` confirms the 60 Hz
  mode for the session; app process still alive after stream end; tunnel
  removed, `tcp:27100` unchanged, no lingering processes.

### 5.2 Soak (600 s)

- Command: `./target/release/vt-host start --port 0 --device XCD1101AC825403908 --once --seconds 600 > host.log 2>&1`
  with filtered logcat running from before app launch until after exit.
  Timeout: 600 + 90 s.
- Checks: same single-session checks as smoke, plus:
  - summary duration 590..630 s, average fps 58..62, frames >= 34,338
    (0.97 × 60 × 590), exact frames/MB/seconds/MB-per-second recorded;
  - at least 550 tablet stats snapshots; last `frames in` within 120 frames of
    summary frames;
  - startup drops recorded; **steady-state drop growth after the first 5 stats
    snapshots == 0**; startup drops > 120 are a WARN;
  - keyframe requests <= 1;
  - shown fps snapshot min/avg/max recorded (average must be 58..62; extremes
    outside 50..66 are WARN);
  - decode avg snapshot min/avg/max and snapshot max min/avg/max recorded
    (WARN if avg snapshot max > 60 ms or max snapshot > 100 ms; no hard failure
    beyond "recorded" because this is socket-receipt→decoder-output, not
    glass-to-glass);
  - zero decoder errors, zero fatal crashes, zero AndroidRuntime E/F, zero
    VTSession/VTMain E/F; harmless `MediaCodec: no metrics handle found`
    warnings counted separately;
  - 60 Hz evidence: VTMain `applyRefreshRate: stream=...` and a matching
    `applyRefreshRate: result=requested|already-current ... @60.0 Hz` line, no
    `result=no-*`/`failed` or readback-mismatch lines (host `tablet ready: ...
    @ 90 Hz` is the pre-switch hello snapshot and not a failure);
  - tunnel removed, protected mapping unchanged, no lingering processes, app
    process still alive.

### 5.3 Reconnect (3 × 8 s, one host)

- Command: `./target/release/vt-host start --port 0 --device XCD1101AC825403908 --seconds 8 > host.log 2>&1`
  (no `--once`) with filtered logcat running throughout.
- Script polls `host.log` until 3 `stream summary:` lines appear, then sends
  SIGINT within ~0.1 s (inside the app's 400–500 ms reconnect delay) and waits
  for exit (timeout 20 s).
- Checks: host exit 0 after SIGINT and logs `stopping...`; `stop requested` is
  expected only if SIGINT lands inside the stream loop (WARN if SIGINT landed in
  the accept loop between sessions, as expected after summary 3);
  `tablet ready:` == 3, `started streaming ... (first frame: IDR)` == 3, `stream
  summary:` == 3 (extra session racing SIGINT is WARN), each session duration
  >= 6 s, frame count within ±5% of 60 × 8 = 480, and average fps 58..68 for
  short sessions (the ~59-frame FFmpeg `-re` startup burst inflates an 8 s
  session's summary average to ~64-66 while frame count and shown fps stay
  correct); keyframe requests <= 3; zero steady-state drop
  growth summed across sessions; shown fps snapshot average 58..62; zero host
  errors; logcat shows 3 `VTMain stream started:` lines and 3 `VTSession
  decoder=c2.mtk.avc.decoder` lines (decoder recreated per session), 3 confirmed
  60 Hz `applyRefreshRate` results, no decoder errors/fatal crashes/app errors;
  tunnel removed, `tcp:27100` unchanged, no lingering processes, app process
  alive.

### 5.4 Record / ffprobe (device-free)

- Commands, for `ENC` in `x264` and `vaapi`:
  `./target/release/vt-host record --encoder $ENC --out record-$ENC.h264 --seconds 5`
  (defaults 1920x1200@60, 12 Mbps, `testsrc2`).
- Checks per encoder: host exit 0; output non-empty; `ffprobe -count_frames`
  exit 0; `codec_name=h264`; `profile=Main`; `width=1920`, `height=1200`;
  `pix_fmt=yuv420p`; color metadata `color_range=tv`, `color_space=bt709`,
  `color_transfer=bt709`, `color_primaries=bt709`; `nb_read_frames` in
  284..316 for 5 s at 60 fps (300 expected).
- Note: raw Annex B H.264 has no container timing, so `ffprobe` reports
  `avg_frame_rate=25/1` for these files; 60 fps is verified from the frame
  count over the 5 s duration, not from `avg_frame_rate`.
- Checks overall: no error-like lines in either host log; no lingering
  `vt-host`/encoder process.

## 6. Metrics to report (exact fields)

For each run, copy from `host-metrics.txt`, `logcat-metrics.txt`, `checks.tsv`,
and `summary.txt` into `docs/verification/m1-report.md`:

- Run metadata: mode, UTC start/end, run dir, exact host command, serial,
  artifact sha256, on-device APK match, host exit code.
- Sessions: authenticated sessions (`tablet ready:`), streaming sessions,
  first-frame IDR/non-IDR counts, stream summaries, full raw `stream summary:`
  lines (frames, MB, seconds, average fps).
- Throughput: `stream:` rate line count; rate fps min/avg/max; rate Mbps
  min/avg/max (note first interval includes the FFmpeg startup burst).
- Tablet stats (`tablet:` 1 s snapshots): stats_lines; shown_fps min/avg/max;
  decode_avg_ms min/avg/max; decode_max_ms min/avg/max; last frames
  in/rendered/dropped; summary frames vs last frames in; first-stats dropped
  and steady_state_drop_delta; keyframe_requests and last cumulative count;
  last codec.
- Logcat: total lines; decoder_errors; decoder_warnings; fatal_crashes;
  runtime_errors; app_errors; harmless_no_metrics_warnings; decoder_lines;
  stream_started_logs; display entry/ok/failure counts; raw excerpts in
  `logcat-errors.txt`, `logcat-harmless.txt`, `logcat-display.txt`,
  `logcat-app.txt`.
- Record: per encoder ffprobe fields, sizes, hashes/paths, and host output.
- Cleanup: host port, reverse-before/after, host mapping absent, protected
  mapping unchanged, app process pid, stray vt-host/ffmpeg before/after,
  stopping/stop-requested lines.
- Verdict: PASS/WARN/FAIL checks from `checks.tsv`; every WARN/FAIL explained.

## 7. Pass/fail summary

**Acceptance PASS** requires zero FAIL checks across smoke, soak, reconnect,
and record, in particular:

- zero decoder errors, zero fatal crashes, zero app/runtime errors;
- full ~600 s soak at ~60 fps with zero steady-state drops and no extra
  keyframe requests;
- reconnect ×3 with three authenticated IDR-started sessions and three decoder
  creations/recreations;
- tunnel removed, `tcp:27100` byte-identical, no lingering processes, app alive;
- record/ffprobe valid Main-profile 1920x1200 H.264 with BT.709 limited-range
  color metadata for both libx264 and VAAPI;
- confirmed 60 Hz `applyRefreshRate` evidence in logcat.

WARNs are reported and judged by the orchestrator; they do not fail the script
but must be listed in the report. Expected/known WARNs: host hello reports the
pre-switch 90 Hz snapshot; first throughput interval includes the startup burst;
decode latency baseline around 30 ms; startup drop burst from FFmpeg `-re`.

## 8. Notes, known risks, and partial baseline

- **Resolution wording:** architecture says "1080p-class"/"1080p60" while the
  implemented M1 stream is 1920x1200@60 (1200p, 16:10 panel). Acceptance runs
  the implemented default 1920x1200@60 and reports exact dimensions; this is a
  documentation terminology mismatch, not a script failure.
- **Partial soak baseline** (`/tmp/vt-10min.log`, 206.8 s, interrupted):
  12,438 frames, 311.37 MB, 60.1 fps average, 205 stats snapshots, shown fps
  min/avg/max 55.8 / 59.98 / 61.9, decode avg snapshot 19.1 / 30.15 / 34.5 ms,
  decode max snapshot 20.5 / 37.51 / 49.0 ms, dropped constant 59 (startup
  only), 1 keyframe request, last stats in 12,397 / rendered 12,336 / dropped
  59, codec `c2.mtk.avc.decoder`.
- **Partial logcat is not valid error evidence:** `/tmp/vt-10min-logcat.txt`
  contains only 2 app lines (`VTSession decoder=...`, `VTMain stream started:
  ...`) from the earlier run; no MediaCodec/CCodec/AndroidRuntime/
  BLASTBufferQueue entries and no `applyRefreshRate:` line. The final runs must
  and do capture the full filtered logcat.
- **Final-build code-review observations to track during runs:**
  - `server.rs stream_frames` blocks on reading the encoder pipe; SIGINT is
    checked only between access units, so cleanup latency could be up to one
    frame/startup delay if the encoder stalls (normal runs exit promptly).
  - `ctrlc` handles SIGINT only; SIGTERM would bypass the `TunnelGuard` (not in
    the M1 Ctrl-C exit criteria; relevant to M2 lifecycle).
  - `run_server` handles one connection synchronously; a client that connects
    and never sends `hello` can hold the accept loop until the 15 s handshake
    timeout.
  - Host's `tablet ready:` hello reports the pre-switch 90 Hz snapshot even
    after the app switches the panel to 60 Hz.
  - Android app has no unit tests; verification is device/log-based.
  - Raw Annex B record files lack container timing; ffprobe `avg_frame_rate` is
    25/1, so acceptance checks frame count (300/5 s) for 60 fps.
  - Expected startup burst: ~59 frames dropped once during the first seconds
    and one keyframe request, then zero further drops/requests.

## 9. Evidence layout and follow-up

```
/tmp/vt-verify/<UTC>-<mode>/
  artifacts.sha256
  device.txt  apk-preflight.txt
  display-before.txt  display-after.txt  app-process.txt
  reverse-before.txt  protected-before.txt  protected-after.txt
  reverse-after.txt  protected-diff.txt  host-port.txt
  host.log  summaries.txt  host-errors.txt  host-metrics.txt
  logcat.txt  logcat-adb.err
  logcat-errors.txt  logcat-harmless.txt  logcat-display.txt
  logcat-decoder.txt  logcat-app.txt  logcat-metrics.txt
  checks.tsv  summary.txt
  # record mode additionally:
  host-x264.log  host-vaapi.log
  record-x264.h264  record-vaapi.h264
  ffprobe-x264.txt  ffprobe-x264.err
  ffprobe-vaapi.txt  ffprobe-vaapi.err
  host-errors-x264.txt  host-errors-vaapi.txt
```

After the runs, Verification writes `docs/verification/m1-report.md` with the
exact command lines, artifact hashes, run directory paths, parsed metrics,
logcat findings, pass/fail per M1 exit criterion, and defects/risks. Raw logs
stay under `/tmp/vt-verify`.
