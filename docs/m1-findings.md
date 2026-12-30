# M1 — Walking skeleton findings

_Draft while the 10-minute run is in progress; final numbers filled in below._

## What was built

- `host/` Rust workspace member `vt-host`:
  - `protocol.rs`: protocol v1 binary media framing and JSON control messages, tests.
  - `annexb.rs`: incremental Annex B NAL/AUD reader, tests with chunked input.
  - `encoder.rs`: supervised FFmpeg child process, VAAPI (`h264_vaapi`, Main,
    CBR, no B-frames, AUD, 1 s GOP) and libx264 fallback, tests.
  - `adb.rs`: device discovery/selection, reverse tunnel setup/removal, app launch, tests.
  - `server.rs`: localhost-only TCP server, 15 s hello / 10 s ready timeouts,
    token auth, SPS/PPS once per connection, per-frame PTS, stats logging.
  - `main.rs`: `vt-host start` and `vt-host record` CLI.
- `android/` Kotlin app (`dev.virtualtablet`, minSdk 30, no AndroidX):
  - `protocol/Protocol.kt`: binary header reader shared with protocol v1.
  - `stream/StreamSession.kt`: socket, handshake, MediaCodec decoder, bounded
    queue, drop-to-keyframe, keyframe requests, stats, reconnect loop.
  - `MainActivity.kt`: full-screen immersive `SurfaceView`, stats overlay,
    keep-screen-on, 60 Hz mode selection when stream starts.
- `protocol/README.md`: protocol v1 specification.
- `scripts/build-android.sh`, `scripts/install-android.sh`.
- `host/tests/server_flow.rs`: TCP integration tests.

## Design notes

- **Separate control framings.** Client → host control is newline JSON (simple to
  debug, easy to extend with input messages later); host → client is a compact
  16-byte binary header + payload for every message, including JSON control
  messages. Only `127.0.0.1` binding + per-session random 128-bit token.
- **Parameter sets out of band.** SPS/PPS are sent as separate typed messages
  before the first frame and stripped from the access units; the client configures
  MediaCodec with `csd-0`/`csd-1`. Every frame is a complete Annex B access unit.
- **Timestamps.** M1 test source uses frame-index PTS. The tablet uses socket
  arrival time as codec PTS so stats measure receipt → decoded output, not
  encoder pacing.
- **Queue and recovery.** 8-frame queue; when full, clear it, discard until the
  next keyframe, request one at most per second. Host counts requests; FFmpeg
  CLI cannot force an IDR, so recovery is bounded by the 1 s GOP.
- **Display refresh.** App requests the panel's 60 Hz mode when a 60 fps stream
  starts (Android `preferredDisplayModeId`); host logs show the tablet reporting
  60 Hz on reconnect. This avoids showing 60 fps content on the default 90 Hz panel.

## Verification

### Build and unit tests

- `cargo test --workspace` (results below).
- Android: `./scripts/build-android.sh` → `BUILD SUCCESSFUL`, APK installed with
  `adb install -r`.

### 20-second smoke run (VAAPI, 1920×1200@60, 12 Mbps)

- `tablet ready: XPPen MNP1095 (Android 14, SDK 34) display 1920x1118 @ 90 Hz, codecs [h264]`
- First session: initial 59-frame drop at startup (FFmpeg `-re` startup burst),
  one keyframe request, then 59.8–60.0 fps shown, 59 frames dropped total over
  1200 frames, decoder `c2.mtk.avc.decoder`.
- Decode latency (socket receipt → codec output): ~19–29 ms average, ~21–36 ms max.

### Reconnect run (three 8-second sessions on one host process)

- Host accepted three consecutive authenticated sessions from the same running
  app (decoder recreated per connection); each started with SPS/PPS + IDR.
- Tablet reported 60 Hz after the first session.
- After Ctrl-C, `adb reverse --list` no longer contained the host's port (the
  pre-existing unrelated `tcp:27100` mapping was untouched).
- Only Android runtime log noise observed: harmless `MediaCodec: no metrics
  handle found` warnings on codec release.

### Final M1 acceptance run (frozen artifacts, 2026-12-29)

Verification-owned artifacts: `docs/verification/m1-plan.md`,
`scripts/verify/m1-acceptance.sh`, `docs/verification/m1-report.md`.

- Host binary sha256: `bc197c0b1610e8dd379039520a4d3f9453dfeef1aafa14868090ac592ed9c7da`
- APK sha256: `26b330b8b3066f433eda847aba3eb4fb0d3cfd28123df345d8994d37e12c6043`
  (`dev.virtualtablet` `0.1.0-m1`, compileSdk/targetSdk 35, minSdk 30)
- Tablet: XP-Pen MNP1095 (`XCD1101AC825403908`), Android 14/API 34, `c2.mtk.avc.decoder`
- **Soak 600 s:** `stream summary: 36000 frames, 901.24 MB sent, 599.5 s, 60.0 fps average`
  - shown fps min/avg/max: 57.60 / 60.00 / 63.50
  - decode avg snapshot min/avg/max: 17.80 / 31.10 / 35.50 ms
  - decode max snapshot: 20.40 / 38.41 / 55.00 ms
  - 596 stats snapshots; dropped constant at 59 (all at startup); steady-state drops 0
  - 1 startup keyframe request; ~60.00 fps / ~12.02 Mbps steady-state stream rate
- **Smoke 30 s:** 1800 frames, 45.02 MB, 29.5 s, 61.0 fps avg; shown fps avg 60.03;
  steady-state drops 0; 1 keyframe request
- **Reconnect 3×8 s:** 3 authenticated sessions, 3 IDR-started summaries each
  `480 frames, 12.04 MB, 7.5 s`; 3 decoder create/stop/release cycles; shown fps
  avg 59.92; SIGINT exit 0; cleanup verified. One expected WARN: `stop requested`
  absent because SIGINT arrived in the accept loop between sessions 3 and cleanup.
- **Record:** x264 and VAAPI both produced `h264 / Main / 1920x1200 / yuv420p`,
  `range=tv`, `space=bt709`, `transfer=bt709`, `primaries=bt709`, 300 frames each
  over 5 s.
- **Logcat:** 0 decoder errors, 0 fatal crashes, 0 `AndroidRuntime E/F`, 0 app
  `E/F`; only harmless `MediaCodec: no metrics handle found` warnings (1/1/3).
- **Cleanup:** every run removed the random host reverse mapping; unrelated
  `tcp:27100` mapping remained byte-identical; no lingering `vt-host`/encoder;
  app stayed alive.
- **Verdict:** M1 acceptance **PASS** (133 PASS, 1 expected WARN, 0 FAIL).

Non-blocking risks carried forward (see report):
- Startup burst drops ~59 frames once per session due to FFmpeg `-re` pacing; then
  no drops in steady state. Real M2 capture should not have this burst.
- Host `hello` logs a stale 90 Hz until the surface is recreated; the tablet
  settled at 60 Hz and `applyRefreshRate` reported `already-current`.
- `request_keyframe` remains advisory; recovery is bounded by the 1 s GOP.
- Measured latency is socket receipt → decoder output (~17.8–35.5 ms avg); true
  glass-to-glass still needs capture/encode/USB/scanout measurement in M2.
- No Android unit tests yet.
