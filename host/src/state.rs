//! Runtime directory, single-instance lock, ownership state file and cleanup.
//!
//! The state file records exactly which virtual output, TCP port and ADB tunnel
//! belong to this host instance. Cleanup only ever touches those exact names;
//! unrelated outputs and reverse mappings are never scanned for or removed.
//!
//! State writes are transactional: the file is written atomically (temp file +
//! fsync + rename + fsync dir) *before* each destructive side effect, with
//! `output_created` / `tunnel_added` phase flags set only after success. The
//! recorded pid is additionally protected against pid reuse with the process
//! start time (`/proc/<pid>/stat` field 22) and the kernel boot id.

use crate::adb;
use crate::hyprland::{self, Hyprland};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const STATE_VERSION: u32 = 1;

pub fn runtime_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("virtualtablet");
        }
    }
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/virtualtablet-{uid}"))
}

/// Resolve the state/lock directory. `--runtime-dir` overrides only the
/// state/lock directory; Wayland/Hyprland discovery remains untouched.
pub fn resolve_runtime_dir(override_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    if let Some(dir) = std::env::var_os("VT_RUNTIME_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    runtime_dir()
}

pub fn state_path(dir: &Path) -> PathBuf {
    dir.join("state.json")
}

pub fn lock_path(dir: &Path) -> PathBuf {
    dir.join("host.lock")
}

/// Last-session metrics file (kept after clean shutdown so `vt-host status`
/// can show the most recent session even when `state.json` has been removed).
pub fn last_session_path(dir: &Path) -> PathBuf {
    dir.join("last-session.json")
}

pub fn read_last_session(dir: &Path) -> Option<SessionMetrics> {
    let bytes = fs::read(last_session_path(dir)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn write_last_session(dir: &Path, metrics: &SessionMetrics) -> Result<()> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create runtime dir {}", dir.display()))?;
    let path = last_session_path(dir);
    let tmp = dir.join(format!(".last-session.json.tmp.{}", std::process::id()));
    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        let mut bytes = serde_json::to_vec_pretty(metrics)
            .context("failed to serialize last-session metrics")?;
        bytes.push(b'\n');
        file.write_all(&bytes)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to fsync {}", tmp.display()))?;
        drop(file);
        fs::rename(&tmp, &path)
            .with_context(|| format!("failed to rename {} to {}", tmp.display(), path.display()))?;
        let dir_file = File::open(dir)
            .with_context(|| format!("failed to open runtime dir {} for fsync", dir.display()))?;
        dir_file
            .sync_all()
            .with_context(|| format!("failed to fsync runtime dir {}", dir.display()))?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn boot_id() -> Result<String> {
    let text = fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .context("failed to read kernel boot id from /proc/sys/kernel/random/boot_id")?;
    let text = text.trim().to_string();
    if text.is_empty() {
        bail!("kernel boot id is empty");
    }
    Ok(text)
}

/// Read field 22 (`starttime` in clock ticks) from `/proc/<pid>/stat`.
pub fn proc_start_ticks(pid: u32) -> Result<u64> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat"))
        .with_context(|| format!("failed to read /proc/{pid}/stat"))?;
    let (_, after_comm) = text
        .rsplit_once(')')
        .with_context(|| format!("malformed /proc/{pid}/stat (no closing paren)"))?;
    let field = after_comm
        .split_whitespace()
        .nth(19)
        .with_context(|| format!("malformed /proc/{pid}/stat (missing starttime)"))?;
    field
        .parse::<u64>()
        .with_context(|| format!("malformed starttime `{field}` in /proc/{pid}/stat"))
}

fn proc_is_zombie(pid: u32) -> bool {
    let Ok(text) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    text.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| state == "Z")
}

/// Host-side metrics for the current or most recent authenticated session.
/// Written to `state.json` by the server at each stats interval and at session
/// end so `vt-host status` can report them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SessionMetrics {
    /// UNIX epoch seconds (fractional).
    pub timestamp: f64,
    pub session_id: String,
    pub capture_fps: f64,
    pub capture_drops: u64,
    pub send_fps: f64,
    pub send_mbps: f64,
    pub capture_to_send_avg_ms: f64,
    pub capture_to_send_max_ms: f64,
    /// Reserved for future client-reported stats; host-side only today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames_received_tablet: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostState {
    pub version: u32,
    pub pid: u32,
    /// `/proc/<pid>/stat` field 22, guarding against pid reuse.
    pub pid_start_ticks: u64,
    /// Kernel boot id (`/proc/sys/kernel/random/boot_id`).
    pub boot_id: String,
    /// Virtual output owned by this host (`None` for the synthetic test source).
    pub output: Option<String>,
    pub mode: Option<String>,
    /// Desired/current output scale (also persisted across runs).
    pub scale: f64,
    /// Saved output position: `"auto"` or `"XxY"` (also persisted across runs).
    #[serde(default = "default_position")]
    pub position: String,
    pub port: u16,
    pub serial: Option<String>,
    pub started_at: u64,
    pub source: String,
    /// Phase flag: true only after `hyprctl output create headless` succeeded.
    pub output_created: bool,
    /// Phase flag: true only after `adb reverse` succeeded.
    pub tunnel_added: bool,
    /// Present after a clean stop: only saved preferences remain, no live
    /// ownership flags. Never true while a host is running.
    #[serde(default)]
    pub stopped: bool,
    /// Current/last session metrics (optional for backward compatibility).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionMetrics>,
}

fn default_position() -> String {
    hyprland::DEFAULT_POSITION.to_string()
}

impl HostState {
    pub fn output_created_str(&self) -> &'static str {
        if self.output_created {
            "true"
        } else {
            "false"
        }
    }

    pub fn tunnel_added_str(&self) -> &'static str {
        if self.tunnel_added {
            "true"
        } else {
            "false"
        }
    }
}

/// Exclusive non-blocking flock held for the lifetime of `vt-host start`.
pub struct HostLock {
    file: File,
}

impl HostLock {
    pub fn acquire(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)
            .with_context(|| format!("failed to create runtime dir {}", dir.display()))?;
        let path = lock_path(dir);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EWOULDBLOCK)
                || error.raw_os_error() == Some(libc::EAGAIN)
            {
                if let Ok(Some(state)) = read_state(dir) {
                    eprintln!(
                        "lock: refused: another vt-host is already running (pid={} output={} port={})",
                        state.pid,
                        state.output.as_deref().unwrap_or("none"),
                        state.port
                    );
                    bail!(
                        "another vt-host is already running (pid {}, output {}, port {}); use `vt-host status` / `vt-host stop`",
                        state.pid,
                        state.output.as_deref().unwrap_or("none"),
                        state.port
                    );
                }
                eprintln!("lock: refused: another vt-host is already running");
                bail!("another vt-host is already running; use `vt-host status` / `vt-host stop`");
            }
            bail!("failed to lock {}: {error}", path.display());
        }
        // Record the lock owner pid for status/stop verification. The flock is
        // what actually owns the lock; the pid content is advisory.
        let pid = std::process::id();
        let _ = file.set_len(0);
        let _ = file.write_all(format!("{pid}\n").as_bytes());
        let _ = file.sync_all();
        Ok(Self { file })
    }
}

impl Drop for HostLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Pid recorded in `host.lock` by the current lock holder, if readable.
pub fn lock_owner_pid(dir: &Path) -> Option<u32> {
    let text = fs::read_to_string(lock_path(dir)).ok()?;
    text.trim().parse::<u32>().ok().filter(|pid| *pid != 0)
}

/// True when some live process currently holds the host lock.
pub fn lock_is_held(dir: &Path) -> bool {
    let path = lock_path(dir);
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
        return false;
    };
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
        false
    } else {
        let error = io::Error::last_os_error();
        error.raw_os_error() == Some(libc::EWOULDBLOCK)
            || error.raw_os_error() == Some(libc::EAGAIN)
    }
}

pub fn read_state(dir: &Path) -> Result<Option<HostState>> {
    let path = state_path(dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let state: HostState = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(Some(state))
}

/// Validate the state file format and ownership fields before any cleanup
/// touches a named output or signals a pid.
pub fn validate_state_file(state: &HostState) -> Result<()> {
    if state.version != STATE_VERSION {
        bail!(
            "state file has unsupported version {} (expected {}); refusing to touch it",
            state.version,
            STATE_VERSION
        );
    }
    if state.pid == 0 {
        bail!("state file has invalid pid 0; refusing to touch it");
    }
    if state.pid_start_ticks == 0 {
        bail!("state file has invalid pid_start_ticks 0; refusing to touch it");
    }
    if state.boot_id.trim().is_empty() {
        bail!("state file has empty boot_id; refusing to touch it");
    }
    hyprland::validate_scale(state.scale).with_context(|| {
        format!(
            "state file has invalid scale {}; refusing to touch it",
            state.scale
        )
    })?;
    hyprland::validate_position(&state.position).with_context(|| {
        format!(
            "state file has invalid position `{}`; refusing to touch it",
            state.position
        )
    })?;
    match state.source.as_str() {
        "hyprland" => {
            if state.output.is_none() {
                bail!("state file source=hyprland is missing output; refusing to touch it");
            }
            if state.mode.is_none() {
                bail!("state file source=hyprland is missing mode; refusing to touch it");
            }
        }
        "test-pattern" => {
            if state.output.is_some() || state.output_created {
                bail!(
                    "state file source=test-pattern must not own a virtual output; refusing to touch it"
                );
            }
        }
        other => {
            bail!("state file has unknown source `{other}`; refusing to touch it");
        }
    }
    if let Some(output) = &state.output {
        hyprland::validate_output_name(output).with_context(|| {
            format!(
                "state output `{output}` is not a valid virtual output name; refusing to touch it"
            )
        })?;
    }
    if state.stopped && (state.output_created || state.tunnel_added) {
        bail!(
            "state file marks stopped=true while ownership flags remain set; refusing to touch it"
        );
    }
    if state.output_created && state.output.is_none() {
        bail!("state file marks output_created=true without an output name; refusing to touch it");
    }
    if let Some(mode) = &state.mode {
        hyprland::validate_mode(mode)
            .with_context(|| format!("state mode `{mode}` is invalid; refusing to touch it"))?;
    }
    if state.tunnel_added {
        if state
            .serial
            .as_deref()
            .map(|serial| serial.trim().is_empty())
            .unwrap_or(true)
        {
            bail!("state file marks tunnel_added=true without a serial; refusing to touch it");
        }
        if state.port == 0 {
            bail!("state file marks tunnel_added=true with port 0; refusing to touch it");
        }
    }
    Ok(())
}

/// Atomically write `state.json`: temp file + fsync + rename + fsync directory.
pub fn write_state_atomic(dir: &Path, state: &HostState) -> Result<()> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create runtime dir {}", dir.display()))?;
    let path = state_path(dir);
    let tmp = dir.join(format!(".state.json.tmp.{}", std::process::id()));
    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        let mut bytes = serde_json::to_vec_pretty(state).context("failed to serialize state")?;
        bytes.push(b'\n');
        file.write_all(&bytes)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to fsync {}", tmp.display()))?;
        drop(file);
        fs::rename(&tmp, &path)
            .with_context(|| format!("failed to rename {} to {}", tmp.display(), path.display()))?;
        let dir_file = File::open(dir)
            .with_context(|| format!("failed to open runtime dir {} for fsync", dir.display()))?;
        dir_file
            .sync_all()
            .with_context(|| format!("failed to fsync runtime dir {}", dir.display()))?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

pub fn remove_state_file(dir: &Path) -> Result<()> {
    match fs::remove_file(state_path(dir)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("failed to remove {}", state_path(dir).display()))
        }
    }
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Alive and not a zombie (a killed-but-unreaped child is effectively dead).
pub fn pid_process_alive(pid: u32) -> bool {
    pid_alive(pid) && !proc_is_zombie(pid)
}

/// True if `/proc/<pid>/cmdline` looks like our own `vt-host` binary.
pub fn pid_looks_like_vt_host(pid: u32) -> bool {
    let Ok(bytes) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    bytes.split(|b| *b == 0).any(|arg| {
        let Ok(text) = std::str::from_utf8(arg) else {
            return false;
        };
        Path::new(text)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "vt-host")
    })
}

/// PID-reuse guard: live process, matching boot id and start ticks, and it
/// still looks like `vt-host`. Never signal or trust a state pid without this.
pub fn state_process_matches(state: &HostState) -> bool {
    if !pid_process_alive(state.pid) {
        return false;
    }
    if boot_id().ok().as_deref() != Some(state.boot_id.as_str()) {
        return false;
    }
    if proc_start_ticks(state.pid).ok() != Some(state.pid_start_ticks) {
        return false;
    }
    pid_looks_like_vt_host(state.pid)
}

pub fn send_signal(pid: u32, signal: i32) -> io::Result<()> {
    let rc = unsafe { libc::kill(pid as libc::pid_t, signal) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Read the output's current scale and x/y from Hyprland and store them as the
/// display preferences in `state`. Returns false if the output is not listed.
fn capture_output_display(hypr: &Hyprland, output: &str, state: &mut HostState) -> bool {
    match hypr.find_monitor(output) {
        Ok(monitor) => {
            if hyprland::validate_scale(monitor.scale).is_ok() {
                state.scale = monitor.scale;
            } else {
                eprintln!(
                    "warning: output {output} reports unsupported scale {}; keeping saved scale {}",
                    monitor.scale,
                    hyprland::format_scale(state.scale)
                );
            }
            state.position = hyprland::format_position(monitor.x, monitor.y);
            true
        }
        Err(_) => false,
    }
}

/// Recover a state file left behind by a dead host. The caller must hold the
/// host lock. Removes only flagged, exactly named resources recorded in state.
pub fn recover_stale(dir: &Path, hypr: &Hyprland, adb_bin: &str) -> Result<Option<HostState>> {
    let Some(mut state) = read_state(dir)? else {
        return Ok(None);
    };
    validate_state_file(&state)?;
    if state.stopped {
        // Cleanly stopped host: only saved display preferences remain.
        return Ok(None);
    }
    if pid_process_alive(state.pid) {
        if state_process_matches(&state) {
            eprintln!(
                "stale state refused: recorded pid {} is still alive and matches a vt-host process",
                state.pid
            );
            bail!(
                "state pid {} is still alive; refusing to clean up or signal while it may be running",
                state.pid
            );
        }
        eprintln!(
            "stale state refused: recorded pid {} is alive but does not match recorded boot_id/start_ticks/vt-host (pid reuse or foreign state)",
            state.pid
        );
        bail!(
            "state pid {} is alive but is not the verified vt-host process; refusing to signal or touch its resources",
            state.pid
        );
    }
    eprintln!(
        "stale state: pid={} output={} mode={} scale={} position={} port={} serial={} started_at={} source={} output_created={} tunnel_added={}",
        state.pid,
        state.output.as_deref().unwrap_or("none"),
        state.mode.as_deref().unwrap_or("none"),
        hyprland::format_scale(state.scale),
        state.position,
        state.port,
        state.serial.as_deref().unwrap_or("none"),
        state.started_at,
        state.source,
        state.output_created_str(),
        state.tunnel_added_str()
    );

    if state.output_created {
        if let Some(output) = state.output.clone() {
            if hypr.output_exists(&output).with_context(|| {
                format!("stale state names output `{output}` but Hyprland is not reachable")
            })? {
                // Capture the user's current Display-menu scale/position before
                // removing the output so the next start can restore them.
                capture_output_display(hypr, &output, &mut state);
                write_state_atomic(dir, &state)
                    .context("failed to save output scale/position before stale cleanup")?;
                eprintln!("stale cleanup: removing output {output}");
                hypr.remove_output(&output)
                    .with_context(|| format!("failed to remove stale output `{output}`"))?;
            } else {
                eprintln!("stale cleanup: output {output} already absent");
            }
        }
    } else if let Some(output) = &state.output {
        eprintln!("stale cleanup: skipping output {output} (output_created=false)");
    }

    if state.tunnel_added {
        if let Some(serial) = &state.serial {
            eprintln!(
                "stale cleanup: removing tunnel tcp:{} on {serial}",
                state.port
            );
            adb::remove_reverse(adb_bin, serial, state.port)
                .with_context(|| format!("failed to remove stale tunnel tcp:{}", state.port))?;
        }
    } else if state.serial.is_some() {
        eprintln!(
            "stale cleanup: skipping tunnel tcp:{} (tunnel_added=false)",
            state.port
        );
    }

    if let Some(serial) = &state.serial {
        eprintln!("stale cleanup: force-stopping app on {serial}");
        if let Err(error) = adb::force_stop(adb_bin, serial) {
            eprintln!("warning: failed to force-stop app on {serial}: {error:#}");
        }
    }

    state.stopped = true;
    state.output_created = false;
    state.tunnel_added = false;
    state.serial = None;
    state.session = None;
    write_state_atomic(dir, &state).context("failed to persist saved state after cleanup")?;
    eprintln!("stale state cleared");
    Ok(Some(state))
}

struct MetricsJob {
    seq: u64,
    state: HostState,
    metrics: SessionMetrics,
}

struct MetricsWriterState {
    pending: Option<MetricsJob>,
    next_seq: u64,
    written_seq: u64,
    stop: bool,
}

/// Dedicated background writer for per-interval session metrics. The media
/// thread only swaps a small snapshot into `pending`; the fsync-heavy
/// `write_state_atomic` + `write_last_session` pair runs on this worker.
struct MetricsWriter {
    shared: Arc<(Mutex<MetricsWriterState>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MetricsWriter {
    fn new(dir: PathBuf) -> Self {
        let shared = Arc::new((
            Mutex::new(MetricsWriterState {
                pending: None,
                next_seq: 0,
                written_seq: 0,
                stop: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = shared.clone();
        let worker_dir = dir.clone();
        let handle = thread::Builder::new()
            .name("vt-metrics-writer".to_string())
            .spawn(move || {
                let (lock, cv) = &*worker_shared;
                loop {
                    let job = {
                        let mut state = lock.lock().unwrap();
                        loop {
                            if let Some(job) = state.pending.take() {
                                break Some(job);
                            }
                            if state.stop {
                                break None;
                            }
                            state = cv.wait(state).unwrap();
                        }
                    };
                    let Some(job) = job else {
                        break;
                    };
                    let result = write_state_atomic(&worker_dir, &job.state)
                        .and_then(|()| write_last_session(&worker_dir, &job.metrics));
                    if let Err(error) = result {
                        eprintln!("stats: failed to update state metrics: {error:#}");
                    }
                    let mut state = lock.lock().unwrap();
                    state.written_seq = state.written_seq.max(job.seq);
                    cv.notify_all();
                }
            })
            .expect("failed to spawn metrics writer thread");
        Self {
            shared,
            handle: Some(handle),
        }
    }

    /// Enqueue the latest metrics snapshot without performing any file I/O.
    /// Pending snapshots are coalesced (latest wins); a worker write already
    /// in progress completes first.
    fn submit(&self, state: HostState, metrics: SessionMetrics) {
        let (lock, cv) = &*self.shared;
        let mut shared = lock.lock().unwrap();
        shared.next_seq = shared.next_seq.wrapping_add(1);
        let seq = shared.next_seq;
        shared.pending = Some(MetricsJob {
            seq,
            state,
            metrics,
        });
        cv.notify_one();
    }

    /// Wait until every submitted snapshot has been persisted. Used only on
    /// the control thread before synchronous state writes/cleanup, never on
    /// the media loop.
    fn flush(&self) {
        let (lock, cv) = &*self.shared;
        let mut shared = lock.lock().unwrap();
        let target = shared.next_seq;
        cv.notify_all();
        while shared.written_seq < target {
            shared = cv.wait(shared).unwrap();
        }
    }
}

impl Drop for MetricsWriter {
    fn drop(&mut self) {
        self.flush();
        {
            let (lock, cv) = &*self.shared;
            lock.lock().unwrap().stop = true;
            cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Owns the runtime resources of one running host and cleans them up in
/// reverse order on every exit path (normal return, error, SIGINT/SIGTERM/SIGHUP).
pub struct HostLifecycle {
    pub dir: PathBuf,
    pub state: HostState,
    adb_bin: String,
    hypr: Hyprland,
    lock: Option<HostLock>,
    state_written: bool,
    metrics_writer: MetricsWriter,
}

impl HostLifecycle {
    pub fn new(
        dir: PathBuf,
        lock: HostLock,
        mut state: HostState,
        adb_bin: String,
        hypr: Hyprland,
    ) -> Self {
        state.version = STATE_VERSION;
        let metrics_writer = MetricsWriter::new(dir.clone());
        Self {
            dir,
            state,
            adb_bin,
            hypr,
            lock: Some(lock),
            state_written: false,
            metrics_writer,
        }
    }

    /// Read-only Hyprland handle used to resolve output input geometry.
    pub fn hypr(&self) -> &Hyprland {
        &self.hypr
    }

    /// Persist state atomically before a side effect and log the state path.
    pub fn write_state(&mut self) -> Result<()> {
        // Never let an async metrics snapshot race with a synchronous write.
        self.metrics_writer.flush();
        write_state_atomic(&self.dir, &self.state)?;
        self.state_written = true;
        eprintln!("state: {}", state_path(&self.dir).display());
        Ok(())
    }

    /// Persist state without repeating the `state:` startup log line.
    fn write_state_quiet(&mut self) -> Result<()> {
        self.metrics_writer.flush();
        write_state_atomic(&self.dir, &self.state)?;
        self.state_written = true;
        Ok(())
    }

    /// Record the latest host-side metrics so `vt-host status` can show
    /// current/last session stats. The state + last-session fsync-heavy writes
    /// are coalesced onto the background metrics writer; the caller (media
    /// loop) never blocks on disk I/O.
    pub fn update_metrics(&mut self, metrics: SessionMetrics) -> Result<()> {
        self.state.session = Some(metrics.clone());
        self.metrics_writer.submit(self.state.clone(), metrics);
        Ok(())
    }

    /// Transactionally create the virtual output: write state with
    /// `output_created=false`, create, then persist `output_created=true`.
    pub fn create_output(&mut self, name: &str, mode: &str) -> Result<()> {
        hyprland::validate_output_name(name)?;
        hyprland::validate_mode(mode)?;
        self.state.output = Some(name.to_string());
        self.state.mode = Some(mode.to_string());
        self.state.output_created = false;
        self.write_state()?;
        self.hypr.create_output(name)?;
        eprintln!("output created: {name}");
        self.state.output_created = true;
        if let Err(error) = self.write_state() {
            // The output exists but state could not confirm ownership; remove
            // it so stale recovery can never orphan an unflagged output.
            eprintln!("cleanup: removing output {name} (state write failed)");
            let _ = self.hypr.remove_output(name);
            self.state.output_created = false;
            let _ = self.write_state_quiet();
            return Err(error);
        }
        Ok(())
    }

    pub fn configure_output(&mut self, width: u32, height: u32, fps: u32) -> Result<()> {
        let output = self
            .state
            .output
            .clone()
            .context("configure_output called before create_output")?;
        let mode = hyprland::format_mode(width, height, fps);
        hyprland::validate_mode(&mode)?;
        hyprland::validate_scale(self.state.scale)?;
        hyprland::validate_position(&self.state.position)?;
        // State already carries this mode/scale/position; flush before configuring.
        self.state.mode = Some(mode.clone());
        self.write_state()?;
        self.hypr
            .configure_output(&output, &mode, self.state.scale, &self.state.position)?;
        Ok(())
    }

    /// Recreate the owned virtual output for a newly negotiated mode. Call only
    /// between sessions (never while streaming). The stable owned name is
    /// reused (never a fresh per-run random name).
    ///
    /// Transaction order:
    /// 1. capture the current scale/position and remove the exact owned output
    ///    (if `output_created=true`), logging `cleanup: removing output <name>`;
    /// 2. atomically record the owned name + mode with `output_created=false`
    ///    before creating it;
    /// 3. create, persist `output_created=true`, configure and wait for mode;
    /// 4. on any create/configure/wait failure remove the exact output, restore
    ///    `output_created=false`, and return a clear error. Unrelated outputs
    ///    are never touched.
    pub fn replace_output(&mut self, width: u32, height: u32, fps: u32) -> Result<()> {
        let mode = hyprland::format_mode(width, height, fps);
        hyprland::validate_mode(&mode)?;
        hyprland::validate_scale(self.state.scale)?;
        hyprland::validate_position(&self.state.position)?;
        let old = self.state.output.clone();
        let old_mode = self
            .state
            .mode
            .clone()
            .unwrap_or_else(|| "none".to_string());

        if let Some(old_name) = old.as_deref() {
            if self.state.output_created {
                capture_output_display(&self.hypr, old_name, &mut self.state);
                eprintln!("cleanup: removing output {old_name}");
                self.hypr
                    .remove_output(old_name)
                    .with_context(|| format!("failed to remove previous output `{old_name}`"))?;
            }
        }

        let name = old
            .clone()
            .context("replace_output requires an owned stable output name")?;
        hyprland::validate_output_name(&name)?;
        self.state.output = Some(name.clone());
        self.state.mode = Some(mode.clone());
        self.state.output_created = false;
        self.write_state_quiet()?;

        if let Err(error) = self
            .hypr
            .create_output(&name)
            .with_context(|| format!("failed to create recreated output `{name}`"))
        {
            eprintln!("cleanup: output recreation failed: {error:#}");
            return Err(error);
        }
        eprintln!("output created: {name}");
        self.state.output_created = true;
        if let Err(error) = self.write_state_quiet() {
            // The output exists but state could not confirm ownership; remove
            // it so stale recovery can never orphan an unflagged output.
            eprintln!("cleanup: removing output {name} (state write failed)");
            let _ = self.hypr.remove_output(&name);
            self.state.output_created = false;
            let _ = self.write_state_quiet();
            return Err(error);
        }

        let configure_result = (|| -> Result<()> {
            hyprland::validate_scale(self.state.scale)?;
            hyprland::validate_position(&self.state.position)?;
            self.hypr
                .configure_output(&name, &mode, self.state.scale, &self.state.position)
                .with_context(|| format!("failed to configure recreated output `{name}`"))?;
            let monitor = self
                .hypr
                .wait_for_mode(&name, width, height, fps, Duration::from_secs(3))
                .with_context(|| {
                    format!("recreated virtual output {name} did not reach mode {mode}")
                })?;
            eprintln!(
                "output configured: {} mode={} scale={} position={}",
                monitor.name,
                mode,
                hyprland::format_scale(self.state.scale),
                self.state.position
            );
            Ok(())
        })();
        if let Err(error) = configure_result {
            eprintln!("cleanup: removing output {name} (recreation failed)");
            if let Err(remove_error) = self.hypr.remove_output(&name) {
                eprintln!("warning: failed to remove recreated output {name}: {remove_error:#}");
            }
            self.state.output_created = false;
            if let Err(state_error) = self.write_state_quiet() {
                eprintln!("warning: failed to update state after cleanup: {state_error:#}");
            }
            return Err(error);
        }

        let old_label = old.as_deref().unwrap_or("none");
        eprintln!(
            "output recreated: old={old_label} new={name} old_mode={old_mode} new_mode={mode}"
        );
        Ok(())
    }

    /// Transactionally add the ADB reverse tunnel: write state with
    /// `tunnel_added=false`, add, then persist `tunnel_added=true`.
    pub fn add_tunnel(&mut self, serial: &str, port: u16) -> Result<()> {
        self.state.serial = Some(serial.to_string());
        self.state.port = port;
        self.state.tunnel_added = false;
        self.write_state()?;
        adb::add_reverse(&self.adb_bin, serial, port).with_context(|| {
            format!("failed to set up `adb reverse tcp:{port}` for device {serial}")
        })?;
        eprintln!("tunnel added: tcp:{port} serial={serial}");
        self.state.tunnel_added = true;
        self.write_state()?;
        Ok(())
    }
}

impl Drop for HostLifecycle {
    fn drop(&mut self) {
        // Drain any pending metrics write before removing/cleaning up state.
        self.metrics_writer.flush();
        let mut tunnel_cleanup_ok = true;
        if self.state.tunnel_added {
            if let Some(serial) = self.state.serial.clone() {
                eprintln!(
                    "cleanup: removing tunnel tcp:{} on {serial}",
                    self.state.port
                );
                if let Err(error) = adb::remove_reverse(&self.adb_bin, &serial, self.state.port) {
                    eprintln!(
                        "warning: failed to remove ADB reverse tcp:{}: {error:#}",
                        self.state.port
                    );
                    tunnel_cleanup_ok = false;
                }
            }
        }
        let mut output_cleanup_ok = true;
        if self.state.output_created {
            if let Some(output) = self.state.output.clone() {
                if hyprland::validate_output_name(&output).is_ok() {
                    // Read the user's current scale/position before deleting
                    // the output and persist it for the next start.
                    if capture_output_display(&self.hypr, &output, &mut self.state)
                        && self.state_written
                    {
                        if let Err(error) = write_state_atomic(&self.dir, &self.state) {
                            eprintln!("warning: failed to save output scale/position: {error:#}");
                        }
                    }
                    eprintln!("cleanup: removing output {output}");
                    match self.hypr.remove_output(&output) {
                        Ok(()) => {}
                        Err(error) => {
                            eprintln!("warning: failed to remove output {output}: {error:#}");
                            output_cleanup_ok = false;
                        }
                    }
                } else {
                    eprintln!("cleanup: refusing to remove invalid output name {output}");
                }
            }
        }
        if let Some(serial) = self.state.serial.clone() {
            eprintln!("cleanup: force-stopping app on {serial}");
            if let Err(error) = adb::force_stop(&self.adb_bin, &serial) {
                eprintln!("warning: failed to force-stop app on {serial}: {error:#}");
            }
        }
        if self.state_written {
            if output_cleanup_ok && tunnel_cleanup_ok {
                self.state.stopped = true;
                self.state.output_created = false;
                self.state.tunnel_added = false;
                self.state.serial = None;
                self.state.session = None;
            }
            let path = state_path(&self.dir);
            if let Err(error) = write_state_atomic(&self.dir, &self.state) {
                eprintln!(
                    "warning: failed to save stopped state {}: {error:#}",
                    path.display()
                );
            } else {
                eprintln!("cleanup: saved stopped state {}", path.display());
            }
        }
        eprintln!("cleanup complete");
        // The lock is released when `self.lock` drops after this function.
        self.lock.take();
    }
}

/// Wall-clock wait until `predicate` holds or timeout elapses.
pub fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state(_dir: &Path) -> HostState {
        let pid = std::process::id();
        HostState {
            version: STATE_VERSION,
            pid,
            pid_start_ticks: proc_start_ticks(pid).unwrap(),
            boot_id: boot_id().unwrap(),
            output: Some("vt-tablet".to_string()),
            mode: Some("1920x1200@60".to_string()),
            scale: 1.0,
            position: "auto".to_string(),
            port: 34567,
            serial: Some("SERIAL".to_string()),
            started_at: 1_700_000_000,
            source: "hyprland".to_string(),
            output_created: false,
            tunnel_added: false,
            stopped: false,
            session: None,
        }
    }

    #[test]
    fn state_file_round_trips_and_parses_expected_json() {
        let dir = std::env::temp_dir().join(format!(
            "vt-state-test-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut state = sample_state(&dir);
        state.output = Some("vt-tablet".to_string());
        state.scale = 2.0;
        state.position = "1920x0".to_string();
        write_state_atomic(&dir, &state).unwrap();
        let loaded = read_state(&dir).unwrap().unwrap();
        assert_eq!(loaded, state);
        validate_state_file(&loaded).unwrap();

        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(state_path(&dir)).unwrap()).unwrap();
        assert_eq!(raw["version"], 1);
        assert_eq!(raw["output"], "vt-tablet");
        assert_eq!(raw["mode"], "1920x1200@60");
        assert_eq!(raw["scale"], 2.0);
        assert_eq!(raw["position"], "1920x0");
        assert_eq!(raw["port"], 34567);
        assert_eq!(raw["source"], "hyprland");
        assert_eq!(raw["output_created"], false);
        assert_eq!(raw["tunnel_added"], false);
        assert_eq!(raw["stopped"], false);
        assert!(raw["pid_start_ticks"].is_u64());
        assert!(raw["boot_id"].is_string());

        remove_state_file(&dir).unwrap();
        assert!(read_state(&dir).unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_validation_strictly_checks_ownership_and_phases() {
        let mut valid = sample_state(Path::new("/tmp"));
        validate_state_file(&valid).unwrap();

        let mut wrong_version = valid.clone();
        wrong_version.version = 2;
        assert!(validate_state_file(&wrong_version).is_err());

        let mut bad_position = valid.clone();
        bad_position.position = "left".to_string();
        assert!(validate_state_file(&bad_position).is_err());

        let mut bad_scale = valid.clone();
        bad_scale.scale = 0.5;
        assert!(validate_state_file(&bad_scale).is_err());

        let mut stopped_with_flags = valid.clone();
        stopped_with_flags.stopped = true;
        stopped_with_flags.output_created = true;
        assert!(validate_state_file(&stopped_with_flags).is_err());

        for bad_output in [
            "DP-2",
            "DP-3",
            "DP-5",
            "DP-1",
            "HDMI-A-1",
            "eDP-1",
            "",
            "vt tablet",
            "vt-tablet;rm",
            "vt-tablet/evil",
            "vt-tablet\"x",
        ] {
            let mut foreign = valid.clone();
            foreign.output = Some(bad_output.to_string());
            assert!(
                validate_state_file(&foreign).is_err(),
                "should reject {bad_output:?}"
            );
        }

        let mut created_without_flag = valid.clone();
        created_without_flag.output_created = true;
        validate_state_file(&created_without_flag).unwrap();

        let mut flag_without_output = valid.clone();
        flag_without_output.output = None;
        flag_without_output.output_created = true;
        assert!(validate_state_file(&flag_without_output).is_err());

        let mut tunnel_without_serial = valid.clone();
        tunnel_without_serial.tunnel_added = true;
        tunnel_without_serial.serial = None;
        assert!(validate_state_file(&tunnel_without_serial).is_err());

        let mut empty_boot = valid.clone();
        empty_boot.boot_id.clear();
        assert!(validate_state_file(&empty_boot).is_err());

        valid.serial = None;
        valid.tunnel_added = false;
        validate_state_file(&valid).unwrap();

        // Test-pattern state has no output.
        let mut test_pattern = valid.clone();
        test_pattern.source = "test-pattern".to_string();
        test_pattern.output = None;
        test_pattern.mode = None;
        test_pattern.output_created = false;
        validate_state_file(&test_pattern).unwrap();

        test_pattern.output = Some("vt-tablet".to_string());
        assert!(validate_state_file(&test_pattern).is_err());
    }

    #[test]
    fn state_parsing_requires_required_fields() {
        let missing: serde_json::Result<HostState> = serde_json::from_str(
            r#"{"version":1,"pid":1,"port":1234,"started_at":0,"source":"hyprland"}"#,
        );
        assert!(missing.is_err());

        let no_flags: serde_json::Result<HostState> = serde_json::from_str(
            r#"{"version":1,"pid":1,"pid_start_ticks":2,"boot_id":"x","output":"vt-1-deadbeef","mode":"1920x1200@60","scale":1,"port":1234,"started_at":0,"source":"hyprland"}"#,
        );
        assert!(no_flags.is_err());
    }

    #[test]
    fn session_metrics_round_trip_and_are_optional_in_old_state() {
        let old: HostState = serde_json::from_str(
            r#"{"version":1,"pid":1,"pid_start_ticks":2,"boot_id":"x","output":"vt-1-deadbeef","mode":"1920x1200@60","scale":1,"port":1234,"serial":null,"started_at":0,"source":"hyprland","output_created":false,"tunnel_added":false}"#,
        )
        .expect("old state without session metrics parses");
        assert!(old.session.is_none());
        assert_eq!(old.position, "auto");
        assert!(!old.stopped);

        let metrics = SessionMetrics {
            timestamp: 1_700_000_001.5,
            session_id: "abc123".to_string(),
            capture_fps: 60.0,
            capture_drops: 2,
            send_fps: 59.9,
            send_mbps: 12.01,
            capture_to_send_avg_ms: 21.5,
            capture_to_send_max_ms: 48.0,
            frames_received_tablet: None,
        };
        let mut state = sample_state(Path::new("/tmp"));
        state.session = Some(metrics.clone());
        let json = serde_json::to_string(&state).unwrap();
        let parsed: HostState = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.session, Some(metrics));
        validate_state_file(&parsed).unwrap();
    }

    #[test]
    fn pid_identity_guard_detects_reuse() {
        let mut state = sample_state(Path::new("/tmp"));
        // Current test process is not `vt-host`, so identity+name must fail.
        assert!(!state_process_matches(&state));
        state.boot_id = "00000000-0000-0000-0000-000000000000".to_string();
        assert!(!state_process_matches(&state));
        state.boot_id = boot_id().unwrap();
        state.pid_start_ticks = state.pid_start_ticks.saturating_add(1);
        assert!(!state_process_matches(&state));
    }

    #[test]
    fn atomic_state_write_uses_temp_rename_and_fsync_dir() {
        let dir = std::env::temp_dir().join(format!(
            "vt-atomic-test-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        let state = sample_state(&dir);
        write_state_atomic(&dir, &state).unwrap();
        assert!(state_path(&dir).exists());
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".state.json.tmp")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp state file should be renamed away"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_is_exclusive_and_reports_owner() {
        let dir = std::env::temp_dir().join(format!(
            "vt-lock-test-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        assert!(!lock_is_held(&dir));
        let lock = HostLock::acquire(&dir).unwrap();
        assert!(lock_is_held(&dir));
        assert_eq!(lock_owner_pid(&dir), Some(std::process::id()));
        let error = match HostLock::acquire(&dir) {
            Ok(_) => panic!("second lock acquisition should fail"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("already running"),
            "unexpected lock error: {error:#}"
        );
        drop(lock);
        assert!(!lock_is_held(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_dir_respects_xdg_and_override() {
        let dir = runtime_dir();
        if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
            assert_eq!(dir, PathBuf::from(xdg).join("virtualtablet"));
        } else {
            assert!(dir.to_string_lossy().contains("virtualtablet"));
        }
        let override_dir = PathBuf::from("/tmp/vt-isolated-state");
        assert_eq!(
            resolve_runtime_dir(Some(&override_dir)),
            override_dir.to_path_buf()
        );
    }

    #[test]
    fn pid_check_recognizes_own_process_name() {
        assert!(!pid_looks_like_vt_host(std::process::id()));
        assert!(!pid_alive(0));
        assert!(proc_start_ticks(std::process::id()).unwrap() > 0);
        assert!(!boot_id().unwrap().is_empty());
    }

    #[test]
    fn metrics_writer_persists_state_and_last_session_in_background() {
        let dir = std::env::temp_dir().join(format!(
            "vt-metrics-writer-test-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        let writer = MetricsWriter::new(dir.clone());
        let mut state = sample_state(&dir);
        state.source = "test-pattern".to_string();
        state.output = None;
        state.mode = None;
        state.output_created = false;
        state.tunnel_added = false;
        let metrics1 = SessionMetrics {
            timestamp: 1_700_000_001.0,
            session_id: "first".to_string(),
            capture_fps: 60.0,
            capture_drops: 0,
            send_fps: 59.8,
            send_mbps: 11.9,
            capture_to_send_avg_ms: 23.0,
            capture_to_send_max_ms: 30.0,
            frames_received_tablet: None,
        };
        let metrics2 = SessionMetrics {
            session_id: "second".to_string(),
            capture_to_send_avg_ms: 24.0,
            ..metrics1.clone()
        };
        let mut state1 = state.clone();
        state1.session = Some(metrics1.clone());
        writer.submit(state1, metrics1);
        state.session = Some(metrics2.clone());
        writer.submit(state.clone(), metrics2.clone());
        writer.flush();
        let loaded = read_state(&dir).unwrap().unwrap();
        assert_eq!(loaded, state);
        assert_eq!(read_last_session(&dir), Some(metrics2));
        drop(writer);
        let _ = fs::remove_dir_all(&dir);
    }
}
