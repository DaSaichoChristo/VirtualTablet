//! Rawvideo stdin -> FFmpeg -> Annex B pipeline smoke test (no display needed).

use std::io::{Read, Write};
use std::process::Command;
use vt_host::annexb::AccessUnitReader;
use vt_host::encoder::{spawn_stream_encoder, EncodeConfig, EncoderKind, InputMode};

#[test]
fn rawvideo_pipe_encodes_to_annexb_and_probes_as_h264() {
    let width = 64u32;
    let height = 48u32;
    let fps = 10u32;
    let frames = 5usize;
    let config = EncodeConfig {
        width,
        height,
        fps,
        bitrate_bps: 300_000,
        encoder: EncoderKind::X264,
        input: InputMode::RawVideo {
            width,
            height,
            fps,
            pix_fmt: "bgr0".to_string(),
        },
        gop_seconds: 1,
        limit_seconds: None,
        realtime: false,
        ..EncodeConfig::default()
    };

    let mut child = spawn_stream_encoder(&config).expect("spawn ffmpeg");
    let mut stdin = child.stdin.take().expect("rawvideo stdin must be piped");
    let mut stdout = child.stdout.take().expect("stdout must be piped");

    let frame_bytes = (width * height * 4) as usize;
    for index in 0..frames {
        let mut frame = vec![0u8; frame_bytes];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let offset = (y * width as usize + x) * 4;
                frame[offset] = (x * 4 + index * 20) as u8; // B
                frame[offset + 1] = (y * 5) as u8; // G
                frame[offset + 2] = (index * 40) as u8; // R
            }
        }
        stdin.write_all(&frame).expect("write raw frame");
    }
    drop(stdin);

    let mut output = Vec::new();
    stdout.read_to_end(&mut output).expect("read h264");
    let status = child.wait().expect("wait ffmpeg");
    assert!(status.success(), "ffmpeg failed: {status}");
    assert!(!output.is_empty());

    let mut reader = AccessUnitReader::new(output.as_slice());
    let mut count = 0usize;
    let mut first_keyframe = false;
    while let Some(au) = reader.next_access_unit().expect("parse access unit") {
        if count == 0 {
            first_keyframe = au.keyframe;
        }
        count += 1;
    }
    assert_eq!(count, frames, "one access unit per raw input frame");
    assert!(first_keyframe, "first access unit must be an IDR");

    let path = std::env::temp_dir().join(format!("vt-rawvideo-test-{}.h264", std::process::id()));
    std::fs::write(&path, &output).expect("write temp h264");
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_entries",
            "stream=codec_name,profile,width,height,nb_read_frames,color_range,color_space,color_transfer,color_primaries",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(&path)
        .output();
    let _ = std::fs::remove_file(&path);
    let probe = probe.expect("run ffprobe");
    assert!(probe.status.success(), "ffprobe failed");
    let text = String::from_utf8_lossy(&probe.stdout);
    assert!(text.contains("codec_name=h264"), "ffprobe: {text}");
    assert!(text.contains("profile=Main"), "ffprobe: {text}");
    assert!(text.contains("width=64"), "ffprobe: {text}");
    assert!(text.contains("height=48"), "ffprobe: {text}");
    assert!(
        text.contains(&format!("nb_read_frames={frames}")),
        "ffprobe: {text}"
    );
    assert!(text.contains("color_range=tv"), "ffprobe: {text}");
    assert!(text.contains("color_space=bt709"), "ffprobe: {text}");
    assert!(text.contains("color_transfer=bt709"), "ffprobe: {text}");
    assert!(text.contains("color_primaries=bt709"), "ffprobe: {text}");
}
