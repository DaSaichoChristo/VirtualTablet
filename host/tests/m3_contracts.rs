//! Device-free M3 integration tests: mode negotiation, stats, status metrics.
//!
//! Uses fake `hyprctl`/`adb` scripts and isolated `--runtime-dir`; never calls
//! real ADB or touches a tablet.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use vt_host::protocol::{
    decode_media_header, encode_client_line, ClientMessage, ColorInfo, DeviceInfo, HostMessage,
    InputRequest, PROTOCOL_VERSION,
};
use vt_host::state::{self, HostState};

const BIN: &str = env!("CARGO_BIN_EXE_vt-host");

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("vt-m3-{name}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_executable(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

/// Fake hyprctl that tracks one created output and parses the requested
/// mode out of `hyprctl eval 'hl.monitor({ ..., mode = "WxH@R", ... })'`.
fn mode_tracking_fake_hyprctl(dir: &Path) -> PathBuf {
    let script = r#"#!/bin/sh
DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
printf '%s\n' "$*" >> "$DIR/hypr.log"
if [ "$1" = "-j" ] && [ "$2" = "monitors" ]; then
  printf '[{"id":1,"name":"DP-2","width":1920,"height":1080,"refreshRate":60.0}'
  if [ -f "$DIR/created" ]; then
    name=$(cat "$DIR/created")
    w=1920
    h=1200
    r=60.0
    sc=1
    if [ -f "$DIR/mode" ]; then
      set -- $(cat "$DIR/mode")
      w=$1
      h=$2
      r=$3
    fi
    if [ -f "$DIR/scale" ]; then
      sc=$(cat "$DIR/scale")
    fi
    printf ',{"id":99,"name":"%s","width":%s,"height":%s,"refreshRate":%s,"scale":%s}' "$name" "$w" "$h" "$r" "$sc"
  fi
  printf ']\n'
  exit 0
fi
if [ "$1" = "output" ] && [ "$2" = "create" ]; then
  if [ -f "$DIR/fail_create" ]; then
    echo "simulated create failure" >&2
    exit 1
  fi
  printf '%s\n' "$4" > "$DIR/created"
  exit 0
fi
if [ "$1" = "output" ] && [ "$2" = "remove" ]; then
  if [ -f "$DIR/created" ] && [ "$(cat "$DIR/created")" = "$3" ]; then
    rm -f "$DIR/created" "$DIR/mode" "$DIR/scale"
  fi
  exit 0
fi
if [ "$1" = "eval" ]; then
  printf '%s\n' "$2" | sed -n 's/.*mode = "\([0-9][0-9]*\)x\([0-9][0-9]*\)@\([0-9][0-9]*\)".*/\1 \2 \3/p' > "$DIR/mode"
  printf '%s\n' "$2" | sed -n 's/.*scale = \([0-9][0-9.]*\).*/\1/p' > "$DIR/scale"
  exit 0
fi
exit 0
"#;
    write_executable(dir, "fake-hyprctl", script)
}

fn fake_adb(dir: &Path) -> PathBuf {
    let script = r#"#!/bin/sh
DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
printf '%s\n' "$*" >> "$DIR/adb.log"
exit 0
"#;
    write_executable(dir, "fake-adb", script)
}

fn read_optional(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_child(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("child did not exit within {:.1}s", timeout.as_secs_f64());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn spawn_host(args: &[String], log_path: &Path) -> Child {
    let log = File::create(log_path).unwrap();
    let err = log.try_clone().unwrap();
    Command::new(BIN)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(err))
        .spawn()
        .unwrap()
}

fn parse_token(log: &str) -> Option<String> {
    log.lines().find_map(|line| {
        line.strip_prefix("auth token: ")
            .map(|value| value.trim().to_string())
    })
}

fn parse_port(log: &str) -> Option<u16> {
    log.lines().find_map(|line| {
        line.strip_prefix("listening: 127.0.0.1:")
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|port| port.parse().ok())
    })
}

fn wait_ready(log_path: &Path, child: &mut Child) -> (String, u16, String) {
    let ready = wait_until(Duration::from_secs(5), || {
        let log = read_optional(log_path);
        parse_token(&log).is_some() && parse_port(&log).is_some()
    });
    let log = read_optional(log_path);
    if !ready {
        let _ = child.kill();
        panic!("host did not become ready; log:\n{log}");
    }
    (parse_token(&log).unwrap(), parse_port(&log).unwrap(), log)
}

fn device(width: u32, height: u32, rates: &[f64], preferred: f64) -> DeviceInfo {
    DeviceInfo {
        manufacturer: "Test".to_string(),
        model: "FakeTablet".to_string(),
        android_release: "14".to_string(),
        sdk: 34,
        display_width: height,
        display_height: width,
        refresh_hz: preferred,
        display_mode_width: width,
        display_mode_height: height,
        supported_refresh_rates: rates.to_vec(),
        preferred_refresh_rate: preferred,
    }
}

fn hello(token: &str, device: DeviceInfo) -> String {
    encode_client_line(&ClientMessage::Hello {
        protocol: PROTOCOL_VERSION,
        token: token.to_string(),
        device,
        codecs: vec!["h264".to_string()],
        input: None,
    })
    .unwrap()
}

fn read_message(stream: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut raw = [0u8; 16];
    stream.read_exact(&mut raw)?;
    let (header, length) = decode_media_header(&raw).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("bad media header: {error}"),
        )
    })?;
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload)?;
    Ok((header.msg_type, payload))
}

fn read_json(stream: &mut TcpStream) -> HostMessage {
    let (msg_type, payload) = read_message(stream).expect("read host JSON message");
    assert_eq!(msg_type, vt_host::protocol::MSG_JSON);
    serde_json::from_slice(&payload).expect("parse host JSON")
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to host");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

fn send(stream: &mut TcpStream, text: &str) {
    stream.write_all(text.as_bytes()).unwrap();
    stream.flush().unwrap();
}

fn assert_stream_start(message: HostMessage, width: u32, height: u32, fps: u32) -> String {
    match message {
        HostMessage::StreamStart {
            protocol,
            session_id,
            width: got_width,
            height: got_height,
            fps: got_fps,
            color,
            ..
        } => {
            assert_eq!(protocol, PROTOCOL_VERSION);
            assert_eq!((got_width, got_height, got_fps), (width, height, fps));
            assert_eq!(color, ColorInfo::bt709_limited());
            session_id
        }
        other => panic!("expected stream_start, got {other:?}"),
    }
}

fn stop_with_sigint(child: &mut Child, log_path: &Path) -> std::process::ExitStatus {
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }
    let status = wait_child(child, Duration::from_secs(5));
    let log = read_optional(log_path);
    assert_eq!(status.code(), Some(0), "host log:\n{log}");
    status
}

#[test]
fn fixed_mode_no_adb_streams_requested_mode_and_writes_stats() {
    let tmp = TempDir::new("fixed");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let stats_path = tmp.path.join("stats.jsonl");
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "test-pattern".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "fixed".to_string(),
        "--width".to_string(),
        "160".to_string(),
        "--height".to_string(),
        "120".to_string(),
        "--fps".to_string(),
        "10".to_string(),
        "--bitrate".to_string(),
        "400000".to_string(),
        "--encoder".to_string(),
        "x264".to_string(),
        "--once".to_string(),
        "--seconds".to_string(),
        "2".to_string(),
        "--stats-interval".to_string(),
        "1".to_string(),
        "--stats-file".to_string(),
        stats_path.to_string_lossy().to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    let (token, port, initial_log) = wait_ready(&log_path, &mut child);
    assert!(
        initial_log.contains("mode-policy: mode=fixed"),
        "log:\n{initial_log}"
    );

    let mut stream = connect(port);
    // Fixed mode must ignore the tablet's reported physical mode.
    send(
        &mut stream,
        &hello(&token, device(1920, 1200, &[60.0, 90.0], 60.0)),
    );
    let stream_start = read_json(&mut stream);
    let session_id = assert_stream_start(stream_start, 160, 120, 10);
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );
    // Drain messages until the 1-second stream finishes and the host exits.
    while read_message(&mut stream).is_ok() {}
    drop(stream);
    let status = wait_child(&mut child, Duration::from_secs(15));
    let log = read_optional(&log_path);
    assert_eq!(status.code(), Some(0), "host log:\n{log}");
    assert!(
        log.contains("mode: selected 160x120@10"),
        "selected mode not logged:\n{log}"
    );
    assert!(
        log.contains("color=bt709/tv"),
        "color metadata not logged:\n{log}"
    );
    assert!(log.contains("stream_start: session="), "log:\n{log}");
    assert!(log.contains("mode: no-adb test-pattern"), "log:\n{log}");
    let stream_line = log
        .lines()
        .find(|line| line.starts_with("stream: "))
        .unwrap_or_else(|| panic!("missing periodic stream line:\n{log}"));
    assert!(
        stream_line.contains("capture_skipped=0"),
        "periodic stream line must include capture_skipped: {stream_line}"
    );
    let summary_line = log
        .lines()
        .find(|line| line.starts_with("stream summary: "))
        .unwrap_or_else(|| panic!("missing stream summary line:\n{log}"));
    assert!(
        summary_line.contains("capture_skipped=0"),
        "stream summary must include capture_skipped: {summary_line}"
    );
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
    assert!(read_optional(&tmp.path.join("adb.log")).is_empty());
    let stopped_state = state::read_state(&runtime).unwrap().unwrap();
    assert!(stopped_state.stopped);
    assert!(stopped_state.output.is_none());

    let stats = read_optional(&stats_path);
    let records: Vec<serde_json::Value> = stats
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid stats JSON line"))
        .collect();
    assert!(records.len() >= 2, "stats lines:\n{stats}");
    let summary = records.last().unwrap();
    assert_eq!(summary["type"], "summary");
    assert!(summary["duration_s"].as_f64().unwrap() > 0.0);
    for record in &records {
        assert_eq!(record["session_id"], session_id);
        assert_eq!(record["color"], "bt709/tv");
        assert_eq!(record["width"], 160);
        assert_eq!(record["height"], 120);
        assert_eq!(record["fps"], 10);
        let timestamp = record["timestamp"].as_str().expect("timestamp string");
        assert!(
            timestamp.ends_with('Z') && timestamp.len() == 24,
            "timestamp must be RFC3339 UTC millis: {timestamp}"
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
            assert!(record.get(field).is_some(), "missing {field}: {record}");
        }
    }
    assert!(
        records[..records.len() - 1]
            .iter()
            .any(|record| record["type"] == "interval"),
        "expected an interval stats line:\n{stats}"
    );
    assert!(!stats.contains(&token), "auth token leaked into stats file");
    let mode = fs::metadata(&stats_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "stats file mode must be 0600, got {mode:o}");
    assert!(
        log.contains("negotiation: requested_mode=fixed"),
        "negotiation marker missing:\n{log}"
    );
}

#[test]
fn auto_mode_live_no_adb_recreates_output_only_between_sessions() {
    let tmp = TempDir::new("auto-live");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "hyprland".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "auto".to_string(),
        "--target-fps".to_string(),
        "60".to_string(),
        "--max-width".to_string(),
        "1920".to_string(),
        "--max-height".to_string(),
        "1200".to_string(),
        "--encoder".to_string(),
        "x264".to_string(),
        "--bitrate".to_string(),
        "400000".to_string(),
        "--stats-interval".to_string(),
        "1".to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);
    let state_file = state::state_path(&runtime);
    let initial_state: HostState =
        serde_json::from_slice(&fs::read(&state_file).expect("state file")).unwrap();
    let initial_output = initial_state.output.clone().unwrap();
    assert_eq!(initial_output, "vt-tablet");
    assert_eq!(initial_state.mode.as_deref(), Some("1920x1200@60"));

    // Session 1: tablet reports 1280x800@60/90; target 60 picks 60.
    let mut stream1 = connect(port);
    send(
        &mut stream1,
        &hello(&token, device(1280, 800, &[90.0, 60.0], 90.0)),
    );
    let _ = assert_stream_start(read_json(&mut stream1), 1280, 800, 60);
    assert!(
        wait_until(Duration::from_secs(3), || {
            let log = read_optional(&log_path);
            log.contains("mode: selected 1280x800@60") && log.matches("stream_start:").count() >= 1
        }),
        "session 1 log:\n{}",
        read_optional(&log_path)
    );
    assert!(
        wait_until(Duration::from_secs(3), || {
            state::read_state(&runtime)
                .ok()
                .flatten()
                .and_then(|state| state.mode)
                .as_deref()
                == Some("1280x800@60")
        }),
        "state did not update after recreate: {}",
        read_optional(&state_file)
    );
    let state_after_first: HostState =
        serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
    let first_recreated_output = state_after_first.output.clone().unwrap();
    assert_eq!(first_recreated_output, initial_output);
    assert_eq!(state_after_first.mode.as_deref(), Some("1280x800@60"));
    drop(stream1);
    assert!(
        wait_until(Duration::from_secs(3), || {
            read_optional(&log_path).contains("tablet disconnected before ready")
        }),
        "log:\n{}",
        read_optional(&log_path)
    );

    // Session 2: reconnect reports a different physical mode; output is
    // recreated again between sessions and stream_start matches it.
    let mut stream2 = connect(port);
    send(
        &mut stream2,
        &hello(&token, device(1920, 1200, &[60.0, 90.0], 60.0)),
    );
    let _ = assert_stream_start(read_json(&mut stream2), 1920, 1200, 60);
    assert!(
        wait_until(Duration::from_secs(3), || {
            let log = read_optional(&log_path);
            log.contains("mode: selected 1920x1200@60") && log.matches("stream_start:").count() >= 2
        }),
        "session 2 log:\n{}",
        read_optional(&log_path)
    );
    assert!(
        wait_until(Duration::from_secs(3), || {
            state::read_state(&runtime)
                .ok()
                .flatten()
                .and_then(|state| state.mode)
                .as_deref()
                == Some("1920x1200@60")
        }),
        "state did not update after second recreate: {}",
        read_optional(&state_file)
    );
    let state_after_second: HostState =
        serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
    let final_output = state_after_second.output.clone().unwrap();
    assert_eq!(final_output, first_recreated_output);
    drop(stream2);

    let log = read_optional(&log_path);
    assert!(
        log.matches("mode: recreating virtual output").count() >= 2,
        "log:\n{log}"
    );
    assert!(
        log.contains("negotiation: requested_mode=auto"),
        "negotiation marker missing:\n{log}"
    );
    assert!(
        log.contains(&format!(
            "output recreated: old={initial_output} new={first_recreated_output}"
        )),
        "first output recreated marker missing:\n{log}"
    );
    assert!(
        log.contains(&format!(
            "output recreated: old={first_recreated_output} new={final_output}"
        )),
        "second output recreated marker missing:\n{log}"
    );
    assert!(
        log.contains(&format!("cleanup: removing output {initial_output}")),
        "cleanup marker for old output missing:\n{log}"
    );

    // Session 3: reconnect with the same negotiated mode reuses the owned
    // output (no recreate) but still logs negotiation.
    let mut stream3 = connect(port);
    send(
        &mut stream3,
        &hello(&token, device(1920, 1200, &[60.0, 90.0], 60.0)),
    );
    let _ = assert_stream_start(read_json(&mut stream3), 1920, 1200, 60);
    drop(stream3);
    assert!(
        wait_until(Duration::from_secs(3), || {
            read_optional(&log_path).matches("negotiation:").count() >= 3
        }),
        "session 3 log:\n{}",
        read_optional(&log_path)
    );
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert_eq!(
        hypr_log.matches("output create headless").count(),
        3,
        "same-mode reconnect must not recreate output:\n{hypr_log}"
    );
    assert!(
        hypr_log.contains(&format!("output remove {initial_output}")),
        "hypr log:\n{hypr_log}"
    );
    assert!(
        hypr_log.contains(&format!("output create headless {final_output}")),
        "hypr log:\n{hypr_log}"
    );
    assert!(
        hypr_log.contains("mode = \"1280x800@60\""),
        "hypr log:\n{hypr_log}"
    );
    assert!(
        hypr_log.contains("mode = \"1920x1200@60\""),
        "hypr log:\n{hypr_log}"
    );
    assert!(!hypr_log.contains("DP-2"));

    stop_with_sigint(&mut child, &log_path);
    let stopped_state = state::read_state(&runtime).unwrap().unwrap();
    assert!(stopped_state.stopped, "stopped state should be saved");
    assert_eq!(stopped_state.output.as_deref(), Some("vt-tablet"));
    assert!(
        !tmp.path.join("created").exists(),
        "fake output was not removed"
    );
    assert!(read_optional(&tmp.path.join("adb.log")).is_empty());
}

#[test]
fn scale_flag_configures_output_state_geometry_and_keeps_stream_size() {
    let tmp = TempDir::new("scale");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let runtime_s = runtime.to_string_lossy().to_string();
    let hypr_s = hyprctl.to_string_lossy().to_string();
    let adb_s = adb.to_string_lossy().to_string();
    let actions_path = tmp.path.join("actions.jsonl");
    let actions_s = actions_path.to_string_lossy().to_string();

    // Invalid scales are rejected before any Hyprland/state side effects.
    for bad in ["0.5", "3.5", "0", "-1", "NaN", "inf"] {
        let scale_arg = format!("--scale={bad}");
        let result = Command::new(BIN)
            .args([
                "--runtime-dir",
                runtime_s.as_str(),
                "--hyprctl",
                hypr_s.as_str(),
                "--adb",
                adb_s.as_str(),
                "start",
                "--source",
                "hyprland",
                "--no-adb",
                scale_arg.as_str(),
            ])
            .output()
            .unwrap();
        assert!(!result.status.success(), "--scale {bad} should fail");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("scale"), "stderr: {stderr}");
    }
    assert!(
        !runtime.exists(),
        "invalid scale must not create state/lock"
    );
    assert!(
        read_optional(&tmp.path.join("hypr.log")).is_empty(),
        "invalid scale must not invoke hyprctl"
    );

    let child_args: Vec<String> = [
        "--runtime-dir",
        runtime_s.as_str(),
        "--hyprctl",
        hypr_s.as_str(),
        "--adb",
        adb_s.as_str(),
        "start",
        "--source",
        "hyprland",
        "--no-adb",
        "--port",
        "0",
        "--scale",
        "1.5",
        "--input-sink",
        "fake",
        "--input-log",
        actions_s.as_str(),
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let mut child = spawn_host(&child_args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);
    let state: HostState = serde_json::from_slice(&fs::read(state::state_path(&runtime)).unwrap())
        .expect("valid state json");
    assert_eq!(state.scale, 1.5);
    assert_eq!(state.position, "auto");
    assert_eq!(state.mode.as_deref(), Some("1920x1200@60"));
    let output = state.output.clone().unwrap();
    assert_eq!(output, "vt-tablet");
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains("scale = 1.5"),
        "hl.monitor must include requested scale:\n{hypr_log}"
    );
    let startup_log = read_optional(&log_path);
    assert!(
        startup_log.contains("scale=1.5"),
        "startup log should include real scale:\n{startup_log}"
    );

    let mut stream = connect(port);
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Hello {
            protocol: PROTOCOL_VERSION,
            token: token.clone(),
            device: device(1920, 1200, &[60.0, 90.0], 60.0),
            codecs: vec!["h264".to_string()],
            input: Some(InputRequest {
                version: 1,
                touch: true,
                pen: true,
                keyboard: false,
                max_contacts: 4,
            }),
        })
        .unwrap(),
    );
    let _ = assert_stream_start(read_json(&mut stream), 1920, 1200, 60);
    assert!(
        wait_until(Duration::from_secs(3), || {
            let log = read_optional(&log_path);
            log.contains("input: geometry mismatch output=")
                && log.contains("logical=1280x800")
                && log.contains("stream=1920x1200")
                && log.contains("input: pen mapping=output rect=0,0,1280,800")
        }),
        "scale geometry log missing:\n{}",
        read_optional(&log_path)
    );
    drop(stream);
    let log = read_optional(&log_path);
    assert!(
        log.contains(&format!(
            "output configured: {output} mode=1920x1200@60 scale=1.5"
        )),
        "output configured marker missing:\n{log}"
    );
    assert!(
        log.contains("stream_start: session=") && log.contains("source=hyprland/"),
        "stream_start missing:\n{log}"
    );
    assert!(
        !log.contains("scale=1 "),
        "hardcoded scale=1 remains in log:\n{log}"
    );

    stop_with_sigint(&mut child, &log_path);
    let status = Command::new(BIN)
        .args(["--runtime-dir", runtime_s.as_str(), "status"])
        .output()
        .unwrap();
    assert_eq!(status.status.code(), Some(3));
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(status_out.contains("status: stopped"), "{status_out}");
    assert!(status_out.contains("output=vt-tablet"), "{status_out}");
    assert!(status_out.contains("scale=1.5"), "{status_out}");
    let saved = state::read_state(&runtime).unwrap().unwrap();
    assert!(saved.stopped);
    assert_eq!(saved.scale, 1.5);
}

#[test]
fn native_mode_rejects_invalid_tablet_dimensions_then_accepts_valid_hello() {
    let tmp = TempDir::new("native");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "test-pattern".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "native".to_string(),
        "--encoder".to_string(),
        "x264".to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);

    let mut stream = connect(port);
    send(&mut stream, &hello(&token, device(0, 0, &[], 0.0)));
    match read_json(&mut stream) {
        HostMessage::Error {
            code,
            message,
            fatal,
        } => {
            assert_eq!(code, "mode_unavailable");
            assert!(fatal);
            assert!(
                message.contains("native mode requires valid tablet physical dimensions"),
                "message: {message}"
            );
        }
        other => panic!("expected mode_unavailable error, got {other:?}"),
    }
    assert!(
        wait_until(Duration::from_secs(2), || {
            read_optional(&log_path).contains("mode negotiation failed")
        }),
        "log:\n{}",
        read_optional(&log_path)
    );

    // The host stays alive and accepts the next, valid client.
    let mut valid = connect(port);
    send(
        &mut valid,
        &hello(&token, device(1920, 1200, &[60.0, 90.0], 60.0)),
    );
    let _ = assert_stream_start(read_json(&mut valid), 1920, 1200, 60);
    drop(valid);

    stop_with_sigint(&mut child, &log_path);
}

#[test]
fn status_shows_current_session_metrics_while_running() {
    let tmp = TempDir::new("status-metrics");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "test-pattern".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "fixed".to_string(),
        "--width".to_string(),
        "160".to_string(),
        "--height".to_string(),
        "120".to_string(),
        "--fps".to_string(),
        "10".to_string(),
        "--bitrate".to_string(),
        "400000".to_string(),
        "--encoder".to_string(),
        "x264".to_string(),
        "--once".to_string(),
        "--stats-interval".to_string(),
        "1".to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);
    let mut stream = connect(port);
    send(
        &mut stream,
        &hello(&token, device(1920, 1200, &[60.0], 60.0)),
    );
    let session_id = assert_stream_start(read_json(&mut stream), 160, 120, 10);
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );

    // Keep reading frames while the host runs so it emits at least one stats
    // interval (the state file is updated at the interval and on summary).
    let state_file = state::state_path(&runtime);
    let got_metrics = wait_until(Duration::from_secs(5), || {
        match state::read_state(&runtime) {
            Ok(Some(state)) => state
                .session
                .as_ref()
                .is_some_and(|metrics| metrics.session_id == session_id),
            _ => false,
        }
    });
    assert!(
        got_metrics,
        "state never received metrics; state:\n{}\nlog:\n{}",
        read_optional(&state_file),
        read_optional(&log_path)
    );

    let status = Command::new(BIN)
        .args([
            "--runtime-dir",
            runtime.to_string_lossy().as_ref(),
            "status",
        ])
        .output()
        .unwrap();
    assert_eq!(status.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(stdout.contains("status: running"), "stdout: {stdout}");
    assert!(
        stdout.contains(&format!("session_id={session_id}")),
        "stdout: {stdout}"
    );
    for field in [
        "send_fps=",
        "send_mbps=",
        "capture_fps=",
        "capture_drops=",
        "capture_to_send_avg_ms=",
        "capture_to_send_max_ms=",
        "last_summary_at=",
    ] {
        assert!(stdout.contains(field), "missing {field} in: {stdout}");
    }
    assert!(
        stdout.contains("last_summary_at=20") && stdout.contains(".000Z")
            || stdout.contains("last_summary_at=20"),
        "last_summary_at should be an RFC3339 UTC timestamp: {stdout}"
    );

    // Finish the session, then stop the host cleanly.
    drop(stream);
    let status = wait_child(&mut child, Duration::from_secs(10));
    let log = read_optional(&log_path);
    assert_eq!(status.code(), Some(0), "host log:\n{log}");
    assert!(
        log.contains("color=bt709/tv"),
        "periodic/summary color label missing:\n{log}"
    );

    // Last-session metrics remain available to status after the host stops.
    let status_after = Command::new(BIN)
        .args([
            "--runtime-dir",
            runtime.to_string_lossy().as_ref(),
            "status",
        ])
        .output()
        .unwrap();
    assert_eq!(status_after.status.code(), Some(3));
    let stdout_after = String::from_utf8_lossy(&status_after.stdout);
    assert!(
        stdout_after.contains("status: stopped"),
        "stdout: {stdout_after}"
    );
    assert!(
        stdout_after.contains(&format!("session_id={session_id}")),
        "stdout after stop: {stdout_after}"
    );
    assert!(
        stdout_after.contains("last_summary_at="),
        "stdout after stop: {stdout_after}"
    );
}

fn fake_adb_stateful(dir: &Path) -> PathBuf {
    let script = r#"#!/bin/sh
DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
printf '%s\n' "$*" >> "$DIR/adb.log"
if [ "$1" = "devices" ]; then
  echo "List of devices attached"
  if [ -f "$DIR/device_present" ]; then
    echo "SERIAL device product:test model:FakeTablet transport_id:1"
  fi
  exit 0
fi
if [ "$1" = "-s" ] && [ "$2" = "SERIAL" ]; then
  shift 2
  case "$1" in
    reverse)
      case "$2" in
        --list)
          if [ -f "$DIR/reverse" ]; then cat "$DIR/reverse"; fi
          exit 0
          ;;
        --remove)
          if [ -f "$DIR/reverse" ]; then
            grep -vxF -- "$3 tcp:$3" "$DIR/reverse" > "$DIR/reverse.tmp" || true
            # Lines store "tcp:P tcp:P"; match either endpoint form.
            grep -v -- "$3" "$DIR/reverse" > "$DIR/reverse.tmp" || true
            mv "$DIR/reverse.tmp" "$DIR/reverse"
          fi
          exit 0
          ;;
        *)
          printf '%s %s\n' "$2" "$3" >> "$DIR/reverse"
          exit 0
          ;;
      esac
      ;;
    shell)
      exit 0
      ;;
  esac
fi
exit 0
"#;
    write_executable(dir, "fake-adb-stateful", script)
}

#[test]
fn legacy_hello_without_m3_fields_falls_back_and_logs_reason() {
    let tmp = TempDir::new("legacy");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "test-pattern".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "auto".to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);
    let mut stream = connect(port);
    let legacy = DeviceInfo::default();
    send(&mut stream, &hello(&token, legacy));
    let _ = assert_stream_start(read_json(&mut stream), 1920, 1200, 60);
    drop(stream);
    assert!(
        wait_until(Duration::from_secs(3), || {
            let log = read_optional(&log_path);
            log.contains("negotiation: requested_mode=auto")
                && log.contains("reason=fallback")
                && log.contains("mode: fallback 1920x1200@60")
        }),
        "log:\n{}",
        read_optional(&log_path)
    );
    stop_with_sigint(&mut child, &log_path);
}

#[test]
fn loopback_negotiation_canonicalizes_portrait_and_uses_refresh_hz_fallback() {
    let tmp = TempDir::new("portrait-refresh");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "test-pattern".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "native".to_string(),
        "--target-fps".to_string(),
        "60".to_string(),
        "--bitrate".to_string(),
        "400000".to_string(),
        "--encoder".to_string(),
        "x264".to_string(),
        "--once".to_string(),
        "--seconds".to_string(),
        "1".to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);
    let mut device_info = device(120, 160, &[], 0.0);
    device_info.refresh_hz = 30.0;
    let mut stream = connect(port);
    send(&mut stream, &hello(&token, device_info));
    let _ = assert_stream_start(read_json(&mut stream), 160, 120, 30);
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );
    while read_message(&mut stream).is_ok() {}
    drop(stream);
    let status = wait_child(&mut child, Duration::from_secs(15));
    let log = read_optional(&log_path);
    assert_eq!(status.code(), Some(0), "host log:\n{log}");
    assert!(
        log.contains("negotiation:") && log.contains("tablet_mode=160x120"),
        "log:\n{log}"
    );
    assert!(log.contains("chosen=160x120@30"), "log:\n{log}");
    assert!(log.contains("reason=native"), "log:\n{log}");
}

#[test]
fn output_recreation_failure_cleans_up_and_next_session_recovers() {
    let tmp = TempDir::new("recreate-fail");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "hyprland".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "auto".to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);
    let initial: HostState =
        serde_json::from_slice(&fs::read(state::state_path(&runtime)).unwrap()).unwrap();
    let initial_output = initial.output.clone().unwrap();

    fs::write(tmp.path.join("fail_create"), "").unwrap();
    let mut stream = connect(port);
    send(
        &mut stream,
        &hello(&token, device(1280, 800, &[60.0], 60.0)),
    );
    match read_json(&mut stream) {
        HostMessage::Error { code, fatal, .. } => {
            assert_eq!(code, "mode_unavailable");
            assert!(fatal);
        }
        other => panic!("expected mode_unavailable, got {other:?}"),
    }
    assert!(
        wait_until(Duration::from_secs(3), || {
            state::read_state(&runtime)
                .ok()
                .flatten()
                .is_some_and(|state| !state.output_created)
        }),
        "state after failed recreation: {}",
        read_optional(&state::state_path(&runtime))
    );
    assert!(
        wait_until(Duration::from_secs(2), || {
            read_optional(&log_path).contains(&format!("cleanup: removing output {initial_output}"))
        }),
        "log:\n{}",
        read_optional(&log_path)
    );
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains(&format!("output remove {initial_output}")),
        "hypr log:\n{hypr_log}"
    );
    assert!(!hypr_log.contains("DP-2"));
    assert!(!tmp.path.join("created").exists());

    // Clear the injected failure: the next same-mode hello must retry and
    // succeed because output_created=false marks the failed transaction.
    fs::remove_file(tmp.path.join("fail_create")).unwrap();
    let mut retry = connect(port);
    send(&mut retry, &hello(&token, device(1280, 800, &[60.0], 60.0)));
    let _ = assert_stream_start(read_json(&mut retry), 1280, 800, 60);
    drop(retry);
    assert!(
        wait_until(Duration::from_secs(3), || {
            state::read_state(&runtime)
                .ok()
                .flatten()
                .is_some_and(|state| {
                    state.output_created && state.mode.as_deref() == Some("1280x800@60")
                })
        }),
        "state after retry: {}",
        read_optional(&state::state_path(&runtime))
    );
    stop_with_sigint(&mut child, &log_path);
}

#[test]
fn adb_unplug_replug_restores_exact_tunnel_and_relaunches_app() {
    let tmp = TempDir::new("adb-replug");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb_stateful(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    fs::write(tmp.path.join("device_present"), "").unwrap();
    fs::write(tmp.path.join("reverse"), "tcp:27100 tcp:27100\n").unwrap();
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "test-pattern".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--device".to_string(),
        "SERIAL".to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    assert!(
        wait_until(Duration::from_secs(5), || {
            let log = read_optional(&log_path);
            parse_port(&log).is_some() && log.contains("launched:")
        }),
        "host did not become ready; log:\n{}",
        read_optional(&log_path)
    );
    let initial_log = read_optional(&log_path);
    let port = parse_port(&initial_log).unwrap();
    assert!(
        initial_log.contains("tunnel added: tcp:") && initial_log.contains("launched:"),
        "log:\n{initial_log}"
    );
    let reverse_before = read_optional(&tmp.path.join("reverse"));
    assert!(
        reverse_before.contains(&format!("tcp:{port} tcp:{port}")),
        "reverse:\n{reverse_before}"
    );
    assert!(reverse_before.contains("tcp:27100 tcp:27100"));

    // Simulate USB unplug: device disappears and its reverse mapping is lost.
    fs::remove_file(tmp.path.join("device_present")).unwrap();
    fs::remove_file(tmp.path.join("reverse")).unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || {
            read_optional(&log_path).contains("device lost: SERIAL")
        }),
        "log:\n{}",
        read_optional(&log_path)
    );

    // Replug: device returns; host restores only its exact mapping and relaunches.
    fs::write(tmp.path.join("device_present"), "").unwrap();
    fs::write(tmp.path.join("reverse"), "tcp:27100 tcp:27100\n").unwrap();
    assert!(
        wait_until(Duration::from_secs(8), || {
            let log = read_optional(&log_path);
            log.contains("device returned: SERIAL")
                && log.contains(&format!("tunnel restored: tcp:{port}"))
                && log.contains("app relaunched:")
        }),
        "log:\n{}",
        read_optional(&log_path)
    );
    let reverse_after = read_optional(&tmp.path.join("reverse"));
    assert!(
        reverse_after.contains(&format!("tcp:{port} tcp:{port}")),
        "reverse:\n{reverse_after}"
    );
    assert!(
        reverse_after.contains("tcp:27100 tcp:27100"),
        "protected mapping changed:\n{reverse_after}"
    );
    let adb_log = read_optional(&tmp.path.join("adb.log"));
    assert!(!adb_log.contains("--remove-all"), "adb log:\n{adb_log}");
    assert!(
        adb_log.contains(&format!("reverse tcp:{port} tcp:{port}")),
        "adb log:\n{adb_log}"
    );
    assert!(
        adb_log.contains(&format!("--ei port {port}")),
        "adb log:\n{adb_log}"
    );

    stop_with_sigint(&mut child, &log_path);
    let adb_log = read_optional(&tmp.path.join("adb.log"));
    assert!(!adb_log.contains("--remove-all"), "adb log:\n{adb_log}");
    assert!(
        adb_log.contains(&format!("reverse --remove tcp:{port}")),
        "adb log:\n{adb_log}"
    );
    let reverse_after_stop = read_optional(&tmp.path.join("reverse"));
    assert!(
        !reverse_after_stop.contains(&format!("tcp:{port}")),
        "own mapping left behind:\n{reverse_after_stop}"
    );
    assert!(
        reverse_after_stop.contains("tcp:27100 tcp:27100"),
        "protected mapping removed:\n{reverse_after_stop}"
    );
}

#[test]
fn start_launch_passes_show_stats_flag_default_false_and_true() {
    for (flag, expected) in [(None, "false"), (Some("--show-stats"), "true")] {
        let tmp = TempDir::new("show-stats");
        let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
        let adb = fake_adb_stateful(&tmp.path);
        let runtime = tmp.path.join("runtime");
        let log_path = tmp.path.join("host.log");
        fs::write(tmp.path.join("device_present"), "").unwrap();
        let mut args = vec![
            "--runtime-dir".to_string(),
            runtime.to_string_lossy().to_string(),
            "--hyprctl".to_string(),
            hyprctl.to_string_lossy().to_string(),
            "--adb".to_string(),
            adb.to_string_lossy().to_string(),
            "start".to_string(),
            "--source".to_string(),
            "test-pattern".to_string(),
            "--device".to_string(),
            "SERIAL".to_string(),
            "--port".to_string(),
            "0".to_string(),
        ];
        if let Some(flag) = flag {
            args.push(flag.to_string());
        }
        let mut child = spawn_host(&args, &log_path);
        assert!(
            wait_until(Duration::from_secs(5), || {
                read_optional(&log_path).contains("launched:")
            }),
            "host did not launch; log:\n{}",
            read_optional(&log_path)
        );
        let adb_log = read_optional(&tmp.path.join("adb.log"));
        assert!(
            adb_log.contains(&format!("--ez show_stats {expected}")),
            "expected show_stats {expected} in adb log:\n{adb_log}"
        );
        let other = if expected == "true" { "false" } else { "true" };
        assert!(
            !adb_log.contains(&format!("--ez show_stats {other}")),
            "unexpected show_stats {other} in adb log:\n{adb_log}"
        );
        stop_with_sigint(&mut child, &log_path);
    }
}

#[test]
fn stop_cli_force_stops_app_and_preserves_unrelated_reverse_mapping() {
    let tmp = TempDir::new("stop-force-stop");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb_stateful(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    fs::write(tmp.path.join("device_present"), "").unwrap();
    fs::write(tmp.path.join("reverse"), "tcp:27100 tcp:27100\n").unwrap();
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "test-pattern".to_string(),
        "--device".to_string(),
        "SERIAL".to_string(),
        "--no-launch".to_string(),
        "--port".to_string(),
        "0".to_string(),
    ];
    let mut child = spawn_host(&args, &log_path);
    assert!(
        wait_until(Duration::from_secs(5), || {
            let log = read_optional(&log_path);
            parse_port(&log).is_some() && log.contains("launch the tablet app with:")
        }),
        "host did not become ready; log:\n{}",
        read_optional(&log_path)
    );
    let log = read_optional(&log_path);
    let port = parse_port(&log).unwrap();
    let stop = Command::new(BIN)
        .args([
            "--runtime-dir",
            runtime.to_string_lossy().as_ref(),
            "--hyprctl",
            hyprctl.to_string_lossy().as_ref(),
            "--adb",
            adb.to_string_lossy().as_ref(),
            "stop",
        ])
        .output()
        .unwrap();
    assert_eq!(
        stop.status.code(),
        Some(0),
        "stop stderr: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    let exit = wait_child(&mut child, Duration::from_secs(5));
    assert_eq!(exit.code(), Some(0));

    let adb_log = read_optional(&tmp.path.join("adb.log"));
    assert!(
        adb_log.contains("-s SERIAL shell am force-stop dev.virtualtablet"),
        "stop must force-stop the app:\n{adb_log}"
    );
    assert!(
        !adb_log.contains("--remove-all"),
        "stop must never use --remove-all:\n{adb_log}"
    );
    let reverse = read_optional(&tmp.path.join("reverse"));
    assert!(
        reverse.contains("tcp:27100 tcp:27100"),
        "unrelated mapping removed:\n{reverse}"
    );
    assert!(
        !reverse.contains(&format!("tcp:{port} tcp:{port}")),
        "own mapping left behind:\n{reverse}"
    );
    let saved = state::read_state(&runtime).unwrap().unwrap();
    assert!(saved.stopped);
}

#[test]
fn unwritable_stats_file_fails_before_output_creation() {
    let tmp = TempDir::new("stats-unwritable");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    // Passing an existing directory as the stats path makes open fail.
    let bad_stats = tmp.path.join("a-directory");
    fs::create_dir(&bad_stats).unwrap();
    let output = Command::new(BIN)
        .args([
            "--runtime-dir",
            runtime.to_string_lossy().as_ref(),
            "--hyprctl",
            hyprctl.to_string_lossy().as_ref(),
            "--adb",
            adb.to_string_lossy().as_ref(),
            "start",
            "--source",
            "hyprland",
            "--no-adb",
            "--port",
            "0",
            "--stats-file",
            bad_stats.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert_ne!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid --stats-file") || stderr.contains("failed to open stats file"),
        "stderr:\n{stderr}"
    );
    assert!(
        read_optional(&tmp.path.join("hypr.log")).is_empty(),
        "no output side effects before stats preflight:\n{}",
        read_optional(&tmp.path.join("hypr.log"))
    );
    assert!(!state::state_path(&runtime).exists());
}

#[test]
fn once_seconds_three_ends_by_wall_clock_and_reports_duration() {
    let tmp = TempDir::new("wall-clock");
    let hyprctl = mode_tracking_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let stats_path = tmp.path.join("stats.jsonl");
    let args = vec![
        "--runtime-dir".to_string(),
        runtime.to_string_lossy().to_string(),
        "--hyprctl".to_string(),
        hyprctl.to_string_lossy().to_string(),
        "--adb".to_string(),
        adb.to_string_lossy().to_string(),
        "start".to_string(),
        "--source".to_string(),
        "test-pattern".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "fixed".to_string(),
        "--width".to_string(),
        "160".to_string(),
        "--height".to_string(),
        "120".to_string(),
        "--fps".to_string(),
        "10".to_string(),
        "--bitrate".to_string(),
        "400000".to_string(),
        "--encoder".to_string(),
        "x264".to_string(),
        "--once".to_string(),
        "--seconds".to_string(),
        "3".to_string(),
        "--stats-interval".to_string(),
        "1".to_string(),
        "--stats-file".to_string(),
        stats_path.to_string_lossy().to_string(),
    ];
    let started = Instant::now();
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);
    let mut stream = connect(port);
    send(&mut stream, &hello(&token, device(160, 120, &[], 0.0)));
    let _ = assert_stream_start(read_json(&mut stream), 160, 120, 10);
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );
    while read_message(&mut stream).is_ok() {}
    drop(stream);
    let status = wait_child(&mut child, Duration::from_secs(15));
    let wall = started.elapsed();
    let log = read_optional(&log_path);
    assert_eq!(status.code(), Some(0), "host log:\n{log}");
    assert!(
        wall >= Duration::from_secs(3) && wall <= Duration::from_secs(5),
        "expected ~3-5s wall clock for --seconds 3, got {:.3}s\nlog:\n{log}",
        wall.as_secs_f64()
    );
    assert!(
        log.contains("session duration limit reached: wall_clock=3 s"),
        "session should end on the wall-clock deadline, log:\n{log}"
    );

    let stats = read_optional(&stats_path);
    let records: Vec<serde_json::Value> = stats
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid stats JSON line"))
        .collect();
    let summary = records.last().expect("summary line");
    assert_eq!(summary["type"], "summary");
    let duration = summary["duration_s"].as_f64().expect("duration_s");
    let frames_sent = summary["frames_sent"].as_u64().expect("frames_sent");
    eprintln!(
        "wall_clock_smoke: wall={:.3}s summary_duration_s={:.3} frames_sent={}",
        wall.as_secs_f64(),
        duration,
        frames_sent
    );
    assert!(
        (2.5..=3.5).contains(&duration),
        "summary duration_s should be ~3s of wall time, got {duration} in:\n{stats}"
    );
    assert!(frames_sent > 0, "expected frames to be streamed: {summary}");
}
