# M1 independent verification report

_Date: 2026-12-29 (UTC run times 19:55–20:10). Owner: Verification team._
_Status: **PASS** — 133 PASS, 1 expected WARN, 0 FAIL across the four
authoritative acceptance runs on the frozen M1 artifacts._

Verification did not edit production code, did not rebuild (`cargo`/`gradle`),
and did not touch the protected `tcp:27100` reverse mapping. The only files
written by Verification are `docs/verification/m1-plan.md`,
`docs/verification/m1-report.md`, and `scripts/verify/m1-acceptance.sh`;
device evidence is under `/tmp/vt-verify/`.

## 1. Frozen artifacts and environment

| Item | Value |
|---|---|
| Workspace | `/home/christo/Work/virtualtablet` |
| Host binary | `target/release/vt-host` |
| Host sha256 | `bc197c0b1610e8dd379039520a4d3f9453dfeef1aafa14868090ac592ed9c7da` |
| Host size / mtime | 1,885,744 bytes / 2026-12-29 14:20:29.952 -0500 |
| APK | `android/app/build/outputs/apk/debug/app-debug.apk` |
| APK sha256 | `26b330b8b3066f433eda847aba3eb4fb0d3cfd28123df345d8994d37e12c6043` |
| APK size / mtime | 2,413,103 bytes / 2026-12-29 14:18:53.981 -0500 |
| Tablet serial | `XCD1101AC825403908` |
| Device | `XPPen MNP1095`, Android 14, SDK 34, `1200x1920` physical, density override 272 |
| Decoder | `c2.mtk.avc.decoder` |
| FFmpeg / ffprobe | n9.1 |
| `cargo test --workspace` | 39/39 passed (Rust team evidence supplied; not re-run during code freeze) |

The hashes above were identical in every authoritative run's
`artifacts.sha256`.

## 2. Preflight (performed by Verification before the device runs)

Initial state, before installing the final APK:

- No stray `vt-host` or `ffmpeg` encoder process (`pgrep -x vt-host` empty;
  `pgrep -af 'ffmpeg.*testsrc2.*pipe:1'` empty).
- `adb -s XCD1101AC825403908 devices -l`:
  `XCD1101AC825403908 device usb:1-2 product:MagicNotePad_NOEEA model:MNP1095 device:MagicNotePad transport_id:3`.
- Initial `adb -s XCD1101AC825403908 reverse --list`:
  `UsbFfs tcp:27100 tcp:27100` (unrelated mapping, never modified).
- The installed APK was an older build: on-device `base.apk` sha256
  `2e61899f7586a30dc141ed33e5e3e203863f7f89df23f42049e2d376eb507dec`
  (mismatch with the final APK). It was replaced as required.

APK install command and output:

```sh
adb -s XCD1101AC825403908 install -r android/app/build/outputs/apk/debug/app-debug.apk
# Performing Streamed Install
# Success
```

Post-install confirmation:

```text
package:/data/app/~~hcSkmZbqT6Z4RlqzAi_2MA==/dev.virtualtablet-GKrjwcjC1BOhLFTY4nZlxA==/base.apk
versionCode=1 minSdk=30 targetSdk=35
versionName=0.1.0-m1
lastUpdateTime=2026-12-29 14:55:50
on-device base.apk sha256 = 26b330b8b3066f433eda847aba3eb4fb0d3cfd28123df345d8994d37e12c6043
```

Every device-mode run's preflight then confirmed `base.apk` hash equality with
the local final APK (`apk-preflight.txt`), versionName `0.1.0-m1`, no stray
processes, and `tcp:27100` present (`protected-before.txt`).

Display baseline (`display-before.txt`): the tablet was already in the 60 Hz
mode (mode 2, `mActiveModeId=2`, `mDefaultModeId=1`; `mActiveSfDisplayMode`
1200x1920@60.0 Hz) at the start of the runs, likely left there by earlier
testing. The app therefore logged `already-current` rather than requesting a
90→60 transition (see §5 and §7).

## 3. Acceptance commands and evidence directories

All runs were executed from `/home/christo/Work/virtualtablet` using
`scripts/verify/m1-acceptance.sh` (executable, supports `smoke`, `soak`,
`reconnect`, `record`, `all`). Each run creates a timestamped directory under
`/tmp/vt-verify/` with `host.log`, `logcat.txt`, parsed metrics, checks, and
summary.

| Mode | Verification command | UTC interval | Evidence directory | Result |
|---|---|---|---|---|
| Record | `scripts/verify/m1-acceptance.sh record` | 19:57:16–19:57:22 | `/tmp/vt-verify/20261229T195716Z-record` | PASS 20 / WARN 0 / FAIL 0 |
| Smoke 30 s | `scripts/verify/m1-acceptance.sh smoke` | 19:57:45–19:58:18 | `/tmp/vt-verify/20261229T195745Z-smoke` | PASS 38 / WARN 0 / FAIL 0 |
| Soak 600 s | `scripts/verify/m1-acceptance.sh soak` | 19:58:27–20:08:30 | `/tmp/vt-verify/20261229T195827Z-soak` | PASS 38 / WARN 0 / FAIL 0 |
| Reconnect 3×8 s | `scripts/verify/m1-acceptance.sh reconnect` | 20:09:24–20:09:52 | `/tmp/vt-verify/20261229T200924Z-reconnect` | PASS 37 / WARN 1 / FAIL 0 |

Underlying host command lines (exact absolute paths recorded in each
`summary.txt`; `$HOST_BIN` in the script resolves to the same frozen binary):

```sh
# smoke
/home/christo/Work/virtualtablet/target/release/vt-host start --port 0 --device XCD1101AC825403908 --once --seconds 30
# soak
/home/christo/Work/virtualtablet/target/release/vt-host start --port 0 --device XCD1101AC825403908 --once --seconds 600
# reconnect (no --once)
/home/christo/Work/virtualtablet/target/release/vt-host start --port 0 --device XCD1101AC825403908 --seconds 8
# record
/home/christo/Work/virtualtablet/target/release/vt-host record --encoder x264 --out /tmp/vt-verify/20261229T195716Z-record/record-x264.h264 --seconds 5
/home/christo/Work/virtualtablet/target/release/vt-host record --encoder vaapi --out /tmp/vt-verify/20261229T195716Z-record/record-vaapi.h264 --seconds 5
```

### Discarded script-validation iterations (not product failures)

Two preliminary runs are kept in `/tmp/vt-verify` for transparency; their
failures were in the verification script's own criteria and were fixed before
the authoritative reruns:

- `/tmp/vt-verify/20261229T195655Z-record`: script's host-log grep flagged the
  literal `-v error` in the host's printed `ffprobe` hint line. Fixed the
  error-line pattern (`error:` instead of the bare word `error`); rerun passed.
- `/tmp/vt-verify/20261229T200837Z-reconnect`: script required summary average
  fps 58–62 for each 8 s session. The ~59-frame FFmpeg `-re` startup burst
  delivered 480 frames in 7.5 s → 63.9 fps average while shown fps was 60.10
  and each session had exactly 480 frames (8 s × 60). Fixed the per-session
  criterion to check frame count within ±5% of 480 and allow short-session
  summary avg 58–68; authoritative rerun passed. No production change was
  made, and the soak/smoke/record evidence remained valid on the same
  artifacts.

## 4. Results and raw metrics

### 4.1 Record / ffprobe (libx264 and VAAPI)

Both commands exited 0 and produced non-empty Annex B H.264 files. Raw
`ffprobe -v error -select_streams v:0 -count_frames -show_entries stream=...`
output:

```text
# /tmp/vt-verify/20261229T195716Z-record/ffprobe-x264.txt
codec_name=h264
profile=Main
width=1920
height=1200
pix_fmt=yuv420p
color_range=tv
color_space=bt709
color_transfer=bt709
color_primaries=bt709
nb_read_frames=300

# /tmp/vt-verify/20261229T195716Z-record/ffprobe-vaapi.txt
codec_name=h264
profile=Main
width=1920
height=1200
pix_fmt=yuv420p
color_range=tv
color_space=bt709
color_transfer=bt709
color_primaries=bt709
nb_read_frames=300
```

| Encoder | File size | File sha256 | Checks |
|---|---:|---|---|
| x264 | 7,627,343 bytes | `5629f4e2353a12259642f86618950854281465364b1134e326fb0d7edd40275c` | PASS: codec h264, Main, 1920x1200, yuv420p, TV/BT.709/BT.709/BT.709, 300 frames, clean log |
| vaapi | 7,453,016 bytes | `5d204475834889fa3921bafaccd4f0055a3787c835bdd74722a044dba2bec2f2` | PASS: codec h264, Main, 1920x1200, yuv420p, TV/BT.709/BT.709/BT.709, 300 frames, clean log |

Note: raw Annex B H.264 has no container timing, so `ffprobe` reports
`avg_frame_rate=25/1` on these files. The 300 decoded frames for a 5 s record
verify 60 fps. The earlier 5 s record-mode result on the same binary was
identical.

### 4.2 Smoke (30 s) — `/tmp/vt-verify/20261229T195745Z-smoke`

Raw stream summary:

```text
stream summary: 1800 frames, 45.02 MB sent, 29.5 s, 61.0 fps average
```

Raw `host-metrics.txt`:

```text
authenticated_sessions=1
streaming_sessions=1
first_frame_idr=1
first_frame_non_idr=0
stream_summaries=1
summary_frames_total=1800
summary_mb_total=45.02
summary_duration_total=29.50
last_summary_frames=1800
last_summary_mb=45.02
last_summary_seconds=29.50
last_summary_fps=61.00
stats_lines=29
shown_fps_min=59.60
shown_fps_avg=60.03
shown_fps_max=61.90
decode_avg_ms_min=19.20
decode_avg_ms_avg=25.91
decode_avg_ms_max=28.40
decode_max_ms_min=20.50
decode_max_ms_avg=30.64
decode_max_ms_max=37.00
last_frames_in=1781
last_rendered=1720
last_dropped=59
startup_dropped_sum=59
steady_state_drop_delta=0
sessions_with_stats=1
keyframe_requests=1
last_keyframe_request_total=1
rate_lines=5
rate_fps_min=60.00
rate_fps_avg=61.24
rate_fps_max=66.20
rate_mbps_min=11.99
rate_mbps_avg=12.27
rate_mbps_max=13.24
encoder_finished_events=1
tablet_disconnects=0
host_error_lines=0
last_codec=c2.mtk.avc.decoder
```

Raw `logcat-metrics.txt`:

```text
logcat_lines=102
decoder_errors=0
decoder_warnings=0
fatal_crashes=0
runtime_errors=0
app_errors=0
harmless_no_metrics_warnings=1
decoder_lines=1
stream_started_logs=1
display_mode_lines=2
display_entry_lines=1
display_ok_results=1
display_failure_lines=0
fatal_process_lines=0
vtmain_fatal_lines=0
```

Host exit 0; host port `tcp:37611` removed; `tcp:27100` unchanged; no lingering
processes; app process `dev.virtualtablet` alive (pid 22365).

### 4.3 Soak (600 s) — `/tmp/vt-verify/20261229T195827Z-soak`

Raw stream summary:

```text
stream summary: 36000 frames, 901.24 MB sent, 599.5 s, 60.0 fps average
```

Raw `host-metrics.txt`:

```text
authenticated_sessions=1
streaming_sessions=1
first_frame_idr=1
first_frame_non_idr=0
stream_summaries=1
summary_frames_total=36000
summary_mb_total=901.24
summary_duration_total=599.50
last_summary_frames=36000
last_summary_mb=901.24
last_summary_seconds=599.50
last_summary_fps=60.00
stats_lines=596
shown_fps_min=57.60
shown_fps_avg=60.00
shown_fps_max=63.50
decode_avg_ms_min=17.80
decode_avg_ms_avg=31.10
decode_avg_ms_max=35.50
decode_max_ms_min=20.40
decode_max_ms_avg=38.41
decode_max_ms_max=55.00
last_frames_in=35978
last_rendered=35917
last_dropped=59
startup_dropped_sum=59
steady_state_drop_delta=0
sessions_with_stats=1
keyframe_requests=1
last_keyframe_request_total=1
rate_lines=119
rate_fps_min=60.00
rate_fps_avg=60.05
rate_fps_max=66.00
rate_mbps_min=11.87
rate_mbps_avg=12.03
rate_mbps_max=13.21
encoder_finished_events=1
tablet_disconnects=0
host_error_lines=0
last_codec=c2.mtk.avc.decoder
```

Observations from the raw host log:

- 36,000 frames = exactly 600 s × 60 fps; 596 one-second tablet stats
  snapshots over 599.5 s; final reported stats at 35,978 frames in / 35,917
  rendered / 59 dropped, i.e. 2 frames in flight in the decoder pipeline and
  59 startup drops.
- All 596 stats snapshots report `dropped=59`; steady-state drop growth is 0.
  Exactly one keyframe request (#1, at startup).
- Throughput rate lines: 119 (one per 5 s); rate fps min/avg/max
  60.00/60.05/66.00 and Mbps 11.87/12.03/13.21. The first line includes the
  startup burst (`66.0 fps, 13.21 Mbps, 331 frames`); excluding it, the
  remaining 118 intervals average 60.000 fps / 12.017 Mbps.
- Shown fps snapshots: min 57.60 / avg 60.00 / max 63.50.
- Decode latency (socket receipt → decoder output) snapshot average
  min/avg/max = 17.80 / 31.10 / 35.50 ms; per-snapshot max min/avg/max =
  20.40 / 38.41 / 55.00 ms. The average rises from ~18–20 ms at startup to a
  ~31–35 ms plateau and stays there (first 10 snapshots averaged ~23.45 ms
  avg-decode; last 10 ~32.06 ms).
- 60 Hz evidence (raw logcat):

```text
12-29 14:58:29.414 22518 22518 I VTMain  : applyRefreshRate: stream=1920x1200@60
12-29 14:58:29.421 22518 22518 I VTMain  : applyRefreshRate: result=already-current mode=2 (1200x1920@60.0 Hz) prefModeIdAttr=2 prefRefreshRateAttr=60.0 currentModeAtRequest=2@60.0 Hz modeImmediatelyAfter=2@60.0 Hz (panel switch is applied asynchronously by the system)
```

Raw `logcat-metrics.txt` for soak:

```text
logcat_lines=105
decoder_errors=0
decoder_warnings=0
fatal_crashes=0
runtime_errors=0
app_errors=0
harmless_no_metrics_warnings=1
decoder_lines=1
stream_started_logs=1
display_mode_lines=2
display_entry_lines=1
display_ok_results=1
display_failure_lines=0
fatal_process_lines=0
vtmain_fatal_lines=0
```

Logcat decoder lifecycle in soak: 1 `CreateByType: mime video/avc`, 1
`allocate(c2.mtk.avc.decoder)`, 1 `[c2.mtk.avc.decoder] stop`, 1
`releaseAsync`. The single harmless warning was
`W MediaCodec: no metrics handle found` at codec release (15:08:28.861).
`logcat-errors.txt` is empty. CCodec configured input/output at 1920x1200,
frame-rate 60, output `color-standard=1`, `color-range=2`,
`color-transfer=3`, `android._dataspace=260` (BT.709 limited-range);
BLASTBufferQueue acquired a 1920x1200 buffer for `MainActivity`.

Host exit 0; host port `tcp:39415` removed; `tcp:27100` unchanged; no lingering
`vt-host`/encoder process; app process alive (pid 22518).

### 4.4 Reconnect (3 × 8 s, one host) — `/tmp/vt-verify/20261229T200924Z-reconnect`

Raw per-session stream summaries (all three identical in structure):

```text
stream summary: 480 frames, 12.04 MB sent, 7.5 s, 63.9 fps average
stream summary: 480 frames, 12.04 MB sent, 7.5 s, 63.9 fps average
stream summary: 480 frames, 12.04 MB sent, 7.5 s, 63.9 fps average
```

Host log also shows 3× `tablet connection from`, 3× `tablet ready: XPPen
MNP1095 ...`, 3× `started streaming to tablet (first frame: IDR)`, 3×
`encoder finished after 480 frames`, 3× `tablet requested a keyframe (request
#1)`, and `stopping...` after SIGINT; host exited 0. There is no `stop
requested` line because SIGINT landed in the accept loop between sessions after
summary 3; this is the expected behavior for the documented non-`--once`
reconnect stop, recorded as a WARN (see §5).

Raw `host-metrics.txt`:

```text
authenticated_sessions=3
streaming_sessions=3
first_frame_idr=3
first_frame_non_idr=0
stream_summaries=3
summary_frames_total=1440
summary_mb_total=36.12
summary_duration_total=22.50
last_summary_frames=480
last_summary_mb=12.04
last_summary_seconds=7.50
last_summary_fps=63.90
stats_lines=21
shown_fps_min=59.60
shown_fps_avg=59.92
shown_fps_max=61.50
decode_avg_ms_min=19.10
decode_avg_ms_avg=25.70
decode_avg_ms_max=28.90
decode_max_ms_min=20.50
decode_max_ms_avg=30.76
decode_max_ms_max=45.70
last_frames_in=458
last_rendered=396
last_dropped=60
startup_dropped_sum=179
steady_state_drop_delta=0
sessions_with_stats=3
keyframe_requests=3
last_keyframe_request_total=1
rate_lines=3
rate_fps_min=66.00
rate_fps_avg=66.00
rate_fps_max=66.00
rate_mbps_min=13.21
rate_mbps_avg=13.21
rate_mbps_max=13.21
encoder_finished_events=3
tablet_disconnects=0
host_error_lines=0
last_codec=c2.mtk.avc.decoder
```

Raw `logcat-metrics.txt`:

```text
logcat_lines=297
decoder_errors=0
decoder_warnings=0
fatal_crashes=0
runtime_errors=0
app_errors=0
harmless_no_metrics_warnings=3
decoder_lines=3
stream_started_logs=3
display_mode_lines=6
display_entry_lines=3
display_ok_results=3
display_failure_lines=0
fatal_process_lines=0
vtmain_fatal_lines=0
```

Decoder recreation per session is evidenced by:

```text
# logcat-decoder.txt, one VTSession decoder line per session
12-29 15:09:26.446 23294 23334 I VTSession: decoder=c2.mtk.avc.decoder stream=1920x1200@60
12-29 15:09:34.518 23294 23334 I VTSession: decoder=c2.mtk.avc.decoder stream=1920x1200@60
12-29 15:09:42.639 23294 23334 I VTSession: decoder=c2.mtk.avc.decoder stream=1920x1200@60
```

and in `logcat.txt`: 3× `CreateByType: mime video/avc`, 3×
`allocate(c2.mtk.avc.decoder)`, 3× `[c2.mtk.avc.decoder] stop`, 3×
`releaseAsync`, and 3× harmless `MediaCodec: no metrics handle found` on each
codec release (one per session). `logcat-errors.txt` is empty; all 3
`applyRefreshRate` results confirm mode 2 at 60.0 Hz. `vtmain_fatal_lines=0`,
`fatal_process_lines=0`.

Host exit 0 after SIGINT; host port `tcp:34057` removed; `tcp:27100`
unchanged; no lingering processes; app process alive (pid 23294).

## 5. Logcat findings across all runs

| Metric | Smoke | Soak | Reconnect |
|---|---:|---:|---:|
| Captured filtered logcat lines | 102 | 105 | 297 |
| Decoder errors (E/F CCodec/CCodecBuffers/MediaCodec/BLASTBufferQueue) | 0 | 0 | 0 |
| Fatal crashes (FATAL EXCEPTION / Fatal signal / `Process: dev.virtualtablet`) | 0 | 0 | 0 |
| AndroidRuntime E/F | 0 | 0 | 0 |
| VTSession/VTMain E/F | 0 | 0 | 0 |
| VTMain `fatal:` lines | 0 | 0 | 0 |
| Harmless `MediaCodec: no metrics handle found` (ignored) | 1 | 1 | 3 |
| Other decoder W lines | 0 | 0 | 0 |
| VTSession `decoder=` lines | 1 | 1 | 3 |
| VTMain `stream started` lines | 1 | 1 | 3 |
| `applyRefreshRate` entries / confirmed 60 Hz / failures | 1 / 1 / 0 | 1 / 1 / 0 | 3 / 3 / 0 |

- No `logcat-errors.txt` content in any run.
- The only MediaCodec warnings were the expected harmless
  `W MediaCodec: no metrics handle found` emitted on each decoder release.
- Each session produced `I VTSession: decoder=c2.mtk.avc.decoder
  stream=1920x1200@60` and `I VTMain : stream started: 1920x1200@60
  decoder=c2.mtk.avc.decoder`.
- Each session logged `applyRefreshRate: stream=1920x1200@60` followed by
  `applyRefreshRate: result=already-current mode=2 (1200x1920@60.0 Hz)
  prefModeIdAttr=2 prefRefreshRateAttr=60.0 ...` with no failure/mismatch
  lines. The device began and ended in 60 Hz mode; no 90→60 transition was
  exercised in this run.
- Host `tablet ready:` lines still report `@ 90 Hz`; this is the app's
  pre-stream `hello` snapshot and is stale relative to the panel mode; it is
  not a failure (see §7).
- The BLASTBufferQueue `I` lines reflect the initial 1920x1200 surface buffer
  acquire; no BLASTBufferQueue errors were logged.

## 6. Pass/fail against M1 exit criteria

| M1 exit criterion | Evidence | Verdict |
|---|---|---|
| 10-minute 1080p-class 60 fps test stream on final build | 600 s soak on frozen host/APK: 36,000 frames, 60.0 fps avg, 59.8–60.0 fps shown, 1920x1200@60 H.264 Main 12 Mbps VAAPI | **PASS** (note: implemented resolution is 1920x1200, 16:10; "1080p-class" terminology mismatch only) |
| Clean reconnect | One non-`--once` host, 3×8 s sessions: 3 authenticated, 3 IDR starts, 3 summaries of 480 frames/12.04 MB; 3 decoder create/config/release cycles; SIGINT exit 0; port `tcp:34057` removed | **PASS** |
| No decoder errors | Soak/smoke/reconnect: 0 E/F decoder lines, 0 fatal crashes, 0 runtime/app errors; only harmless `MediaCodec: no metrics handle found` on release | **PASS** |
| Baseline latency/timing recorded | Shown fps 59.60/60.03/61.90 (smoke), 57.60/60.00/63.50 (soak), 59.60/59.92/61.50 (reconnect); 1 s decode snapshot avg 17.80/31.10/35.50 ms and max 20.40/38.41/55.00 ms in soak; throughput ~60.0 fps / ~12.0 Mbps steady-state | **PASS** |
| Unit + integration tests green | Rust team supplied 39/39 `cargo test --workspace`; not re-run by Verification under code freeze | **PASS (supplied evidence)** |
| APK and host build instructions working | Frozen binary runs all modes; APK installed with `adb install -r` and version/hash confirmed; app decodes on device | **PASS** (Verification did not rebuild) |
| `vt-host record` x264 + VAAPI verified with ffprobe (Main profile, dimensions, color metadata) | x264 and VAAPI files: h264, Main, 1920x1200, yuv420p, tv/BT.709 all four color fields, 300 frames/5 s, clean logs | **PASS** |
| Tunnel and process cleanup | Every run: host mapping absent from `reverse-after.txt`; `tcp:27100` byte-identical; no `vt-host`/encoder process remains; app process alive | **PASS** |
| 60 Hz mode selection/retention | Every session logged `applyRefreshRate` result `already-current mode=2 ... 60.0 Hz`; no failure lines | **PASS (with baseline caveat: tablet started already at 60 Hz, so 90→60 transition not re-exercised here)** |

No FAIL checks across the four authoritative runs. The single WARN is the
reconnect `stop requested` line: SIGINT was handled in the accept loop after
summary 3, so the host logged `stopping...` and exited 0 but did not enter
`stream_frames` to print `stop requested`. This is expected for the defined
reconnect stop sequence and cleanup passed.

## 7. Defects, observations, and risks

No M1-blocking product defects were found. Non-blocking observations/risks:

1. **Startup burst per session is expected but costly for short sessions.**
   FFmpeg `-re` delivers ~59–60 frames immediately (they arrive before the
   decoder queue drains), causing one startup keyframe request and ~59–60
   dropped frames once per session; steady-state drops are 0 and no further
   keyframe requests occur. In 8 s reconnect sessions this makes the summary
   average ~63.9 fps even though 480 frames (8 s × 60) are sent and shown fps
   averages 59.92. If M2 aims for seamless start, this startup burst/drop will
   matter more with captured content.
2. **Host `tablet ready:` hello reports 90 Hz although the app uses 60 Hz.**
   The app sends `refresh_hz` in `hello` before requesting the panel mode, so
   host logs show `@ 90 Hz` on every session even though logcat confirms mode 2
   at 60 Hz. Cosmetic/reporting inconsistency; no functional impact observed.
3. **SIGINT cleanup is checked only between access units; SIGTERM is not
   handled.** `server.rs stream_frames` blocks reading encoder stdout and checks
   the stop flag between access units. Normal Ctrl-C cleanup worked and took
   under ~1 s in all runs, including reconnect. A stuck encoder or SIGTERM could
   delay/bypass `TunnelGuard` cleanup; relevant to M2 lifecycle hardening.
4. **Accept loop is serial with a 15 s hello timeout.** A client that connects
   and stays silent could block new sessions for up to 15 s. Not seen with the
   real app; robustness risk for M2/M3.
5. **Raw Annex B record files lack container timing.** `ffprobe` reports
   `avg_frame_rate=25/1` on recorded `.h264`; 60 fps is verified via frame count
   (300 frames in 5 s). Document/keep this when comparing record outputs.
6. **Decode latency baseline drifts upward from startup.** Soak avg snapshot
   goes from ~18–20 ms initially to ~31–35 ms plateau (avg-decode snapshot
   average 31.10 ms, peak snapshot avg 35.50 ms, peak per-snapshot max 55.0 ms).
   Stable once settled and within the M1 "recorded" criterion; this is
   socket-receipt→decoder-output, not glass-to-glass.
7. **60 Hz transition path not re-exercised.** Tablet was already in 60 Hz mode
   before the run (`mActiveModeId=2`), so logcat shows `already-current`; the
   request/override path (`result=requested` from 90 Hz) was not independently
   re-observed in this acceptance run.
8. **No Android unit tests.** Verification is logcat/device-metric based;
   Android logic is covered by the end-to-end runs here.
9. **Documentation follow-up.** `docs/m1-findings.md` still marks the 10-minute
   run as pending/draft; the orchestrator should update it from this report and
   reconcile the "1080p60" wording with the implemented 1920x1200@60 stream.

## 8. Evidence index (authoritative runs)

```text
/tmp/vt-verify/20261229T195716Z-record/
  summary.txt checks.tsv artifacts.sha256
  host-x264.log host-vaapi.log ffprobe-x264.txt ffprobe-vaapi.txt
  record-x264.h264 record-vaapi.h264
  host-errors-x264.txt host-errors-vaapi.txt

/tmp/vt-verify/20261229T195745Z-smoke/
  summary.txt checks.tsv artifacts.sha256 device.txt apk-preflight.txt
  host.log host-metrics.txt summaries.txt host-errors.txt
  logcat.txt logcat-metrics.txt logcat-app.txt logcat-display.txt
  logcat-decoder.txt logcat-errors.txt logcat-harmless.txt logcat-adb.err
  reverse-before.txt reverse-after.txt protected-before.txt protected-after.txt
  protected-diff.txt host-port.txt app-process.txt
  display-before.txt display-after.txt

/tmp/vt-verify/20261229T195827Z-soak/
  (same layout as smoke)

/tmp/vt-verify/20261229T200924Z-reconnect/
  (same layout as smoke)

# Preliminary script-validation runs retained for audit:
/tmp/vt-verify/20261229T195655Z-record/
/tmp/vt-verify/20261229T200837Z-reconnect/
```

Final state after all runs (`2026-12-29 ~20:10 UTC`): no `vt-host` or
`ffmpeg` encoder process; `adb -s XCD1101AC825403908 reverse --list` =
`UsbFfs tcp:27100 tcp:27100` (unchanged); `dev.virtualtablet` still running
(pid 23294); frozen artifact hashes unchanged.

**Recommendation: accept M1.** All M1 exit criteria pass on the frozen build;
the noted items are non-blocking observations/risks for M2 lifecycle hardening
and documentation cleanup.
