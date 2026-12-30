# M3 independent acceptance report — daily-use hardening

_Date: 2026-12-29. Owner: Verification team._
_Scope: independent verification of the frozen M3 host/APK on the reserved
tablet `XCD1101AC825403908`, per `docs/verification/m3-plan.md`. No production
code, protocol, Android sources, or build files were edited by Verification._

## 1. Verdict

**Overall: FAIL / not accepted as-is.** Most M3 functionality works on the
frozen build (setup/loopback negotiation, native 1920x1200@60 negotiation,
packaging, color metadata + visual match, host restart recovery, fake-ADB
unplug/replug, rotation limitation, background/sleep teardown+reconnect,
post-reboot streaming). Two product failures prevent acceptance:

1. **One-hour soak duration overrun.** `--once --seconds 3600` streamed
   216,000 frames and ended after **3706.49 s** instead of 3600 s (plan C3
   allowed 3550–3690 s). Average rate 58.28 fps means the session limit is
   frame-count-based (216,000 = 3600×60), not wall-clock; slower real fps
   stretches the session by ~106 s.
2. **BLASTBufferQueue `E` lines persist.** 50 `E BLASTBufferQueue` lines in
   the one-hour soak; 5–24 in every short device run; 0 other logcat E/F lines,
   0 fatal/crash/app/decoder errors. Plan C4/SOAK-2 requires 0 decoder E/F
   including `BLASTBufferQueue`. This is the same M2 finding, still unfixed.

All other checklist items passed on reruns after fixing bugs in the
Verification-owned scripts (raw runs preserved; see §4). Notable evidence:
negotiation selects native 1920x1200@60 with recorded tablet mode/rates;
soak averages send/capture 58.28 fps and tablet shown 58.32 fps with bounded
drops (37 host, 46 tablet = 0.016%/0.02%) and 35.2 ms mean decode latency;
4 sessions/3 disconnects, 4 decoders recreated and 0 output recreations in the
background/sleep cycle; stale SIGKILL recovery, SIGKILL-then-`stop` recovery
and normal restarts clean; color bitstream/decoder/visual checks agree
(mean max-channel diff 12.9/255 vs tablet screencap); packaging hashes match
and install-from-dist streams.

**Cursor verification (explicit answer):** automated capture verification used
`vt-host capture --output ... --frames 2 --no-cursor` only (`--cursor off`) in
`color-check`, with **no physical pointer movement** — no
`hyprctl dispatch movecursor`, `movecursor`, warp, or pointer repositioning was
issued during any check, and the soak stimulus was placed by focusing the
virtual output and opening a window. **Cursor-included capture (`--cursor
on`/pointer over the virtual output) was left as a manual step** and was not
automated. It can be done manually by moving the pointer onto the owned
`vt-*` output and repeating the `capture --cursor on` command; the automated
comparison covers cursor-off frames only.

## 2. Frozen artifacts and environment

| Item | Value |
|---|---|
| Host | `target/release/vt-host` sha256 `9a9458a61a08744813a240e28136aa9c11a6828cde30c0feea6c02f0f12b0026`, 2,900,664 bytes, mtime 2026-12-29 16:48:47 -0500, `--version` = `vt-host 0.3.0-m3` |
| APK | `android/app/build/outputs/apk/debug/app-debug.apk` sha256 `e5f890798395420fe25fe73c00276dd24b2b042b8fa208d60d43c1861bd700d1`, 2,431,059 bytes, versionName `0.3.0-m3`, installed base.apk hash matched |
| Frozen copies | `/tmp/vt-verify/m3-frozen-artifacts/{vt-host,app-debug.apk,source.sha256,artifacts.txt}`; host/APK hashes were identical before and after every accepted run |
| Brief pin vs actual | The task brief pinned APK size 2,430,295 / sha256 `2da1ec8f…e8e9b1a`; no file with that hash/size exists in the workspace, freeze copies, or clean builds. The actual final APK at the specified path, in `dist/`, and installed on the tablet is 2,431,059 / `e5f89079…`, reproduced identically by two independent clean-checkout builds. Verification proceeded on the actual artifact and records the pin mismatch as a coordination/documentation defect (see §6). |
| Dist | `dist/virtualtablet-0.3.0-m3/` — `vt-host` `9a9458a6…`, `virtualtablet.apk` `e5f89079…`, 15 files, `SHA256SUMS` 14/14 OK, `manifest.txt` built_at `2026-12-29T23:37:01Z`, source=clean-checkout |
| Tablet | XP-Pen Magic Note Pad MNP1095, serial `XCD1101AC825403908`, Android 14 / SDK 34, codec `c2.mtk.avc.decoder` |
| Tablet panel | logcat device marker `orientation=landscape-locked display_mode=1920x1200 ... supported_rates=[60.0, 90.0] preferred_rate=60.0`; display config 1920x1118 @ 60/90 Hz |
| Host desktop | Omarchy / Hyprland 0.57.2, AMD VAAPI `/dev/dri/renderD128`, existing outputs `DP-2`, `DP-3`, `DP-5` (unchanged in every run) |
| Baseline reverse mapping | `UsbFfs tcp:27100 tcp:27100` (protected; present pre-reboot; see §6 for reboot clearing and exact restore) |
| Verification scripts | `scripts/verify/m3-acceptance.sh`, `m3_analyze.py`, `m3_loopback.py` (owned by Verification; defects found and fixed during this session, §4) |

Clean-checkout pre-step evidence (operator/implementation build before freeze,
reused as A1 evidence): `/tmp/vt-m3-clean-215554` was copied with no
`target/`, `android/app/build/`, or `dist/`; `scripts/setup-host.sh` reported
ready; `cargo build --release` and `./scripts/build-android.sh` succeeded and
the resulting host/APK hashes were exactly the frozen hashes
(`/tmp/vt-m3-clean-setup.log`, `vt-m3-clean-cargo.log`,
`vt-m3-clean-android.log`, `vt-m3-clean-package.log`,
`vt-m3-clean-dist-record.log`). A pristine source copy of the current tree
without build artifacts was also checked by `setup-check`
(`/tmp/vt-m3-pristine-232718`, 62 files).

## 3. Acceptance runs (final evidence)

Raw summaries and `checks.tsv` are in each run directory; console outputs are
also copied to `/tmp/vt-final-*.out`.

| Area / mode | Run dir (`/tmp/vt-verify/…`) | UTC start–finish | Raw checks | Result / notes |
|---|---|---|---|---|
| One-hour soak | `20261229T222424Z-soak` | 22:24:24–23:26:14 | PASS=52 WARN=2 FAIL=5 | **FAIL** raw: `stats_duration`, `logcat_no_e_f_errors` (product); `stimulus_soak`, `soak_single_session`, analyzer crash (tool bugs). Corrected reanalysis: 40 checks from analyzer (33 PASS, 2 WARN, 2 FAIL) + 7/7 safety PASS; product fails unchanged |
| Setup-check / loopback | `20261229T232718Z-setup-check` | 23:27:18–23:27:21 | PASS=43 WARN=0 FAIL=0 | **PASS** (after checker fix; see §4) |
| Color-check + live chart | `20261229T232954Z-color-check` | 23:29:54–23:30:43 | PASS=63 WARN=3 FAIL=0 | **PASS**; WARN: live record frames 258 x264 / 269 VAAPI vs nominal 300; 12 `BLASTBufferQueue` E downgraded to WARN in color analyzer. Visual 14-patch mean diff 12.9, worst 30 |
| Host restart recovery | `20261229T233121Z-host-restart` | 23:31:21–23:31:45 | PASS=49 WARN=0 FAIL=1 | **FAIL** only `host_restart_no_errors`: 9 `BLASTBufferQueue` E + `host1.log` ffmpeg `Broken pipe` after SIGKILL. All recovery/cleanup/safety checks PASS |
| ADB replug (simulated fake ADB) | `20261229T233159Z-adb-replug` | 23:31:59–23:32:03 | PASS=17 WARN=0 FAIL=0 | **PASS** (device-free fake-adb contract test) |
| Rotation (operator-equivalent adb actions) | `20261229T233259Z-rotation` | 23:32:59–23:33:16 | PASS=31 WARN=0 FAIL=1 | **FAIL** only `rotation_no_fatal_errors`: 8 `BLASTBufferQueue` E. All stream/lifecycle/contract/safety PASS |
| Background/sleep (operator-equivalent adb actions) | `20261229T233331Z-background-sleep` | 23:33:31–23:34:10 | PASS=32 WARN=0 FAIL=1 | **FAIL** only `background_no_fatal_errors`: 6 `BLASTBufferQueue` E. Lifecycle/sessions/teardown/cleanup/safety PASS |
| Post-reboot 60 s smoke | `20261229T233552Z-soak` (`--seconds 60`) | 23:35:52–23:36:56 | PASS=63 WARN=3 FAIL=1 | **FAIL** only `logcat_no_e_f_errors` (24 BLAST E); WARN protected tcp:27100 absent after reboot, BLAST, mapping. Native negotiation/fps/duration/cleanup PASS |
| Package check (after `package.sh` rebuild) | `20261229T233705Z-package-check` | 23:37:05–23:37:30 | PASS=38 WARN=2 FAIL=0 | **PASS**; WARN tcp:27100 absent pre-run/safety (reboot; restored after). Dist live stream + record/color + hashes PASS |
| Package build `scripts/package.sh` from `/tmp` | log `/tmp/vt-final-package-build.out` | 23:37:01 | exit 0 | Dist rebuilt, hashes identical (`9a9458a6…`, `e5f89079…`), `sha256sum -c` 14/14 OK |
| Tablet reboot (operator) | `/tmp/vt-verify/reboot-evidence` | 23:34:18–23:35:36 | — | boot id `85da9789-…` → `830ca85c-…`, uptime reset, boot_completed=1 after 68 s; APK still `0.3.0-m3`; unlocked and used by post-reboot smoke |

Superseded raw runs caused by Verification tool bugs (kept as evidence, not
counted as product failures): `20261229T232707Z-setup-check` (checker regex),
`20261229T232724Z-color-check` (heredoc stdin bug + wait), `20261229T233056Z-host-restart`
(SIGKILL helper bug; leftover host was stopped with `vt-host stop`),
`20261229T233148Z-adb-replug` (cleanup expectation for test-pattern source).
Earlier wrapper/pre-install evidence: `/tmp/vt-m3-soak-wrapper.log`,
`/tmp/vt-m3-preinstall*.log`.

## 4. Verification tool defects found and fixed (not product defects)

Raw `summary.txt`/`checks.tsv` from the first runs were preserved. Fixes were
made only to Verification-owned `scripts/verify/m3-acceptance.sh` and
`scripts/verify/m3_analyze.py`; affected modes were rerun cleanly. None of
these bugs masked the two product failures above.

1. `start_stimulus`/`monitor_id_for_output` piped `hyprctl` JSON into
   `python3 - <<'PY'`, where the heredoc consumed stdin so `sys.stdin` was not
   the pipe. Window detection and monitor id therefore always failed (and
   `stimulus_soak`/chart checks FAILed). Switched to `python3 -c` with the
   pipe as data; also wait up to 5 s for monitor registration and 15 s for
   window mapping. Reruns show real `monitor_id=4` and PASS.
2. `kill_own_host_sigkill` used `! $(pid_alive ...)`, which treated function
   output (none) as failure, so SIGKILL was never sent and host-restart left
   its host running. Fixed to `! pid_alive "$HOST_PID"` and the duplicate
   unconditional `pass host1_sigkill` was replaced with if/else. The leftover
   host from the buggy run was cleaned with `vt-host stop`.
3. `m3_analyze.py::safety_snapshots` had `for n, in b.items()` unpacking dict
   keys into two variables (ValueError), aborting the safety analyzer. Fixed
   to `for n in b`. Re-ran safety analyzer on the soak directory
   (`analyzer-safety-postfix.txt`): 7/7 PASS.
4. `analyze_soak` required a client `tablet disconnected` marker for a clean
   `--once` session that ends server-side; it now requires one
   `stream_start` + one `started_streaming` + final `summary` (plus cleanup
   checks) as proof of a single session. Raw FAIL preserved and explained.
5. `setup_host_no_system_mutation` grepped guidance text (which suggests
   `sudo pacman -S ffmpeg` / `sdkmanager`) and failed. It now ignores
   comment/`guidance` lines and checks for executed mutation commands; script
   has none. `setup-check` rerun PASS.
6. `analyze_color_static` required `disconnected=1` for a clean `--once` chart
   stream; now checks tablet stats + summary + cleanup markers + no host
   errors. `color-check` rerun PASS.
7. `analyze_adb_replug` required `output_removed=1` even for the fake-adb
   `test-pattern` run, which never creates a Hyprland output. Now only
   requires output removal when `output created:` appears in host.log.
   Simulated adb-replug rerun PASS.
8. During concurrent work the analyzer was updated to separate
   `BLASTBufferQueue` E lines (WARN in color contexts) from other E/F lines;
   the soak analyzer still fails `logcat_no_e_f_errors` on any E/F, correctly
   reflecting plan C4. Verification rechecked and kept the product failure.

## 5. Results by plan area

### A. Clean-checkout setup — PASS
- `setup-check` PASS 43/0/0 with `VT_CLEAN_CHECKOUT_DIR=/tmp/vt-m3-pristine-232718`:
  `scripts/setup-host.sh` exit 0 from repo root and `/tmp`, `--help` contract,
  missing-tool PATH exits 1 with actionable guidance and makes no system
  changes; `package.sh --help`; M3 subcommands/flags present; README/protocol
  docs complete; clean copy has no build artifacts.
- `cargo build --release`, Android build and `scripts/package.sh` from a clean
  checkout produced the identical frozen host/APK hashes (evidence above).
- No fixed tokens in repo/dist; stats file had no token/32-hex secret.

### B. Tablet reboot — PASS with mapping caveat
- Operator reboot via `adb reboot` at 23:34:18 UTC; device returned after
  68 s, `sys.boot_completed=1`, boot id changed
  `85da9789-bf99-4cde-a820-2482b0827e2c` → `830ca85c-ee42-4025-864e-2b74e7d6f527`,
  uptime restarted (17855 s → 54 s). Unlocked with swipe (no PIN prompt).
- Installed APK hash/version unchanged (`e5f89079…`, `0.3.0-m3`).
- Post-reboot 60 s smoke `20261229T233552Z-soak`: authenticated stream
  started, native 1920x1200@60 in 1920x1200@60 output, send 59.64 / capture
  59.59 / tablet shown 59.81 fps avg, duration 60.365 s, clean cleanup,
  safety PASS. Only FAIL was 24 `BLASTBufferQueue` E lines.
- Caveat: reboot cleared the pre-existing `tcp:27100` reverse mapping (ADB
  reverse mappings do not survive reboot). Verification restored exactly
  `adb reverse tcp:27100 tcp:27100` after the post-reboot checks; runs made
  between reboot and restore correctly WARN `tcp:27100 absent`. Script never
  removes or modifies that mapping.

### C. One-hour soak at native resolution — FAIL (duration + BLAST)
`20261229T222424Z-soak`, host pid 323938, output `vt-323938-6c7b4b69`, port
43629, session `918e570d3ef5922b`, one session throughout.

> Scope note: the completed one-hour soak above ran **before** the tablet
> reboot. The longest completed soak is 3706.49 s / 216,000 frames (requested
> 3600 s; over the 3690 s plan bound). A **post-reboot one-hour soak was not
> run**; the post-reboot evidence is the 60 s smoke in §B / the run table. This
> gap is recorded rather than claiming a post-reboot one-hour session.
- **Negotiation/native mode PASS:** tablet reported `1920x1200`,
  rates `[60.00, 90.00]`, preferred 60 → chosen `1920x1200@60`
  (`reason=native origin=native`); `stream_start` 1920x1200@60 H.264 Main
  12 Mbps `color=bt709/tv`; virtual output 1920x1200@60 scale 1;
  logcat device mode 1920x1200.
- **Duration FAIL:** `encoder finished after 216000 frames`; summary
  `216000 frames, 5407.01 MB sent, 3706.5 s, 58.3 fps average`; stats
  `duration_s=3706.486` vs allowed 3550–3690 for requested 3600. `--once
  --seconds 3600` did not bound wall-clock time to 3600 s.
- **FPS/frames PASS (near lower bound):** host summary send/capture 58.28 fps
  (interval min/avg/max send 17.37/58.28/60.37; capture 17.74/58.29/60.19);
  frames 216,000 ≥ 0.97×60×3706.5 = 215,717; tablet shown fps avg 58.32
  (min 8.00 startup, max 65.70, last 59.70); 3687 tablet stat samples; codec
  `c2.mtk.avc.decoder`.
- **Latency:** capture→send avg 42.41 ms, max 350.51 ms (interval avg of
  avg: 42.98, max interval max 350.51); first-quarter avg 41.71 ms vs
  last-quarter 42.86 ms (delta +1.15 ms, not growing); tablet decode avg
  mean 35.21 ms, max reported 67.50 ms.
- **Keyframe requests:** summary `keyframe_requests=2`; host log records
  `tablet requested a keyframe (request #1)` and `(request #2)`; steady-state
  tablet drop growth was 46 (0.02%, WARN, bounded) with rendered 215,899 /
  received 215,948 of 216,000 host-sent frames.
- **Drops (WARN, bounded):** host capture drops 37 total, 34 after first 5
  snapshots (0.016% of frames); tablet received 215,948, rendered 215,899,
  dropped 46 after first 5 snapshots (0.02%); received-vs-sent diff 52 (<2%).
- **Errors FAIL:** logcat has 50 `E BLASTBufferQueue` lines (all E/F lines
  are BLASTBufferQueue; 0 fatal/crash/AndroidRuntime/app/decoder errors; 1
  harmless `MediaCodec: no metrics handle found` warning); host log 0
  error-like lines, 4467 lines/634 KB concise (0 `frame:`/`nal:` lines).
  Refresh marker `applyRefreshRate: result=already-current mode=2
  (1200x1920@60.0 Hz)`, `setFrameRate: applied fps=60`; decoder color
  metadata `color-standard=1 range=2 transfer=3 dataspace=260` PASS.
- **Stats/log contract PASS:** `host-stats.jsonl` 740 records = 739 interval
  + 1 summary, 0 bad lines, all required fields/types/timestamps,
  `color=bt709/tv`, session id matches log, permissions `0600`, no token,
  interval count matches duration/5 s. Host log/stat file/logcat retained
  (`host.log` 634,038 B, `logcat.txt` 21,170 B, `host-stats.jsonl` 278,646 B).
- **RSS checkpoints (every 60 s, 62 samples):** host 31.8→41.1 MB max 41.1
  MB; ffmpeg 126.7→127.7 MB; tablet PSS 159.3→166.8 MB max 171.7 MB — no
  runaway growth.
- **Cleanup/safety PASS:** host exit 0; cleanup removed tunnel tcp:43629,
  output `vt-323938-6c7b4b69`, state; encoder/capture start=stop=1; app
  process 28087 alive; `status` exit 3 `status: stopped` with last-session
  metrics; outputs DP-2/DP-3/DP-5 unchanged; reverse before=after
  `tcp:27100`; no orphan processes; artifacts unchanged.
- **Stimulus:** foot `VT M3 STIM soak` (`anim-soak.sh`) on virtual output
  monitor 4, workspace 1041, size 1920x1176 at 2500,24, pid 324701, visible
  throughout (`soak-stimulus-supplement.txt`). Raw `stimulus_soak` FAIL was a
  script timing/stdin bug, not missing stimulus.

### D. Resolution/fps negotiation — PASS (device-free + native)
- `setup-check` loopback matrix PASS: legacy hello fallback 160x120@60;
  native portrait-canonicalized 120x160 → 160x120@60 tie; auto target 90 →
  160x120@90 native; caps 128x96@60 reason=cap; fixed 160x120@30;
  native with invalid dims → fatal `mode_unavailable` while host stays alive,
  then clean exit on SIGINT. Invalid CLI args (odd fixed width, stats-interval
  0, odd cap) rejected nonzero.
- Real native selection verified in soak/rotation/background/color/post-reboot
  runs (1920x1200@60, stream/start/output/encoder/panel agree).
- Mode-change-between-sessions (D4) was not exercised with a real alternate
  physical mode because rotation is a documented landscape-only limitation;
  host restart creates new identity/output cleanly and same-mode reconnects
  keep the output (background run `output_recreated=0`).

### E. Rotation — PASS except BLAST errors
- README explicitly documents landscape-only limitation (`sensorLandscape`,
  portrait rotation not supported) — analyzer contract PASS.
- Operator-equivalent adb actions in `20261229T233259Z-rotation`: while
  streaming, `wm user-rotation lock 1` (90°), `lock 3` (270°), `lock 0`,
  then `wm user-rotation free`; settings restored to accelerometer_rotation=1,
  user_rotation=0. Task stayed `dev.virtualtablet/.MainActivity`, host stayed
  alive, stream survived with 1 session / 0 disconnects / summary / clean
  cleanup; app process alive after; outputs/tunnel/state restored.
- Only FAIL: 8 `BLASTBufferQueue` E lines in logcat. Lifecycle lines 4,
  `surfaceChanged: 1920x1200` line 1 from start; no rotation surface change,
  consistent with landscape lock.

### F. Background / sleep — PASS except BLAST errors
- `20261229T233331Z-background-sleep`: operator-equivalent adb actions with
  host streaming: 2× (`input keyevent KEYCODE_HOME`, 3 s background,
  `am task focus <task>`, 5 s foreground) and 1× sleep/wake
  (`KEYCODE_SLEEP`, confirmed `mWakefulness=Dozing`, `KEYCODE_WAKEUP`,
  `wm dismiss-keyguard`, `am task focus`).
- Results: app lifecycle `onPause=3 onStop=3 onStart=4 onResume=4`;
  host sessions `stream_starts=4`, `tablet_disconnected=3`; encoder
  started/stopped 4/4, capture 4/4; `output_recreated=0` (same output kept);
  decoders recreated 4 (`c2.mtk.avc.decoder`), `stream started` lines 4;
  final cleanup complete/output removed/tunnel removed/state removed;
  safety and app-alive PASS.
- Only FAIL: 6 `BLASTBufferQueue` E lines (`background_no_fatal_errors`).

### G. ADB unplug / replug — simulated PASS; physical unplug MANUAL
- Pinned contract (README/m3 architecture): host detects device loss while
  idle, keeps output/state, polls `adb devices`, restores only exact
  `tcp:<port>`, relaunches app, logs `device lost:` / `device returned:` /
  `tunnel restored:` / `app relaunched:`.
- Device-free fake-adb run `20261229T233159Z-adb-replug` PASS 17/17:
  initial reverse has protected `tcp:27100` + host tcp:39001; simulated
  unplug logs device lost; replug logs device returned + tunnel restored
  tcp:39001 + app relaunched; reverse exactly restored with tcp:27100
  preserved; no broad removal in fake adb invocation log; host exit 0;
  cleanup removed own tunnel/state. `adb_replug_contract_events` saw
  device_lost=1, device_returned=1, tunnel_restored=1, app_relaunched=1.
- **Physical USB-C unplug/replug was NOT performed** (no operator available
  to physically unplug the cable; script intentionally never toggles USB/ADB).
  Real-device `adb-replug` mode remains a manual step.

### H. Host restart recovery — PASS except BLAST/kill-artifact log
`20261229T233121Z-host-restart` PASS 49, WARN 0, FAIL 1.
- SIGKILL own host1 pid 565277 (-9, rc 137): state/output/tunnel remained;
  `status` exit 3 reported `status: stale ... stale=yes` without mutating
  state; app alive. Next `start` (host2) logged stale cleanup, removed old
  output `vt-565277-500ec7af`/tunnel 37789, created new output
  `vt-566612-841b61c4`/port 46343/session `42cca47b…`, re-streamed; old gone,
  new present, tcp:27100 intact.
- SIGKILL host3 then `stop`: exit 0 stale cleanup; second `stop` exit 0
  idempotent; hosts 4 and 5 normal start/SIGINT exit 0; final state removed,
  status stopped exit 3, no orphan (after-kill encoder exit check PASS).
- Only FAIL `host_restart_no_errors`: 9 `BLASTBufferQueue` E lines in logcat
  plus expected ffmpeg `Broken pipe` error lines in `host1.log` (encoder
  stderr after its host was SIGKILLed); host2–host5 logs clean.

### I. Color check — PASS with WARNs
`20261229T232954Z-color-check` PASS 63, WARN 3, FAIL 0.
- Synthetic `record` x264/vaapi: 300 frames each (expected 283–317 for 5 s),
  h264 Main 1920x1200 yuv420p, `tv`/`bt709`×3, clean logs, no output leak.
- Live `record --source hyprland` x264 258 frames / VAAPI 269 frames for 5 s:
  same bitstream color/format, temporary outputs removed, no attach; WARN
  frames below 90% of nominal 300 (startup/chart delay) — recorded.
- Live stream 25 s with full-screen `smptebars` chart on owned output
  `vt-561033-ccda98f2`: host markers `streaming`/`stream:`/`stream_start`/
  `summary` all `color=bt709/tv`, 0 host errors; logcat decoder lines
  `VTSession decoder=c2.mtk.avc.decoder ... color=bt709/bt709/bt709/tv`,
  `color-standard=1 range=2 transfer=3 dataspace=260` PASS; non-BLAST E/F 0,
  12 BLASTBufferQueue E WARN.
- **Visual comparison:** `capture --output ... --frames 2 --out-dir frames
  --no-cursor` wrote `frame-0000.ppm`/`frame-0001.ppm` (6,912,017 bytes);
  `adb exec-out screencap -p` wrote 1920x1200 `tablet-chart.png`; 14 SMPTE
  patches (7 top bars at y=0.25h, bottom row at y=0.72h) compared:
  `mean_max_channel_diff=12.9`, `worst_diff=30` at y0.25 bar3
  host (0,191,0) vs tablet (0,161,0). No gross range/channel/primaries error.
- No camera photograph was taken; tablet evidence is adb screencap (plan
  permits honest fallback). Cursor-off capture only; cursor-included capture
  is manual (§1).

### J. Stats/log collection — PASS
- `host-stats.jsonl` schema/fields/timestamps/color/summary/session id/
  permissions/no-secret all PASS in soak and short runs; `--stats-interval`
  validated; unwritable/invalid interval rejected (setup-check).
- Host text markers present: `tablet ready: ... mode_w mode_h reported_mode
  rates preferred`, `negotiation: ...`, `output created/configured`,
  `stream_start`, `streaming`, `stream:`, `stream summary`, cleanup markers;
  concise default log.
- `status` after stop: exit 3 `status: stopped ... session_id=... send_fps
  58.28 send_mbps 11.67 capture_fps 58.28 capture_drops 37
  capture_to_send_avg_ms 42.41 capture_to_send_max_ms 350.51
  last_summary_at=2026-12-29T23:26:13.026Z`.
- Full-hour artifacts retained in run dir (740-line stats file, 4467-line
  host log, 162-line filtered logcat without `logcat -c`, checks/summary,
  artifact hashes, monitor/reverse snapshots, RSS).

### K. Packaging — PASS
- `scripts/package.sh` run from `/tmp` exit 0 with no prompt; output
  `package: virtualtablet-0.3.0-m3`, dist path; host/APK hashes unchanged;
  `sha256sum -c SHA256SUMS` 14/14 OK.
- `package-check` PASS 38 WARN 2 (both tcp:27100 absent after reboot before
  restore): 15 files including vt-host, virtualtablet.apk, README, protocol
  README, docs, scripts/setup-host.sh, manifest, SHA256SUMS; no forbidden
  files/secrets; dist host version matches; dist record smoke h264
  tv/bt709; device base.apk hash equals dist APK; dist host live native
  stream 20 s `--once` exit 0, `color=bt709/tv`, summary, cleanup; safety
  snapshots pass.

## 6. Defects, risks, and gaps

1. **Soak duration depends on frame count, not wall clock (major).**
   `--once --seconds 3600` ended at 3706.49 s because it stopped after
   216,000 frames at 58.28 fps. This exceeds the plan's 3690 s upper bound
   and means short systems runs are similarly stretched. Fix by bounding
   session wall time (or accounting for real fps) and rerun the one-hour
   soak.
2. **BLASTBufferQueue acquire errors persist (major).** 50 E lines/hour,
   present at startup bursts and intermittently thereafter; `SurfaceView`
   buffer queue reports `Can't acquire next buffer. Already acquired max
   frames 4 max:2 + 2`. It causes FAIL in soak, host-restart, rotation,
   background-sleep and post-reboot smoke; no other decoder/fatal errors.
   This blocks C4/SOAK-2 despite table stats showing zero steady drop growth.
3. **Soak fps margin is thin.** Averages 58.28/58.32 fps pass the 58–62
   window by only 0.28 fps; some 5 s intervals dropped to ~17 fps (startup
   and occasional system stalls). Not a plan failure, but little margin.
4. **Small steady-state drops WARN.** Host capture drops 37 (34 steady,
   0.016%); tablet drops 46 (0.02%); both bounded and non-growing.
5. **Live record frame counts below nominal.** 258/269 frames vs nominal 300
   for 5 s (`record_live_*_frames` WARN); consistent with M2 behavior that
   `--seconds` counts encoded frames/startup rather than wall clock.
6. **Reboot clears protected ADB reverse mapping.** `tcp:27100` existed
   before reboot and was absent after; Verification restored exact mapping
   `UsbFfs tcp:27100 tcp:27100`. ADB reverse mappings are not persistent; note
   for future reboot tests and preflight expectations.
7. **Manual steps not automated.** Physical USB-C unplug/replug for real
   `adb-replug` was not performed (simulated fake-adb contract passed).
   Cursor-included capture (`--cursor on`) is a manual step (automated capture
   used `--no-cursor`, no pointer movement). No camera photo of the tablet
   was taken (screencap used for visual comparison). Rotation and
   background/sleep operator actions were executed via adb shell commands
   (recorded in run dirs) rather than physical handling; tablet state was
   restored afterwards.
8. **D4/RST/D4-adjacent coverage.** Mode-change-between-sessions with a
   different physical mode was not exercised live because rotation is
   landscape-only; same-mode reconnect and host restart output replacement were
   verified. Verification independently reran `cargo test --workspace` on the
   frozen source at 21:57 UTC: **97/97 passed** (60 lib + 6 main +
   9 `m3_contracts` + 1 `raw_video` + 7 `server_flow` + 14
   `testability_contracts`; log `/tmp/vt-m3-cargo-test.log`), including pure
   negotiation, caps/tie/fixed precedence, output recreation/failure recovery,
   stats schema, and fake-ADB replug exact-tunnel restore.
9. **Verification tooling bugs fixed mid-run (not product).** See §4. Raw
   `summary.txt` files retain original FAIL counts; use the corrected rerun
   dirs in §3 and the notes above for interpretation. Any automated reader
   must not treat raw `stimulus_soak`, `soak_single_session`,
   `setup_host_no_system_mutation`, `adb_replug_cleanup` or the analyzer
   crash as product failures.
10. **Brief artifact pin mismatch (coordination).** The pinned APK values in
    the acceptance brief (`size=2430295`, sha256 `2da1ec8f…`) do not match any
    artifact on disk or any clean rebuild of the frozen tree; the verified and
    shipped artifact is `size=2431059`, sha256 `e5f89079…` (identical across
    clean checkout, workspace, dist and device). Source/API/version behavior is
    unaffected, but the stale pin should be corrected before any future
    re-freeze or reproducibility check.

## 7. Evidence index

```text
/tmp/vt-verify/m3-frozen-artifacts/       vt-host, app-debug.apk, source.sha256, artifacts.txt
/tmp/vt-verify/20261229T222424Z-soak/     one-hour soak: summary.txt, checks.tsv, host.log,
                                          logcat.txt, host-stats.jsonl, metrics.txt, rss.tsv,
                                          analyzer-soak-postfix.txt, analyzer-safety-postfix.txt,
                                          monitors/reverse/state snapshots, stimulus-soak.log
/tmp/vt-verify/soak-stimulus-supplement.txt  read-only stimulus window evidence during soak
/tmp/vt-verify/20261229T232718Z-setup-check/   setup-check PASS 43; loopback cases; logs
/tmp/vt-verify/20261229T232954Z-color-check/   color-check PASS 63; record-*.h264, ffprobe-*,
                                          frames/frame-0000.ppm, tablet-chart.png, visual-metrics.txt
/tmp/vt-verify/20261229T233121Z-host-restart/  host1..5 logs, stale status/stop, monitors/reverse
/tmp/vt-verify/20261229T233159Z-adb-replug/    fake-adb run PASS 17, fake-adb/, matches
/tmp/vt-verify/20261229T233259Z-rotation/      rotation run, operator instruction, checks
/tmp/vt-verify/20261229T233331Z-background-sleep/ background/sleep run, host/logcat/checks
/tmp/vt-verify/20261229T233552Z-soak/          post-reboot 60 s smoke (PASS 63 WARN 3 FAIL 1)
/tmp/vt-verify/20261229T233705Z-package-check/ dist checks PASS 38 WARN 2
/tmp/vt-verify/reboot-evidence/               pre/post reboot boot_id/uptime/screenshots
/tmp/vt-verify/{20261229T232707Z-setup-check,20261229T232724Z-color-check,
  20261229T233056Z-host-restart,20261229T233148Z-adb-replug}/  superseded raw runs (§4)
/tmp/vt-verify/m3-frozen-artifacts/source.sha256   48 source files at freeze
/tmp/vt-final-{setup-check-2,color-check-2,host-restart-2,adb-replug-sim-2,
  rotation,background-sleep,postreboot-smoke,package-check-2,package-build}.out
/tmp/vt-m3-clean-*                        clean-checkout build logs and dist copy
```

No leftover Verification output/state/tunnel/process remains after the runs;
final checks showed outputs `DP-2`, `DP-3`, `DP-5` only, reverse list
`UsbFfs tcp:27100 tcp:27100`, state absent, and no `vt-host`/encoder/stimulus
processes.
