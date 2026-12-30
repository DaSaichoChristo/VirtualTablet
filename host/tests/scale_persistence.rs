//! Device-free tests for stable output names, --name validation, and
//! persisted scale/position across host restarts.

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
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
            std::env::temp_dir().join(format!("vt-scale-{name}-{}-{nanos}", std::process::id()));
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

/// Fake hyprctl that tracks the created output's mode, scale and x/y, lets a
/// test mutate those files to emulate the Omarchy Display menu, and logs every
/// invocation (including the exact `hl.monitor` eval string).
fn persistent_fake_hyprctl(dir: &Path) -> PathBuf {
    let script = r#"#!/bin/sh
DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
printf '%s\n' "$*" >> "$DIR/hypr.log"
if [ "$1" = "-j" ] && [ "$2" = "monitors" ]; then
  printf '[{"id":1,"name":"DP-2","width":1920,"height":1080,"refreshRate":60.0,"x":0,"y":0,"scale":1,"transform":0}'
  if [ -f "$DIR/created" ]; then
    name=$(cat "$DIR/created")
    w=1920
    h=1200
    r=60.0
    if [ -f "$DIR/mode" ]; then
      set -- $(cat "$DIR/mode")
      w=$1
      h=$2
      r=$3
    fi
    sc=1
    if [ -f "$DIR/scale" ]; then sc=$(cat "$DIR/scale"); fi
    px=0
    py=0
    if [ -f "$DIR/pos" ]; then
      p=$(cat "$DIR/pos")
      px=$(printf '%s' "$p" | cut -d' ' -f1)
      py=$(printf '%s' "$p" | cut -d' ' -f2)
    fi
    printf ',{"id":99,"name":"%s","width":%s,"height":%s,"refreshRate":%s,"x":%s,"y":%s,"scale":%s,"transform":0}' "$name" "$w" "$h" "$r" "$px" "$py" "$sc"
  fi
  if [ -f "$DIR/extra" ]; then
    printf ',{"id":98,"name":"%s","width":1920,"height":1080,"refreshRate":60.0,"x":0,"y":0,"scale":1,"transform":0}' "$(cat "$DIR/extra")"
  fi
  printf ']\n'
  exit 0
fi
if [ "$1" = "output" ] && [ "$2" = "create" ]; then
  printf '%s\n' "$4" > "$DIR/created"
  printf '1\n' > "$DIR/scale"
  printf '0 0\n' > "$DIR/pos"
  exit 0
fi
if [ "$1" = "output" ] && [ "$2" = "remove" ]; then
  if [ -f "$DIR/created" ] && [ "$(cat "$DIR/created")" = "$3" ]; then
    rm -f "$DIR/created" "$DIR/mode" "$DIR/scale" "$DIR/pos"
  fi
  exit 0
fi
if [ "$1" = "eval" ]; then
  printf '%s\n' "$2" | sed -n 's/.*mode = "\([0-9][0-9]*\)x\([0-9][0-9]*\)@\([0-9][0-9]*\)".*/\1 \2 \3/p' > "$DIR/mode"
  printf '%s\n' "$2" | sed -n 's/.*scale = \([0-9][0-9.]*\).*/\1/p' > "$DIR/scale"
  p=$(printf '%s\n' "$2" | sed -n 's/.*position = "\([^"]*\)".*/\1/p')
  case "$p" in
    auto) printf '0 0\n' > "$DIR/pos" ;;
    *x*) printf '%s\n' "$p" | sed 's/x/ /' > "$DIR/pos" ;;
  esac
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

fn start_args(tmp: &TempDir, runtime: &Path, extra: &[&str]) -> Vec<String> {
    let hyprctl = persistent_fake_hyprctl(&tmp.path);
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
        "hyprland".to_string(),
        "--no-adb".to_string(),
        "--port".to_string(),
        "0".to_string(),
    ];
    for arg in extra {
        args.push((*arg).to_string());
    }
    args
}

fn wait_ready(log_path: &Path, child: &mut Child) -> String {
    let ready = wait_until(Duration::from_secs(5), || {
        read_optional(log_path).contains("listening: 127.0.0.1:")
    });
    let log = read_optional(log_path);
    if !ready {
        let _ = child.kill();
        panic!("host did not become ready; log:\n{log}");
    }
    log
}

fn running_state(runtime: &Path) -> HostState {
    let state: HostState =
        serde_json::from_slice(&fs::read(state::state_path(runtime)).unwrap()).unwrap();
    assert!(!state.stopped);
    state
}

fn state_after_clean_stop(runtime: &Path) -> HostState {
    let state: HostState =
        serde_json::from_slice(&fs::read(state::state_path(runtime)).unwrap()).unwrap();
    assert!(state.stopped);
    state
}

fn stop_with_sigterm(child: &mut Child, log_path: &Path) {
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let status = wait_child(child, Duration::from_secs(5));
    assert_eq!(
        status.code(),
        Some(0),
        "host log:\n{}",
        read_optional(log_path)
    );
}

#[test]
fn name_validation_rejects_protected_and_unsafe_output_names_before_side_effects() {
    let tmp = TempDir::new("bad-names");
    let runtime = tmp.path.join("runtime");
    for bad in [
        "DP-2", "DP-3", "DP-5", "DP-1", "eDP-1", "HDMI-A-1", "bad name", "bad/name", "bad;name",
        "bad.name",
    ] {
        let args = start_args(&tmp, &runtime, &["--name", bad]);
        let output = Command::new(BIN).args(&args).output().unwrap();
        assert!(
            !output.status.success(),
            "--name {bad:?} must be rejected; stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("output name"),
            "--name {bad:?} stderr: {stderr}"
        );
    }
    assert!(
        read_optional(&tmp.path.join("hypr.log")).is_empty(),
        "invalid names must not invoke hyprctl"
    );
    assert!(!state::state_path(&runtime).exists());
    assert!(
        !runtime.exists(),
        "invalid names must not create runtime dir"
    );
}

#[test]
fn scale_and_position_persist_across_stop_and_start_and_cli_overrides_saved() {
    let tmp = TempDir::new("roundtrip");
    let runtime = tmp.path.join("runtime");
    let log1 = tmp.path.join("host1.log");

    // First run: explicit CLI scale/position, custom stable name.
    let args = start_args(
        &tmp,
        &runtime,
        &[
            "--name",
            "my-tablet",
            "--scale",
            "1.25",
            "--position",
            "1920x0",
        ],
    );
    let mut child = spawn_host(&args, &log1);
    let _ = wait_ready(&log1, &mut child);
    let running = running_state(&runtime);
    assert_eq!(running.output.as_deref(), Some("my-tablet"));
    assert_eq!(running.scale, 1.25);
    assert_eq!(running.position, "1920x0");
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains(
            "eval hl.monitor({ output = \"my-tablet\", mode = \"1920x1200@60\", position = \"1920x0\", scale = 1.25 })"
        ),
        "hypr log:\n{hypr_log}"
    );

    // User changes scale/position at runtime via the Display menu.
    fs::write(tmp.path.join("scale"), "2\n").unwrap();
    fs::write(tmp.path.join("pos"), "3840 100\n").unwrap();

    stop_with_sigterm(&mut child, &log1);
    let saved = state_after_clean_stop(&runtime);
    assert_eq!(saved.output.as_deref(), Some("my-tablet"));
    assert_eq!(saved.scale, 2.0, "stop must capture current monitor scale");
    assert_eq!(
        saved.position, "3840x100",
        "stop must capture current monitor x/y"
    );
    assert!(hypr_log_has_remove(&tmp), "output was not removed on stop");

    // Status after stop shows stable output name and saved scale.
    let status = Command::new(BIN)
        .args([
            "--runtime-dir",
            runtime.to_string_lossy().as_ref(),
            "status",
        ])
        .output()
        .unwrap();
    assert_eq!(status.status.code(), Some(3));
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(status_out.contains("status: stopped"), "{status_out}");
    assert!(status_out.contains("output=my-tablet"), "{status_out}");
    assert!(status_out.contains("scale=2"), "{status_out}");
    assert!(status_out.contains("position=3840x100"), "{status_out}");

    // Second run: no --scale/--position -> saved values applied.
    fs::write(tmp.path.join("hypr.log"), "").unwrap();
    let log2 = tmp.path.join("host2.log");
    let args = start_args(&tmp, &runtime, &["--name", "my-tablet"]);
    let mut child = spawn_host(&args, &log2);
    let _ = wait_ready(&log2, &mut child);
    let running = running_state(&runtime);
    assert_eq!(running.output.as_deref(), Some("my-tablet"));
    assert_eq!(running.scale, 2.0);
    assert_eq!(running.position, "3840x100");
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains(
            "eval hl.monitor({ output = \"my-tablet\", mode = \"1920x1200@60\", position = \"3840x100\", scale = 2 })"
        ),
        "saved display not applied on start:\n{hypr_log}"
    );
    stop_with_sigterm(&mut child, &log2);

    // Third run: explicit CLI flags override and become the saved values.
    fs::write(tmp.path.join("hypr.log"), "").unwrap();
    let log3 = tmp.path.join("host3.log");
    let args = start_args(
        &tmp,
        &runtime,
        &[
            "--name",
            "my-tablet",
            "--scale",
            "1.5",
            "--position",
            "auto",
        ],
    );
    let mut child = spawn_host(&args, &log3);
    let _ = wait_ready(&log3, &mut child);
    let running = running_state(&runtime);
    assert_eq!(running.scale, 1.5);
    assert_eq!(running.position, "auto");
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    assert!(
        hypr_log.contains(
            "eval hl.monitor({ output = \"my-tablet\", mode = \"1920x1200@60\", position = \"auto\", scale = 1.5 })"
        ),
        "CLI override not applied:\n{hypr_log}"
    );
    stop_with_sigterm(&mut child, &log3);
}

fn hypr_log_has_remove(tmp: &TempDir) -> bool {
    read_optional(&tmp.path.join("hypr.log"))
        .lines()
        .any(|line| line == "output remove my-tablet")
}

#[test]
fn stale_recovery_removes_only_the_stable_name_output_and_keeps_saved_display() {
    let tmp = TempDir::new("stale-stable");
    let runtime = tmp.path.join("runtime");
    let log1 = tmp.path.join("host1.log");
    fs::write(tmp.path.join("extra"), "vt-other\n").unwrap();

    let args = start_args(&tmp, &runtime, &["--name", "vt-tablet"]);
    let mut child = spawn_host(&args, &log1);
    let _ = wait_ready(&log1, &mut child);
    let running = running_state(&runtime);
    assert_eq!(running.output.as_deref(), Some("vt-tablet"));

    // Emulate a Display-menu change, then crash the host (no cleanup).
    fs::write(tmp.path.join("scale"), "1.75\n").unwrap();
    fs::write(tmp.path.join("pos"), "1920 50\n").unwrap();
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGKILL);
    }
    let exit = wait_child(&mut child, Duration::from_secs(5));
    assert!(!exit.success());
    assert!(tmp.path.join("created").exists());

    // Next start recovers the stable-name output only, capturing display prefs.
    fs::write(tmp.path.join("hypr.log"), "").unwrap();
    let log2 = tmp.path.join("host2.log");
    let args = start_args(&tmp, &runtime, &["--name", "vt-tablet"]);
    let mut child = spawn_host(&args, &log2);
    let _ = wait_ready(&log2, &mut child);
    let hypr_log = read_optional(&tmp.path.join("hypr.log"));
    let removals: Vec<&str> = hypr_log
        .lines()
        .filter(|line| line.starts_with("output remove"))
        .collect();
    assert_eq!(
        removals,
        vec!["output remove vt-tablet"],
        "stale recovery must remove only the state-recorded stable output:\n{hypr_log}"
    );
    assert!(!hypr_log.contains("DP-2"), "{hypr_log}");
    assert!(!hypr_log.contains("output remove vt-other"), "{hypr_log}");
    assert!(
        read_optional(&tmp.path.join("extra")).contains("vt-other"),
        "unrelated output must be untouched"
    );

    let running = running_state(&runtime);
    assert_eq!(running.output.as_deref(), Some("vt-tablet"));
    assert_eq!(running.scale, 1.75);
    assert_eq!(running.position, "1920x50");
    assert!(
        hypr_log.contains(
            "eval hl.monitor({ output = \"vt-tablet\", mode = \"1920x1200@60\", position = \"1920x50\", scale = 1.75 })"
        ),
        "recovered display prefs not applied:\n{hypr_log}"
    );
    assert!(
        read_optional(&log2).contains("stale cleanup: removing output vt-tablet"),
        "log:\n{}",
        read_optional(&log2)
    );
    stop_with_sigterm(&mut child, &log2);
    let saved = state_after_clean_stop(&runtime);
    assert_eq!(saved.output.as_deref(), Some("vt-tablet"));
}
