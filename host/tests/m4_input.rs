//! Device-free M4 input integration tests using the fake sink and real TCP
//! loopback. Never opens `/dev/uinput` or touches the real cursor.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use vt_host::protocol::{
    decode_media_header, encode_client_line, ClientMessage, DeviceInfo, HostMessage, InputGrant,
    InputRequest, MSG_JSON, PROTOCOL_VERSION,
};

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
            std::env::temp_dir().join(format!("vt-m4-{name}-{}-{nanos}", std::process::id()));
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

fn fake_hyprctl(dir: &Path) -> PathBuf {
    let script = r#"#!/bin/sh
DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
printf '%s\n' "$*" >> "$DIR/hypr.log"
if [ "$1" = "-j" ] && [ "$2" = "monitors" ]; then
  printf '[{"id":1,"name":"DP-2","width":1920,"height":1080,"refreshRate":60.0,"x":0,"y":0,"scale":1,"transform":0}'
  if [ -f "$DIR/created" ]; then
    name=$(cat "$DIR/created")
    printf ',{"id":99,"name":"%s","width":320,"height":240,"refreshRate":10.0,"x":0,"y":0,"scale":1,"transform":0}' "$name"
  fi
  printf ']\n'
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

fn base_args(tmp: &TempDir, runtime: &Path, log_path: &Path, input: &[&str]) -> Vec<String> {
    let hyprctl = fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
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
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--mode".to_string(),
        "fixed".to_string(),
        "--width".to_string(),
        "320".to_string(),
        "--height".to_string(),
        "240".to_string(),
        "--fps".to_string(),
        "10".to_string(),
        "--bitrate".to_string(),
        "400000".to_string(),
        "--encoder".to_string(),
        "x264".to_string(),
        "--stats-interval".to_string(),
        "1".to_string(),
    ];
    for arg in input {
        args.push((*arg).to_string());
    }
    let _ = log_path;
    args
}

fn device() -> DeviceInfo {
    DeviceInfo {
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
    }
}

fn hello_line(token: &str, input: Option<InputRequest>) -> String {
    encode_client_line(&ClientMessage::Hello {
        protocol: PROTOCOL_VERSION,
        token: token.to_string(),
        device: device(),
        codecs: vec!["h264".to_string()],
        input,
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

fn read_stream_start(stream: &mut TcpStream) -> (String, Option<InputGrant>) {
    let (msg_type, payload) = read_message(stream).expect("read stream_start");
    assert_eq!(msg_type, MSG_JSON);
    match serde_json::from_slice::<HostMessage>(&payload).expect("parse host JSON") {
        HostMessage::StreamStart {
            session_id, input, ..
        } => (session_id, input),
        other => panic!("expected stream_start, got {other:?}"),
    }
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

fn input_line(json: &str) -> String {
    format!("{json}\n")
}

fn read_actions(path: &Path) -> Vec<serde_json::Value> {
    read_optional(path)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("valid action JSON line"))
        .collect()
}

fn stop_with_sigint(child: &mut Child, log_path: &Path) {
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }
    let status = wait_child(child, Duration::from_secs(5));
    let log = read_optional(log_path);
    assert_eq!(status.code(), Some(0), "host log:\n{log}");
    assert!(log.contains("cleanup complete"), "host log:\n{log}");
}

fn request(touch: bool, pen: bool, max_contacts: u32) -> InputRequest {
    InputRequest {
        version: 1,
        touch,
        pen,
        keyboard: false,
        max_contacts,
    }
}

#[test]
fn fake_sink_records_touch_pen_actions_and_counters() {
    let tmp = TempDir::new("fake-actions");
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let actions_path = tmp.path.join("actions.jsonl");
    let actions_arg = actions_path.to_string_lossy().to_string();
    let args = base_args(
        &tmp,
        &runtime,
        &log_path,
        &[
            "--input-sink",
            "fake",
            "--input-log",
            actions_arg.as_str(),
            "--palm-guard-ms",
            "0",
            "--once",
            "--seconds",
            "4",
        ],
    );
    let mut child = spawn_host(&args, &log_path);
    let (token, port, initial_log) = wait_ready(&log_path, &mut child);
    assert!(
        initial_log.contains("input: backend")
            && initial_log.contains("status=ready")
            && initial_log.contains("eraser=yes"),
        "backend marker missing:\n{initial_log}"
    );
    assert!(
        initial_log.contains("reason=fake-sink"),
        "fake backend reason missing:\n{initial_log}"
    );

    let mut stream = connect(port);
    send(
        &mut stream,
        &hello_line(&token, Some(request(true, true, 4))),
    );
    let (session_id, grant) = read_stream_start(&mut stream);
    let grant = grant.expect("fake sink should grant input");
    assert_eq!(grant.version, 1);
    assert!(grant.touch && grant.pen && grant.eraser);
    assert_eq!(grant.max_contacts, 4);
    assert_eq!(grant.coordinate_space, "video_content");
    assert!(
        wait_until(Duration::from_secs(2), || {
            let log = read_optional(&log_path);
            log.contains(&format!(
                "input: session session={session_id} touch=on pen=on eraser=on max_contacts=4"
            ))
        }),
        "session marker missing:\n{}",
        read_optional(&log_path)
    );
    let log = read_optional(&log_path);
    assert!(
        log.contains("input: pen mapping=output rect=0,0,320,240"),
        "pen mapping marker missing:\n{log}"
    );

    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );

    let lines = [
        r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5,"modifiers":["ctrl","shift"]}"#,
        r#"{"type":"input","tool":"touch","phase":"move","contact":0,"x":0.25,"y":0.75}"#,
        r#"{"type":"input","tool":"touch","phase":"up","contact":0,"x":0.25,"y":0.75}"#,
        r#"{"type":"input","tool":"pen","phase":"hover","contact":0,"x":0.5,"y":0.5,"pressure":0.0}"#,
        r#"{"type":"input","tool":"pen","phase":"down","contact":0,"x":0.25,"y":0.75,"pressure":0.25,"tilt_x":-45.0,"tilt_y":8.0}"#,
        r#"{"type":"input","tool":"pen","phase":"move","contact":0,"x":0.5,"y":0.5,"pressure":0.5}"#,
        r#"{"type":"input","tool":"pen","phase":"cancel","contact":0,"x":0.5,"y":0.5}"#,
        // contact >= max_contacts=4: rejected
        r#"{"type":"input","tool":"touch","phase":"down","contact":4,"x":0.5,"y":0.5}"#,
        // move for unknown contact: rejected
        r#"{"type":"input","tool":"touch","phase":"move","contact":2,"x":0.5,"y":0.5}"#,
        // malformed field type: rejected
        r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":"bad","y":0.5}"#,
    ];
    for line in lines {
        send(&mut stream, &input_line(line));
    }

    assert!(
        wait_until(Duration::from_secs(3), || read_actions(&actions_path).len()
            >= 10),
        "actions not written:\n{}",
        read_optional(&actions_path)
    );
    // Wait for at least one interval stats line while the session is active.
    assert!(
        wait_until(Duration::from_secs(3), || {
            read_optional(&log_path).contains("input stats: session=")
        }),
        "input stats interval missing:\n{}",
        read_optional(&log_path)
    );

    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Bye).unwrap(),
    );
    drop(stream);
    let status = wait_child(&mut child, Duration::from_secs(10));
    let log = read_optional(&log_path);
    assert_eq!(status.code(), Some(0), "host log:\n{log}");

    let actions = read_actions(&actions_path);
    assert_eq!(actions.len(), 11, "actions:\n{log}");
    for (index, action) in actions.iter().enumerate() {
        assert_eq!(action["seq"], (index + 1) as u64);
        assert_eq!(action["session"], session_id);
    }
    assert_eq!(actions[0]["action"], "pointer_move");
    assert_eq!(actions[0]["x"], 160);
    assert_eq!(actions[0]["y"], 120);
    assert_eq!(actions[1]["action"], "modifiers");
    assert_eq!(actions[1]["keys"], serde_json::json!(["shift", "ctrl"]));
    assert_eq!(actions[1]["pressed"], true);
    assert_eq!(actions[2]["action"], "pointer_button");
    assert_eq!(actions[2]["button"], "left");
    assert_eq!(actions[2]["pressed"], true);
    assert_eq!(actions[3]["action"], "pointer_move");
    assert_eq!(actions[3]["x"], 80);
    assert_eq!(actions[3]["y"], 180);
    assert_eq!(actions[4]["action"], "pointer_button");
    assert_eq!(actions[4]["pressed"], false);
    assert_eq!(actions[5]["action"], "modifiers");
    assert_eq!(actions[5]["pressed"], false);
    assert_eq!(actions[6]["action"], "tablet");
    assert_eq!(actions[6]["tool"], "pen");
    assert_eq!(actions[6]["phase"], "hover");
    assert_eq!(actions[6]["pressure"], 0);
    assert_eq!(actions[7]["action"], "tablet");
    assert_eq!(actions[7]["phase"], "down");
    assert_eq!(actions[7]["x"], 80);
    assert_eq!(actions[7]["y"], 180);
    assert_eq!(actions[7]["pressure"], 2048);
    assert_eq!(actions[7]["tilt_x"], -4500);
    assert_eq!(actions[7]["tilt_y"], 800);
    assert_eq!(actions[7]["mapping"], "output");
    assert_eq!(actions[8]["action"], "tablet");
    assert_eq!(actions[8]["phase"], "move");
    assert_eq!(actions[8]["pressure"], 4096);
    assert_eq!(actions[9]["action"], "tablet");
    assert_eq!(actions[9]["phase"], "cancel");
    assert_eq!(actions[9]["pressure"], 0);
    assert_eq!(actions[10]["action"], "release_all");
    assert_eq!(actions[10]["reason"], "bye");

    assert!(
        log.contains(&format!(
            "input: released session={session_id} contacts=0 reason=bye"
        )),
        "log:\n{log}"
    );
    let summary_line = log
        .lines()
        .find(|line| line.starts_with("input summary: "))
        .expect("input summary line");
    assert!(summary_line.contains(&format!("session={session_id}")));
    assert!(summary_line.contains("events=10"), "{summary_line}");
    assert!(summary_line.contains("accepted=7"), "{summary_line}");
    assert!(summary_line.contains("rejected=3"), "{summary_line}");
    assert!(summary_line.contains("dropped=0"), "{summary_line}");
    assert!(
        summary_line.contains("suppressed_touch=0"),
        "{summary_line}"
    );
    assert!(summary_line.contains("input_latency_avg_ms="));
    assert!(summary_line.contains("input_latency_max_ms="));
    let mode = fs::metadata(&actions_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "action log mode {mode:o}");
}

#[test]
fn capability_matrix_old_client_wrong_version_and_before_ready() {
    let tmp = TempDir::new("capabilities");
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let actions_path = tmp.path.join("actions.jsonl");
    let args = base_args(
        &tmp,
        &runtime,
        &log_path,
        &[
            "--input-sink",
            "fake",
            "--input-log",
            actions_path.to_string_lossy().as_ref(),
            "--palm-guard-ms",
            "0",
            "--seconds",
            "2",
        ],
    );
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);

    // touch only, max_contacts=3
    let mut s1 = connect(port);
    send(&mut s1, &hello_line(&token, Some(request(true, false, 3))));
    let (_, grant) = read_stream_start(&mut s1);
    let grant = grant.unwrap();
    assert!(grant.touch && !grant.pen && !grant.eraser);
    assert_eq!(grant.max_contacts, 3);
    send(&mut s1, &encode_client_line(&ClientMessage::Ready).unwrap());
    send(&mut s1, &encode_client_line(&ClientMessage::Bye).unwrap());
    drop(s1);

    // pen only
    let mut s2 = connect(port);
    send(&mut s2, &hello_line(&token, Some(request(false, true, 99))));
    let (_, grant) = read_stream_start(&mut s2);
    let grant = grant.unwrap();
    assert!(!grant.touch && grant.pen && grant.eraser);
    assert_eq!(grant.max_contacts, 10);
    send(&mut s2, &encode_client_line(&ClientMessage::Ready).unwrap());
    send(&mut s2, &encode_client_line(&ClientMessage::Bye).unwrap());
    drop(s2);

    // old client: no hello.input -> no grant
    let mut s3 = connect(port);
    send(&mut s3, &hello_line(&token, None));
    let (_, grant) = read_stream_start(&mut s3);
    assert!(grant.is_none());
    send(&mut s3, &encode_client_line(&ClientMessage::Ready).unwrap());
    send(&mut s3, &encode_client_line(&ClientMessage::Bye).unwrap());
    drop(s3);

    // wrong input version (raw JSON) -> no grant, hello still succeeds
    let mut s4 = connect(port);
    let raw = format!(
        "{{\"type\":\"hello\",\"protocol\":1,\"token\":\"{token}\",\"device\":{},\"codecs\":[\"h264\"],\"input\":{{\"version\":2,\"touch\":true,\"pen\":true,\"max_contacts\":10}}}}\n",
        serde_json::to_string(&device()).unwrap()
    );
    send(&mut s4, &raw);
    let (_, grant) = read_stream_start(&mut s4);
    assert!(grant.is_none());
    send(&mut s4, &encode_client_line(&ClientMessage::Ready).unwrap());
    send(&mut s4, &encode_client_line(&ClientMessage::Bye).unwrap());
    drop(s4);

    // input before ready is ignored/counted, then ready streams normally
    let mut s5 = connect(port);
    send(&mut s5, &hello_line(&token, Some(request(true, true, 10))));
    let (session5, grant) = read_stream_start(&mut s5);
    assert!(grant.is_some());
    send(
        &mut s5,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        ),
    );
    send(&mut s5, &encode_client_line(&ClientMessage::Ready).unwrap());
    send(&mut s5, &encode_client_line(&ClientMessage::Bye).unwrap());
    drop(s5);
    assert!(
        wait_until(Duration::from_secs(3), || {
            let log = read_optional(&log_path);
            log.contains(&format!("input summary: session={session5}"))
        }),
        "summary missing:\n{}",
        read_optional(&log_path)
    );
    let log = read_optional(&log_path);
    let summary = log
        .lines()
        .find(|line| line.starts_with(&format!("input summary: session={session5}")))
        .unwrap();
    assert!(summary.contains("events=1"), "{summary}");
    assert!(summary.contains("rejected=1"), "{summary}");
    // No actions from rejected pre-ready input.
    let actions = read_actions(&actions_path);
    assert!(
        !actions
            .iter()
            .any(|a| a["session"] == session5.as_str() && a["action"] != "release_all"),
        "unexpected pre-ready actions: {actions:?}"
    );
    stop_with_sigint(&mut child, &log_path);
}

#[test]
fn input_off_omits_grant_and_video_still_streams() {
    let tmp = TempDir::new("input-off");
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let args = base_args(
        &tmp,
        &runtime,
        &log_path,
        &["--input", "off", "--once", "--seconds", "2"],
    );
    let mut child = spawn_host(&args, &log_path);
    let (token, port, initial_log) = wait_ready(&log_path, &mut child);
    assert!(
        initial_log.contains("input: backend") && initial_log.contains("status=disabled"),
        "log:\n{initial_log}"
    );
    let mut stream = connect(port);
    send(
        &mut stream,
        &hello_line(&token, Some(request(true, true, 10))),
    );
    let (session_id, grant) = read_stream_start(&mut stream);
    assert!(grant.is_none());
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );
    send(
        &mut stream,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        ),
    );
    // Video continues: read at least one frame after rejecting input.
    let mut saw_frame = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match read_message(&mut stream) {
            Ok((msg_type, payload)) if !payload.is_empty() => {
                if msg_type == 3 {
                    saw_frame = true;
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(saw_frame, "expected video frames with --input off");
    drop(stream);
    let status = wait_child(&mut child, Duration::from_secs(10));
    let log = read_optional(&log_path);
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(!log.contains(&format!("input: session session={session_id}")));
    assert!(!log.contains("input summary:"));
}

#[test]
fn force_no_input_reports_unavailable_and_keeps_video_streaming() {
    for (mode, expect_touch, expect_pen) in [
        ("all", false, false),
        ("touch", false, true),
        ("pen", true, false),
    ] {
        let tmp = TempDir::new(&format!("force-{mode}"));
        let runtime = tmp.path.join("runtime");
        let log_path = tmp.path.join("host.log");
        let actions_path = tmp.path.join("actions.jsonl");
        let actions_arg = actions_path.to_string_lossy().to_string();
        let args = base_args(
            &tmp,
            &runtime,
            &log_path,
            &[
                "--input-sink",
                "fake",
                "--input-log",
                actions_arg.as_str(),
                "--palm-guard-ms",
                "0",
                "--force-no-input",
                mode,
                "--once",
                "--seconds",
                "3",
            ],
        );
        let mut child = spawn_host(&args, &log_path);
        let (token, port, initial_log) = wait_ready(&log_path, &mut child);

        let backend_line = initial_log
            .lines()
            .find(|line| line.starts_with("input: backend "))
            .unwrap_or_else(|| panic!("backend line missing for {mode}:\n{initial_log}"));
        assert!(
            !backend_line.contains("status=disabled"),
            "force-no-input is not --input off: {backend_line}"
        );
        if expect_touch {
            assert!(
                backend_line.contains("touch=hyprland-pointer"),
                "{backend_line}"
            );
        } else {
            assert!(backend_line.contains("touch=unavailable"), "{backend_line}");
        }
        if expect_pen {
            assert!(
                backend_line.contains("pen=uinput-tablet eraser=yes"),
                "{backend_line}"
            );
        } else {
            assert!(
                backend_line.contains("pen=unavailable eraser=no"),
                "{backend_line}"
            );
        }
        if expect_touch || expect_pen {
            assert!(
                backend_line.contains("status=ready"),
                "partial force should stay ready: {backend_line}"
            );
        } else {
            assert!(
                backend_line.contains("status=unavailable"),
                "{backend_line}"
            );
        }

        let mut stream = connect(port);
        send(
            &mut stream,
            &hello_line(&token, Some(request(true, true, 10))),
        );
        let (_session_id, grant) = read_stream_start(&mut stream);
        if !expect_touch && !expect_pen {
            assert!(grant.is_none(), "force all must omit the grant");
        } else {
            let grant = grant.expect("partial force should still grant the available tool");
            assert_eq!(grant.touch, expect_touch, "mode={mode}");
            assert_eq!(grant.pen, expect_pen, "mode={mode}");
            assert_eq!(grant.eraser, expect_pen, "mode={mode}");
        }
        send(
            &mut stream,
            &encode_client_line(&ClientMessage::Ready).unwrap(),
        );
        // Send an input line for each tool; only granted tools may act.
        for line in [
            r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
            r#"{"type":"input","tool":"pen","phase":"hover","contact":0,"x":0.5,"y":0.5}"#,
        ] {
            send(&mut stream, &input_line(line));
        }
        let mut saw_frame = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match read_message(&mut stream) {
                Ok((3, payload)) if !payload.is_empty() => {
                    saw_frame = true;
                    break;
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        assert!(
            saw_frame,
            "video must still stream with force-no-input={mode}"
        );

        send(
            &mut stream,
            &encode_client_line(&ClientMessage::Bye).unwrap(),
        );
        drop(stream);
        let status = wait_child(&mut child, Duration::from_secs(10));
        let log = read_optional(&log_path);
        assert_eq!(status.code(), Some(0), "mode={mode} log:\n{log}");
        let actions = read_actions(&actions_path);
        if !expect_touch && !expect_pen {
            assert!(
                actions.is_empty(),
                "force all produced actions: {actions:?}"
            );
            assert!(!log.contains("input: session "), "log:\n{log}");
        } else if expect_pen {
            assert!(
                actions.iter().any(|a| a["action"] == "tablet"
                    && a["tool"] == "pen"
                    && a["phase"] == "hover"
                    && a["mapping"] == "output"
                    && a["x"] == 160
                    && a["y"] == 120),
                "mode={mode} actions: {actions:?}"
            );
            assert!(
                !actions.iter().any(|a| a["action"] == "pointer_move"),
                "touch must be unavailable: {actions:?}"
            );
        } else {
            assert!(
                actions
                    .iter()
                    .any(|a| a["action"] == "pointer_move" && a["x"] == 160 && a["y"] == 120),
                "mode={mode} actions: {actions:?}"
            );
            assert!(
                !actions.iter().any(|a| a["action"] == "tablet"),
                "pen must be unavailable: {actions:?}"
            );
        }
        let mode_bits = fs::metadata(&actions_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode_bits, 0o600, "action log mode {mode_bits:o}");
    }
}

#[test]
fn disconnect_releases_all_and_reconnect_starts_fresh() {
    let tmp = TempDir::new("disconnect");
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let actions_path = tmp.path.join("actions.jsonl");
    let args = base_args(
        &tmp,
        &runtime,
        &log_path,
        &[
            "--input-sink",
            "fake",
            "--input-log",
            actions_path.to_string_lossy().as_ref(),
            "--palm-guard-ms",
            "0",
        ],
    );
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);

    let mut s1 = connect(port);
    send(&mut s1, &hello_line(&token, Some(request(true, true, 10))));
    let (session1, grant) = read_stream_start(&mut s1);
    assert!(grant.is_some());
    send(&mut s1, &encode_client_line(&ClientMessage::Ready).unwrap());
    send(
        &mut s1,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        ),
    );
    assert!(
        wait_until(Duration::from_secs(3), || {
            read_actions(&actions_path)
                .iter()
                .any(|a| a["session"] == session1.as_str() && a["action"] == "pointer_button")
        }),
        "down action missing:\n{}",
        read_optional(&actions_path)
    );
    // Abrupt disconnect without Bye.
    drop(s1);
    assert!(
        wait_until(Duration::from_secs(3), || {
            let log = read_optional(&log_path);
            log.contains(&format!(
                "input: released session={session1} contacts=1 reason=disconnect"
            ))
        }),
        "release marker missing:\n{}",
        read_optional(&log_path)
    );
    let actions = read_actions(&actions_path);
    let release = actions
        .iter()
        .find(|a| a["action"] == "release_all")
        .expect("release_all action");
    assert_eq!(release["session"], session1);
    assert_eq!(release["reason"], "disconnect");

    // Reconnect: fresh contact state; an old contact move is rejected, new down works.
    let mut s2 = connect(port);
    send(&mut s2, &hello_line(&token, Some(request(true, true, 10))));
    let (session2, grant) = read_stream_start(&mut s2);
    assert!(grant.is_some());
    assert_ne!(session1, session2);
    send(&mut s2, &encode_client_line(&ClientMessage::Ready).unwrap());
    send(
        &mut s2,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"move","contact":0,"x":0.5,"y":0.5}"#,
        ),
    );
    send(
        &mut s2,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.25,"y":0.25}"#,
        ),
    );
    assert!(
        wait_until(Duration::from_secs(3), || {
            read_actions(&actions_path).iter().any(|a| {
                a["session"] == session2.as_str()
                    && a["action"] == "pointer_button"
                    && a["pressed"] == true
            })
        }),
        "reconnect down missing:\n{}",
        read_optional(&actions_path)
    );
    send(&mut s2, &encode_client_line(&ClientMessage::Bye).unwrap());
    drop(s2);
    assert!(
        wait_until(Duration::from_secs(3), || {
            let log = read_optional(&log_path);
            log.contains(&format!("input summary: session={session2}"))
        }),
        "session2 summary missing:\n{}",
        read_optional(&log_path)
    );
    let log = read_optional(&log_path);
    let summary2 = log
        .lines()
        .find(|line| line.starts_with(&format!("input summary: session={session2}")))
        .expect("summary2");
    assert!(summary2.contains("rejected=1"), "{summary2}");
    assert!(summary2.contains("accepted=1"), "{summary2}");
    // Sequence numbers are monotonic across the host run and across sessions.
    let actions = read_actions(&actions_path);
    for pair in actions.windows(2) {
        let a = pair[0]["seq"].as_u64().unwrap();
        let b = pair[1]["seq"].as_u64().unwrap();
        assert_eq!(b, a + 1, "seq must be monotonic: {actions:?}");
    }
    assert!(actions
        .iter()
        .any(|a| a["session"] == session2 && a["action"] == "release_all" && a["reason"] == "bye"));
    stop_with_sigint(&mut child, &log_path);
}

#[test]
fn palm_rejection_guard_is_enforced_over_loopback() {
    let tmp = TempDir::new("palm");
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let actions_path = tmp.path.join("actions.jsonl");
    let actions_arg = actions_path.to_string_lossy().to_string();
    let args = base_args(
        &tmp,
        &runtime,
        &log_path,
        &[
            "--input-sink",
            "fake",
            "--input-log",
            actions_arg.as_str(),
            "--palm-guard-ms",
            "100",
            "--once",
            "--seconds",
            "4",
        ],
    );
    let mut child = spawn_host(&args, &log_path);
    let (token, port, _) = wait_ready(&log_path, &mut child);
    let mut stream = connect(port);
    send(
        &mut stream,
        &hello_line(&token, Some(request(true, true, 10))),
    );
    let (session_id, grant) = read_stream_start(&mut stream);
    assert!(grant.is_some());
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );

    send(
        &mut stream,
        &input_line(r#"{"type":"input","tool":"pen","phase":"hover","contact":0,"x":0.5,"y":0.5}"#),
    );
    assert!(wait_until(Duration::from_secs(3), || read_actions(
        &actions_path
    )
    .iter()
    .any(|a| a["action"] == "tablet" && a["phase"] == "hover")));

    // Touch during pen proximity is suppressed and emits no pointer actions.
    send(
        &mut stream,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        ),
    );
    send(
        &mut stream,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"move","contact":0,"x":0.25,"y":0.25}"#,
        ),
    );
    // End pen hover (cancel lifts it) and immediately touch inside the guard.
    send(
        &mut stream,
        &input_line(
            r#"{"type":"input","tool":"pen","phase":"cancel","contact":0,"x":0.5,"y":0.5}"#,
        ),
    );
    send(
        &mut stream,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        ),
    );
    // Wait beyond the 100 ms guard, then a fresh touch must drive the pointer.
    thread::sleep(Duration::from_millis(220));
    send(
        &mut stream,
        &input_line(
            r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        ),
    );
    assert!(
        wait_until(Duration::from_secs(3), || {
            read_actions(&actions_path)
                .iter()
                .any(|a| a["action"] == "pointer_move" && a["x"] == 160 && a["y"] == 120)
        }),
        "final touch pointer action missing:\n{}",
        read_optional(&actions_path)
    );
    send(
        &mut stream,
        &input_line(r#"{"type":"input","tool":"touch","phase":"up","contact":0,"x":0.5,"y":0.5}"#),
    );
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Bye).unwrap(),
    );
    drop(stream);
    let status = wait_child(&mut child, Duration::from_secs(10));
    let log = read_optional(&log_path);
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let actions = read_actions(&actions_path);
    let pointer_moves: Vec<_> = actions
        .iter()
        .filter(|a| a["action"] == "pointer_move")
        .collect();
    assert_eq!(
        pointer_moves.len(),
        1,
        "suppressed touches moved pointer: {actions:?}"
    );
    assert!(actions.iter().any(|a| a["action"] == "release_all"));
    let summary = log
        .lines()
        .find(|line| line.starts_with(&format!("input summary: session={session_id}")))
        .expect("summary line");
    assert!(summary.contains("suppressed_touch=3"), "{summary}");
    assert!(summary.contains("dropped=0"), "{summary}");
}

#[test]
fn invalid_input_flags_fail_before_output_or_state_side_effects() {
    let tmp = TempDir::new("invalid-flags");
    let runtime = tmp.path.join("runtime");
    let hyprctl = fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let base = vec![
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
        "fixed".to_string(),
        "--width".to_string(),
        "320".to_string(),
        "--height".to_string(),
        "240".to_string(),
        "--fps".to_string(),
        "10".to_string(),
        "--bitrate".to_string(),
        "400000".to_string(),
        "--encoder".to_string(),
        "x264".to_string(),
    ];

    // fake sink without --input-log
    let output = Command::new(BIN)
        .args(&base)
        .args(["--input-sink", "fake"])
        .output()
        .unwrap();
    assert_ne!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--input-sink fake requires --input-log"),
        "{stderr}"
    );
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
    assert!(!runtime.join("state.json").exists());

    // palm guard out of range
    let output = Command::new(BIN)
        .args(&base)
        .args(["--palm-guard-ms", "2001"])
        .output()
        .unwrap();
    assert_ne!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--palm-guard-ms"), "{stderr}");
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
    assert!(!runtime.join("state.json").exists());

    // unwritable fake log path (a directory)
    let bad_log = tmp.path.join("log-is-dir");
    fs::create_dir(&bad_log).unwrap();
    let output = Command::new(BIN)
        .args(&base)
        .args([
            "--input-sink",
            "fake",
            "--input-log",
            bad_log.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert_ne!(output.status.code(), Some(0));
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
    assert!(!runtime.join("state.json").exists());
}
