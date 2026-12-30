//! End-to-end tests for the host session server over real TCP.
//!
//! These use FFmpeg's libx264 at a tiny resolution so they run quickly and do
//! not depend on a VAAPI device or an attached tablet.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use vt_host::annexb::nal_type;
use vt_host::encoder::{EncodeConfig, EncoderKind, InputMode};
use vt_host::input::InputHost;
use vt_host::protocol::{
    decode_client_line, decode_media_header, encode_client_line, ClientMessage, ColorInfo,
    DeviceInfo, HostMessage, MediaHeader, FLAG_KEYFRAME, MSG_FRAME, MSG_JSON, MSG_PPS, MSG_SPS,
    PROTOCOL_VERSION,
};
use vt_host::server::{run_server, ServerConfig};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn test_config(once: bool) -> ServerConfig {
    ServerConfig {
        encode: EncodeConfig {
            width: 320,
            height: 240,
            fps: 10,
            bitrate_bps: 400_000,
            encoder: EncoderKind::X264,
            input: InputMode::TestPattern {
                pattern: "testsrc2".to_string(),
            },
            gop_seconds: 1,
            limit_seconds: Some(2),
            realtime: false,
            ..EncodeConfig::default()
        },
        token: TOKEN.to_string(),
        once,
        source_label: "test-pattern/testsrc2".to_string(),
        capture: None,
        stats_interval: Duration::from_secs(5),
        stats_file: None,
        verbose: false,
        skip_unchanged: true,
        input: Arc::new(InputHost::disabled()),
    }
}

fn hello(protocol: u32, token: &str) -> String {
    encode_client_line(&ClientMessage::Hello {
        protocol,
        token: token.to_string(),
        device: DeviceInfo {
            manufacturer: "Test".to_string(),
            model: "FakeTablet".to_string(),
            android_release: "14".to_string(),
            sdk: 34,
            display_width: 320,
            display_height: 240,
            refresh_hz: 60.0,
            display_mode_width: 320,
            display_mode_height: 240,
            supported_refresh_rates: vec![60.0],
            preferred_refresh_rate: 60.0,
        },
        codecs: vec!["h264".to_string()],
        input: None,
    })
    .unwrap()
}

fn read_message(stream: &mut TcpStream) -> std::io::Result<(MediaHeader, Vec<u8>)> {
    let mut raw = [0u8; 16];
    stream.read_exact(&mut raw)?;
    let (header, length) = decode_media_header(&raw).map_err(|e| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, format!("bad header: {e}"))
    })?;
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload)?;
    Ok((header, payload))
}

fn read_json(stream: &mut TcpStream) -> HostMessage {
    let (header, payload) = read_message(stream).expect("read host message");
    assert_eq!(header.msg_type, MSG_JSON);
    serde_json::from_slice(&payload).expect("host JSON")
}

fn annexb_nal_types(payload: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut i = 0;
    while i + 3 <= payload.len() {
        if payload[i..].starts_with(&[0, 0, 0, 1]) {
            if i + 4 < payload.len() {
                types.push(payload[i + 4] & 0x1f);
            }
            i += 4;
        } else if payload[i..].starts_with(&[0, 0, 1]) {
            if i + 3 < payload.len() {
                types.push(payload[i + 3] & 0x1f);
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    types
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

fn send_line(stream: &mut TcpStream, line: &str) {
    stream.write_all(line.as_bytes()).unwrap();
    stream.flush().unwrap();
}

fn start_server(config: ServerConfig) -> (u16, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let handle = thread::spawn(move || {
        run_server(listener, &config, &thread_stop).expect("server loop");
    });
    (port, stop, handle)
}

#[test]
fn happy_path_handshake_then_sps_pps_and_frames() {
    let (port, stop, handle) = start_server(test_config(true));
    let mut stream = connect(port);

    send_line(&mut stream, &hello(PROTOCOL_VERSION, TOKEN));
    match read_json(&mut stream) {
        HostMessage::StreamStart {
            protocol,
            codec,
            profile,
            width,
            height,
            fps,
            bitrate,
            gop_frames,
            color,
            source,
            ..
        } => {
            assert_eq!(protocol, PROTOCOL_VERSION);
            assert_eq!(codec, "h264");
            assert_eq!(profile, "main");
            assert_eq!((width, height, fps), (320, 240, 10));
            assert_eq!(bitrate, 400_000);
            assert_eq!(gop_frames, 10);
            assert_eq!(color, ColorInfo::bt709_limited());
            assert_eq!(source, "test-pattern/testsrc2");
        }
        other => panic!("expected stream_start, got {other:?}"),
    }

    send_line(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );

    let (sps_header, sps) = read_message(&mut stream).unwrap();
    assert_eq!(sps_header.msg_type, MSG_SPS);
    assert_eq!(nal_type(&sps), Some(7));

    let (pps_header, pps) = read_message(&mut stream).unwrap();
    assert_eq!(pps_header.msg_type, MSG_PPS);
    assert_eq!(nal_type(&pps), Some(8));

    let (first_header, first_payload) = read_message(&mut stream).unwrap();
    assert_eq!(first_header.msg_type, MSG_FRAME);
    assert_eq!(first_header.flags & FLAG_KEYFRAME, FLAG_KEYFRAME);
    assert_eq!(first_header.pts_us, 0);
    let first_nals = annexb_nal_types(&first_payload);
    assert!(first_payload.starts_with(&[0, 0, 0, 1]));
    assert!(
        first_nals.contains(&9),
        "first access unit needs an AUD: {first_nals:?}"
    );
    assert!(
        first_nals.contains(&5),
        "first access unit must be IDR: {first_nals:?}"
    );
    assert!(
        !first_nals.contains(&7) && !first_nals.contains(&8),
        "SPS/PPS belong out of band"
    );

    let mut frames = 1u64;
    let mut saw_non_key = false;
    let mut last_key_pts = 0u64;
    let mut request_sent = false;
    loop {
        let message = read_message(&mut stream);
        let Ok((header, payload)) = message else {
            break; // encoder finished and the server closed the connection
        };
        if header.msg_type == MSG_JSON {
            continue;
        }
        assert_eq!(header.msg_type, MSG_FRAME);
        assert!(!payload.is_empty());
        let keyframe = header.flags & FLAG_KEYFRAME != 0;
        if keyframe && frames > 1 {
            assert!(header.pts_us > last_key_pts);
            last_key_pts = header.pts_us;
            // Exercise keyframe requests and stats while streaming.
            if !request_sent {
                send_line(
                    &mut stream,
                    &encode_client_line(&ClientMessage::RequestKeyframe).unwrap(),
                );
                send_line(
                    &mut stream,
                    &encode_client_line(&ClientMessage::Stats {
                        shown_fps: 10.0,
                        decode_avg_ms: 3.0,
                        decode_max_ms: 5.0,
                        frames_received: frames,
                        frames_rendered: frames,
                        frames_dropped: 0,
                        codec: "test".to_string(),
                    })
                    .unwrap(),
                );
                request_sent = true;
            }
        } else if !keyframe {
            saw_non_key = true;
        }
        frames += 1;
        if frames >= 15 {
            break;
        }
    }
    assert!(frames >= 15, "expected a stream of frames, got {frames}");
    assert!(saw_non_key, "expected at least one non-keyframe");
    assert_eq!(last_key_pts, 1_000_000, "second IDR should be at 1 s");

    drop(stream);
    handle
        .join()
        .expect("server thread should exit after one session");
    assert!(!stop.load(Ordering::Relaxed));
}

#[test]
fn wrong_token_is_rejected_fatally_and_server_keeps_listening() {
    let (port, stop, handle) = start_server(test_config(false));
    let mut stream = connect(port);
    send_line(&mut stream, &hello(PROTOCOL_VERSION, "wrong-token"));
    match read_json(&mut stream) {
        HostMessage::Error {
            code,
            message,
            fatal,
        } => {
            assert_eq!(code, "auth_failed");
            assert!(fatal);
            assert!(!message.is_empty());
        }
        other => panic!("expected auth error, got {other:?}"),
    }

    // The rejected connection is closed; the server remains alive for the real client.
    let mut buf = [0u8; 1];
    assert_eq!(stream.read(&mut buf).unwrap_or(0), 0);

    stop.store(true, Ordering::SeqCst);
    handle.join().expect("server should stop cleanly");
}

#[test]
fn missing_token_is_rejected_as_auth_failure() {
    let (port, stop, handle) = start_server(test_config(false));
    let mut stream = connect(port);
    send_line(&mut stream, "{\"type\":\"hello\",\"protocol\":1}\n");
    match read_json(&mut stream) {
        HostMessage::Error {
            code,
            message,
            fatal,
        } => {
            assert_eq!(code, "auth_failed");
            assert!(fatal);
            assert!(!message.is_empty());
        }
        other => panic!("expected auth error, got {other:?}"),
    }

    stop.store(true, Ordering::SeqCst);
    handle.join().expect("server should stop cleanly");
}

#[test]
fn version_mismatch_is_rejected_with_fatal_error() {
    let (port, stop, handle) = start_server(test_config(false));
    let mut stream = connect(port);
    send_line(&mut stream, &hello(PROTOCOL_VERSION + 1, TOKEN));
    match read_json(&mut stream) {
        HostMessage::Error { code, fatal, .. } => {
            assert_eq!(code, "protocol_mismatch");
            assert!(fatal);
        }
        other => panic!("expected protocol error, got {other:?}"),
    }
    stop.store(true, Ordering::SeqCst);
    handle.join().expect("server should stop cleanly");
}

#[test]
fn malformed_first_message_is_rejected_with_protocol_error() {
    let (port, stop, handle) = start_server(test_config(false));
    let mut stream = connect(port);
    send_line(&mut stream, "this is not json\n");
    match read_json(&mut stream) {
        HostMessage::Error { code, fatal, .. } => {
            assert_eq!(code, "protocol_error");
            assert!(fatal);
        }
        other => panic!("expected protocol error, got {other:?}"),
    }
    stop.store(true, Ordering::SeqCst);
    handle.join().expect("server should stop cleanly");
}

#[test]
fn ready_must_come_after_stream_start() {
    let (port, stop, handle) = start_server(test_config(true));
    let mut stream = connect(port);
    send_line(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );
    match read_json(&mut stream) {
        HostMessage::Error { code, fatal, .. } => {
            assert_eq!(code, "protocol_error");
            assert!(fatal);
        }
        other => panic!("expected protocol error, got {other:?}"),
    }
    // Not authenticated, so the once-server is still running until stopped.
    stop.store(true, Ordering::SeqCst);
    handle.join().expect("server should stop cleanly");
    // Keep decode_client_line referenced for symmetry with client parsing tests.
    assert!(decode_client_line(r#"{"type":"bye"}"#).is_ok());
}

#[test]
fn stats_file_writes_interval_and_final_summary_json_lines() {
    let stats_path: PathBuf = std::env::temp_dir().join(format!(
        "vt-stats-test-{}-{}.jsonl",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&stats_path);

    let mut config = test_config(true);
    config.encode.realtime = true;
    config.encode.limit_seconds = Some(1);
    config.stats_interval = Duration::from_millis(150);
    config.stats_file = Some(stats_path.clone());
    config.verbose = false;

    let (port, stop, handle) = start_server(config);
    let mut stream = connect(port);
    send_line(&mut stream, &hello(PROTOCOL_VERSION, TOKEN));
    let session_id = match read_json(&mut stream) {
        HostMessage::StreamStart { session_id, .. } => session_id,
        other => panic!("expected stream_start, got {other:?}"),
    };
    send_line(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );
    while read_message(&mut stream).is_ok() {}
    handle.join().expect("server exits after once session");
    assert!(!stop.load(Ordering::Relaxed));

    let text = std::fs::read_to_string(&stats_path).expect("stats file exists");
    let _ = std::fs::remove_file(&stats_path);
    let records: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid JSON line"))
        .collect();
    assert!(
        records.len() >= 2,
        "expected at least one interval plus summary, got {} line(s): {text}",
        records.len()
    );
    let summary = records.last().unwrap();
    assert_eq!(summary["type"], "summary");
    assert!(!text.contains(TOKEN), "auth token leaked into stats file");
    for record in &records {
        assert_eq!(record["session_id"], session_id);
        let timestamp = record["timestamp"].as_str().expect("timestamp string");
        assert!(
            timestamp.ends_with('Z') && timestamp.len() == 24,
            "timestamp format: {timestamp}"
        );
        for field in [
            "capture_fps",
            "capture_drops",
            "capture_skipped",
            "send_fps",
            "send_mbps",
            "capture_to_send_avg_ms",
            "capture_to_send_max_ms",
        ] {
            assert!(
                record.get(field).is_some(),
                "missing {field} in stats record: {record}"
            );
        }
        assert_eq!(record["color"], "bt709/tv");
        assert_eq!(record["width"], 320);
        assert_eq!(record["height"], 240);
        assert_eq!(record["fps"], 10);
    }
    assert!(records[..records.len() - 1]
        .iter()
        .any(|record| record["type"] == "interval"));
    assert!(summary["frames_sent"].as_u64().unwrap() >= 1);
    assert!(summary["duration_s"].as_f64().unwrap() > 0.0);
    assert_eq!(summary["capture_skipped"], 0);
}
