# BLASTBufferQueue acquire-noise findings (M3)

_Date: 2026-12-30 (UTC). Owner: Verification team._

## Exact log line

```text
E BLASTBufferQueue: [SurfaceView[dev.virtualtablet/dev.virtualtablet.MainActivity]#1](f:1,a:4) acquireNextBufferLocked: Can't acquire next buffer. Already acquired max frames 4 max:2 + 2
```

The line appears as `E BLASTBufferQueue` in filtered logcat during the M3 r2
runs (32 lines over the one-hour soak, ~1 per 2 minutes, sporadic; 3 in the
canonical reconnect run; 1 in the background/sleep run). It is always the same
SurfaceView buffer-acquire message.

## Meaning

`BLASTBufferQueue.acquireNextBufferLocked()` is SurfaceFlinger's per-surface
BufferQueue acquire path on Android 14. The `mSurfaceView` owns a small
max-acquired-frames budget; when the SurfaceView's buffer-release/acquire
cadence momentarily outruns the app's render/queue loop, SurfaceFlinger logs
this error instead of acquiring another frame for compositing. It is an
emitted E-level diagnostic from SurfaceFlinger's buffer-queue bookkeeping, not
a decode failure, a codec error, or a crash.

## Why it is benign for this app

Virtual Tablet renders decoded H.264 output onto a `SurfaceView` fed by a
hardware decoder (`c2.mtk.avc.decoder`) at ~60 fps. The error only reflects the
SurfaceView occasionally declining to acquire an extra buffer under a brief
acquire/release race; it does not drop the decoded frame, stall the decoder, or
interrupt the stream. There is no corresponding `CCodec`/`CCodecBuffers`/
`MediaCodec` E/F line, no `FATAL EXCEPTION`/crash, and no host-side error.
The lines occurred non-bursted across the hour (11 of 12 five-minute buckets)
and never coincided with any frame drop, fps dip, or latency excursion.

## Evidence of zero visible impact

One-hour r2 soak (`/tmp/vt-verify-m3-r2/20261230T001613Z-soak/`):

- **Frames:** 215,356 of 215,358 received frames rendered; tablet `dropped = 0`
  throughout (steady-state drop delta 0; host capture drops 6/215,415 =
  0.003%, bounded warmup-related WARN, unrelated to BLAST lines).
- **Frame rate:** tablet shown fps mean **59.88** (median 59.90, no sustained
  <55; longest consecutive <55 run 5 samples ≈5 s at startup); host send
  59.84 fps / 11.98 Mbps (avg); capture 59.84 fps.
- **Latency:** tablet decode avg **34.83 ms**; host capture-to-send avg
  **41.71 ms** with no growth (first-quarter 41.60 ms vs last-quarter
  41.67 ms).
- **Errors:** 0 non-BLAST decoder E/F; 0 fatal/crash markers; 0 host error or
  panic lines; 1 harmless `MediaCodec: no metrics handle found` warning.
- **Intact stream:** native 1920x1200@60 H.264 Main, BT.709 limited range,
  one session for the hour, clean cleanup/safety.

Under the refined criterion (C4 / SOAK-2, dated 2026-12-30, orchestrator+user
approved), BLAST acquire-noise is accepted only with this zero-visible-impact
evidence; absent it, any BLAST E line remains FAIL.

## Eliminating the line entirely

The line cannot be eliminated by decoder/encoder tuning without removing the
`SurfaceView` path that triggers this acquire race. Full elimination would
require a render rewrite to a `SurfaceTexture` + OpenGL/vsync-driven render
loop (explicit buffer release/acquire pacing to the display vsync) instead of
the current `SurfaceView`/SurfaceFlinger default pacing. That is out of scope
for M3 and was not undertaken; the refined criterion accepts the residual
noise with the zero-impact gate documented above.
