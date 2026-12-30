//! Device-free M5 keyboard/gesture integration tests using the fake sink and
//! real TCP loopback. Never opens `/dev/uinput` or touches the real cursor.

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
            std::env::temp_dir().join(format!("vt-m5-{name}-{}-{nanos}", std::process::id()));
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
    let (token, port) = (parse_token(&log).unwrap(), parse_port(&log).unwrap());
    (token, port, log)
}

fn base_args(tmp: &TempDir, runtime: &Path, log_path: &Path, extra: &[&str]) -> Vec<String> {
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
    for arg in extra {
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

fn read_stream_start_value(
    stream: &mut TcpStream,
) -> (String, Option<InputGrant>, serde_json::Value) {
    let (msg_type, payload) = read_message(stream).expect("read stream_start");
    assert_eq!(msg_type, MSG_JSON);
    let value: serde_json::Value =
        serde_json::from_slice(&payload).expect("parse stream_start JSON");
    match serde_json::from_value::<HostMessage>(value.clone()).expect("parse host JSON") {
        HostMessage::StreamStart {
            session_id, input, ..
        } => (session_id, input, value),
        other => panic!("expected stream_start, got {other:?}"),
    }
}

fn read_stream_start(stream: &mut TcpStream) -> (String, Option<InputGrant>) {
    let (session_id, input, _) = read_stream_start_value(stream);
    (session_id, input)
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

fn line(json: &str) -> String {
    format!("{json}\n")
}

fn read_actions(path: &Path) -> Vec<serde_json::Value> {
    read_optional(path)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("valid action JSON line"))
        .collect()
}

fn request(touch: bool, pen: bool, keyboard: bool, max_contacts: u32) -> InputRequest {
    InputRequest {
        version: 1,
        touch,
        pen,
        keyboard,
        max_contacts,
    }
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

fn summary_line(log: &str, session: &str) -> String {
    log.lines()
        .find(|line| line.starts_with(&format!("input summary: session={session} ")))
        .unwrap_or_else(|| panic!("summary missing for {session}:\n{log}"))
        .to_string()
}

#[test]
fn fake_sink_logs_key_and_two_finger_scroll_actions_and_counters() {
    let tmp = TempDir::new("key-scroll");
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
            "5",
        ],
    );
    let mut child = spawn_host(&args, &log_path);
    let (token, port, initial_log) = wait_ready(&log_path, &mut child);
    assert!(
        initial_log.contains("input: backend")
            && initial_log.contains("keyboard=on")
            && initial_log.contains("gesture=scroll")
            && initial_log.contains("status=ready"),
        "backend/gesture marker missing:\n{initial_log}"
    );

    let mut stream = connect(port);
    send(
        &mut stream,
        &hello_line(&token, Some(request(true, false, true, 4))),
    );
    let (session_id, grant) = read_stream_start(&mut stream);
    let grant = grant.expect("fake sink should grant touch+keyboard");
    assert_eq!(grant.version, 1);
    assert!(grant.touch && grant.keyboard);
    assert!(!grant.pen && !grant.eraser);
    assert!(wait_until(Duration::from_secs(2), || {
        read_optional(&log_path).contains(&format!(
            "input: session session={session_id} touch=on pen=off eraser=off max_contacts=4 keyboard=on gesture=scroll"
        ))
    }));
    send(
        &mut stream,
        &encode_client_line(&ClientMessage::Ready).unwrap(),
    );

    let lines = [
        r#"{"type":"key","keycode":30,"phase":"down","modifiers":["shift","ctrl"],"timestamp_us":1}"#,
        r#"{"type":"key","keycode":30,"phase":"repeat","modifiers":["shift","ctrl"],"timestamp_us":2}"#,
        r#"{"type":"key","keycode":30,"phase":"up","modifiers":[],"timestamp_us":3}"#,
        // Invalid evdev keycodes are dropped + counted, never fatal.
        r#"{"type":"key","keycode":0,"phase":"down"}"#,
        r#"{"type":"key","keycode":768,"phase":"down"}"#,
        // Two-finger vertical scroll on the 320x240 fake output.
        r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        r#"{"type":"input","tool":"touch","phase":"down","contact":1,"x":0.5,"y":0.6}"#,
        r#"{"type":"input","tool":"touch","phase":"move","contact":0,"x":0.5,"y":0.4}"#,
        r#"{"type":"input","tool":"touch","phase":"move","contact":1,"x":0.5,"y":0.5}"#,
    ];
    for item in lines {
        send(&mut stream, &line(item));
    }

    assert!(
        wait_until(Duration::from_secs(3), || {
            let actions = read_actions(&actions_path);
            actions.iter().any(|a| a["action"] == "scroll")
                && actions.iter().filter(|a| a["action"] == "key").count() >= 3
        }),
        "actions missing:\n{}",
        read_optional(&actions_path)
    );
    assert!(
        wait_until(Duration::from_secs(3), || {
            let log = read_optional(&log_path);
            log.lines().any(|line| {
                line.starts_with("input stats: ")
                    && line.contains("keys=3")
                    && line.contains("scroll_events=1")
            })
        }),
        "input stats interval missing keys/scroll_events:\n{}",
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
    for (index, action) in actions.iter().enumerate() {
        assert_eq!(action["seq"], (index + 1) as u64);
        assert_eq!(action["session"], session_id);
    }
    let keys: Vec<_> = actions.iter().filter(|a| a["action"] == "key").collect();
    assert_eq!(keys.len(), 3, "actions: {actions:?}");
    assert_eq!(keys[0]["keycode"], 30);
    assert_eq!(keys[0]["phase"], "down");
    assert_eq!(keys[0]["modifiers"], serde_json::json!(["shift", "ctrl"]));
    assert_eq!(keys[1]["phase"], "repeat");
    assert_eq!(keys[2]["phase"], "up");
    assert_eq!(keys[2]["modifiers"], serde_json::json!([]));

    let scrolls: Vec<_> = actions.iter().filter(|a| a["action"] == "scroll").collect();
    assert_eq!(scrolls.len(), 1, "actions: {actions:?}");
    assert_eq!(scrolls[0]["dx"], 0);
    assert_eq!(scrolls[0]["dy"], -24);
    // The two-finger gesture released the initial primary pointer button and
    // never pressed another button/click; release_all is the last action.
    assert!(
        actions
            .iter()
            .any(|a| a["action"] == "pointer_button" && a["pressed"] == false),
        "actions: {actions:?}"
    );
    let release = actions.last().unwrap();
    assert_eq!(release["action"], "release_all");
    assert_eq!(release["reason"], "bye");

    let summary = summary_line(&log, &session_id);
    assert!(summary.contains("keys=3"), "{summary}");
    assert!(summary.contains("scroll_events=1"), "{summary}");
    assert!(summary.contains("rejected=2"), "{summary}");
    let mode = fs::metadata(&actions_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "action log mode {mode:o}");
    stop_with_sigint(&mut child, &log_path);
}

#[test]
fn keyboard_capability_matrix_off_force_no_input_and_keyboard_only() {
    // 1) --input off disables keyboard + gestures and omits the grant.
    {
        let tmp = TempDir::new("off");
        let runtime = tmp.path.join("runtime");
        let log_path = tmp.path.join("host.log");
        let actions_path = tmp.path.join("actions.jsonl");
        let args = base_args(
            &tmp,
            &runtime,
            &log_path,
            &[
                "--input",
                "off",
                "--input-sink",
                "fake",
                "--input-log",
                actions_path.to_string_lossy().as_ref(),
                "--once",
                "--seconds",
                "2",
            ],
        );
        let mut child = spawn_host(&args, &log_path);
        let (token, port, initial_log) = wait_ready(&log_path, &mut child);
        assert!(
            initial_log.contains("keyboard=off")
                && initial_log.contains("gesture=off")
                && initial_log.contains("status=disabled"),
            "input-off markers missing:\n{initial_log}"
        );
        let mut stream = connect(port);
        send(
            &mut stream,
            &hello_line(&token, Some(request(true, true, true, 10))),
        );
        let (_, grant) = read_stream_start(&mut stream);
        assert!(grant.is_none());
        send(
            &mut stream,
            &encode_client_line(&ClientMessage::Ready).unwrap(),
        );
        send(
            &mut stream,
            &line(r#"{"type":"key","keycode":30,"phase":"down"}"#),
        );
        assert!(wait_until(Duration::from_secs(3), || {
            matches!(read_message(&mut stream), Ok((3, payload)) if !payload.is_empty())
        }));
        drop(stream);
        let status = wait_child(&mut child, Duration::from_secs(10));
        let log = read_optional(&log_path);
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        assert!(read_actions(&actions_path).is_empty());
        assert!(!log.contains("input: session "));
        assert!(!log.contains("input summary:"));
    }

    // 2) --force-no-input keyboard hides keyboard but keeps touch/gesture and
    // rejects key lines without closing the video session.
    {
        let tmp = TempDir::new("force-keyboard");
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
                "--force-no-input",
                "keyboard",
                "--once",
                "--seconds",
                "3",
            ],
        );
        let mut child = spawn_host(&args, &log_path);
        let (token, port, initial_log) = wait_ready(&log_path, &mut child);
        assert!(
            initial_log.contains("keyboard=unavailable")
                && initial_log.contains("gesture=scroll")
                && initial_log.contains("status=ready"),
            "forced keyboard markers missing:\n{initial_log}"
        );
        let mut stream = connect(port);
        send(
            &mut stream,
            &hello_line(&token, Some(request(true, false, true, 10))),
        );
        let (session_id, grant, start_value) = read_stream_start_value(&mut stream);
        let grant = grant.expect("touch remains grantable");
        assert!(grant.touch && !grant.keyboard);
        assert_eq!(start_value["input"]["touch"], true);
        assert_eq!(start_value["input"]["keyboard"], false);
        assert!(wait_until(Duration::from_secs(2), || {
            read_optional(&log_path).contains(&format!(
                "input: session session={session_id} touch=on pen=off eraser=off max_contacts=10 keyboard=off gesture=scroll"
            ))
        }));
        send(
            &mut stream,
            &encode_client_line(&ClientMessage::Ready).unwrap(),
        );
        send(
            &mut stream,
            &line(r#"{"type":"key","keycode":30,"phase":"down"}"#),
        );
        send(
            &mut stream,
            &line(r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#),
        );
        assert!(wait_until(Duration::from_secs(3), || {
            read_actions(&actions_path)
                .iter()
                .any(|a| a["action"] == "pointer_move" && a["x"] == 160 && a["y"] == 120)
        }));
        send(
            &mut stream,
            &line(r#"{"type":"input","tool":"touch","phase":"up","contact":0,"x":0.5,"y":0.5}"#),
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
        assert!(!actions.iter().any(|a| a["action"] == "key"));
        assert!(actions.iter().any(|a| a["action"] == "pointer_move"));
        let summary = summary_line(&log, &session_id);
        assert!(summary.contains("keys=0"), "{summary}");
        assert!(summary.contains("rejected=1"), "{summary}");
    }

    // 3) --force-no-input all omits the grant even when keyboard is requested.
    {
        let tmp = TempDir::new("force-all");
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
                "--force-no-input",
                "all",
                "--once",
                "--seconds",
                "2",
            ],
        );
        let mut child = spawn_host(&args, &log_path);
        let (token, port, initial_log) = wait_ready(&log_path, &mut child);
        assert!(
            initial_log.contains("keyboard=unavailable")
                && initial_log.contains("status=unavailable"),
            "force-all markers missing:\n{initial_log}"
        );
        let mut stream = connect(port);
        send(
            &mut stream,
            &hello_line(&token, Some(request(true, true, true, 10))),
        );
        let (_, grant, start_value) = read_stream_start_value(&mut stream);
        assert!(grant.is_none());
        assert!(
            start_value.get("input").is_none(),
            "force-all must omit the whole input object: {start_value}"
        );
        send(
            &mut stream,
            &encode_client_line(&ClientMessage::Ready).unwrap(),
        );
        send(
            &mut stream,
            &line(r#"{"type":"key","keycode":30,"phase":"down"}"#),
        );
        send(
            &mut stream,
            &line(r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#),
        );
        let had_frame = wait_for_frame(&mut stream);
        assert!(had_frame, "video must still stream with force-no-input=all");
        drop(stream);
        let status = wait_child(&mut child, Duration::from_secs(10));
        assert_eq!(status.code(), Some(0), "log:\n{}", read_optional(&log_path));
        assert!(read_actions(&actions_path).is_empty());
    }

    // 4) Keyboard-only request grants keyboard but no touch/gesture; key
    // actions still work and old clients without `keyboard` get no grant.
    {
        let tmp = TempDir::new("keyboard-only");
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
        send(
            &mut s1,
            &hello_line(&token, Some(request(false, false, true, 10))),
        );
        let (session1, grant, start_value) = read_stream_start_value(&mut s1);
        let grant = grant.expect("keyboard-only request should be granted");
        assert!(!grant.touch && !grant.pen && !grant.eraser && grant.keyboard);
        assert_eq!(start_value["input"]["keyboard"], true, "{start_value}");
        assert_eq!(start_value["input"]["touch"], false, "{start_value}");
        assert_eq!(start_value["input"]["pen"], false, "{start_value}");
        assert_eq!(start_value["input"]["eraser"], false, "{start_value}");
        assert_eq!(
            start_value["input"]["coordinate_space"],
            "video_content",
            "{start_value}"
        );
        assert!(wait_until(Duration::from_secs(2), || {
            read_optional(&log_path).contains(&format!(
                "input: session session={session1} touch=off pen=off eraser=off max_contacts=10 keyboard=on gesture=off"
            ))
        }));
        send(&mut s1, &encode_client_line(&ClientMessage::Ready).unwrap());
        send(
            &mut s1,
            &line(r#"{"type":"key","keycode":28,"phase":"down","modifiers":["ctrl"]}"#),
        );
        send(
            &mut s1,
            &line(r#"{"type":"key","keycode":28,"phase":"up"}"#),
        );
        // Touch is not granted in a keyboard-only session and must not act.
        send(
            &mut s1,
            &line(r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#),
        );
        assert!(wait_until(Duration::from_secs(3), || {
            read_actions(&actions_path)
                .iter()
                .filter(|a| a["session"] == session1.as_str() && a["action"] == "key")
                .count()
                >= 2
        }));
        assert!(
            wait_for_frame(&mut s1),
            "keyboard-only grant must still stream video"
        );
        send(&mut s1, &encode_client_line(&ClientMessage::Bye).unwrap());
        drop(s1);
        assert!(wait_until(Duration::from_secs(3), || {
            read_optional(&log_path).contains(&format!("input summary: session={session1} "))
        }));
        let summary1 = summary_line(&read_optional(&log_path), &session1);
        assert!(summary1.contains("keys=2"), "{summary1}");
        assert!(summary1.contains("rejected=1"), "{summary1}");
        assert!(summary1.contains("scroll_events=0"), "{summary1}");
        let actions = read_actions(&actions_path);
        assert!(
            !actions
                .iter()
                .any(|a| a["session"] == session1.as_str()
                    && (a["action"] == "pointer_move" || a["action"] == "scroll")),
            "touch acted without a grant: {actions:?}"
        );

        // Old M4 client (no keyboard field in hello.input): keyboard not granted.
        let mut s2 = connect(port);
        send(
            &mut s2,
            &hello_line(&token, Some(request(true, false, false, 10))),
        );
        let (session2, grant) = read_stream_start(&mut s2);
        let grant = grant.expect("touch grant remains");
        assert!(grant.touch && !grant.keyboard);
        send(&mut s2, &encode_client_line(&ClientMessage::Ready).unwrap());
        send(
            &mut s2,
            &line(r#"{"type":"key","keycode":30,"phase":"down"}"#),
        );
        send(&mut s2, &encode_client_line(&ClientMessage::Bye).unwrap());
        drop(s2);
        assert!(wait_until(Duration::from_secs(3), || {
            read_optional(&log_path).contains(&format!("input summary: session={session2} "))
        }));
        let log = read_optional(&log_path);
        let summary2 = summary_line(&log, &session2);
        assert!(summary2.contains("rejected=1"), "{summary2}");
        assert!(summary2.contains("keys=0"), "{summary2}");
        let actions = read_actions(&actions_path);
        assert!(
            !actions
                .iter()
                .any(|a| a["session"] == session2.as_str() && a["action"] == "key"),
            "ungranted key acted: {actions:?}"
        );
        stop_with_sigint(&mut child, &log_path);
    }
}

fn wait_for_frame(stream: &mut TcpStream) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match read_message(stream) {
            Ok((3, payload)) if !payload.is_empty() => return true,
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    false
}

#[test]
fn release_all_clears_keys_buttons_scroll_and_reconnect_starts_fresh() {
    let tmp = TempDir::new("release");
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
    send(
        &mut s1,
        &hello_line(&token, Some(request(true, false, true, 10))),
    );
    let (session1, grant) = read_stream_start(&mut s1);
    assert!(grant.expect("grant").keyboard);
    send(&mut s1, &encode_client_line(&ClientMessage::Ready).unwrap());
    for item in [
        r#"{"type":"key","keycode":30,"phase":"down","modifiers":["shift"]}"#,
        r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        r#"{"type":"input","tool":"touch","phase":"down","contact":1,"x":0.5,"y":0.6}"#,
        r#"{"type":"input","tool":"touch","phase":"move","contact":0,"x":0.5,"y":0.4}"#,
        r#"{"type":"input","tool":"touch","phase":"move","contact":1,"x":0.5,"y":0.5}"#,
    ] {
        send(&mut s1, &line(item));
    }
    assert!(wait_until(Duration::from_secs(3), || {
        read_actions(&actions_path)
            .iter()
            .any(|a| a["session"] == session1.as_str() && a["action"] == "scroll")
    }));
    // Abrupt disconnect while key is down, pointer touch is active and scroll
    // state exists: release_all must release everything.
    drop(s1);
    assert!(wait_until(Duration::from_secs(3), || {
        let log = read_optional(&log_path);
        log.contains(&format!(
            "input: released session={session1} contacts=2 reason=disconnect"
        ))
    }));
    let log = read_optional(&log_path);
    let summary1 = summary_line(&log, &session1);
    assert!(summary1.contains("keys=1"), "{summary1}");
    assert!(summary1.contains("scroll_events=1"), "{summary1}");
    let actions = read_actions(&actions_path);
    assert!(actions.iter().any(|a| {
        a["session"] == session1.as_str()
            && a["action"] == "release_all"
            && a["reason"] == "disconnect"
    }));

    // Reconnect: fresh router state; keyboard and two-finger scroll work and a
    // stale key up for an unpressed key cannot wedge anything.
    let mut s2 = connect(port);
    send(
        &mut s2,
        &hello_line(&token, Some(request(true, false, true, 10))),
    );
    let (session2, grant) = read_stream_start(&mut s2);
    assert!(grant.expect("grant").keyboard);
    send(&mut s2, &encode_client_line(&ClientMessage::Ready).unwrap());
    for item in [
        r#"{"type":"key","keycode":30,"phase":"up"}"#,
        r#"{"type":"key","keycode":31,"phase":"down"}"#,
        r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#,
        r#"{"type":"input","tool":"touch","phase":"down","contact":1,"x":0.5,"y":0.6}"#,
        r#"{"type":"input","tool":"touch","phase":"move","contact":0,"x":0.5,"y":0.45}"#,
        r#"{"type":"input","tool":"touch","phase":"move","contact":1,"x":0.5,"y":0.55}"#,
    ] {
        send(&mut s2, &line(item));
    }
    assert!(wait_until(Duration::from_secs(3), || {
        let actions = read_actions(&actions_path);
        actions
            .iter()
            .any(|a| a["session"] == session2.as_str() && a["action"] == "key")
            && actions
                .iter()
                .any(|a| a["session"] == session2.as_str() && a["action"] == "scroll")
    }));
    send(&mut s2, &encode_client_line(&ClientMessage::Bye).unwrap());
    drop(s2);
    assert!(wait_until(Duration::from_secs(3), || {
        read_optional(&log_path).contains(&format!("input summary: session={session2} "))
    }));
    let log = read_optional(&log_path);
    let summary2 = summary_line(&log, &session2);
    assert!(summary2.contains("keys=2"), "{summary2}");
    assert!(summary2.contains("scroll_events=1"), "{summary2}");
    assert!(summary2.contains("rejected=0"), "{summary2}");
    let actions = read_actions(&actions_path);
    for pair in actions.windows(2) {
        let a = pair[0]["seq"].as_u64().unwrap();
        let b = pair[1]["seq"].as_u64().unwrap();
        assert_eq!(b, a + 1, "seq must be monotonic: {actions:?}");
    }
    stop_with_sigint(&mut child, &log_path);
}

#[test]
fn version_and_scroll_threshold_cli_flags() {
    let output = Command::new(BIN).arg("--version").output().unwrap();
    assert!(output.status.success());
    let version = String::from_utf8_lossy(&output.stdout);
    assert!(
        version.contains("0.5.0-m5"),
        "unexpected version: {version}"
    );

    let tmp = TempDir::new("invalid-threshold");
    let runtime = tmp.path.join("runtime");
    let log_path = tmp.path.join("host.log");
    let args = base_args(
        &tmp,
        &runtime,
        &log_path,
        &["--scroll-threshold-px", "10001"],
    );
    let output = Command::new(BIN).args(&args).output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--scroll-threshold-px"), "{stderr}");
    assert!(!runtime.join("state.json").exists());
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
}
