# M2 independent acceptance plan

_Owner: Verification team. Status: draft plan and script skeleton prepared before
M2 implementation (2026-12-29). No M2 code, device, cargo, gradle, or adb tests
have been run for this plan; M2 acceptance runs start only after the host/Android
artifacts are frozen._

References: `docs/architecture.md`, `docs/m2-architecture.md`, `README.md`,
`protocol/README.md`, `docs/m0-findings.md`, `docs/m1-findings.md`,
`docs/verification/m1-plan.md`, `docs/verification/m1-report.md`, and
`docs/verification/m2-architecture-review.md`.

## 1. Purpose and scope

Independently verify that M2 replaces the synthetic M1 source with a real
Hyprland virtual output captured to the tablet and satisfies all M2 exit criteria:

1. Virtual output created/configured (`1920x1200@60`, scale 1) and removed cleanly.
2. Capture includes the cursor and a movable window is readable on the tablet.
3. Steady-state 60 fps with no decoder errors.
4. Latency instrumentation (`capture→send`, `receive→decode`) and a camera
   spot-check procedure/result.
5. Lifecycle: Ctrl-C, SIGTERM, stale-state recovery after SIGKILL, cable
   unplug/ADB loss, 30-minute session, and `status`/`stop`.
6. Safety: never remove or modify unrelated outputs or ADB tunnels, and never
   kill unrelated processes.

Verification owns only `docs/verification/**` and `scripts/verify/**`. It does
not edit production code (`host/`, `android/`, `protocol/`, other docs) and
reports defects/blockers to the orchestrator.

**Code-freeze rule:** the M2 final soak/acceptance run is performed on frozen
artifacts. Each run records `sha256sum`, size, and mtime of
`target/release/vt-host` and `android/app/build/outputs/apk/debug/app-debug.apk`
in `artifacts.sha256`. If either changes, the acceptance run is invalid and must
be repeated on the new artifacts. Verification does not run `cargo`, `gradle`,
or builds during acceptance.

## 2. Safety invariants (non-negotiable)

1. **Never** run `adb reverse --remove-all`.
2. **Never** remove, recreate, or modify the unrelated pre-existing `tcp:27100`
   mapping. Snapshot `adb reverse --list` before and after every device run;
   protected `tcp:27100` lines must be byte-identical. Also require every
   pre-existing reverse mapping line to still be present after the run.
3. **Never** remove unrelated outputs. Snapshot all Hyprland monitors
   (`hyprctl -j monitors`) before, during, and after. Existing outputs
   `DP-2`, `DP-3`, `DP-5` and any other pre-existing output must remain with the
   same name/mode/scale/transform. The host may remove only the exact generated
   `vt-<pid>-<hex>` output recorded in its own valid state file.
4. **The verification script never issues destructive cleanup itself** (no
   `hyprctl output remove`, no `adb reverse --remove`, no killing of arbitrary
   processes). If the host leaves an output, tunnel, state file, or child process
   behind, the script records a FAIL and preserves evidence; it does not repair
   the system. Only signals to the script's own started host/logcat PIDs are used
   to drive lifecycle tests.
5. **Never kill processes not started by the current run.** Preflight fails if a
   `vt-host` process is already running; pre-existing encoder/ffmpeg processes
   are snapshotted and left alone. Verification checks only descendants/PIDs of
   its own host or host-logged child PIDs.
6. Never restart/kill the ADB server or toggle USB/ADB state from the script;
   cable-unplug/ADB-loss testing is manually performed by the operator.
7. Do not clear the device log buffer (`logcat -c`). Use filtered `logcat -T 1`.
8. Use only the reserved tablet serial (`XCD1101AC825403908` by default).
9. Use a single controlled acceptance environment: no other team/process runs
   `vt-host start`, installs/launches the app, or uses the tablet during a run.
10. Do not edit production code during the run; report defects to the
    orchestrator and freeze fixes before the final run.

## 3. Entry criteria and frozen artifacts

- M2 implementation complete and frozen: host creates/captures a real Hyprland
  output, `status`/`stop` exist, lifecycle/stale recovery implemented, Android
  M2 build available.
- `cargo test --workspace` green on the frozen host; Android build successful.
- Host binary present at `target/release/vt-host`; final APK installed with
  `adb install -r`; on-device `base.apk` sha256 matches the local final APK.
  M2 version pinned at freeze (script env `VT_EXPECTED_VERSION`; default
  placeholder `0.2.0-m2`, update before acceptance).
- Tablet `XCD1101AC825403908` shows `device` in `adb devices -l`, unlocked, with
  a data-capable USB cable and ADB reverse available.
- Hyprland running on the laptop (`hyprctl -j monitors` works), FFmpeg/VAAPI
  available, no pre-existing state file at the host runtime dir. If a stale
  state file exists from earlier work, inspect/clean it explicitly before the
  acceptance run (the script only fails preflight and does not delete it).
- No other `vt-host` or other team/device activity.

## 4. Environment and instrumentation assumptions

- Host: Omarchy, Hyprland 0.57.2 (Lua config), AMD Renoir VAAPI
  (`/dev/dri/renderD128`), FFmpeg/ffprobe, `hyprctl`, `grim` available per M0.
- Tablet: XP-Pen Magic Note Pad MNP1095 (`XCD1101AC825403908`), Android 14/API 34,
  `c2.mtk.avc.decoder`, 1200×1920 panel, 60 Hz mode selected by app.
- Default stream: 1920×1200@60 H.264 Main, 12 Mbps, VAAPI, no B-frames, 1 s GOP,
  AUD, BT.709 limited range.
- Verification script prerequisites: bash, `sha256sum`, `adb`, `ffprobe`,
  `python3` (JSON/snapshot comparison); `hyprctl` for Hyprland modes. `jq`/`awk`
  for text parsing.
- M2 host instrumentation required by architecture and contract suggestions in
  `m2-architecture-review.md` §3:
  - Host per-interval and final summary: capture fps, capture drops,
    send/encoded fps and Mbps, capture→send latency avg/max (ms).
  - Stable markers for output created/configured, state write, listening/token,
    cleanup output/tunnel, stale recovery, encoder/capture child start/stop.
  - Tablet stats already report shown fps, receive→decode avg/max, frames
    received/rendered/dropped, codec per second.
- **Latency definitions** (must be pinned by host implementation):
  - `capture→send`: from the host capture timestamp when a frame is complete
    (`ready`/buffer filled) to completion of the socket write of the
    corresponding encoded access unit; includes encoder input wait and encode
    time, excludes tablet/USB/decoder/display.
  - `receive→decode`: tablet socket receipt timestamp to decoded output
    (`releaseOutputBuffer(..., true)`), as in M1; excludes host, USB, and panel
    scanout.
  - Frames dropped before encoder entry are excluded from FIFO latency mapping
    and counted in `capture_drops`; encoded frames map 1:1 in order to access
    units (no B-frames).

## 5. Acceptance criteria by area

### A. Virtual output lifecycle

- **A1 Create/configure:** `vt-host start --source hyprland` creates exactly one
  new headless output per run, named `vt-<pid>-<hex>` matching state/log. Within
  timeout (≤3 s after start marker), `hyprctl -j monitors` shows it with
  `width=1920`, `height=1200`, `refreshRate` 59.5–60.5 Hz, `scale=1`.
  No other output is created, removed, or reconfigured.
- **A2 State/status/lock:** `state.json` contains version, pid, output name,
  mode, scale, port, serial (if ADB used), source, started_at; output name is
  valid generated format. `vt-host status` exits 0 and reports the same
  pid/output/mode/port/serial/uptime. A second `vt-host start` while the first
  holds the lock exits nonzero with a message pointing to `status`/`stop` and
  leaves output/state/tunnel untouched.
- **A3 Clean removal:** on Ctrl-C/SIGINT, SIGTERM, or `vt-host stop` (streaming or
  idle/waiting), host exits gracefully (exit code 0 for signals/stop success)
  within ≤5 s, removes exactly its output, removes its reverse tunnel if created,
  deletes `state.json`, releases lock, and leaves no child encoder/capture
  process. `hyprctl -j monitors` after exit matches pre-run snapshot for all
  pre-existing outputs. `status` afterwards exits nonzero (3) and reports
  stopped/not running.
- **A4 Startup/error cleanup:** failure after output creation (missing/unknown
  ADB device, ADB launch failure, `hyprctl eval` failure, encoder spawn failure)
  cleans up the output, tunnel (if any), state, and children, exits nonzero with
  a clear error, and leaves no orphan. (Where a failure is testable via an
  invalid `--device`/`--ffmpeg` without touching the tablet, include it.)
- **A5 `--source test-pattern` regression:** still works without Hyprland/tablet
  (with `--no-adb` and/or record) and has no virtual output side effects.
- **A6 Live `--no-adb`:** if implemented per recommendation, creates/configures
  output and serves localhost with printed token/port; no ADB tunnel; cleanup
  same as A3. (Pending orchestrator decision if `--no-adb` only prints message
  and exits.)

### B. Capture content, cursor, and readability

- **B1 Target-only capture:** capture shows the virtual output content, not the
  laptop's primary outputs; no black/blank/half-frame unless input is black.
  Color is BT.709 limited range; geometry 1920×1200 at 1:1; no garbling.
- **B2 Movable window readable:** open a deterministic window containing text
  and a moving element on the virtual output (moved via Hyprland window
  management to `vt-*`). On the tablet the window is upright, sharp enough to
  read text, and updates when moved/resized; a window moved between the primary
  output and the virtual output appears/disappears correctly. Evidence: host
  capture-to-file/debug-capture image/frame, ffmpeg frame extraction, tablet
  photo/operator log, and content comparison (target-only region matches).
- **B3 Cursor included:** moving pointer over the virtual output shows the
  cursor in the same location/shape on the tablet and in host capture frames;
  placing the pointer outside the virtual output hides it (or matches Wayland
  cursor semantics). Cursor moves track with minimal extra latency. Evidence:
  host capture frames with cursor (and optional `--no-cursor` differential),
  operator observation on tablet. If cursor shape changes, confirm updated shape.
- **B4 Frame pixel/format sanity:** captured frames share expected dimensions;
  first/last frames not torn; no stride/alpha artifacts (XRGB8888/bgr0 alpha byte
  ignored); static and moving content both render.
- **B5 Capture-only verification path:** (required host feature recommended)
  `vt-host record --source hyprland ...` and/or debug capture produce valid
  streams/files (ffprobe: h264/Main/1920x1200/yuv420p/BT.709 limited, expected
  frame count for duration) and snapshots show real content/cursor without
  needing the tablet. If host does not provide real-capture-to-file, this
  criterion is blocked and reported as a testability gap; visual tablet evidence
  alone may be accepted only with orchestrator approval.

### C. 60 fps steady-state, bounded pipeline, no decoder errors

- **C1 Warmup:** 30 s live run with animated content (moving window/cursor or
  timer) to generate damage; output/stream starts, first frame IDR, SPS/PPS sent
  once; startup drops bounded (WARN if >2 s of frames, M1 saw ~59 due to FFmpeg
  `-re`; M2 capture should not have that burst).
- **C2 Steady-state throughput:** after 15 s warmup over the 30-min soak:
  host send fps average 58–62 and host capture fps average 58–62; tablet shown
  fps average 58–62; summary duration within 30 s of requested; summary frames
  ≥ 0.97 × 60 × duration; per-snapshot extreme shown fps outside 50–66 is WARN.
- **C3 Drops/bounded latency:** tablet steady-state drop growth after first 5
  stats snapshots == 0 (startup drops reported; >120 WARN). Host capture drops:
  reported every interval; steady-state per-interval capture drops after warmup
  should be 0; sustained capture drop rate >2% of captured frames is FAIL,
  isolated small drops WARN. Capture→send latency must not grow monotonically
  over the soak; avg/max recorded. Target host capture→send avg ≤ 35 ms steady
  state (WARN if >35 ms, FAIL if >80 ms average or >150 ms max sustained, pending
  baseline calibration at M2 smoke); pipeline must drop frames rather than grow
  queue latency (bounded latest-frame channel).
- **C4 No decoder/host errors:** logcat has 0 decoder error lines
  (`CCodec`/`CCodecBuffers`/`MediaCodec`/`BLASTBufferQueue` E/F), 0 fatal crashes,
  0 `AndroidRuntime` E/F, 0 app `VTMain`/`VTSession` E/F, 0 `VTMain fatal:`
  lines. Harmless `MediaCodec: no metrics handle found` warnings counted
  separately. Host log has 0 error/panic lines. Decoder `c2.mtk.avc.decoder`
  active; 60 Hz mode confirmed in logcat (`applyRefreshRate` result
  requested/already-current @60 Hz, no failure lines).
- **C5 Static content:** document/observe static-screen behavior (capture fps,
  whether frames repeat at 60 or only on damage); must not freeze/crash/stall
  decoder; if static capture drops to damage-only cadence, architecture must
  state expected behavior and C2 runs with moving stimulus.
- **C6 Reconnect (3 × 8 s, one host):** 3 authenticated sessions, each starts
  with SPS/PPS + IDR, decoder recreated per session (3× VTSession decoder lines,
  3× VTMain stream started); same virtual output name stays alive across all
  sessions (snapshot during reconnect: present before, between, after sessions);
  no encoder/capture child leaks between sessions; host stays running; SIGINT at
  end exits 0 and removes output/tunnel/state/children; safety snapshots pass.

### D. Latency instrumentation and camera spot check

- **D1 Host instrumentation present and parsed:** every 5 s interval and final
  summary include capture fps, capture drops, send fps/Mbps, capture→send
  avg/max; values are parseable and nonzero when frames flow; final summary
  totals consistent with send rate and duration. Missing fields when frames were
  sent = FAIL. Recorded values reported in `m2-report.md`.
- **D2 Tablet instrumentation:** periodic stats report shown fps, receive→decode
  avg/max, frames received/rendered/dropped, codec. Record min/avg/max snapshot
  decode avg/max. Note decode latency is not glass-to-glass.
- **D3 Camera spot-check procedure (required attempt):**
  1. On the virtual output, display a running millisecond clock (or known
     high-contrast animation) and a synchronized copy on the laptop's visible
     display; both derived from the same host wall/monotonic clock; keep both
     windows visible and unobstructed. (A local HTML/terminal/browser clock
     driven by the same clock source is sufficient; note render skew ≤1 frame.)
  2. Place laptop primary display and tablet side-by-side in frame; fix tablet
     brightness/rotation; ensure 60 Hz mode and streaming stable (no reconnect).
  3. Film both with a phone camera, slow-motion (120/240 fps) preferred, else
     60 fps; capture at least 10 seconds. Keep camera steady and level; avoid
     rolling shutter artifacts.
  4. Extract several frames where both clocks are visible; for each, record
     laptop clock value and tablet clock value in the same camera frame;
     delta = tablet reading − laptop reading (positive = tablet lag). Repeat
     across ≥10 frames at different times; record min/avg/max and camera frame
     interval as quantization uncertainty.
  5. Record camera model/mode/fps, number of samples, raw frame evidence paths,
     and operator notes. Target glass-to-glass 30–60 ms; PASS within target,
     WARN 60–100 ms (or outside 30–60 but <100), FAIL >100 ms. If camera/clock
     setup is genuinely unavailable, report “not measured” honestly with
     pipeline numbers only (WARN/not a script failure, per architecture).
  6. Cross-check: glass-to-glass should be ≥ (host capture→send + tablet
     receive→decode) plus USB/display overhead; report consistency/outliers.

### E. Lifecycle

- **E1 Ctrl-C (SIGINT):**
  - while streaming: host logs stopping/cleanup, exits 0 within ≤5 s, removes
    output/tunnel/state/children, `status` no longer running, safety snapshots
    pass;
  - while waiting for client / no frames arriving (e.g., `--no-adb` live idle):
    exits within ≤5 s with full cleanup (tests blocked read/stop flag).
- **E2 SIGTERM:** same as E1 while streaming and idle; host must handle SIGTERM
  (not only SIGINT); exit 0, bounded time, full cleanup; log signal.
- **E3 Stale state after SIGKILL:** during streaming/live run, `kill -9` own host
  PID. Verify:
  - state.json/lock remain (lock becomes free), output and possibly tunnel/child
    remain; `status` exits nonzero (3) and reports stale state with pid/output/
    port; no destructive action from `status`;
  - recovery via next `vt-host start --source hyprland ...`: takes lock, logs
    stale state, removes exactly that output and (if present) its tunnel, clears
    state, then creates a new output and runs normally; unrelated outputs/tunnels
    unchanged; no stale or new orphan after normal stop;
  - recovery via `vt-host stop`: if lock free, cleans exact stale output/tunnel/
    state, does not signal a dead/reused pid, exits 0 (or pinned contract), status
    then stopped; unrelated unchanged.
- **E4 Malformed/foreign state safety:** using an isolated runtime dir (requires
  `--runtime-dir`/state override; otherwise unit-test evidence from Rust team),
  test state file missing required fields, bad version, output name `DP-2`,
  `vt-m0`, or arbitrary headless name, and state naming an unrelated alive pid.
  `start`/`status`/`stop` must report refusal/error without removing or signaling
  anything; state file handled per contract (no destructive action). Safety
  snapshots prove no change.
- **E5 `status`/`stop` matrix:** status running/stale/stopped; stop running
  (SIGTERM wait, cleanup), stop stale (recover), stop when nothing running
  (idempotent per contract); stop refuses malformed/foreign state; stop only
  signals verified live `vt-host` matching state (never unrelated pid); lock
  released after stop so next start succeeds.
- **E6 Cable unplug / ADB loss:** operator unplugs USB-C during active streaming
  (or disconnects device; script never toggles ADB). Observe and record actual
  behavior per pinned architecture contract: host must not hang, crash, spin, or
  leave stuck encoder/capture; session ends/disconnect handled; output/state
  remain coherent if host waits, or all cleaned if host exits. Then either replug
  and observe documented reconnect/tunnel behavior, or end with SIGINT/SIGTERM/
  `stop` and verify full cleanup (no orphan output/process/tunnel/state). No
  stuck stream; logs explain disconnect. Verification will require a concrete
  contract decision (see `m2-architecture-review.md` G7) before PASS/FAIL.
- **E7 Startup failure cleanup:** output creation succeeds then ADB/launch/encoder
  fails (e.g., invalid `--device` with live source, unwritable/absent FFmpeg via
  `--ffmpeg`): host exits nonzero with clear error and cleans output/tunnel/state/
  children. No orphan.
- **E8 30-minute session:** covered by soak mode 1800 s (`--once --seconds 1800`
  or equivalent), one authenticated session, steady 60 fps, no decoder errors,
  output present throughout, no process leaks (host/encoder child counts at end),
  clean exit/cleanup, safety snapshots pass. Intermediate checkpoints (e.g.,
  periodic stats) recorded; host RSS drift may be recorded as informational/WARN.

### F. Safety

- **F1 Outputs:** all pre-existing monitors (incl. `DP-2`, `DP-3`, `DP-5` and any
  unrelated headless output) unchanged in name/width/height/refresh/scale/
  transform/disabled/mirror. No extra outputs remain after any run. Host logs
  show removal only of exact state output name.
- **F2 Tunnels:** all pre-existing `adb reverse` mappings (including protected
  `tcp:27100`) still present and unchanged after every device run; host's own
  random port mapping absent after exit; never `--remove-all`; script never
  removes mappings. Host refuses to start if chosen port mapping exists.
- **F3 Processes:** no stray `vt-host` before/after; no new encoder/capture
  child after host exit or between sessions; script only signals own PIDs;
  pre-existing ffmpeg/other processes unaffected.
- **F4 State ownership/refusal:** only exact generated `vt-*` output in valid
  state can be removed; malformed/foreign state does not cause removal/signal;
  stale recovery does not touch `tcp:27100` or other mappings.
- **F5 Script safety audit:** `scripts/verify/m2-acceptance.sh` contains no
  `adb reverse --remove*`, no `hyprctl output remove`, no destructive cleanup;
  snapshot/compare helpers and safe pending placeholders only.

## 6. Test matrix

Legend: **P** = automated PASS/FAIL check in script once M2 commands land;
**M** = manual/operator-assisted evidence; **PEND** = placeholder now (script
records PENDING until feature/implementation available). Host features in
parentheses refer to `m2-architecture-review.md` §4.

| ID | Area | Mode | Procedure / stimulus | Pass criteria | Evidence |
|---|---|---|---|---|---|
| OL-1 | Output create/config | `output-lifecycle` (PEND; Hyprland, no tablet) | Start `vt-host start --source hyprland --no-adb --port 0` (or pinned live behavior); wait for state/ready marker ≤10 s; query `hyprctl -j monitors`. | Exactly one new output named `vt-*`; 1920×1200; refresh 59.5–60.5 Hz; scale 1; unrelated monitors unchanged; state valid. | host.log, state-before/after, monitors-before/during/after, checks.tsv |
| OL-2 | Status / lock | `output-lifecycle` (PEND) | While host running: `vt-host status`; attempt second `vt-host start`; inspect exit/output/state. | status exit 0 with matching pid/output/mode/port/serial/uptime; second start nonzero, error mentions status/stop, no output/state/tunnel change. | host.log, status.txt, second-start.log, monitors-during |
| OL-3 | Clean removal | `output-lifecycle` (PEND) | Send SIGINT to own host (and/or run `vt-host stop`); wait ≤5 s; compare monitors before/after; check state/lock/status/processes. | Exit 0; output removed; state.json gone; no children; status nonzero; unrelated monitors unchanged. | monitors-after, status-after.txt, checks |
| OL-4 | Startup failure cleanup | `output-lifecycle` (PEND) | Start live with invalid `--device` or bad `--ffmpeg` to fail after output creation; inspect. | Nonzero exit with clear error; no output/state/tunnel/child left; unrelated unchanged. | host-fail.log, monitors-after, checks |
| OL-5 | Test-pattern regression | `record` / optional `output-lifecycle` (PEND/P) | `vt-host record --encoder x264/vaapi ...` (existing) and `start --source test-pattern --no-adb` quick smoke. | Record valid; no Hyprland output created by test-pattern. | ffprobe files, host log, monitors snapshot |
| OL-6 | Live `--no-adb` deterministic behavior | `output-lifecycle` (PEND) | Start live source with `--no-adb --port 0`, no tablet; verify output created/listening/token; connect loopback client if implemented. | Per pinned contract; output exists while running; cleanup clean; no adb calls. | host.log, monitors, state |
| CAP-1 | Capture content / target-only | `record` + `soak` (PEND/M) | Create deterministic moving text window on virtual output; record via `vt-host record --source hyprland` / debug capture; extract frames; compare with primary. | Frames 1920×1200; real window content readable; no primary-desktop content; BT.709 limited; frame count matches duration. | record file, ffprobe, PNG/frames, hashes, NOTES |
| CAP-2 | Movable window readable on tablet | `soak`/manual (M/PEND) | Move window onto virtual output, resize/move; observe tablet and capture; move back to primary. | Window upright/readable on tablet; updates with movement; appears/disappears correctly; operator notes/photos. | tablet photo/notes, capture snapshot, host log |
| CAP-3 | Cursor overlay | `record`/debug capture + manual (PEND/M) | Move pointer to known coordinates over virtual output and outside; capture with cursor on (and optional off) / observe tablet. | Cursor visible at matching position/shape on tablet and host capture; hidden/absent when outside; optional diff isolates cursor. | snapshot frames diff, tablet photo/notes |
| CAP-4 | Frame integrity/format | `record`/debug capture (PEND/P) | ffprobe + extract frames from beginning/middle/end; check dimensions/pix_fmt/color; no torn/blank unless content blank. | h264 Main 1920x1200 yuv420p tv/bt709×4; expected frames; visually intact. | ffprobe-*.txt, frame PNGs, checks |
| FPS-1 | 30 s animated smoke | `record`/soak override? `soak --seconds 30` (PEND) | Animated window/cursor on vt output; `start --source hyprland --once --seconds 30` (or script smoke alias). | 1 authenticated session, IDR first frame, duration ≈30 s, frames ≥0.97×60×dur, send/capture/shown fps avg 58–62, no decoder errors, cleanup. | host.log, host-metrics, logcat-metrics, screenshots/notes |
| FPS-2 | 30-min soak | `soak` default 1800 s (PEND) | Animated moving content full 30 min; `--once --seconds 1800`; periodic stats. | Same as FPS-1 for 1800 s; steady-state tablet drops 0; capture drops ≤2% sustained (0 preferred) & latency not growing; output present throughout; clean cleanup. | host.log, summaries, host-metrics, logcat-metrics, rss-checkpoints |
| FPS-3 | Decoder/logcat clean | `soak`, `reconnect` (P) | Analyze filtered logcat (same filters as M1). | 0 decoder error/fatal/runtime/app errors; harmless no-metrics warnings counted; decoder/stream-started lines as expected; 60 Hz mode confirmed. | logcat.txt, logcat-metrics, logcat-errors (empty) |
| FPS-4 | Static screen behavior | manual/`record` (PEND/M) | Leave static content on virtual output for ≥10 s; observe capture fps/frames/shown fps. | Documented expected behavior; no stall/crash/decoder errors; if damage-only cadence, architecture note matches observation. | host.log sampling, tablet stats, NOTES |
| FPS-5 | Bounded pipeline / drops | `soak` (PEND/M) | Review periodic capture_drops/latency; optional stress (move big window/encode x264 or CPU load) to observe drop-not-queue. | Drops counted; latency bounded/no growth; no unbounded queue; steady-state send fps meets target. | host-metrics, time-series extract |
| RC-1 | Reconnect ×3 | `reconnect` (PEND) | One non-once host `--source hyprland --seconds 8`; let 3 sessions complete; stop with SIGINT; snapshot monitors before/during/after and child PIDs. | 3 authenticated/streaming/IDR sessions; 3 decoder create/stream logs; same output name across sessions; output alive between sessions; no encoder/capture leaks; final exit 0 and cleanup; safety pass. | host.log, summaries, logcat-metrics, monitor snapshots during sessions, child checks |
| LAT-1 | Host latency instrumentation | `soak`/`record` (PEND) | Parse every `stream:`/summary key=value fields; cross-check totals/rate; verify fields present when frames flow. | Required fields present, nonzero, consistent; avg/max recorded; PASS thresholds per C3. | host-metrics.txt, extracted latency series |
| LAT-2 | Tablet latency instrumentation | `soak`/`reconnect` (PEND) | Parse `tablet:` stats lines; compute min/avg/max decode avg/max. | Stats present every ~1 s; shown fps avg 58–62 in soak; decode avg/max recorded; codec present. | host-metrics, logcat-decoder, NOTES |
| LAT-3 | Camera spot-check | manual (M, PEND notes) | Follow §5 D3 with ms clock on laptop + vt output; film with phone slow-mo; extract ≥10 samples. | Procedure performed and recorded; PASS 30–60 ms, WARN 60–100 ms or outside target, FAIL >100 ms; if no camera, documented honestly with pipeline numbers only. | camera-sample.tsv, raw frames, NOTES, report table |
| LAT-4 | Latency stability | `soak` (PEND) | Compare early/mid/late soak decode and capture→send latency; check monotonic growth. | No sustained growth beyond thresholds; report startup vs plateau. | extracted time-series |
| LC-1 | Ctrl-C streaming | `lifecycle` (PEND) | Start live stream with tablet; once streaming, send SIGINT to own host; wait. | Exit 0 ≤5 s; full cleanup output/tunnel/state/children; status stopped; safety pass. | host.log, monitors-after, reverse-after, status-after, checks |
| LC-2 | Ctrl-C idle/no frames | `lifecycle` (PEND) | Start live `--no-adb` (or waiting for client) with no frames/client; send SIGINT. | Exit 0 ≤5 s; full cleanup (blocked read/encoder stop works); no output/child/state. | host.log, monitors-after, status-after |
| LC-3 | SIGTERM streaming/idle | `lifecycle` (PEND) | Same as LC-1/LC-2 using `kill -TERM`. | Exit 0 ≤5 s; full cleanup; log shows SIGTERM handled; safety pass. | host.log, snapshots |
| LC-4 | SIGKILL → start recovery | `lifecycle` (PEND) | Start live stream (tablet or no-adb); `kill -9` own host; verify stale status; start new host with same runtime-dir; stop normally. | Stale status nonzero w/ fields; next start logs stale cleanup, removes exact old output/tunnel/state then creates new; unrelated unchanged; no orphan after stop. | host-killed.log, status-stale.txt, host-restart.log, monitors during/after, reverse snapshots |
| LC-5 | SIGKILL → stop recovery | `lifecycle` (PEND) | Repeat kill -9; run `vt-host stop` instead of start. | stop cleans exact stale output/tunnel/state, does not signal dead/reused pid, exits 0, status stopped; unrelated unchanged. | stop-stale.log, monitors-after, reverse-after, status-after |
| LC-6 | Status/stop matrix | `lifecycle` (PEND) | `status` running/stale/stopped; `stop` running/stale/not-running/idempotent; `stop` malformed state; lock release/re-start. | Exact pinned exit codes/fields; correct behavior each case; no mutation on refusal; restart works. | status-*.txt, stop-*.log, checks |
| LC-7 | Malformed/foreign state safety | `lifecycle` with isolated runtime dir (PEND) | Seed malformed state / state naming `DP-2`/`vt-m0`/foreign pid; run status/start/stop; snapshot outputs/tunnels/PIDs. | Refuses to touch/signal; clear error/refusal log; state handling per contract; unrelated outputs/tunnels/PIDs unchanged. (If no runtime-dir override, rely on Rust unit tests + report blocker.) | state-seed.json, host-refusal.log, monitors/reverse before/after, checks |
| LC-8 | Cable unplug / ADB loss | `lifecycle` manual (M, PEND orchestration) | During active streaming, operator unplugs USB-C; wait/observe logs/status/processes; optionally replug per contract; then end with signal/stop/replug path. | Per pinned contract (no hang/crash/spin/stuck encoder; output/state coherent; eventual signal/stop cleanup with no orphan output/process/tunnel; logs disconnect). | operator timeline, host.log, monitors/reverse snapshots, status-after |
| LC-9 | Startup failure cleanup | `lifecycle`/`output-lifecycle` (PEND) | Live source with invalid `--device` or failing `--ffmpeg`; inspect. | Nonzero exit, clear error, output/tunnel/state/children cleaned, unrelated unchanged. | fail.log, snapshots |
| LC-10 | Stop refuses unrelated pid | `lifecycle` isolated state (PEND) | Seed state pointing to alive non-vt process; run stop. | Refuses to signal; process still alive; no output/tunnel touched; nonzero error. | seeded state, ps before/after, stop.log |
| LC-11 | 30-min session no orphans | `soak` (PEND) | FPS-2 1800 s session; after exit check output/tunnel/state/children/status. | No orphan output/process/tunnel/state; status stopped; app alive or documented; safety pass. | soak evidence, monitors-after, reverse-after, ps-after |
| SAFE-1 | Outputs preserved | all Hyprland modes (P) | Compare `hyprctl -j monitors` before/during/after with python snapshot checker; specifically check DP-2/DP-3/DP-5 and any pre-existing vt/headless. | All pre-existing outputs present with same mode/scale/transform; no extra outputs after run; only run's exact output added/removed. | monitors-before/during/after.json, checks.tsv |
| SAFE-2 | Tunnels preserved | device modes + lifecycle (P) | Snapshot `adb reverse --list` before/after; check protected `tcp:27100` byte-identical; all pre-existing mappings remain; run's port removed. | No unrelated mapping removed/changed; host port absent after exit; never `--remove-all`. | reverse-before/after, protected-before/after, protected-diff, checks |
| SAFE-3 | Processes | all modes (P) | Preflight stray `vt-host` check; snapshot ffmpeg/pids; post-run check own host/children gone; compare pre-existing pids. | No pre-existing processes killed; no new vt-host/encoder/capture child remains; only own PIDs signaled. | process snapshots, host child logs, checks |
| SAFE-4 | Script audit | static (P) | Inspect script for forbidden commands/strings; script never calls destructive cleanup itself. | No `adb reverse --remove*`, no `hyprctl output remove`, no broad pkill/killall, no logcat clear; only own PIDs signaled. | script audit note, checks |

## 7. Script skeleton and modes

`scripts/verify/m2-acceptance.sh` is a safe skeleton runner. Current state:
M2 CLI/features are not implemented, so non-record modes detect missing host
features and record PENDING placeholders without creating outputs, touching ADB,
or signaling anything. `record` runs the existing device-free synthetic
encode checks (x264 + VAAPI, ffprobe) and records PENDING placeholders for the
new real-capture-to-file/debug-capture checks.

Usage:

```sh
scripts/verify/m2-acceptance.sh <mode> [options]
```

| Mode | Environment | Purpose |
|---|---|---|
| `record` | device-free | Synthetic x264/VAAPI record checks (existing) + PENDING live-capture record/debug-capture checks |
| `output-lifecycle` | Hyprland, no tablet | Create/configure 1920×1200@60 scale 1, state/status/lock, clean removal, startup-failure cleanup, safety snapshots |
| `reconnect` | Hyprland + tablet | One host, 3×8 s sessions, output persists, decoder/encoder teardown, clean stop |
| `lifecycle` | Hyprland + tablet (some checks idle/no-adb; ADB-loss manual) | Ctrl-C, SIGTERM, SIGKILL stale recovery, status/stop matrix, malformed state, cable unplug, failure cleanup |
| `soak` | Hyprland + tablet | Default 1800 s 60 fps steady-state, no decoder errors, latency instrumentation, clean 30-min session |

Options: `--seconds N` override soak duration; `--sessions N` /
`--session-seconds N` for reconnect; `--record-seconds N` (or env) for record;
`--serial SERIAL`; `--log-root DIR`; `--runtime-dir DIR` (pass through when host
supports; isolated state dir); `--allow-pending` exit 0 with PENDING checks;
`--help`.

Environment equivalents: `VT_HOST_BIN`, `VT_APK_PATH`, `VT_SERIAL`,
`VT_LOG_ROOT`, `VT_RUNTIME_DIR`, `VT_SOAK_SECONDS`, `VT_RECONNECT_SESSIONS`,
`VT_RECONNECT_SECONDS`, `VT_RECORD_SECONDS`, `VT_ALLOW_PENDING`,
`VT_EXPECTED_VERSION`.

Exit/result semantics: `PASS` (exit 0) only when there are zero FAIL and zero
PENDING checks; `PENDING` (exit 2) when placeholders/not-yet-available checks
remain and no FAIL (uses exit 2 deliberately so the skeleton cannot be mistaken
for acceptance PASS); `FAIL` (exit 1) for any failed check. `--allow-pending`
makes PENDING exit 0 for skeleton dry runs.

Safety behavior of the script:

- Never runs `adb reverse --remove-all`, `adb reverse --remove`, or
  `hyprctl output remove`; it only snapshots and compares, and fails/report
  leftovers.
- Only signals host/logcat PIDs it started itself (and in lifecycle future
  implementation, the host PID it started for SIGINT/SIGTERM/SIGKILL tests).
- Preflight fails if any `vt-host` is already running; never kills it.
- Fails preflight if `state.json` already exists (does not delete/modify it).
- Never runs `logcat -c`; never restarts ADB server or modifies USB; never
  builds/installs.
- Detects missing M2 CLI features (`status`, `stop`, `start --source`,
  `record --source`) via safe `--help` probes and records PENDING instead of
  invoking unavailable commands.

Each run creates `/tmp/vt-verify/<UTC>-<mode>/` (or `--log-root`) with:
`summary.txt`, `checks.tsv`, `artifacts.sha256`, plus mode-specific `host*.log`,
`state*.json` snapshots, `monitors-before/during/after.json`,
`reverse-before/after.txt`, `protected-*.txt`, `status-*.txt`,
`host-metrics.txt`, `logcat*.txt`, `host-errors*.txt`, `ffprobe-*.txt`, and
record/debug-capture evidence. Raw logs remain on disk for report audit.

## 8. Evidence to record in `docs/verification/m2-report.md`

- Frozen artifact hashes/sizes/mtimes; tablet/device properties; Hyprland version;
  baseline monitor list (including DP-2/DP-3/DP-5) and baseline reverse mappings
  (`tcp:27100`); app version/hash.
- Per-mode UTC start/end, exact commands, run directory, exit codes, checks.tsv
  summary (PASS/WARN/FAIL/PENDING), and every WARN explanation.
- Output lifecycle: generated output name, monitors JSON snippet while running
  and after exit, state.json contents, status/stop outputs and exit codes,
  stale-recovery logs, cleanup timing.
- Capture: record/debug-capture files, ffprobe fields, extracted frame
  checksums/notes, window/cursor verification notes and images.
- Throughput/latency: raw `stream:`/`stream summary:` lines, extracted host
  capture fps/drops, send fps/Mbps, capture→send avg/max (min/avg/max across
  intervals), tablet shown fps and receive→decode avg/max stats, 60 Hz logcat
  evidence, decoder log lines, raw logcat error counts, steady-state drop deltas,
  startup drops, keyframe requests, host RSS checkpoints if available.
- Camera spot-check: camera model/mode/fps, sample table (laptop clock, tablet
  clock, delta), min/avg/max, uncertainty, raw frame paths, or honest “not
  measured” statement with pipeline numbers.
- Lifecycle: per-case logs/timings, exit codes, monitor/reverse/state/process
  snapshots before/after, stale-recovery exact actions, unplug timeline, 30-min
  session result.
- Safety: monitor diff, protected reverse diff, pre-existing mapping retention,
  process snapshots, script audit result, and confirmation script performed no
  destructive cleanup.
- Verdict against each M2 exit criterion and list of defects/risks/blockers.

## 9. Testability blockers to resolve before M2 acceptance

These are detailed in `docs/verification/m2-architecture-review.md`; acceptance
plan assumes they are pinned in `docs/m2-architecture.md` or implementation notes
before freeze:

1. Exact `status`/`stop` output/exit codes and stale behavior.
2. Stable M2 metric/log markers and latency endpoint definition.
3. Transactional state schema, strict output ownership, PID-reuse guard and
   `--runtime-dir` override for isolated safety tests.
4. Real-capture-to-file / debug-capture command(s) for device-free content/cursor
   verification.
5. Deterministic `--no-adb` live behavior and documented test stimulus/cursor
   procedure plus static-output cadence expectation.
6. Defined cable-unplug/ADB-loss behavior and whether replug restores the reverse
   tunnel in M2.
7. Signal coverage (SIGINT/SIGTERM/SIGHUP), bounded graceful exit, and
   `--hyprctl`/test-double injection for ownership-logic unit tests.
8. Per-session encoder/capture PID logging for leak checks.
