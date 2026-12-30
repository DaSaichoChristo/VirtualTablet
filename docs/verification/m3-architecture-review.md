# M3 architecture testability and ownership review

_Date: 2026-12-29. Owner: Verification team._
_Status: pre-implementation review of `docs/m3-architecture.md` against the M2
host/Android code (`host/src/*`, `host/tests/*`, `android/app/src/main/java/**`,
`protocol/README.md`). M3 is not implemented. No cargo, gradle, adb, or device
tests were run for this review._

References: `docs/architecture.md`, `docs/m3-architecture.md`,
`docs/m2-architecture.md`, `README.md`, `protocol/README.md`,
`docs/verification/m1-report.md`, `docs/verification/m2-plan.md`, and the
current source tree.

> Evidence note: `docs/verification/m2-report.md` does not exist in the tree yet
> (only `m1-report.md` and the M2 plan/review). M3 acceptance should not start
> without a frozen M2 baseline/report; Verification treats this as a
> documentation gap, not a code defect.

## 1. Summary

The M3 brief names the right objectives, but most of the new behavior is
described as product intent rather than externally testable contracts. The
highest-priority gaps are:

1. **Negotiation timing conflicts with the current host structure.** The host
   currently creates/configured its virtual output and freezes encoder/capture
   config before it listens; M3 requires negotiation after `hello` and before
   `stream_start`. The contract must say what exists before the first client,
   what is logged, how state/status change, and how a mode change recreates the
   output between sessions.
2. **Mode negotiation rules are ambiguous** (valid mode, orientation,
   supported vs preferred refresh, `target-fps` vs `--fps`, ties, invalid
   lists, and `--max-*` caps vs "never scale up").
3. **Rotation is contradictory** with the current manifest
   (`sensorLandscape` + `configChanges`); the brief neither commits to portrait
   support nor states a landscape-only limitation in testable terms.
4. **Lifecycle tests need stable markers** for backgrounding/sleep, surface
   changes, device loss/return, tunnel restoration, and host restart. Today
   Android has no `onPause`/`onStop` session teardown, `surfaceChanged` is a
   no-op, and the host never re-adds an ADB reverse tunnel after USB loss.
5. **ADB unplug/replug is not pinned.** M2 says the host keeps the output alive
   but does not restore the tunnel; M3's exit criteria mention unplug/replug.
   Verification cannot pass/fail this until the expected recovery path is
   defined.
6. **Color and stats logging lack exact schemas/markers.** The brief asks for
   `color=bt709/tv` logs and a `--stats-file` JSON line schema, but not the
   exact fields, final-summary shape, timestamps, truncation/append behavior,
   redaction, or which log lines carry color.
7. **Packaging/setup scripts do not exist yet** and have no CLI/exit-code/dist
   layout contract. `android/app/build.gradle.kts` is still `0.1.0-m1` and the
   host banner still says M2.
8. **Protocol docs lag the code.** `host/src/protocol.rs` already contains the
   optional `DeviceInfo` fields (`display_mode_width`, `display_mode_height`,
   `supported_refresh_rates`, `preferred_refresh_rate`), but
   `protocol/README.md` does not document them and Android does not send them.
9. **No M3 test aids exist** for device-free negotiation tests (a scripted
   loopback client with a synthetic `hello`) or for deterministic animated
   stimulus during a one-hour soak.

## 2. Testability gaps

| ID | Area | Gap in `docs/m3-architecture.md` | Why it matters for verification | Recommendation |
|---|---|---|---|---|
| G1 | Negotiation timing / startup order | Negotiation must happen after `hello` before `stream_start`, but current `run_start` creates the virtual output and builds `ServerConfig` (`EncodeConfig`, `CaptureTarget`) before listening. Brief does not say whether an output exists before the first client, or what `state/status/monitors` show while waiting. | Acceptance runs inspect state/status and monitors; `--no-adb` readiness tests wait for `listening:`. If output creation moves after hello, existing M2 lifecycle/latency expectations change. | Pin the order: (a) lock + stale recovery + listener + state before side effects as today; (b) for `--source hyprland`, either create a provisional output before listening or defer creation until first authenticated `hello`; document which. Log stable markers (`negotiation: ...`, `output recreated: ...`). Keep `state.json`/`status` consistent at every phase. |
| G2 | Mode validity/orientation | "Physical panel mode" is not defined against Android APIs: `Display.Mode.physicalWidth/physicalHeight` are always portrait-ish, while the stream is landscape 1920×1200. Brief does not say how to canonicalize orientation, whether odd/out-of-range modes are rejected, or whether the host swaps W/H. Also `display_width/height` in `hello` currently come from app window metrics (`displayMetrics`), not panel mode. | A wrong canonicalization gives a 1200×1920 virtual output or a rejected valid mode. Verification must independently predict the expected `stream_start` dimensions from `hello` values. | Add to `protocol/README.md`: new fields are landscape-canonicalized physical panel mode (`max(w,h)` × `min(w,h)`), positive even dimensions in 64..7680 × 64..4320, `supported_refresh_rates` deduplicated sorted positive values, `preferred_refresh_rate` > 0. Host treats missing/zero/invalid fields as unknown and falls back. Document Android's exact source (e.g., `Display.Mode.physicalWidth/Height` from current mode or max supported mode) and how rotation affects reported values. |
| G3 | Resolution/fps selection rules | Rules say "closest supported refresh to target, preferring 60 when tied", but do not define precedence between `preferred_refresh_rate`, `supported_refresh_rates`, `target-fps`, `--fps`, `--target-fps`, tie-breaking beyond 60 (e.g. 60 vs 90 vs 120), or behavior when `supported_refresh_rates` omits the chosen value. `--mode` defaults to `auto`, changing M2's explicit `--width/--height/--fps`. | Verification needs deterministic expected width/height/fps for every input combination; otherwise negotiated values cannot be asserted. | Pin a pure selection algorithm (easier to unit test): fixed uses explicit width/height/fps; native/auto uses valid panel dims, applies max caps, chooses refresh closest to `target-fps` (default 60) from `supported_refresh_rates` (fallback `[preferred_refresh_rate]` if list empty, fallback `[60]` if none), exact tie prefers 60, then lower rate, then lower mode id/stable order. Invalid caps/inputs fail or fall back with logged reason. Document flag precedence and reject conflicting combinations (e.g. `--width` with `--mode native`). |
| G4 | `--max-width/--max-height` vs no upscale | Rule 1 says never choose dimensions that require scaling up; caps can force dimensions smaller than the panel, which the Android brief says must not be scaled. | Ambiguous PASS/FAIL for capped native mode; could produce a virtual output smaller than panel with letterboxing or scaling. | Define caps as upper bounds only: choose largest panel mode (or panel mode itself if it fits) ≤ caps, require host output dims equal `stream_start`; on Android, SurfaceView may letterbox (preserve aspect) but must not scale the video buffer; log effective/output surface dims. If panel native exceeds caps and only one physical mode exists, document fallback to capped mode and expected tablet presentation. |
| G5 | Output recreation between sessions | Brief says output "may" be recreated if negotiated mode differs, but only between sessions. It does not pin the generated output name (reuse old name or new `vt-<pid>-<hex>`?), state writes (`output_created`/mode), cleanup markers, failure handling (old output removed then create fails), or behavior when reconnect reports same/different mode. | Verification checks safety: pre-existing outputs untouched, exact own output removed/created, no output change during active stream, stale state recoverable at every step. | Require a new owned name or safe reconfiguration of the same owned name; update `state.json` atomically before each side effect; log `output recreated: old=<name> new=<name> old_mode=<m> new_mode=<m>` and `cleanup: removing output <old>`; never remove an output during an active session; if recreation fails, clean up owned resources and return a clear error (session end) without touching unrelated outputs. Add unit tests with fake `hyprctl`. |
| G6 | Negotiation observability | No stable log/stat markers exist for the tablet's reported physical mode, supported rates, chosen mode, or fallback reason; current `tablet ready:` line only prints display window metrics and `refresh_hz`. | Verification must prove negotiation actually used the reported fields and that fallback happened when expected, not just that some 1920×1200 stream appeared. | Extend `tablet ready:` with `mode_w= mode_h= rates=[...] preferred=`, add `negotiation: requested_mode=... tablet_mode=WxH rates=... target_fps=... -> chosen=WxH@F requested_fps=... reason=native|fixed|fallback|cap`, and include the final mode in `stream_start` log/summary. Keep M1 prefixes. |
| G7 | Rotation support/limitation | Brief says handle orientation changes and recreate if surface changes, but manifest declares `screenOrientation="sensorLandscape"`, `configChanges` means no Activity recreation, `surfaceChanged` is a no-op, and there is no statement whether portrait (1200×1920) is supported. Host output configured landscape; `applyRefreshRate` picks modes by aspect only. | Rotation test cannot have a pass/fail rule today. A "documented limitation" is acceptable only if it is explicit and observable. | Decide and document one contract: (a) landscape-only app (rotation locked; reverse-landscape/180° handled without crash, stream unchanged), or (b) true rotation: app reports portrait/landscape physical mode in a new `hello` on reconnect, host ends session, recreates output with rotated dimensions between sessions, contract orientation stays landscape-canonical? (must define sensor-vs-stream mapping), and updates stats/UI. Log `VTMain display: orientation=... surface=WxH`, `surfaceChanged: WxH`; log host `negotiation` on each session. Mention limitation in README and plan; Verification tests both rotation directions and reverse landscape. |
| G8 | Background/sleep markers and teardown | Android brief requires stop decoder/session promptly on background and reconnect on foreground, but `MainActivity` has no `onPause`/`onStop`/`onStart` teardown (only `onDestroy`/`surfaceDestroyed`), and `FLAG_KEEP_SCREEN_ON` may hide sleep behavior. Host already logs `tablet disconnected` and keeps output; brief does not state expected latency to stop or reconnect. | Without lifecycle logs and defined decoders-stop timing, verification can only observe "still works", not "stopped promptly / no overnight CPU burn". | Add explicit `VTMain lifecycle: onStart/onResume/onPause/onStop/onDestroy/surfaceCreated/surfaceDestroyed(surface=WxH)` logs; stop session in `onStop` (and release decoder), restart in `onStart` when surface valid; on `onPause` decide (recommend keep streaming only for transient overlays, stop on `onStop`). Host logs `tablet disconnected` / `tablet ready` per lifecycle; pin reconnect backoff cap. Verification: background/sleep -> decoder released within ~2 s, no host spin, foreground/wake -> new decoder + IDR within ~5 s. |
| G9 | ADB unplug/replug contract | M2 pinned behavior: host keeps output/state alive and **does not** auto-re-add a reverse tunnel removed by USB unplug; next `start` does. M3 exit mentions "ADB unplug/replug" without changing that contract. Also `adb::launch_app` force-stops/relaunches; no device-loss watcher or tunnel restore exists. | Acceptance outcome is undefined: keeping output alive after unplug is expected, but after replug the app cannot reach the host without a restored reverse tunnel (or relaunch). | Pin one contract for M3. Recommended: host detects client disconnect and (only while running, not during active stream) watches for the device and, if its own exact `tcp:<port>` mapping is gone and the same serial returns, re-adds only `tcp:<port>` and relaunches the app with the same port/token; never touches other mappings; logs `device lost: <serial>`, `device returned: <serial>`, `tunnel restored: tcp:<port>`; if the app socket already reconnects after replug (adb reverse may persist on some transports), accept that too. Alternative: explicitly document "replug does not auto-recover; run `vt-host stop`/`start`", and have the script/plan test that documented path. Either way, no hang/crash/stuck encoder, output/state coherent, exact cleanup on stop. |
| G10 | Host restart/app retry | Brief says app retries old port/token and `vt-host start` is supported recovery because new host force-stops/relaunches app. But `StreamSession` treats `auth_failed`/protocol mismatch as **fatal** and stops retrying; if a host is restarted with the same runtime dir but app not relaunched (e.g. `--no-launch`), the tablet shows fatal error until manual relaunch. Also host SIGKILL leaves stale state; next `start` recovers it. No exact timing/markers for "app sees host down -> retry" vs "new host relaunches". | Test must distinguish expected app waiting during host downtime from expected fresh launch on host restart. | Document: while host is down/connection refused the app retries every 400–500 ms; when `vt-host start` launches the app, force-stop + new intent replaces the old process so stale token/port fatal state is cleared; with `--no-launch` the operator must run the printed launch command after host restart. Host logs `stale state:`, `stale cleanup:`, `output created` as in M2; app logs `VTMain waiting`/`stream started` with session id. Verification checks stale status (exit 3), recovery, no orphan, tablet resumes within ~10 s. |
| G11 | Color contract and stimulus | Brief requires VUI BT.709/tv, `ffprobe` check, "if possible" screenshot comparison, host logs `color=bt709/tv` in `stream_start` and periodic stats, no Android override. No exact log line, no stats-file color field, no deterministic color chart or capture procedure (host `capture` writes PPM from live output; `record --source test-pattern` does not exercise capture/decoder). | Verification cannot assert `color=` markers that are not specified; screenshot comparison needs a repeatable chart and comparison method. | Pin: host prints `color=bt709/tv` on the `streaming ...` line and in every `stream:`/`stream summary:` line and `color={"primaries":"bt709",...}` in `stream_start` log/stats; `--stats-file` lines include `color=bt709/tv` or `color` object. Add a documented way to display a known color chart/pattern on the virtual output for the tablet (e.g., a small generated chart window or documented `smptebars`/HTML page placed on `vt-*`), and state that PPM capture + `ffprobe` + operator photo/comparison are the evidence. Android logs decoder color config (already visible in CCodec lines) and must not set color overrides unless a documented OEM quirk requires it. |
| G12 | Stats/log file schema | `--stats-file` fields are listed in prose with a trailing `?`, no exact key set/types/timestamp format, no final-summary marker, no file open mode (truncate per host run or append), no `session_id` source, no behavior across multiple sessions, no redaction rule for auth token, no schema for `vt-host status` metrics, no `--stats-interval` bounds. | Script must parse JSON lines robustly; ambiguous schema means false FAILs or accepting malformed output. Auth token is currently printed to stdout; must not leak into stats/packaging. | Pin JSONL schema, e.g. interval: `{"type":"interval","timestamp":"2026-...Z","session_id":"<hex>","capture_fps":60.0,"capture_drops":0,"send_fps":60.0,"send_mbps":12.0,"capture_to_send_avg_ms":21.5,"capture_to_send_max_ms":48.0,"color":"bt709/tv"}`; final line `{"type":"summary", ... same fields ..., "duration_s":300.0}`. One file per host run opened with create/truncate (or append pinned) with 0600, flush per line, no token, `--stats-interval` integer 1..3600 default 5. Include interval lines even when stalled (zeros). `status` adds current/last session metrics fields (`session_id`, `send_fps`, `send_mbps`, `capture_fps`, `capture_drops`, `last_summary_at` or `-`). Expand `--verbose` contract (per-frame/NAL to stderr only, never default). |
| G13 | Packaging / setup scripts | `scripts/setup-host.sh` and `scripts/package.sh` do not exist; dist layout, version source, release vs debug APK, reproducibility/checksums, exit codes, network/sudo behavior, and cleanliness (no secrets/state/build caches) are unspecified. README still describes M2. | Packaging acceptance must run the script and verify dist contents/install from dist; without a contract the check is arbitrary. | Pin: `scripts/setup-host.sh` is check/guidance only or explicit install flag (no silent sudo/apt); prints required tool/version checks for rust/cargo/ffmpeg/h264_vaapi/libx264/hyprctl/adb/JDK17/Android SDK; exit 0 when ready, nonzero with per-tool guidance otherwise. `scripts/package.sh` builds `--release` host + APK (state debug/release), writes `dist/virtualtablet-<version>/` with `vt-host`, `virtualtablet.apk`, `scripts/` (setup/install/build), `README.md`, relevant `docs/`, and `SHA256SUMS` + `manifest.txt`; prints version and dist path; fails nonzero on missing prerequisite; excludes `.git`, `target`, `.gradle`, `state.json`, `host.lock`, logs, tokens, key material. Pin M3 version in Cargo.toml/build.gradle/README (currently `0.1.0-m1`). Script must run from repo root and from arbitrary cwd without interactive prompts. |
| G14 | Version/help/readme truth | Host `--version`/banner is M2; `about` mentions M2; Android versionName `0.1.0-m1`; README status says M2; protocol README says v1 implemented for M1 and omits M3 fields. | `VT_EXPECTED_VERSION` checks and user-facing setup docs need current M3 identifiers; docs are acceptance artifacts. | Bump version consistently (suggest `0.3.0-m3`), update help/about/README setup-run-status-stop-troubleshooting-reboot sections, document protocol extension (optional fields, still protocol 1 framing) and rotation limitation/ADB replug behavior. |
| G15 | Device-free negotiation/loopback tests | Existing `server_flow.rs` only uses test-pattern `hello` with legacy fields; no scripted loopback client in repo; `--no-adb` live still requires real Hyprland. Android has no unit tests. | Testing negotiation rules, rotation mode changes, `--stats-file`, and fallback without the tablet/touchy device requires unit/integration test seams; otherwise every edge case needs manual device runs. | Add Rust unit tests for the pure selection function and state/recreation using fake `hyprctl`/`adb`; extend `server_flow.rs` with a loopback client sending new `DeviceInfo` fields and asserting `stream_start.width/height/fps` and logs; add stats-file parser/round-trip tests. Optionally provide a documented `--simulate-device-mode`/test-client script aid (not required for production). Android: add lifecycle/session-id log markers and a device-test checklist; unit-test pure negotiation/device-info formatting helpers if extracted. |
| G16 | Static capture cadence / animated stimulus | M2/M3 never pinned whether a static Hyprland output produces frames continuously or only on damage; one-hour soak requires 60 fps sustained. No test aid places a deterministic animated window/clock on `vt-*`. | If capture is damage-only, a static desktop will make fps/soak checks fail or need an explanation; verification needs reproducible moving content. | Pin expected cadence and document a stimulus procedure (moving window/clock on the virtual output; pointer motion; or host-provided `--test-pattern-overlay` / debug window). Plan runs the soak with animated content on the virtual output and records how it was placed (`hyprctl` dispatch or operator). |
| G17 | Tablet reboot lifecycle | Exit requires "tablet reboot, then stable session"; brief has no procedure/contract for boot completion, ADB authorization after reboot, app launch after reboot, or host state across reboot. | Reboot can leave adb unauthorized/locked; Verification needs deterministic setup and evidence. | Document reboot procedure: operator unlocks tablet, confirms `adb devices` shows `device` (authorization persists if previously accepted), optional `adb reboot` manual, wait `getprop sys.boot_completed` = 1, record boot id/uptime; then `vt-host start` must launch the app and stream at native mode; stale host state (if any) recovered by `start`/`stop`. No auto-start on boot expected; document that host is the launcher. |
| G18 | Safety of new automation | M3 adds tunnel-restore/output-recreate logic; script must not remove mappings/outputs or toggle device state. | Regression could touch `tcp:27100`, unrelated `DP-*` outputs, or other processes. | Keep M2 ownership guards: only exact `vt-<pid>-<hex>` output in valid state, only own exact `tcp:<port>` for tunnel restore/cleanup, refuse foreign/malformed state, transactional flags; log every destructive action with exact target; script snapshots and reports, never repairs. |

## 3. Required host features and contracts (priority order)

1. **Protocol doc + Android `hello` fields**: document the four optional
   `DeviceInfo` fields in `protocol/README.md`; have Android send them
   landscape-canonicalized from `Display.Mode` (`physicalWidth/Height`,
   `supportedModes` refresh rates, preferred refresh) and keep defaults valid.
2. **CLI + pure negotiation function**: `start --mode auto|native|fixed`,
   `--target-fps`, `--max-width/--max-height`, keep `--width/--height/--fps`
   for fixed; deterministic selection with logged `negotiation:` marker and
   fallback reasons; reject invalid/conflicting args; unit tests.
3. **Negotiation-timed output lifecycle**: define when the virtual output is
   created relative to first `hello`, keep it alive across reconnects with the
   same mode, recreate only between sessions if mode changes (new/owned name,
   atomic state updates, `output recreated:`/cleanup markers), and ensure
   `stream_start` width/height/fps always equal actual output and encoder.
   Never touch unrelated outputs; add fake-`hyprctl` contract tests.
4. **Color observability**: `color=bt709/tv` on `streaming ...`, `stream:` and
   `stream summary:` lines (and stats file); keep `stream_start.color` object;
   VUI kept on both encoders; documented chart/stimulus for live capture.
5. **Stats/log collection**: `--stats-interval`, `--stats-file` JSONL interval
   + final summary schema (no token in file), `--verbose`, `status` session
   metrics fields, stable reconnect/disconnect/device-loss/tunnel-restore
   markers.
6. **ADB unplug/replug policy**: implement and document either automatic exact
   tunnel restore + relaunch on device return, or explicit documented
   limitation requiring stop/start; ensure no spin/hang, encoder/capture
   teardown on disconnect, output/state alive while waiting, exact cleanup on
   stop/signal; log device serial/port events.
7. **Host restart recovery contract**: stale state recovery via next `start`
   (already M2) and via `stop`; log markers; no stale output/tunnel/children;
   process-tested with fake tools and real device run.
8. **Packaging/setup**: `scripts/setup-host.sh`, `scripts/package.sh` with
   pinned CLI/exit codes/dist layout/`SHA256SUMS`/`manifest.txt`; version bump
   to M3; clean dist with no secrets/state/build artifacts; README setup,
   build, install, run, status, stop, troubleshooting, tablet reboot, rotation
   limitation/ADB policy; protocol/README extension.
9. **Testability aid**: scripted loopback client / unit tests for negotiation
   and stats schema; deterministic animated-window procedure for soak.

## 4. Required Android features and contract

1. **Physical-mode reporting in `hello`**: `display_mode_width/height`
   (landscape-canonicalized physical mode), `supported_refresh_rates`,
   `preferred_refresh_rate`; keep existing fields; log reported values in
   `VTMain`/`VTSession` for verification.
2. **Panel mode/refresh request**: existing `applyRefreshRate` +
   `Surface.setFrameRate` must use negotiated stream fps/geometry; log
   `applyRefreshRate` result and surface dims; never scale video (SurfaceView
   fill/letterbox only).
3. **Rotation**: explicit landscape-only limitation or real rotation support
   with `surfaceChanged` logging (`WxH`), session restart/reconnect and new
   mode negotiation; no crash/black screen on reverse landscape; README
   documents behavior. Remove/adjust `sensorLandscape` only if rotation is
   supported and tested.
4. **Background/sleep lifecycle**: stop session/decoder promptly on
   `onStop`/background/sleep; restart on foreground/wake when surface valid;
   avoid crash if surface destroyed during sleep; log
   `VTMain lifecycle: onPause/onStop/onStart/onResume/surfaceDestroyed/
   surfaceCreated/surfaceChanged`; bounded reconnect with IDR; no CPU spin.
5. **Waiting/status overlay**: show port, connection state, last error, and
   session id when available; log codec name and surface dimensions on session
   start; keep stats overlay.
6. **Host restart compatibility**: continue retrying connection-refused with
   same port/token; on fatal auth/protocol error stop retrying and show reason
   (host relaunches new app instance); document that host `start` is supported
   recovery path and `--no-launch` needs printed launch command after restart.
7. **Error/lifecycle logging**: stable logcat markers for above events without
   E/F noise; no decoder errors over one-hour soak; harmless MediaCodec
   release warnings counted separately.

## 5. Verification plan implications

`docs/verification/m3-plan.md` and `scripts/verify/m3-acceptance.sh` assume the
contracts above. Until they are pinned/implemented, the script records
`PENDING` placeholders; the plan lists the exact checks and evidence required
for M3 acceptance.
