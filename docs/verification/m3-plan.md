# M3 independent acceptance plan — daily-use hardening

_Owner: Verification team. Status: pre-implementation plan and script skeleton
prepared before M3 implementation (2026-12-29). M3 is not implemented yet; no
M3 host/Android feature exists for native negotiation, lifecycle hardening,
stats files, or packaging. No cargo, gradle, adb, or device tests have been run
for this plan. Acceptance runs start only after the M3 artifacts are frozen._

References: `docs/architecture.md`, `docs/m3-architecture.md`,
`docs/m2-architecture.md`, `README.md`, `protocol/README.md`,
`docs/verification/m1-report.md`, `docs/verification/m2-plan.md`,
`docs/verification/m2-architecture-review.md`, and
`docs/verification/m3-architecture-review.md`.

> Note: `docs/verification/m2-report.md` is not present in the workspace. M3
> acceptance assumes the M2 report/baseline is completed by the orchestrator
> first; this plan does not modify M2 evidence.

## 1. Purpose and scope

Independently verify that M3 makes Virtual Tablet usable day-to-day:

1. **Clean-checkout setup** on this laptop, following documented steps.
2. **Tablet reboot**, then host start and streaming recovery.
3. **One-hour stable session at native resolution** on the frozen build.
4. **Resolution/fps negotiation** from tablet capabilities, with fallback.
5. **Rotation** (real support or documented, verified limitation).
6. **Background/sleep** lifecycle without crash, stall, or leaked work.
7. **ADB unplug/replug** behavior against the pinned M3 contract.
8. **Host restart recovery** (crash/stale state and normal restart).
9. **Color check** (BT.709 limited range via ffprobe, logs, and visual check).
10. **Stats/log collection** for the full hour with stable schemas.
11. **Packaging test**: run `scripts/package.sh`, install from `dist/`, run,
    verify contents/no secrets, and record evidence.

Verification owns only `docs/verification/**` and `scripts/verify/**`. It does
not edit production code, docs owned by others, protocol, or build files. It
reports defects/gaps to the orchestrator. M3 is implemented by Rust/Android
teams; this plan is the independent acceptance gate.

**Code-freeze rule:** the one-hour run and other acceptance runs are performed
on frozen artifacts. Each run records `sha256sum`, size, and mtime of the host
binary, APK, and (for package checks) `dist/` contents in
`artifacts.sha256`. If any artifact changes, affected runs are invalid and must
be repeated on the new artifacts. Verification does not run `cargo`, `gradle`,
or installs during acceptance except the explicitly separated clean-checkout /
packaging operator pre-steps described below.

## 2. Safety invariants (non-negotiable)

1. **Never** run `adb reverse --remove-all` or remove mappings not created by
   the current run. The pre-existing unrelated `tcp:27100` mapping is protected:
   snapshot it before/after every device run and require byte-identical lines.
2. **Never** remove or modify unrelated Hyprland outputs (`DP-2`, `DP-3`,
   `DP-5`, any other pre-existing output). The host may remove/create only its
   exact owned `vt-<pid>-<hex>` output recorded in valid state. Script never
   issues output removal itself; leftovers are FAIL evidence.
3. **Never** kill processes not started by the current run. Preflight fails if
   a `vt-host` is already running (does not kill it); script tracks only own
   host/logcat PIDs. Pre-existing `ffmpeg`/other processes are snapshotted only.
4. **Never** trigger tablet reboot, USB unplug/replug, rotation, background/
   sleep, or app force-stop from the acceptance script. Those are operator
   actions in the physical-device tests; the script records read-only snapshots,
   timeline markers, and results. No `adb reboot`, no `am force-stop`, no
   toggling of ADB/USB from the script.
5. **Never** clear logcat (`logcat -c`); use filtered `logcat -T 1` from before
   launch. Never restart/kill the ADB server or modify USB state.
6. **Never** build/install inside the acceptance script. Clean-checkout setup
   and packaging are operator pre-steps; scripts verify artifacts/hashes and
   that the installed APK matches the packaged APK.
7. **Never** let secrets/tokens reach `dist/`, `stats-file`, or verification
   artifacts beyond the transient host log needed for setup. Tokens are
   per-session; verify package/dist config contains none.
8. Use only the reserved tablet serial (`XCD1101AC825403908` by default).
9. No other team/process uses the tablet or starts `vt-host` during an
   acceptance run.
10. Single controlled environment: Hyprland running, FFmpeg/VAAPI available,
    no pre-existing state file at the runtime dir (script fails preflight and
    does not delete it).

## 3. Entry criteria and frozen artifacts

- M2 complete and reported (`m2-report.md` present) and M3 implementation
  complete/frozen.
- Host binary present at `target/release/vt-host`; APK at
  `android/app/build/outputs/apk/debug/app-debug.apk` (or pinned packaged path);
  versions pinned (suggested M3 `0.3.0-m3`; update `VT_EXPECTED_VERSION`).
- `cargo test --workspace` green on frozen host (Rust team evidence); Android
  build successful; APK installed with `adb install -r` and on-device
  `base.apk` sha256 matches local frozen APK.
- Tablet `XCD1101AC825403908` shows `device` in `adb devices -l`, unlocked,
  data-capable USB cable, ADB reverse available.
- `scripts/setup-host.sh` and `scripts/package.sh` exist and are executable
  per M3 architecture; README updated for clean checkout, setup, build, install,
  run, status, stop, troubleshooting, reboot, and rotation/ADB limitations.
- No competing `vt-host`, install, or device activity; no pre-existing state
  file (if stale state exists from earlier work, operator resolves explicitly
  before acceptance).
- Protocol extension documented in `protocol/README.md` and implemented in both
  `host/` and `android/` (optional `DeviceInfo` fields with defaults); M3
  contracts (negotiation markers, stats schema, lifecycle/ADB policy, color
  markers) pinned in `docs/m3-architecture.md` or implementation notes.

## 4. Environment and instrumentation assumptions

- Host: Omarchy, Hyprland 0.57.2 (Lua config), AMD Renoir VAAPI
  (`/dev/dri/renderD128`), FFmpeg/ffprobe, `hyprctl`, `adb`, `python3`, `jq`
  or awk; bash.
- Tablet: XP-Pen Magic Note Pad MNP1095 (`XCD1101AC825403908`), Android 14/API
  34, `c2.mtk.avc.decoder`, physical panel mode landscape 1920×1200 class,
  supported refresh rates expected `[60, 90]` Hz (record actual reported
  values; do not assume).
- Default target: native panel mode (landscape canonicalized) at 60 fps,
  H.264 Main, 12 Mbps, VAAPI, no B-frames, 1 s GOP, AUD, BT.709 limited range.
- Instrumentation required from M3 implementation (see architecture review):
  - Host stable markers: `negotiation: ...`, `output created/configured`,
    `output recreated: ...`, `state:`, `listening:`, `encoder: started/stopped`
    with session id, `capture: started/stopped`, `tablet ready:` extended with
    mode/rates/preferred, `stream:`/`stream summary:` with `color=bt709/tv`,
    `tablet disconnected`, `device lost/returned`, `tunnel restored` (if
    implemented), `stale state:`, `cleanup:`/`cleanup complete`.
  - Host `--stats-file` JSONL interval + final summary schema (pinned in M3
    docs; see review G12).
  - Android logcat markers: `VTMain stream started:`, `VTSession decoder=`, `applyRefreshRate:`,
    `setFrameRate:`, `VTMain lifecycle: ...`, `surfaceChanged: ...`,
    `surfaceCreated/Destroyed`, `host:`, stats overlay; session id in
    waiting/status when available.
- **Latency definitions** unchanged from M2: capture→send from capture frame
  ready to socket write completion; receive→decode from socket receipt to
  decoded output dequeue; neither is glass-to-glass. One-hour soak records both
  (camera spot-check optional per M2 plan D3, not required by M3).

## 5. Acceptance criteria by area

### A. Clean-checkout setup

- **A1 Clean checkout copy:** From a clean copy of the repository (no
  `target/`, `android/.gradle`, `android/app/build`, `dist/`, no state/logs),
  follow README exactly. Record tree/file list and that no untracked build
  artifacts were required.
- **A2 Setup-host helper:** `scripts/setup-host.sh` exists, executable, runs
  from repo root and other cwd, checks Rust/cargo, FFmpeg (`h264_vaapi` and/or
  `libx264`), `hyprctl`/Hyprland (0.57.2+), `adb`, JDK 17, Android SDK platform
  35/build-tools 35, and gives actionable guidance per missing tool. Check-only
  mode exits 0 when ready and nonzero when a required tool is missing (test with
  a controlled PATH/override if the script supports it); no silent sudo or
  system changes.
- **A3 Build/install:** `cargo build --release` (or documented command) produces
  `target/release/vt-host`; `./scripts/build-android.sh` produces APK;
  `./scripts/install-android.sh` installs it; README commands match actual
  scripts and are runnable from repo root. Host `--help`/`--version` show M3
  version/banner; APK versionName expected `VT_EXPECTED_VERSION`.
- **A4 Docs completeness:** README covers clean-checkout prerequisites, build,
  install, run, status, stop, troubleshooting, tablet reboot, rotation
  support/limitation, ADB unplug/replug policy, native negotiation/fallback,
  stats/log locations, and packaging. `protocol/README.md` documents the
  optional `DeviceInfo` extension and unchanged framing/handshake.
- **A5 No secrets:** repo/scripts/README contain no fixed tokens, tokens are
  per-session random hex, no state/log files committed as required inputs.

### B. Tablet reboot

- **B1 Reboot procedure:** Operator reboots tablet (manual `adb reboot` or
  power cycle), unlocks, confirms `adb devices -l` shows `device` and
  `sys.boot_completed=1`. Record tablet boot id and uptime (`getprop`/`/proc/
  uptime`); verify boot id changed from pre-reboot baseline (when a prior
  baseline exists).
- **B2 Post-reboot host start:** With no host running and clean runtime state,
  `vt-host start` (hyprland source, device serial, port 0) creates output,
  installs tunnel, force-stops/launches app, authenticates, streams at native
  negotiated mode; app was not required to auto-start at boot. Verify
  `dev.virtualtablet` installed version unchanged, reverse mapping created and
  cleaned on stop, protected `tcp:27100` unchanged.
- **B3 Post-reboot stability:** 60 s smoke after reboot is stable (fps 58–62,
  no decoder errors apart from the refined C4 BLAST exclusion when its
  zero-visible-impact evidence holds, clean exit); then the one-hour run may
  start. No crash from screen lock/unlock or resumed activity.

### C. One-hour stable session at native resolution

- **C1 Frozen build:** Host/APK hashes recorded and unchanged across the hour;
  APK on device matches local APK; version expected. Hyprland and monitor
  snapshots recorded; pre-existing outputs unchanged.
- **C2 Native mode:** Host negotiates and reports stream dimensions equal to
  the tablet's reported landscape physical panel mode (expected 1920×1200; use
  actual `hello`/negotiation values). Virtual output mode equals the same
  W×H@fps; encoder config matches; `stream_start.width/height/fps` equals
  actual output/encoder; no downscale/upscale on tablet (app fills/letterboxes
  only). Document actual selected fps and panel mode (preferred 60 Hz match).
- **C3 Duration/throughput:** One continuous authenticated session of 3600 s
  (`--once --seconds 3600`, allow 3550–3690 s), animated stimulus on the
  virtual output so capture has damage. Host summary/send fps 58–62, capture
  fps 58–62, tablet shown fps average 58–62, total frames ≥ 0.97 × 60 ×
  duration, exactly one session (no reconnects), no stream summary gaps.
  Startup burst/drops recorded; steady-state tablet drop growth after first 5
  stats snapshots == 0; attack/capture drops reported and bounded (0 preferred;
  sustained >2% FAIL, isolated WARN); capture→send avg/max bounded/not growing
  monotonically; record host/tablet RSS checkpoints if available.
- **C4 No errors (refined 2026-12-30, orchestrator+user-approved):**
  Filtered logcat over the full hour: 0 decoder E/F
  (`CCodec`/`CCodecBuffers`/`MediaCodec`), 0 fatal crashes
  (`FATAL EXCEPTION`/`Fatal signal`/`Process: dev.virtualtablet`), 0
  `AndroidRuntime` E/F, 0 `VTMain`/`VTSession` E/F, 0 `VTMain fatal:`, 0
  panics/host error lines. **BLASTBufferQueue exclusion (refined criterion):**
  `E BLASTBufferQueue` `acquireNextBufferLocked: Can't acquire next buffer.
  Already acquired max frames ...` lines are known-benign SurfaceFlinger/
  SurfaceView acquire-noise and are excluded from the error count **only** when
  the run also shows evidence of zero visible impact: 0 tablet dropped frames
  (received == rendered, steady-state drop delta 0), shown host/tablet fps
  within tolerance (58–62 average, no sustained <55), no latency spike (decode
  and capture-to-send averages bounded and not growing, no correlation between
  BLAST lines and fps/drop/latency excursions), and no corruption or decoder
  errors (0 non-BLAST decoder E/F, stream/visual integrity intact). Without all
  of that evidence, any BLAST E line remains a FAIL. Harmless
  `MediaCodec: no metrics handle found` counted separately. Decoder
  `c2.mtk.avc.decoder` active; panel mode/refresh
  matches negotiated fps (`applyRefreshRate` result confirming configured rate;
  `setFrameRate` applied; no failure/readback-mismatch lines).
  Host log has 0 error/panic lines; app process alive after stream; output
  removed, tunnel removed, state/lock cleared, no child/thread/process leaks,
  status stopped (exit 3), safety snapshots pass.
- **C5 Stats/log collection:** Host run logs and `--stats-file` retained for
  full hour in run dir; JSONL parses every line; interval lines ≈ duration /
  stats-interval (±5%); final summary present; fields present even when zero;
  values consistent with text logs (fps/Mbps/drops/latency/color/session id);
  no token/secret in stats file; rotated/collected logs complete; log volume
  reasonable (concise default; no per-frame spam unless `--verbose`).
- **C6 Static-content behavior:** Observe/record static-screen behavior for
  ≥10 s (expected cadence documented in M3 architecture/README); no freeze/
  crash/decoder error; soak uses moving stimulus and notes how stimulus was
  placed. If capture is damage-only, C3 uses moving content and the plan/
  report records the cadence expectation.

### D. Resolution/fps negotiation

- **D1 Protocol fields:** Both implementations accept optional `DeviceInfo`
  fields (`display_mode_width`, `display_mode_height`,
  `supported_refresh_rates`, `preferred_refresh_rate`); old `hello`/new fields
  omitted/defaulted preserve M2 behavior; `protocol/README.md` matches
  `host/src/protocol.rs` and Android `buildHello`. Host logs reported tablet
  mode/rates/preferred in `tablet ready:` and `negotiation:` decision.
- **D2 Native selection:** With real tablet reporting valid physical mode and
  supported refresh rates, default `--mode auto`/`native` selects native
  landscape dimensions (no upscaling; width/height equal tablet mode), chooses
  refresh closest to `--target-fps` (default 60), exact tie prefers 60; panel
  mode/`stream_start`/output/encoder/stats agree. `--mode fixed` with explicit
  `--width/--height/--fps` reproduces M2 behavior and validates even dims and
  1..120 fps. `--mode auto` with missing/invalid device mode falls back to
  fixed 1920×1200@60 and logs the fallback reason.
- **D3 Caps and precedence:** `--max-width/--max-height` cap auto/native
  selection without upscaling; chosen dims ≤ caps and ≤ panel; stream/display
  behavior documented (letterbox, no video buffer scaling). Validate conflicts
  (e.g., fixed width/height with native) and invalid values fail clearly.
  Verify tie/preference cases device-free with scripted loopback `hello`
  (or unit-test evidence plus live check) once a test client/feature exists.
- **D4 Mode change between sessions:** On reconnect with a different reported
  physical mode (e.g., rotation if supported, or fake client), host ends the
  current session, recreates the virtual output with the new mode only between
  sessions (never during active stream), updates state/log, and new
  `stream_start` matches new output/encoder. Same mode reconnect keeps the
  existing output alive (no output recreate, no desktop jump). Fallback mode
  recreation failure cleans owned resources and reports error without
  affecting unrelated outputs. Exact cleanup of old/new owned names verified.
- **D5 Output/status during negotiation:** Pin and verify lifecycle order
  (state/status/monitors before first hello and during waiting; status fields
  reflect negotiated mode after selection; `--no-adb` readiness marker timing).
  No output removal/creation mid-stream.

### E. Rotation (or documented limitation)

- **E1 Contract:** README/M3 architecture states whether portrait rotation is
  supported or documented as landscape-only limitation. No third behavior.
- **E2 If rotation supported:** Rotate tablet portrait ↔ landscape while
  streaming/backgrounded; app logs `surfaceChanged`/orientation/surface dims,
  restarts session as needed, reconnects with new physical mode; host ends old
  session, recreates output at new mode between sessions, streams upright
  content at native rotated dimensions without scaling; decoder recreated per
  connection; stats/overlay readable; reverse/landscape and 180° cases
  handled or explicitly limited; no crash/black screen; at end clean cleanup.
- **E3 If documented limitation:** Rotating tablet does not crash, does not
  produce a black/frozen screen, does not leave a stuck/ghost session; app
  remains landscape (or restarts into landscape) with a clear behavior matching
  docs; stream resumes or stays on landscape native mode; logcat has no fatal/
  runtime/decoder errors; documented text is explicit in README and report.
  Record rotation attempt and evidence either way.

### F. Background / sleep

- **F1 Background:** During active stream press Home/recent (app background).
  App stops decoder/session promptly (within ~2 s; logs `VTMain lifecycle:
  onStop`/`surfaceDestroyed`, decoder stop/release, no `VTSession` E/F); host
  logs `tablet disconnected`, tears down session encoder/capture (no leaked
  child), keeps virtual output/state alive and listening; no CPU spin/stuck
  stream. Return app to foreground: decoder recreated, new authenticated
  session + IDR, stream resumes at negotiated mode within ~5 s; tablet stats
  reset/report; host logs new session, same output alive; no decoder errors.
- **F2 Sleep:** Lock/power off tablet during stream (screen off/sleep). Treat as
  background: no crash if surface destroyed during sleep, decoder/session
  released promptly, host disconnects cleanly/waits without stuck encoder or
  process leak; wake + unlock: app recovers/reconnects (or documented
  limitation if OEM kills activity), stream resumes; if app process was killed
  by OS, host restart/relaunch path documented and verified. Record timeline,
  logcat (no fatal crash), host log, safety snapshots; final SIGINT/stop
  cleanup removes exact output/tunnel/state/children, protected mapping/outputs
  unchanged, status stopped.
- **F3 Repeated cycles:** At least 2 background/foreground cycles and 1
  sleep/wake cycle show deterministic recovery; host stays running throughout
  (or documented behavior); no leaked decoder/encoder resources.

### G. ADB unplug / replug

- **G1 Pinned contract:** The M3 contract is explicit: either (recommended)
  host detects device loss, keeps output/state alive, and on replug restores
  only its exact reverse mapping (same port/token) and relaunches app so
  streaming resumes without host restart, or documented limitation requiring
  `vt-host stop`/`start` (or manual launch) after replug. Script/plan test only
  the pinned path; record contract in report.
- **G2 Unplug:** During active streaming, operator unplugs USB-C. Host must not
  hang, crash, spin, or leave stuck encoder/capture; logs disconnect/device
  lost; session ends/tears down encoder/capture; virtual output/state remain
  coherent if host waits, or host exits after full cleanup per contract. No
  orphan child; status reflects state; no destructive action on unrelated
  outputs/mappings.
- **G3 Replug:** Operator replugs USB-C, confirms `adb devices` serial returns
  (device state). Per contract: if auto-restore, host logs device returned +
  tunnel restored for exact `tcp:<port>`, app relaunches/reconnects, stream
  resumes with new decoder/IDR at negotiated native mode within a bounded time
  (e.g., ≤15 s), no host restart; if limitation, operator runs documented
  stop/start path and verifies streaming resumes and stale/old tunnel cleaned
  exactly. Verify protected `tcp:27100` byte-identical before/after, all
  pre-existing mappings preserved, no duplicate/leftover host mappings; test
  never uses destructive remove-all.
- **G4 Post-replug stability/cleanup:** After recovery run ≥60 s stable (fps,
  no decoder errors apart from the refined C4 BLAST exclusion when its
  zero-visible-impact evidence holds); end with SIGINT/stop; exit 0 within 5 s, exact output/
  tunnel/state/children removed, status stopped, no new orphan processes,
  safety snapshots pass.

### H. Host restart recovery

- **H1 Crash (SIGKILL) and stale status:** During active streaming, `kill -9`
  own host PID (operator/script own PID only). Verify state/lock remain, output
  and possibly tunnel/child remain; `vt-host status` exit 3 and reports
  `status: stale` with pid/output/mode/port/stale=yes; `status` mutates
  nothing; tablet app logs disconnect/waiting and keeps retrying (not fatal)
  while host is down.
- **H2 Recovery via next `start`:** Run `vt-host start` with same runtime-dir
  (hyprland source, serial, port 0): logs `stale state:`, removes exact old
  flagged output/tunnel/state (`stale cleanup:`), creates new output, adds new
  tunnel, launches new app instance (force-stop + new port/token), authenticates
  and streams at negotiated native mode; old output gone, new output only;
  unrelated outputs/mappings unchanged; protected `tcp:27100` unchanged;
  tablet recovers (new app process, new decoder, IDR) within bounded time;
  no stale/new orphan after stop.
- **H3 Recovery via `stop` and normal restart:** Repeat SIGKILL then
  `vt-host stop`: cleans exact stale state (never signals dead/reused pid),
  exits 0, status stopped; then `vt-host start` works. Normal restart (SIGINT
  exit 0, then start) preserves safety and clean state. Repeated
  `stop`/`status` behavior matches M2 contract (idempotent stop exit 0, status
  stopped exit 3, malformed/foreign state refused). App behavior with
  documented `--no-launch` (manual launch command after restart) verified or
  limitation documented.

### I. Color check

- **I1 Bitstream color metadata:** For frozen host `record --source
  test-pattern` (x264 and vaapi) and live `record --source hyprland` at native
  mode: `ffprobe -v error -select_streams v:0 -count_frames -show_entries
  stream=codec_name,profile,width,height,pix_fmt,nb_read_frames,color_range,
  color_space,color_transfer,color_primaries` gives h264, Main, expected native
  dimensions, yuv420p, `color_range=tv`, `color_space=bt709`,
  `color_transfer=bt709`, `color_primaries=bt709`; frame count matches duration
  (within ±5% for record; live capture frame count recorded); raw Annex B frame
  count verified as in M1. No errors in record logs; temporary output removed
  by host; attaching via `--output` never removes; repeated runs leave no
  orphan output/process.
- **I2 Host color observability:** `stream_start` JSON `color` object is
  `primaries/transfer/matrix=bt709`, `range=tv`; host text logs include
  `color=bt709/tv` in `streaming`/`stream:`/`stream summary:` lines (per pinned
  marker) and in `--stats-file` lines; values agree across text logs, stats
  file, and stream_start. No host error lines.
- **I3 Tablet/decoder color path:** During live stream logcat shows decoder
  configured with BT.709 limited range/output color metadata (e.g., CCodec
  `color-standard`/`color-range`/`color-transfer`/`android._dataspace` as in
  M1) and no color-related decoder errors/warnings beyond harmless release
  warnings; document any OEM quirk in README/report. Android must not override
  decoder color metadata.
- **I4 Visual comparison (attempt required):** Place a known color chart or
  deterministic pattern (e.g., `smptebars`/documented chart window) on the
  virtual output; capture host frames (`record`/`capture` PPM) and photograph
  tablet screen; compare representative patches for gross BT.709/range errors
  (crushed blacks, swapped chroma, washed-out/wrong primaries). Record method,
  chart, photo file, operator notes; if camera unavailable, report honestly
  with bitstream/log/pipeline evidence only (not a hard failure). Record
  whether color chart procedure was documented/available; if no deterministic
  chart aid exists, note as testability gap/WARN per review.

### J. Stats/log collection

- **J1 Host stats file contract:** `--stats-interval SECONDS` (default 5) and
  `--stats-file PATH` work; each interval writes one JSON object per line,
  final summary line written on clean exit (and behavior on signal documented);
  required fields present with correct types/units: `timestamp` (valid format),
  `session_id` (matches log/stream sessions), `capture_fps`, `capture_drops`,
  `send_fps`, `send_mbps`, `capture_to_send_avg_ms`, `capture_to_send_max_ms`,
  plus pinned color/summary fields; fields emitted even when 0/static;
  `--stats-interval` validates bounds; stats file created with safe permissions
  (0600) and no auth token; interval lines count consistent with duration and
  interval; summary totals align with host final summary and tablet stats
  (frames, fps, drops, latency); multiple sessions (reconnect) carry distinct
  session ids/order; unwritable stats path fails clearly at startup (or logs
  error per pinned contract) without orphan resources.
- **J2 Host text logs/status:** Existing M1/M2 lines preserved; new stable
  markers for negotiation/output recreate/color/lifecycle/device loss/tunnel
  restore present and parseable; concise default log (no per-frame spam);
  `--verbose` enables extra tracing without breaking stable lines;
  `vt-host status` shows current/last session metrics per pinned contract
  (session id/fps/mbps/drops/latency or documented fields) while running and
  after stop; status never mutates state; exit codes 0/3/1 unchanged.
- **J3 Android stats/logs:** Stats overlay shows shown fps, decode avg/max,
  received/rendered/dropped, codec, and session id when available; logcat has
  stable app markers (stream started geometry/decoder, session id, apply
  refresh/frame rate, surface/lifecycle, waiting/errors); no crash/decoder E/F
  over one-hour session; stats reported to host (`tablet:` lines) every ~1 s;
  logs captured for full hour and retained in run dir; no crash/non-BLAST
  decoder E/F over one-hour session (BLAST lines subject to the refined C4
  exclusion and zero-visible-impact gate); no logcat buffer clear.
- **J4 Full-hour collection:** One-hour run directory contains host.log,
  host-stats.jsonl, filtered logcat.txt + parsed metrics/errors, checks.tsv,
  summary.txt, artifact hashes, monitor/device/protected-mapping snapshots,
  duration/size/line counts; parse scripts/report capture every metric and
  WARN explanation; report records full-hour tables.

### K. Packaging test

- **K1 Package script contract:** `scripts/package.sh` exists, executable,
  runs from repo root and arbitrary cwd without interactive prompts; builds
  release host and APK (or uses documented `--no-build` only if explicitly
  pinned), writes `dist/virtualtablet-<version>/` and prints dist path/version;
  exits nonzero with clear error on missing prerequisites; honors pinned
  version consistently across host/APK/README.
- **K2 Dist contents and cleanliness:** Dist contains `vt-host` (executable),
  APK (name/type pinned), `scripts/setup-host.sh` (and build/install/verify
  helpers as documented), `README.md`, relevant docs/manifest/changelog, and
  `SHA256SUMS`/manifest. No `.git`, `.env`, secrets/tokens, `state.json`,
  `host.lock`, logs, `target/`, `.gradle/`, build caches, editor junk, or
  pre-existing tunnel/output references. Manifest/checksums verify every
  expected file (hash check passes).
- **K3 Install/run from dist:** Install APK from `dist/virtualtablet-<version>/`
  on the tablet (operator); verify on-device `base.apk` sha256 equals dist APK
  hash and versionName matches. Run host binary from dist (not from `target/`)
  with native negotiation to the tablet; authenticate and stream ≥60 s with no
  decoder/host errors (BLAST lines subject to the refined C4 exclusion and
  zero-visible-impact gate), fps 58–62, native resolution; verify `--version`/help;
  run device-free `record`/`capture` smoke from dist. Clean exit removes
  output/tunnel/state; app alive; safety snapshots pass. Record dist hashes and
  run evidence; packaging test does not modify frozen source tree.

## 6. Test matrix

Legend: **P** = automated script check when M3 features exist; **M** =
operator/manual action/observation; **PEND** = placeholder now (script records
PENDING until implementation/feature available).

| ID | Area | Mode | Procedure / stimulus | Pass criteria | Evidence |
|---|---|---|---|---|---|
| SET-1 | Clean checkout | `setup-check` (PEND) | Copy repo without build dirs; follow README; run setup-host helper/build/install. | Fresh build succeeds, scripts exit codes match contract, versions M3. | setup logs, artifact hashes, file tree |
| SET-2 | Setup helper checks | `setup-check` (PEND) | `scripts/setup-host.sh` with ready/missing-tool PATH; inspect output. | Actionable guidance; no silent sudo/system mutation; exits 0/ nonzero per contract. | setup-host log, env |
| SET-3 | Docs/protocol update | `setup-check` (PEND/P) | Inspect README/protocol docs vs implementation; grep required sections/fields. | Docs cover clean setup/reboot/troubleshooting/negotiation/rotation/ADB/stats/package; protocol fields documented. | doc excerpts, checks |
| REB-1 | Tablet reboot | `setup-check`/operator (M/PEND) | Reboot tablet; wait boot complete; unlock; confirm adb device, boot id changed. | Device ready, boot evidence recorded, no stale/unauthorized state. | tablet-boot.txt, device.txt |
| REB-2 | Post-reboot start | `setup-check`/`soak` (PEND) | Start host after reboot; observe 60 s smoke. | Output/tunnel/app launch/stream at native mode; clean cleanup; protected mapping unchanged. | host.log, logcat, monitors/reverse |
| NEG-1 | Protocol fields | `setup-check`/`soak` (PEND/P) | Fake loopback hello with/without new fields; inspect logs/stream_start; unit-test evidence. | Old/new hello parse; defaults preserved; negotiation log/fields match; documented. | negotiation logs, metrics, test output |
| NEG-2 | Native selection | `soak`/`setup-check` (PEND/P) | Real tablet auto/native; compare hello mode/rates, logs, stream_start, output/encoder, panel mode. | Native dims equal tablet mode (no upscale), fps selected per rule, all agree. | host.log, state, monitors, logcat display |
| NEG-3 | Fixed/fallback/caps | `setup-check` (PEND/P) | `--mode fixed`; `--mode native` with missing/invalid hello mode (loopback/fake); caps; invalid args. | Fixed reproduces M2; fallback 1920x1200@60 logged; caps respected; invalid rejected clearly. | logs, exit codes, checks |
| NEG-4 | Mode change between sessions | `rotation`/`setup-check` (PEND) | Reconnect with different reported mode (rotation/fake client); same-mode reconnect. | Different mode recreates output only between sessions, updates state/log; same mode keeps output; no mid-stream change; exact cleanup. | host.log, monitors snapshots, state |
| ROT-1 | Rotation | `rotation` (M/PEND) | Rotate tablet both ways during/around stream per contract. | Supported: upright native rotated stream, logs/restart; limited: no crash/black screen, explicit doc behavior; cleanup. | logcat, host.log, notes/photos, checks |
| BG-1 | Background/foreground | `background-sleep` (M/PEND) | Home during stream; observe; return to app. | Session/decoder stops promptly; host disconnect/cleanup; foreground reconnect IDR ≤~5 s; no errors. | logcat, host.log, checks, timeline |
| BG-2 | Sleep/wake | `background-sleep` (M/PEND) | Power/sleep tablet; wake/unlock; observe; 2 BG cycles + 1 sleep. | No crash; reconnect/resume or documented OS-kill path; no leaks/spin; final clean cleanup. | logcat, host.log, notes, safety |
| ADB-1 | Unplug/replug | `adb-replug` (M/PEND) | Unplug during stream; observe; replug per pinned contract. | No hang/crash/stuck encoder; recovery or doc limitation verified; exact tunnel restore/no touch others; protected mapping intact; ≤15 s resume or documented path; cleanup. | timeline, host.log, reverse before/after, status |
| RST-1 | Host SIGKILL/start | `host-restart` (M/PEND) | SIGKILL own host during stream; status; start same runtime dir. | Stale status exit 3; next start stale-cleans exact old output/tunnel/state, creates new, relaunches app, streams; tablet recovers; unrelated unchanged. | status-stale, host logs, monitors/reverse, logcat |
| RST-2 | Host stop/normal restart | `host-restart` (M/PEND) | SIGKILL -> `stop`; normal exit -> start; repeated stop. | Exact stale cleanup no signal to dead pid; idempotent stop; clean restart; app path per docs. | logs, status, checks |
| SOAK-1 | One-hour native session | `soak` (PEND) | 3600 s `--once --seconds 3600` animated content at negotiated native mode. | One session, duration/fps/frames thresholds, native mode match, zero steady drops, bounded latency, output persists. | host.log, stats.jsonl, metrics, monitors |
| SOAK-2 | Soak logs/errors | `soak` (PEND/P) | Full-hour filtered logcat + host log. | 0 non-BLAST decoder/fatal/runtime/app errors; `E BLASTBufferQueue acquireNextBufferLocked` excluded only with zero-visible-impact evidence (0 dropped frames, fps 58–62 / no sustained <55, no latency spike, no corruption, 0 non-BLAST decoder E/F); harmless warnings counted; 0 host errors/panics; app alive. | logcat.txt, metrics, host-errors, blast-correlation |
| SOAK-3 | Soak cleanup/safety | `soak` (PEND/P) | Stop after hour; snapshots compare. | Exit 0 ≤5 s; exact output/tunnel/state/children removed; protected mapping/outputs unchanged; status stopped. | snapshots, status, processes |
| SOAK-4 | Stats file/status/logs | `soak` (PEND/P) | Parse stats JSONL, interval count, final summary, color/session fields, status metrics; verify no token. | Schema/fields correct, consistent with logs, full hour retained, status fields, no secrets. | stats.jsonl, parsed metrics, status |
| SOAK-5 | Static behavior | `soak`/manual (M/PEND) | Leave static content ≥10 s; observe. | Documented cadence; no freeze/crash/decoder errors; soak uses moving stimulus. | host stats, logcat, notes |
| COL-1 | Bitstream color | `color-check` (P) | Record synthetic x264/vaapi + live native; ffprobe fields/frame count. | h264 Main, native dims, yuv420p, tv/bt709×3, expected frames, clean logs, temp output cleanup. | record files, ffprobe txt, logs |
| COL-2 | Host color logs/stats | `color-check`/`soak` (PEND) | Inspect stream_start/stream/summary/stats-file color markers. | `color=bt709/tv`/JSON color agree across logs/stats; no errors. | host.log, stats.jsonl, checks |
| COL-3 | Decoder color/visual | `color-check` (M/PEND) | Live stream logcat color metadata; chart window/photo comparison. | BT.709/tv visible to decoder/no override; visual patches plausible; document OEM quirks or honest not-measured. | logcat, PPM/photo, notes |
| PKG-1 | Package build/layout | `package-check` (PEND/P) | Run `scripts/package.sh`; inspect `dist/virtualtablet-<version>/`. | Dist exists with vt-host, APK, scripts, README/docs, checksums/manifest; no caches/secrets/state/logs; hashes verify. | dist listing, SHA256SUMS, script log |
| PKG-2 | Install/run from dist | `package-check` (PEND/M) | Install dist APK; verify device hash; run dist host stream + record/capture smoke. | Device APK hash/version match; stream native/fps/errors clean; clean cleanup; safety snapshots. | hashes, host.log, logcat, monitors/reverse |
| SAFE-1 | Outputs/tunnels/processes | all modes (P/PEND) | Snapshot monitors, `adb reverse --list`, processes before/after/between; compare protected tcp:27100/DP-* and own cleanup. | Pre-existing outputs/mappings unchanged; own output/tunnel removed; no new orphan processes; no destructive commands by script; status stopped. | snapshots, diffs, checks |
| SAFE-2 | Script audit | static (P) | Audit `scripts/verify/m3-acceptance.sh` for forbidden commands/strings; verify only own PIDs signalled. | No remove-all mapping removal, no output removal, no reboot/toggle/build/install/logcat-clear, no kill of non-owned PIDs. | audit note, checks |

## 7. Script skeleton and modes

`scripts/verify/m3-acceptance.sh` is a safe skeleton runner. M3 features are
not implemented, so modes detect missing commands/scripts/features via safe
`--help`/file probes and record `PENDING` placeholders without creating or
removing outputs/tunnels, toggling USB, rebooting, building, installing, or
signalling anything except own child PIDs (only if it starts any; current
skeleton color-check runs device-free `record` bounded by timeout). `color-check`
runs existing device-free synthetic record/ffprobe checks and records PENDING
for live-capture/M3 color checks. `setup-check` and `package-check` perform
read-only file/tool/dist checks where possible.

Usage:

```sh
scripts/verify/m3-acceptance.sh <mode> [options]
```

Modes:

| Mode | Environment | Purpose |
|---|---|---|
| `setup-check` | host, no required device (read-only if present) | Clean-checkout/setup script/docs/feature probes, Hyprland/device/state safety preflight, tablet boot evidence, placeholders for clean checkout + reboot |
| `soak` (alias `one-hour`) | Hyprland + tablet | Default 3600 s native resolution stable session, fps/drops/latency, full-hour logs/stats, color/negotiation checks, clean cleanup |
| `rotation` | Hyprland + tablet | Rotation support or documented limitation, surface/lifecycle logs, mode renegotiation |
| `background-sleep` | Hyprland + tablet | Background/foreground and sleep/wake teardown/reconnect checks (operator actions) |
| `adb-replug` | Hyprland + tablet | Operator USB-C unplug/replug per pinned contract, device/tunnel recovery, safety snapshots |
| `host-restart` | Hyprland + tablet | SIGKILL stale recovery via start/stop, normal restart, app recovery |
| `color-check` | device-free (+ manual tablet part) | Synthetic record/ffprobe color checks; PENDING live native record, host color logs/stats, decoder/visual check |
| `package-check` | host + optional tablet read-only | Dist/package contents, hashes, cleanliness; PENDING package script execution/install-from-dist run |

Options: `--seconds N` override soak duration (default 3600, max 7200);
`--serial SERIAL`; `--log-root DIR` (default `/tmp/vt-verify`);
`--runtime-dir DIR`; `--allow-pending` exit 0 when only PENDING checks remain;
`--help`.

Environment equivalents: `VT_HOST_BIN`, `VT_APK_PATH`, `VT_SERIAL`,
`VT_LOG_ROOT`, `VT_RUNTIME_DIR`, `VT_SOAK_SECONDS`, `VT_ALLOW_PENDING`,
`VT_EXPECTED_VERSION`, `VT_DIST_ROOT` (default `dist`).

Exit/result semantics: `PASS` (exit 0) only when zero FAIL and zero PENDING;
`PENDING` (exit 2) when placeholders remain and no FAIL; `FAIL` (exit 1) for any
failed check. `--allow-pending` makes exit 0 for skeleton dry runs. Safety
behavior matches §2: script never removes mappings/outputs, never reboots/
toggles/builds/installs, only snapshots/compares, fails leftovers as evidence,
and never clears logcat.

Each run creates `/tmp/vt-verify/<UTC>-<mode>/` (or `--log-root`) with
`summary.txt`, `checks.tsv`, `artifacts.sha256`, host/logcat/logs, state/
monitor/reverse/process snapshots, stats files, ffprobe outputs, and mode
evidence.

## 8. Acceptance run sequence

Operator-assisted, on frozen artifacts after preflight:

1. Clean-checkout setup on this laptop per README/`scripts/setup-host.sh`;
   build/install; record versions/hashes. (`setup-check` + operator clean-copy
   evidence.)
2. Reboot tablet; unlock; confirm device ready/boot evidence.
3. `scripts/verify/m3-acceptance.sh setup-check` and 60 s smoke (or soak smoke
   override) after reboot; verify safety snapshots.
4. `scripts/verify/m3-acceptance.sh color-check` (device-free checks) + live
   native record/tablet visual check.
5. `scripts/verify/m3-acceptance.sh soak` (full 3600 s native resolution with
   animated stimulus, stats-file full-hour collection).
6. `scripts/verify/m3-acceptance.sh rotation` (operator rotates; limitation or
   support per contract).
7. `scripts/verify/m3-acceptance.sh background-sleep` (operator Home/sleep/
   wake cycles).
8. `scripts/verify/m3-acceptance.sh adb-replug` (operator unplugs/replugs USB-C
   per contract).
9. `scripts/verify/m3-acceptance.sh host-restart` (SIGKILL recovery/normal
   restart; own PID only).
10. `scripts/verify/m3-acceptance.sh package-check` after `scripts/package.sh`
    operator pre-step; install from `dist/` and run dist host smoke/stream per
    contract.
11. Write `docs/verification/m3-report.md` with per-run results, exact
    commands/log paths/metrics, all WARN/FAIL explanations, safety evidence,
    and verdict against each M3 exit criterion.

## 9. Evidence to record in `docs/verification/m3-report.md`

- Frozen artifact hashes/sizes/mtimes (host, APK, dist manifest), versions,
  tablet/device properties (boot id, panel modes/refresh rates), Hyprland
  version, baseline monitors (`DP-2`/`DP-3`/`DP-5`, etc.) and baseline reverse
  mappings (`tcp:27100`).
- Per-mode UTC start/end, exact commands, run dir, exit codes, checks.tsv
  summary (PASS/WARN/FAIL/PENDING), every WARN explanation, script safety
  audit.
- Clean checkout: setup-check output, clean copy file list, build/install
  commands/results, doc/version checks.
- Reboot: reboot procedure, boot id before/after, device/adb readiness, post-
  reboot start/stream evidence.
- Negotiation: reported `hello` mode/rates/preferred, selected mode/rates,
  output/encoder/stream_start/panel mode alignment, fallback/cap evidence,
  mode-change-between-sessions evidence.
- One-hour soak: raw host summary/interval stats, stats.jsonl parse metrics
  (count, min/avg/max fps/bitrate/latency, drops, color, session id, summary
  consistency), tablet shown fps/decode latency/drop stats, logcat error counts
  and 60 Hz/refresh evidence, output persistence, RSS checkpoints, cleanup/
  safety snapshots, full-hour collection inventory.
- Lifecycle: rotation result/limitation text/logs; background/sleep timelines
  and decoder teardown/reconnect logs; unplug/replug timeline, contract, host
  logs, tunnel restore evidence, protected mapping diff; host restart SIGKILL
  status/recovery logs and app recovery evidence.
- Color: ffprobe outputs for synthetic/live records, host/stats color markers,
  decoder color lines, visual comparison method/notes/photos, OEM quirks.
- Packaging: package.sh command/log, dist tree, manifest/SHA256SUMS
  verification, cleanliness scan (no secrets/state/caches), installed dist APK
  hash/version, dist host smoke/stream results, safety.
- Verdict against each M3 exit criterion and list of defects/risks/blockers/
  testability gaps from `m3-architecture-review.md`.

## 10. Testability blockers to resolve before M3 acceptance

See `docs/verification/m3-architecture-review.md` §2 for details; summary of
what the script/plan assume must be pinned/implemented before freeze:

1. Negotiation timing/output lifecycle order and stable `negotiation:`/
   `output recreated:` markers; state/status behavior before first hello.
2. Exact `DeviceInfo` extension schema, orientation canonicalization, selection
   algorithm (target vs preferred vs supported, ties, invalid/fallback, caps,
   flag precedence/mode default), and protocol doc update.
3. Rotation contract (support vs documented landscape-only limitation) and
   Android surface/orientation logging.
4. Background/sleep lifecycle markers/teardown timing and reconnect bounds.
5. ADB unplug/replug contract (auto exact tunnel restore/relaunch vs documented
   restart path) and device-loss markers.
6. Host restart app-retry/relaunch semantics (`--no-launch` path).
7. Color markers in host logs/stats and deterministic chart/stimulus procedure.
8. `--stats-file` JSONL schema/final-summary/timestamps/redaction/status fields
   and `--stats-interval` bounds.
9. Packaging/setup script contracts/dist layout/version bump/cleanliness;
   README/protocol doc updates.
10. Device-free negotiation/stats tests and animated-stimulus procedure; M2
    report baseline present.
