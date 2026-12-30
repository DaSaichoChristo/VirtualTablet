//! Device-free safety/testability contract tests for M2 host lifecycle.
//!
//! These use fake `hyprctl` and `adb` scripts that record every invocation and
//! an isolated `--runtime-dir`; no tablet, ADB server, or Hyprland session is
//! required.

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use vt_host::hyprland::Hyprland;
use vt_host::state::{
    self, boot_id, proc_start_ticks, recover_stale, write_state_atomic, HostState, STATE_VERSION,
};

const BIN: &str = env!("CARGO_BIN_EXE_vt-host");

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "vt-contract-{name}-{}-{}",
            std::process::id(),
            state::now_unix_secs()
        ));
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

fn stateful_fake_hyprctl(dir: &Path) -> PathBuf {
    let script = r#"#!/bin/sh
DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
printf '%s\n' "$*" >> "$DIR/hypr.log"
if [ "$1" = "-j" ] && [ "$2" = "monitors" ]; then
  printf '[{"id":1,"name":"DP-2","width":1920,"height":1080,"refreshRate":60.0}'
  if [ -f "$DIR/created" ]; then
    name=$(cat "$DIR/created")
    printf ',{"id":99,"name":"%s","width":1920,"height":1200,"refreshRate":60.0,"scale":1}' "$name"
  fi
  printf ']\n'
  exit 0
fi
if [ "$1" = "output" ] && [ "$2" = "create" ]; then
  printf '%s\n' "$4" > "$DIR/created"
  exit 0
fi
if [ "$1" = "output" ] && [ "$2" = "remove" ]; then
  if [ -f "$DIR/created" ] && [ "$(cat "$DIR/created")" = "$3" ]; then
    rm -f "$DIR/created"
  fi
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

fn run_host(args: &[&str]) -> std::process::Output {
    Command::new(BIN).args(args).output().unwrap()
}

fn spawn_host(args: &[&str], log_path: &Path) -> Child {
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

fn valid_state(pid: u32, output: Option<String>) -> HostState {
    HostState {
        version: STATE_VERSION,
        pid,
        pid_start_ticks: 12345,
        boot_id: "00000000-0000-0000-0000-000000000001".to_string(),
        output,
        mode: Some("1920x1200@60".to_string()),
        scale: 1.0,
        position: "auto".to_string(),
        port: 41234,
        serial: Some("SERIAL".to_string()),
        started_at: 1_700_000_000,
        source: "hyprland".to_string(),
        output_created: true,
        tunnel_added: true,
        stopped: false,
        session: None,
    }
}

#[test]
fn stale_recovery_removes_only_the_flagged_exact_output_and_tunnel() {
    let tmp = TempDir::new("stale");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let pid = 2_000_000_000u32; // deliberately not a live local pid
    let output = "vt-tablet".to_string();
    fs::write(tmp.path.join("created"), format!("{output}\n")).unwrap();
    let mut state = valid_state(pid, Some(output.clone()));
    state.output_created = true;
    state.tunnel_added = true;
    state.scale = 1.5;
    state.position = "1920x0".to_string();
    write_state_atomic(&tmp.path, &state).unwrap();

    let recovered = recover_stale(
        &tmp.path,
        &Hyprland::new(hyprctl.to_string_lossy()),
        adb.to_string_lossy().as_ref(),
    )
    .unwrap()
    .expect("stale state should be recovered");
    assert_eq!(recovered.pid, pid);
    let saved = state::read_state(&tmp.path)
        .unwrap()
        .expect("stopped saved state remains after stale recovery");
    assert!(saved.stopped);
    assert!(!saved.output_created);
    assert!(!saved.tunnel_added);
    assert_eq!(saved.output.as_deref(), Some(output.as_str()));

    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains(&format!("output remove {output}")),
        "expected exact output removal, got:\n{hypr_log}"
    );
    assert!(!hypr_log.contains("DP-2"), "must not touch DP-2");
    let adb_log = read_optional(&tmp.path.join("adb.log"));
    assert!(
        adb_log.contains("reverse --remove tcp:41234"),
        "expected exact tunnel removal, got:\n{adb_log}"
    );
    assert!(
        adb_log.contains("-s SERIAL shell am force-stop dev.virtualtablet"),
        "expected app force-stop during stale cleanup, got:\n{adb_log}"
    );
    assert!(
        !adb_log.contains("--remove-all"),
        "must never use --remove-all:\n{adb_log}"
    );
}

#[test]
fn stale_recovery_honours_phase_flags() {
    let tmp = TempDir::new("phases");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let pid = 2_000_000_000u32;
    let output = "vt-tablet".to_string();
    fs::write(tmp.path.join("created"), format!("{output}\n")).unwrap();
    let mut state = valid_state(pid, Some(output));
    state.output_created = false;
    state.tunnel_added = false;
    write_state_atomic(&tmp.path, &state).unwrap();

    recover_stale(
        &tmp.path,
        &Hyprland::new(hyprctl.to_string_lossy()),
        adb.to_string_lossy().as_ref(),
    )
    .unwrap()
    .expect("stale state should be cleared");
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(!hypr_log.contains("output remove"), "hypr log:\n{hypr_log}");
    let adb_log = read_optional(&tmp.path.join("adb.log"));
    assert!(!adb_log.contains("--remove"), "adb log:\n{adb_log}");
    let saved = state::read_state(&tmp.path).unwrap().unwrap();
    assert!(saved.stopped);
}

#[test]
fn stale_recovery_refuses_foreign_state_without_calling_tools() {
    let tmp = TempDir::new("foreign");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    for foreign_output in [
        "DP-2",
        "DP-3",
        "DP-5",
        "HDMI-A-1",
        "eDP-1",
        "vt tablet",
        "vt-tablet/evil",
        "vt-tablet;rm",
    ] {
        let state = valid_state(1234, Some(foreign_output.to_string()));
        write_state_atomic(&tmp.path, &state).unwrap();
        let result = recover_stale(
            &tmp.path,
            &Hyprland::new(hyprctl.to_string_lossy()),
            adb.to_string_lossy().as_ref(),
        );
        assert!(result.is_err(), "should refuse {foreign_output}");
        assert!(
            state::state_path(&tmp.path).exists(),
            "state must be preserved"
        );
    }
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    let adb_log = read_optional(&tmp.path.join("adb.log"));
    assert!(!hypr_log.contains("output remove"), "hypr log:\n{hypr_log}");
    assert!(!adb_log.contains("--remove"), "adb log:\n{adb_log}");
}

#[test]
fn status_stop_cli_contract_empty_runtime_dir() {
    let tmp = TempDir::new("empty");
    let dir = tmp.path.to_string_lossy().to_string();

    let status = run_host(&["--runtime-dir", &dir, "status"]);
    assert_eq!(status.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(stdout.contains("status: stopped"), "stdout: {stdout}");
    for field in [
        "pid=",
        "output=",
        "mode=",
        "port=",
        "serial=",
        "started_at=",
        "uptime_s=",
        "source=",
        "stale=",
        "session_id=-",
        "send_fps=-",
        "send_mbps=-",
        "capture_fps=-",
        "capture_drops=-",
        "capture_to_send_avg_ms=-",
        "capture_to_send_max_ms=-",
        "last_summary_at=-",
    ] {
        assert!(stdout.contains(field), "missing {field} in: {stdout}");
    }

    for _ in 0..2 {
        let stop = run_host(&["--runtime-dir", &dir, "stop"]);
        assert_eq!(stop.status.code(), Some(0));
        let stdout = String::from_utf8_lossy(&stop.stdout);
        assert!(stdout.contains("stop: stopped"), "stdout: {stdout}");
    }
}

#[test]
fn malformed_or_foreign_state_is_refused_by_status_stop_and_start() {
    let tmp = TempDir::new("refuse");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let dir = tmp.path.to_string_lossy().to_string();
    let hypr_s = hyprctl.to_string_lossy().to_string();
    let adb_s = adb.to_string_lossy().to_string();

    let mut bad = valid_state(1234, Some("DP-2".to_string()));
    bad.output_created = true;
    write_state_atomic(&tmp.path, &bad).unwrap();
    let original = fs::read(state::state_path(&tmp.path)).unwrap();

    let status = run_host(&["--runtime-dir", &dir, "status"]);
    assert_eq!(status.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&status.stderr).contains("refused"));

    let stop = run_host(&[
        "--runtime-dir",
        &dir,
        "--hyprctl",
        &hypr_s,
        "--adb",
        &adb_s,
        "stop",
    ]);
    assert_eq!(stop.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&stop.stderr).contains("refused"));

    let start = run_host(&[
        "--runtime-dir",
        &dir,
        "--hyprctl",
        &hypr_s,
        "--adb",
        &adb_s,
        "start",
        "--source",
        "hyprland",
        "--no-adb",
        "--port",
        "0",
    ]);
    assert_eq!(start.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&start.stderr).contains("refused"));
    assert_eq!(fs::read(state::state_path(&tmp.path)).unwrap(), original);
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
    assert!(read_optional(&tmp.path.join("adb.log")).is_empty());

    // Malformed JSON.
    fs::write(state::state_path(&tmp.path), b"{not json").unwrap();
    let status = run_host(&["--runtime-dir", &dir, "status"]);
    assert_eq!(status.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&status.stderr).contains("malformed"));
    let stop = run_host(&["--runtime-dir", &dir, "stop"]);
    assert_eq!(stop.status.code(), Some(1));
    assert_eq!(
        fs::read(state::state_path(&tmp.path)).unwrap(),
        b"{not json"
    );
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
    assert!(read_optional(&tmp.path.join("adb.log")).is_empty());
}

#[test]
fn stop_refuses_state_pointing_at_alive_foreign_pid() {
    let tmp = TempDir::new("foreign-pid");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let dir = tmp.path.to_string_lossy().to_string();
    let me = std::process::id();
    let output = format!("vt-{me}-deadbeef");
    let mut state = valid_state(me, Some(output));
    state.pid_start_ticks = proc_start_ticks(me).unwrap();
    state.boot_id = boot_id().unwrap();
    state.output_created = true;
    state.tunnel_added = true;
    write_state_atomic(&tmp.path, &state).unwrap();

    let stop = run_host(&[
        "--runtime-dir",
        &dir,
        "--hyprctl",
        hyprctl.to_string_lossy().as_ref(),
        "--adb",
        adb.to_string_lossy().as_ref(),
        "stop",
    ]);
    assert_eq!(stop.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&stop.stderr);
    assert!(stderr.contains("refused"), "stderr: {stderr}");
    assert!(state::state_path(&tmp.path).exists());
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
    assert!(read_optional(&tmp.path.join("adb.log")).is_empty());
    assert!(state::pid_alive(me), "test process must not be signalled");
}

#[test]
fn start_no_adb_live_transactional_lifecycle_and_second_start_refusal() {
    let tmp = TempDir::new("start");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("state-dir");
    let log_path = tmp.path.join("host.log");
    let runtime_s = runtime.to_string_lossy().to_string();
    let hypr_s = hyprctl.to_string_lossy().to_string();
    let adb_s = adb.to_string_lossy().to_string();

    let mut child = spawn_host(
        &[
            "--runtime-dir",
            &runtime_s,
            "--hyprctl",
            &hypr_s,
            "--adb",
            &adb_s,
            "start",
            "--source",
            "hyprland",
            "--no-adb",
            "--port",
            "0",
        ],
        &log_path,
    );

    assert!(
        wait_until(Duration::from_secs(5), || {
            state::state_path(&runtime).exists()
                && read_optional(&log_path).contains("listening: 127.0.0.1:")
        }),
        "host did not become ready; log:\n{}",
        read_optional(&log_path)
    );
    let state: HostState = serde_json::from_slice(&fs::read(state::state_path(&runtime)).unwrap())
        .expect("valid state json");
    assert_eq!(state.pid, child.id());
    assert_eq!(state.source, "hyprland");
    assert!(state.output_created);
    assert!(!state.tunnel_added);
    assert!(state.serial.is_none());
    assert_eq!(state.scale, 1.0);
    assert_eq!(state.pid_start_ticks, proc_start_ticks(state.pid).unwrap());
    assert_eq!(state.boot_id, boot_id().unwrap());
    assert_eq!(state.output.as_deref(), Some("vt-tablet"));
    assert_eq!(state.position, "auto");
    assert!(!state.stopped);
    assert!(state.mode.as_deref() == Some("1920x1200@60"));

    let output = state.output.clone().unwrap();
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains(&format!("output create headless {output}")),
        "hypr log:\n{hypr_log}"
    );
    assert!(
        hypr_log.contains(&format!("output configured: {output}")) || hypr_log.contains(&output),
        "hypr log:\n{hypr_log}"
    );
    assert!(
        read_optional(&tmp.path.join("adb.log")).is_empty(),
        "--no-adb must not call adb"
    );

    // status while running
    let status = run_host(&["--runtime-dir", &runtime_s, "status"]);
    assert_eq!(status.status.code(), Some(0));
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(status_out.contains("status: running"), "{status_out}");
    assert!(
        status_out.contains(&format!("pid={}", child.id())),
        "{status_out}"
    );
    assert!(
        status_out.contains(&format!("output={output}")),
        "{status_out}"
    );
    assert!(status_out.contains("mode=1920x1200@60"), "{status_out}");
    assert!(status_out.contains("serial=-"), "{status_out}");
    assert!(status_out.contains("source=hyprland"), "{status_out}");
    assert!(status_out.contains("stale=no"), "{status_out}");

    // A second start fails fast and must not create another output or alter state.
    let state_before = fs::read(state::state_path(&runtime)).unwrap();
    let second = run_host(&[
        "--runtime-dir",
        &runtime_s,
        "--hyprctl",
        &hypr_s,
        "--adb",
        &adb_s,
        "start",
        "--source",
        "hyprland",
        "--no-adb",
        "--port",
        "0",
    ]);
    assert_ne!(second.status.code(), Some(0));
    let second_err = String::from_utf8_lossy(&second.stderr);
    assert!(
        second_err.contains("already running"),
        "second start must fail with already running: {second_err}"
    );
    assert!(
        second_err.contains("status") && second_err.contains("stop"),
        "second start error should point at status/stop: {second_err}"
    );
    assert_eq!(fs::read(state::state_path(&runtime)).unwrap(), state_before);
    assert_eq!(
        read_optional(&tmp.path.join("hypr.log"))
            .matches("output create headless")
            .count(),
        1
    );

    // SIGTERM while idle (no client, no frames): graceful cleanup, exit 0, <=5s.
    let started = Instant::now();
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let exit = wait_child(&mut child, Duration::from_secs(5));
    assert!(
        started.elapsed() <= Duration::from_secs(5),
        "cleanup took {:?}",
        started.elapsed()
    );
    assert_eq!(exit.code(), Some(0), "log:\n{}", read_optional(&log_path));
    let saved = state::read_state(&runtime)
        .unwrap()
        .expect("stopped state with saved display prefs");
    assert!(saved.stopped);
    assert_eq!(saved.output.as_deref(), Some("vt-tablet"));
    assert!(!tmp.path.join("created").exists());
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains(&format!("output remove {output}")),
        "hypr log:\n{hypr_log}"
    );
    assert!(
        read_optional(&tmp.path.join("adb.log")).is_empty(),
        "--no-adb cleanup must not call adb"
    );
    let log = read_optional(&log_path);
    assert!(log.contains("signal: SIGTERM received"), "log:\n{log}");
    assert!(log.contains("cleanup: removing output"), "log:\n{log}");
    assert!(log.contains("cleanup complete"), "log:\n{log}");
    assert!(log.contains("listening: 127.0.0.1:"), "log:\n{log}");

    let status_after = run_host(&["--runtime-dir", &runtime_s, "status"]);
    assert_eq!(status_after.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&status_after.stdout).contains("status: stopped"));
    let stop_after = run_host(&["--runtime-dir", &runtime_s, "stop"]);
    assert_eq!(stop_after.status.code(), Some(0));
}

#[test]
fn signals_int_term_hup_exit_zero_and_clean_up_idle_live_host() {
    for (signal, name) in [
        (libc::SIGINT, "SIGINT"),
        (libc::SIGTERM, "SIGTERM"),
        (libc::SIGHUP, "SIGHUP"),
    ] {
        let tmp = TempDir::new(&format!("sig-{name}"));
        let hyprctl = stateful_fake_hyprctl(&tmp.path);
        let adb = fake_adb(&tmp.path);
        let runtime = tmp.path.join("state-dir");
        let log_path = tmp.path.join("host.log");
        let runtime_s = runtime.to_string_lossy().to_string();
        let hypr_s = hyprctl.to_string_lossy().to_string();
        let adb_s = adb.to_string_lossy().to_string();
        let mut child = spawn_host(
            &[
                "--runtime-dir",
                &runtime_s,
                "--hyprctl",
                &hypr_s,
                "--adb",
                &adb_s,
                "start",
                "--source",
                "hyprland",
                "--no-adb",
                "--port",
                "0",
            ],
            &log_path,
        );
        assert!(
            wait_until(Duration::from_secs(5), || {
                state::state_path(&runtime).exists()
                    && read_optional(&log_path).contains("listening: 127.0.0.1:")
            }),
            "host did not become ready for {name}; log:\n{}",
            read_optional(&log_path)
        );
        let state: HostState =
            serde_json::from_slice(&fs::read(state::state_path(&runtime)).unwrap()).unwrap();
        let output = state.output.unwrap();
        let started = Instant::now();
        unsafe {
            libc::kill(child.id() as libc::pid_t, signal);
        }
        let exit = wait_child(&mut child, Duration::from_secs(5));
        assert!(
            started.elapsed() <= Duration::from_secs(5),
            "{name} cleanup took {:?}",
            started.elapsed()
        );
        assert_eq!(
            exit.code(),
            Some(0),
            "{name} log:\n{}",
            read_optional(&log_path)
        );
        let log = read_optional(&log_path);
        assert!(log.contains(&format!("signal: {name} received")), "{log}");
        assert!(
            log.contains(&format!("cleanup: removing output {output}")),
            "{log}"
        );
        assert!(
            read_optional(&tmp.path.join("hypr.log")).contains(&format!("output remove {output}")),
            "{name} hypr log:\n{}",
            read_optional(&tmp.path.join("hypr.log"))
        );
        let saved = state::read_state(&runtime)
            .unwrap()
            .expect("{name} saved stopped state missing");
        assert!(saved.stopped, "{name} state should be stopped");
        assert!(
            !tmp.path.join("created").exists(),
            "{name} output left behind"
        );
        assert!(read_optional(&tmp.path.join("adb.log")).is_empty());
    }
}

#[test]
fn test_pattern_no_adb_start_has_no_hyprland_or_adb_side_effects() {
    let tmp = TempDir::new("test-pattern");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("state-dir");
    let log_path = tmp.path.join("host.log");
    let runtime_s = runtime.to_string_lossy().to_string();
    let hypr_s = hyprctl.to_string_lossy().to_string();
    let adb_s = adb.to_string_lossy().to_string();
    let mut child = spawn_host(
        &[
            "--runtime-dir",
            &runtime_s,
            "--hyprctl",
            &hypr_s,
            "--adb",
            &adb_s,
            "start",
            "--source",
            "test-pattern",
            "--no-adb",
            "--port",
            "0",
        ],
        &log_path,
    );
    assert!(wait_until(Duration::from_secs(5), || {
        state::state_path(&runtime).exists()
            && read_optional(&log_path).contains("listening: 127.0.0.1:")
    }));
    let state: HostState =
        serde_json::from_slice(&fs::read(state::state_path(&runtime)).unwrap()).unwrap();
    assert_eq!(state.source, "test-pattern");
    assert!(state.output.is_none());
    assert!(!state.output_created);
    assert!(!state.tunnel_added);
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }
    let exit = wait_child(&mut child, Duration::from_secs(5));
    assert_eq!(exit.code(), Some(0));
    let saved = state::read_state(&runtime).unwrap().unwrap();
    assert!(saved.stopped);
    assert!(saved.output.is_none());
    assert_eq!(saved.source, "test-pattern");
    assert!(read_optional(&tmp.path.join("hypr.log")).is_empty());
    assert!(read_optional(&tmp.path.join("adb.log")).is_empty());
}

#[test]
fn record_hyprland_temp_output_cleanup_and_attach_never_removes_existing() {
    let tmp = TempDir::new("record-safety");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let hypr_s = hyprctl.to_string_lossy().to_string();
    let adb_s = adb.to_string_lossy().to_string();
    let out = tmp.path.join("out.h264");

    // Temporary output is created, then removed on encoder spawn failure.
    let temp_run = run_host(&[
        "--hyprctl",
        &hypr_s,
        "--adb",
        &adb_s,
        "record",
        "--source",
        "hyprland",
        "--ffmpeg",
        "/nonexistent/vt-no-such-ffmpeg",
        "--encoder",
        "x264",
        "--out",
        out.to_string_lossy().as_ref(),
        "--seconds",
        "1",
    ]);
    assert_ne!(temp_run.status.code(), Some(0));
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains("output create headless vt-"),
        "{hypr_log}"
    );
    assert!(hypr_log.contains("output remove vt-"), "{hypr_log}");
    assert!(!tmp.path.join("created").exists());

    // Attach to an existing output: failure must never remove it.
    fs::write(tmp.path.join("hypr.log"), "").unwrap();
    let existing = "vt-4242-deadbeef";
    fs::write(tmp.path.join("created"), format!("{existing}\n")).unwrap();
    let attach_run = run_host(&[
        "--hyprctl",
        &hypr_s,
        "--adb",
        &adb_s,
        "record",
        "--source",
        "hyprland",
        "--output",
        existing,
        "--width",
        "1920",
        "--height",
        "1200",
        "--cursor",
        "off",
        "--ffmpeg",
        "/nonexistent/vt-no-such-ffmpeg",
        "--encoder",
        "x264",
        "--out",
        out.to_string_lossy().as_ref(),
        "--seconds",
        "1",
    ]);
    assert_ne!(attach_run.status.code(), Some(0));
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        !hypr_log.contains("output remove"),
        "attaching must not remove existing output:\n{hypr_log}"
    );
    assert!(tmp.path.join("created").exists());
}

#[test]
fn stop_running_host_exits_zero_and_cleans_up_idempotently() {
    let tmp = TempDir::new("stop-running");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("state-dir");
    let log_path = tmp.path.join("host.log");
    let runtime_s = runtime.to_string_lossy().to_string();
    let hypr_s = hyprctl.to_string_lossy().to_string();
    let adb_s = adb.to_string_lossy().to_string();
    let mut child = spawn_host(
        &[
            "--runtime-dir",
            &runtime_s,
            "--hyprctl",
            &hypr_s,
            "--adb",
            &adb_s,
            "start",
            "--source",
            "hyprland",
            "--no-adb",
            "--port",
            "0",
        ],
        &log_path,
    );
    assert!(wait_until(Duration::from_secs(5), || {
        state::state_path(&runtime).exists()
            && read_optional(&log_path).contains("listening: 127.0.0.1:")
    }));
    let state: HostState =
        serde_json::from_slice(&fs::read(state::state_path(&runtime)).unwrap()).unwrap();
    let output = state.output.unwrap();

    let started = Instant::now();
    let stop = run_host(&[
        "--runtime-dir",
        &runtime_s,
        "--hyprctl",
        &hypr_s,
        "--adb",
        &adb_s,
        "stop",
    ]);
    assert_eq!(
        stop.status.code(),
        Some(0),
        "stop stderr: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(started.elapsed() <= Duration::from_secs(5));
    let exit = wait_child(&mut child, Duration::from_secs(5));
    assert_eq!(exit.code(), Some(0));
    let saved = state::read_state(&runtime).unwrap().unwrap();
    assert!(saved.stopped);
    assert!(!tmp.path.join("created").exists());
    assert!(read_optional(&tmp.path.join("hypr.log")).contains(&format!("output remove {output}")));
    assert!(read_optional(&tmp.path.join("adb.log")).is_empty());

    // Idempotent second stop.
    let stop2 = run_host(&["--runtime-dir", &runtime_s, "stop"]);
    assert_eq!(stop2.status.code(), Some(0));
    let status = run_host(&["--runtime-dir", &runtime_s, "status"]);
    assert_eq!(status.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&status.stdout).contains("status: stopped"));
}

#[test]
fn sigkill_leaves_stale_status_and_next_start_recovers_exactly_old_output() {
    let tmp = TempDir::new("sigkill");
    let hyprctl = stateful_fake_hyprctl(&tmp.path);
    let adb = fake_adb(&tmp.path);
    let runtime = tmp.path.join("state-dir");
    let log1 = tmp.path.join("host1.log");
    let runtime_s = runtime.to_string_lossy().to_string();
    let hypr_s = hyprctl.to_string_lossy().to_string();
    let adb_s = adb.to_string_lossy().to_string();
    let mut child1 = spawn_host(
        &[
            "--runtime-dir",
            &runtime_s,
            "--hyprctl",
            &hypr_s,
            "--adb",
            &adb_s,
            "start",
            "--source",
            "hyprland",
            "--no-adb",
            "--port",
            "0",
        ],
        &log1,
    );
    assert!(wait_until(Duration::from_secs(5), || {
        state::state_path(&runtime).exists()
            && read_optional(&log1).contains("listening: 127.0.0.1:")
    }));
    let old_state: HostState =
        serde_json::from_slice(&fs::read(state::state_path(&runtime)).unwrap()).unwrap();
    let old_output = old_state.output.clone().unwrap();
    unsafe {
        libc::kill(child1.id() as libc::pid_t, libc::SIGKILL);
    }
    let exit = wait_child(&mut child1, Duration::from_secs(5));
    assert!(!exit.success());
    // SIGKILL cannot run cleanup: state, lock file and output remain.
    assert!(state::state_path(&runtime).exists());
    assert!(tmp.path.join("created").exists());

    let status = run_host(&["--runtime-dir", &runtime_s, "status"]);
    assert_eq!(status.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(stdout.contains("status: stale"), "{stdout}");
    assert!(
        stdout.contains(&format!("pid={}", old_state.pid)),
        "{stdout}"
    );
    assert!(stdout.contains(&format!("output={old_output}")), "{stdout}");
    assert!(stdout.contains("stale=yes"), "{stdout}");

    let log2 = tmp.path.join("host2.log");
    let mut child2 = spawn_host(
        &[
            "--runtime-dir",
            &runtime_s,
            "--hyprctl",
            &hypr_s,
            "--adb",
            &adb_s,
            "start",
            "--source",
            "hyprland",
            "--no-adb",
            "--port",
            "0",
        ],
        &log2,
    );
    assert!(wait_until(Duration::from_secs(5), || {
        read_optional(&log2).contains("listening: 127.0.0.1:")
    }));
    let log2_text = read_optional(&log2);
    assert!(log2_text.contains("stale state:"), "{log2_text}");
    assert!(
        log2_text.contains(&format!("stale cleanup: removing output {old_output}")),
        "{log2_text}"
    );
    assert!(log2_text.contains("stale state cleared"), "{log2_text}");
    let new_state: HostState =
        serde_json::from_slice(&fs::read(state::state_path(&runtime)).unwrap()).unwrap();
    let new_output = new_state.output.clone().unwrap();
    assert_eq!(new_output, old_output);
    assert_eq!(new_output, "vt-tablet");
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    let remove_pos = hypr_log
        .find(&format!("output remove {old_output}"))
        .expect("old output removal logged");
    let create_new_pos = hypr_log
        .rfind(&format!("output create headless {new_output}"))
        .expect("new output creation logged");
    assert!(remove_pos < create_new_pos, "hypr log:\n{hypr_log}");
    assert_eq!(
        hypr_log.matches("output remove").count(),
        1,
        "stale recovery must remove exactly one old output:\n{hypr_log}"
    );
    assert!(!hypr_log.contains("DP-2"));
    assert!(read_optional(&tmp.path.join("adb.log")).is_empty());

    let stop = run_host(&["--runtime-dir", &runtime_s, "stop"]);
    assert_eq!(stop.status.code(), Some(0));
    let exit2 = wait_child(&mut child2, Duration::from_secs(5));
    assert_eq!(exit2.code(), Some(0));
    let saved = state::read_state(&runtime).unwrap().unwrap();
    assert!(saved.stopped);
    assert_eq!(saved.output.as_deref(), Some(old_output.as_str()));
    assert!(!tmp.path.join("created").exists());
}

#[test]
fn status_and_stop_work_with_runtime_dir_after_cwd_is_elsewhere() {
    // --runtime-dir must be independent from XDG_RUNTIME_DIR/Wayland discovery.
    let tmp = TempDir::new("cwd");
    let runtime = tmp.path.join("isolated");
    fs::create_dir_all(&runtime).unwrap();
    let dir_s = runtime.to_string_lossy().to_string();
    let status = Command::new(BIN)
        .current_dir("/")
        .args(["--runtime-dir", &dir_s, "status"])
        .output()
        .unwrap();
    assert_eq!(status.status.code(), Some(3));
    let stop = Command::new(BIN)
        .current_dir("/")
        .args(["stop", "--runtime-dir", &dir_s])
        .output()
        .unwrap();
    assert_eq!(stop.status.code(), Some(0));
}

#[test]
fn fake_adb_script_is_executable_and_logs_only_explicit_args() {
    // Sanity check for the test double itself.
    let tmp = TempDir::new("fake-tool");
    let adb = fake_adb(&tmp.path);
    let status = Command::new(&adb)
        .args(["-s", "SERIAL", "reverse", "--remove", "tcp:41234"])
        .status()
        .unwrap();
    assert!(status.success());
    let log = read_optional(&tmp.path.join("adb.log"));
    assert_eq!(log.trim(), "-s SERIAL reverse --remove tcp:41234");
}
