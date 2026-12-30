//! Device-free frame-skip tests using the production memcmp change gate,
//! `LatestFrame` slot and real FFmpeg/libx264 encoding.
//!
//! Limitation: the real wlr-screencopy path needs a Wayland/Hyprland compositor
//! and cannot run device-free. Production capture uses the same
//! `FrameGate`/`publish_captured` code exercised here with synthetic static and
//! animated raw BGRX frames.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use vt_host::annexb::AccessUnitReader;
use vt_host::capture::{publish_captured, CaptureStats, FrameGate, LatestFrame};
use vt_host::encoder::{spawn_stream_encoder, EncodeConfig, EncoderKind, InputMode};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const FPS: u32 = 60;
const FRAMES: usize = 60;

#[derive(Clone, Copy)]
enum Stimulus {
    Static,
    Animated,
}

#[derive(Debug)]
struct SimResult {
    published: u64,
    skipped: u64,
    encoded: usize,
    dropped: u64,
    elapsed: Duration,
}

impl SimResult {
    fn send_fps(&self) -> f64 {
        self.published as f64 / self.elapsed.as_secs_f64().max(1e-9)
    }
}

fn simulate(stimulus: Stimulus, skip_unchanged: bool) -> SimResult {
    let config = EncodeConfig {
        width: WIDTH,
        height: HEIGHT,
        fps: FPS,
        bitrate_bps: 300_000,
        encoder: EncoderKind::X264,
        input: InputMode::RawVideo {
            width: WIDTH,
            height: HEIGHT,
            fps: FPS,
            pix_fmt: "bgr0".to_string(),
        },
        gop_seconds: 1,
        limit_seconds: None,
        realtime: true,
        ..EncodeConfig::default()
    };
    let mut child = spawn_stream_encoder(&config).expect("spawn ffmpeg");
    let mut stdin = child.stdin.take().expect("rawvideo stdin must be piped");
    let mut stdout = child.stdout.take().expect("stdout must be piped");
    let stdout_thread = thread::spawn(move || {
        let mut output = Vec::new();
        stdout.read_to_end(&mut output).expect("read h264");
        output
    });

    let sink = Arc::new(LatestFrame::new());
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let sink = sink.clone();
        let stop = stop.clone();
        thread::spawn(move || {
            while let Some(frame) = sink.take(&stop) {
                stdin.write_all(&frame.data).expect("write raw frame");
                sink.recycle(frame.data);
            }
        })
    };

    let stats = CaptureStats::default();
    let mut gate = FrameGate::new(skip_unchanged);
    let epoch = Instant::now();
    let frame_period = Duration::from_nanos(1_000_000_000 / FPS as u64);
    let mut frame = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
    for (index, byte) in frame.iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }

    for index in 0..FRAMES {
        let target = epoch + frame_period * index as u32;
        let now = Instant::now();
        if target > now {
            thread::sleep(target - now);
        }
        if matches!(stimulus, Stimulus::Animated) {
            let offset = ((index * 37) % (frame.len() - 4)) & !3;
            frame[offset] = frame[offset].wrapping_add(17);
            frame[offset + 1] = frame[offset + 1].wrapping_add(29);
            frame[offset + 2] = frame[offset + 2].wrapping_add(43);
        }
        publish_captured(&mut gate, &sink, &stats, &frame, epoch);
    }
    let elapsed = epoch.elapsed();

    sink.close();
    stop.store(true, Ordering::SeqCst);
    writer.join().expect("encoder writer thread");
    let output = stdout_thread.join().expect("encoder reader thread");
    let status = child.wait().expect("wait ffmpeg");
    assert!(status.success(), "ffmpeg failed: {status}");

    let mut reader = AccessUnitReader::new(output.as_slice());
    let mut encoded = 0usize;
    while reader
        .next_access_unit()
        .expect("parse encoded access units")
        .is_some()
    {
        encoded += 1;
    }

    SimResult {
        published: stats.frames.load(Ordering::Relaxed),
        skipped: stats.skipped.load(Ordering::Relaxed),
        encoded,
        dropped: sink.dropped(),
        elapsed,
    }
}

#[test]
fn static_stimulus_skips_unchanged_frames_and_animates_at_60fps() {
    let static_skipping = simulate(Stimulus::Static, true);
    eprintln!(
        "frame_skip static: {static_skipping:?} send_fps={:.2}",
        static_skipping.send_fps()
    );
    assert_eq!(
        static_skipping.dropped, 0,
        "sink must not drop animated frames: {static_skipping:?}"
    );
    assert_eq!(static_skipping.published, 1, "only first frame is sent");
    assert_eq!(static_skipping.encoded, 1, "only first frame is encoded");
    assert!(
        static_skipping.skipped >= (FRAMES as u64 - 2),
        "static stimulus must skip nearly every frame: {static_skipping:?}"
    );
    assert!(
        static_skipping.send_fps() < 2.0,
        "static stimulus must be near-zero send fps: {static_skipping:?}"
    );

    let animated = simulate(Stimulus::Animated, true);
    eprintln!(
        "frame_skip animated: {animated:?} send_fps={:.2}",
        animated.send_fps()
    );
    assert_eq!(animated.skipped, 0, "animated frames are never skipped");
    assert_eq!(animated.published, FRAMES as u64);
    assert_eq!(animated.encoded, FRAMES);
    assert_eq!(animated.dropped, 0);
    let fps = animated.send_fps();
    assert!(
        (45.0..=75.0).contains(&fps),
        "animated stimulus should stream ~60 fps, got {fps:.2}: {animated:?}"
    );

    let static_disabled = simulate(Stimulus::Static, false);
    eprintln!(
        "frame_skip static(disabled): {static_disabled:?} send_fps={:.2}",
        static_disabled.send_fps()
    );
    assert_eq!(static_disabled.skipped, 0);
    assert_eq!(static_disabled.published, FRAMES as u64);
    assert_eq!(static_disabled.encoded, FRAMES);
    assert!(
        (45.0..=75.0).contains(&static_disabled.send_fps()),
        "skip-unchanged=false must restore ~60 fps publishing: {static_disabled:?}"
    );
}
