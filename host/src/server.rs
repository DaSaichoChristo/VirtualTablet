//! TCP session server for the test-pattern and live Hyprland capture streams.
//!
//! One tablet connects at a time. Each connection performs a JSON handshake,
//! then the host streams binary media frames (SPS, PPS, then access units).

use crate::annexb::{nal_type, parse_access_units, AccessUnit};
use crate::capture::{
    spawn_capture, CaptureHandle, CaptureStats, CaptureStatus, CaptureTarget, FrameStamp,
    LatestFrame,
};
use crate::encoder::{spawn_mpegts_stream_encoder, EncodeConfig};
use crate::input::{
    negotiate_input, raw_is_input_line, spawn_input_session, InputGeometry, InputHost,
    InputPipeline, InputRoute, InputSession, InputSessionConfig, PenMapping, RejectLogger,
    ReleaseReason,
};
use crate::protocol::{
    decode_client_line, encode_host_message, encode_media_message, ClientMessage, ColorInfo,
    DeviceInfo, HostMessage, MediaHeader, FLAG_KEYFRAME, MAX_CLIENT_LINE, MSG_FRAME, MSG_PPS,
    MSG_SPS, PROTOCOL_VERSION,
};
use crate::state::SessionMetrics;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const READY_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_STATS_INTERVAL_SECS: u32 = 5;
/// Upper bound on a single socket write so stop/disconnect cannot hang forever.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
pub const COLOR_LOG_LABEL: &str = "bt709/tv";

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub encode: EncodeConfig,
    pub token: String,
    /// Exit after the first authenticated client session ends.
    pub once: bool,
    /// Source description for the stream_start message.
    pub source_label: String,
    /// `Some` selects live wlr-screencopy of this Hyprland output; `None`
    /// selects the synthetic test pattern.
    pub capture: Option<CaptureTarget>,
    /// Periodic rate/capture/latency log and JSON stats interval.
    pub stats_interval: Duration,
    /// Optional path for JSON-lines stats (interval records + final summary).
    pub stats_file: Option<PathBuf>,
    /// Emit per-frame/per-NAL tracing in addition to concise default logs.
    pub verbose: bool,
    /// Skip publishing captured frames whose content is unchanged.
    pub skip_unchanged: bool,
    /// Host-run-scoped input backends/capabilities (disabled or fake for tests).
    pub input: Arc<InputHost>,
}

impl ServerConfig {
    fn is_live(&self) -> bool {
        self.capture.is_some()
    }
}

/// Per-session configuration after tablet negotiation. `prepare_session` runs
/// after an authenticated `hello` and before `stream_start`; it may recreate
/// the virtual output between sessions and returns the exact encode/capture
/// settings that match the configured output.
#[derive(Debug, Clone)]
pub struct SessionPlan {
    pub encode: EncodeConfig,
    pub capture: Option<CaptureTarget>,
    pub source_label: String,
    /// Owned output logical geometry resolved during prepare_session.
    pub input_geometry: InputGeometry,
    /// Owned output name when this is a live Hyprland session.
    pub output_name: Option<String>,
}

impl SessionPlan {
    pub fn from_config(config: &ServerConfig) -> Self {
        Self {
            encode: config.encode.clone(),
            capture: config.capture.clone(),
            source_label: config.source_label.clone(),
            input_geometry: InputGeometry::synthetic(config.encode.width, config.encode.height),
            output_name: None,
        }
    }

    pub fn is_live(&self) -> bool {
        self.capture.is_some()
    }
}

/// Host-side hook invoked by the server for negotiation and state metrics.
pub trait SessionController {
    /// Negotiate the session mode from `device` and prepare the output. Must
    /// only be called between sessions (before `stream_start`).
    fn prepare_session(&mut self, device: &DeviceInfo, base: &ServerConfig) -> Result<SessionPlan>;

    /// Record current/last session metrics (state update for `status`).
    fn record_metrics(&mut self, _metrics: &SessionMetrics) -> Result<()> {
        Ok(())
    }

    /// Called periodically while the server is idle between sessions (no
    /// stream active). The host uses it to observe ADB loss/return and restore
    /// its exact reverse tunnel without touching active streams.
    fn service_idle(&mut self) -> Result<()> {
        Ok(())
    }
}

/// No-negotiation controller used by library tests and callers that already
/// have fixed encode/capture configuration.
pub struct StaticSessionController;

impl SessionController for StaticSessionController {
    fn prepare_session(
        &mut self,
        _device: &DeviceInfo,
        base: &ServerConfig,
    ) -> Result<SessionPlan> {
        Ok(SessionPlan::from_config(base))
    }
}

fn unix_now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// Format a UNIX epoch timestamp as RFC 3339 UTC with millisecond precision:
/// `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn format_unix_utc(unix_seconds: f64) -> String {
    let total_ms = if unix_seconds.is_finite() && unix_seconds > 0.0 {
        (unix_seconds * 1000.0).round() as i64
    } else {
        0
    };
    let seconds = total_ms.div_euclid(1000);
    let millis = total_ms.rem_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let hour = seconds_of_day / 3600;
    let minute = (seconds_of_day % 3600) / 60;
    let second = seconds_of_day % 60;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Validate/create/truncate a stats file path with safe 0600 permissions
/// before the host performs any side effects. The server reopens it later.
pub fn prepare_stats_file(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create stats directory {}", parent.display())
            })?;
        }
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("failed to open stats file {}", path.display()))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to set permissions on stats file {}", path.display()))?;
    Ok(())
}

struct StatsWriter {
    path: PathBuf,
    file: File,
}

#[derive(Serialize)]
struct StatsLine<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    timestamp: String,
    session_id: &'a str,
    capture_fps: f64,
    capture_drops: u64,
    capture_skipped: u64,
    send_fps: f64,
    send_mbps: f64,
    capture_to_send_avg_ms: f64,
    capture_to_send_max_ms: f64,
    color: &'a str,
    width: u32,
    height: u32,
    fps: u32,
    source: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    frames_sent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes_sent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keyframe_requests: Option<u64>,
}

impl StatsWriter {
    fn open(path: &Path) -> Result<Self> {
        prepare_stats_file(path)?;
        let file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
            .with_context(|| format!("failed to open stats file {}", path.display()))?;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to set stats permissions on {}", path.display()))?;
        eprintln!("stats: writing JSON lines to {}", path.display());
        Ok(Self {
            path: path.to_path_buf(),
            file,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        metrics: &SessionMetrics,
        kind: &str,
        width: u32,
        height: u32,
        fps: u32,
        source: &str,
        capture_skipped: u64,
        summary: Option<(u64, u64, f64, u64)>,
    ) -> Result<()> {
        let line = StatsLine {
            kind,
            timestamp: format_unix_utc(metrics.timestamp),
            session_id: &metrics.session_id,
            capture_fps: metrics.capture_fps,
            capture_drops: metrics.capture_drops,
            capture_skipped,
            send_fps: metrics.send_fps,
            send_mbps: metrics.send_mbps,
            capture_to_send_avg_ms: metrics.capture_to_send_avg_ms,
            capture_to_send_max_ms: metrics.capture_to_send_max_ms,
            color: COLOR_LOG_LABEL,
            width,
            height,
            fps,
            source,
            frames_sent: summary.map(|values| values.0),
            bytes_sent: summary.map(|values| values.1),
            duration_s: summary.map(|values| values.2),
            keyframe_requests: summary.map(|values| values.3),
        };
        serde_json::to_writer(&mut self.file, &line)
            .with_context(|| format!("failed to encode stats JSON for {}", self.path.display()))?;
        self.file
            .write_all(b"\n")
            .with_context(|| format!("failed to write stats file {}", self.path.display()))?;
        self.file
            .flush()
            .with_context(|| format!("failed to flush stats file {}", self.path.display()))?;
        if kind == "summary" {
            let _ = self.file.sync_data();
        }
        Ok(())
    }
}

#[derive(Debug)]
struct SessionReport {
    authenticated: bool,
    error: Option<anyhow::Error>,
    /// A live capture/encoder session failure must stop the host, not reconnect.
    fatal: bool,
}

#[derive(Debug)]
enum ClientEvent {
    Line(String),
    Eof,
    Error(String),
}

/// Kill and reap the FFmpeg child on every exit path.
struct ChildGuard {
    child: Child,
    reaped: bool,
    status: Option<std::process::ExitStatus>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
            status: None,
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Wait for a naturally exiting encoder and report its status.
    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self.child.wait()?;
        self.reaped = true;
        self.status = Some(status);
        Ok(status)
    }

    /// Kill and reap the encoder immediately (used to unblock stdout reads on stop).
    fn terminate(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            if let Ok(status) = self.child.wait() {
                self.status = Some(status);
            }
            self.reaped = true;
        }
    }

    fn status_text(&self) -> String {
        self.status
            .map(|status| status.to_string())
            .unwrap_or_else(|| "not-reaped".to_string())
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            if let Ok(status) = self.child.wait() {
                self.status = Some(status);
            }
            self.reaped = true;
        }
    }
}

fn client_reader_loop(stream: TcpStream, tx: Sender<ClientEvent>, route: Arc<InputRoute>) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = Vec::new();
        let limit = (MAX_CLIENT_LINE + 1) as u64;
        match reader.by_ref().take(limit).read_until(b'\n', &mut line) {
            Ok(0) => {
                let _ = tx.send(ClientEvent::Eof);
                break;
            }
            Ok(_) => {
                if line.len() > MAX_CLIENT_LINE {
                    let _ = tx.send(ClientEvent::Error(format!(
                        "client message exceeds {MAX_CLIENT_LINE} bytes"
                    )));
                    break;
                }
                match String::from_utf8(line) {
                    Ok(text) => {
                        let mut routed = false;
                        if let Some(pipeline) = route.current_pipeline() {
                            let parsed = crate::input::parse_input_line(&text);
                            if !matches!(parsed, crate::input::ParsedInputLine::NotInput) {
                                pipeline.ingest_parsed(parsed, Instant::now());
                                routed = true;
                            }
                        }
                        if !routed && tx.send(ClientEvent::Line(text)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(ClientEvent::Error(
                            "client message is not valid UTF-8".to_string(),
                        ));
                        break;
                    }
                }
            }
            Err(error) => {
                let _ = tx.send(ClientEvent::Error(error.to_string()));
                break;
            }
        }
    }
}

fn send_host_message(writer: &mut TcpStream, message: &HostMessage) -> Result<()> {
    let packet = encode_host_message(message)?;
    writer
        .write_all(&packet)
        .context("failed to send control message to tablet")?;
    writer.flush().ok();
    Ok(())
}

fn send_error(writer: &mut TcpStream, code: &str, message: &str, fatal: bool) -> Result<()> {
    send_host_message(
        writer,
        &HostMessage::Error {
            code: code.to_string(),
            message: message.to_string(),
            fatal,
        },
    )
}

fn wait_for_client(
    rx: &Receiver<ClientEvent>,
    stop: &AtomicBool,
    deadline: Instant,
) -> Result<Option<ClientEvent>> {
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let now = Instant::now();
        if now >= deadline {
            bail!("timed out waiting for the tablet");
        }
        let wait = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(100));
        match rx.recv_timeout(wait) {
            Ok(event) => return Ok(Some(event)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(Some(ClientEvent::Eof)),
        }
    }
}

/// Run the accept loop until `stop` is set, or until the first authenticated
/// session ends when `config.once` is true.
pub fn run_server(listener: TcpListener, config: &ServerConfig, stop: &AtomicBool) -> Result<()> {
    let mut controller = StaticSessionController;
    run_server_with_controller(listener, config, stop, &mut controller)
}

/// Run the accept loop with a host-supplied negotiation/metrics controller.
pub fn run_server_with_controller<C: SessionController>(
    listener: TcpListener,
    config: &ServerConfig,
    stop: &AtomicBool,
    controller: &mut C,
) -> Result<()> {
    let mut stats_writer = match &config.stats_file {
        Some(path) => Some(StatsWriter::open(path)?),
        None => None,
    };
    listener
        .set_nonblocking(true)
        .context("failed to configure TCP listener")?;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                eprintln!("tablet connection from {peer}");
                let report = handle_connection(stream, config, stop, controller, &mut stats_writer);
                if let Some(error) = report.error {
                    if !stop.load(Ordering::Relaxed) {
                        eprintln!("session ended with error: {error:#}");
                    }
                    if report.fatal && !stop.load(Ordering::Relaxed) {
                        return Err(error).context("live session failed");
                    }
                }
                if config.once && report.authenticated {
                    break;
                }
                if !report.authenticated {
                    eprintln!("connection was not authenticated");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if let Err(error) = controller.service_idle() {
                    eprintln!("device monitor: {error:#}");
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                eprintln!("accept failed: {error}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Ok(())
}

fn handle_connection<C: SessionController>(
    stream: TcpStream,
    config: &ServerConfig,
    stop: &AtomicBool,
    controller: &mut C,
    stats_writer: &mut Option<StatsWriter>,
) -> SessionReport {
    let mut authenticated = false;
    let result = (|| -> Result<()> {
        stream
            .set_nonblocking(false)
            .context("failed to make client socket blocking")?;
        stream.set_nodelay(true).ok();
        stream
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .context("failed to set client write timeout")?;

        let read_half = stream
            .try_clone()
            .context("failed to clone client socket")?;
        let shutdown_half = stream
            .try_clone()
            .context("failed to clone client socket")?;
        let (tx, rx) = mpsc::channel();
        let input_route = InputRoute::new();
        let reader_route = input_route.clone();
        let reader_handle = thread::spawn(move || client_reader_loop(read_half, tx, reader_route));
        let mut writer = stream;

        let session_result = (|| -> Result<()> {
            // ---- Hello ----
            let hello_deadline = Instant::now() + HANDSHAKE_TIMEOUT;
            let hello = loop {
                match wait_for_client(&rx, stop, hello_deadline)? {
                    None => return Ok(()),
                    Some(ClientEvent::Eof) => {
                        eprintln!("tablet disconnected before hello");
                        return Ok(());
                    }
                    Some(ClientEvent::Error(error)) => bail!("client read error: {error}"),
                    Some(ClientEvent::Line(line)) => {
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        match decode_client_line(line) {
                            Ok(ClientMessage::Hello {
                                protocol,
                                token,
                                device,
                                codecs,
                                input,
                            }) => break (protocol, token, device, codecs, input),
                            Ok(other) => {
                                let message =
                                    format!("expected hello as first message, got {other:?}");
                                send_error(&mut writer, "protocol_error", &message, true)?;
                                eprintln!("rejected client: {message}");
                                return Ok(());
                            }
                            Err(error) => {
                                let message = format!("invalid client message: {error}");
                                send_error(&mut writer, "protocol_error", &message, true)?;
                                eprintln!("rejected client: {message}");
                                return Ok(());
                            }
                        }
                    }
                }
            };
            let (client_protocol, token, device, codecs, hello_input) = hello;

            if client_protocol != PROTOCOL_VERSION {
                let message = format!(
                    "incompatible protocol version {client_protocol}; host speaks {PROTOCOL_VERSION}"
                );
                send_error(&mut writer, "protocol_mismatch", &message, true)?;
                eprintln!("rejected client: {message}");
                return Ok(());
            }
            if token != config.token {
                let message = "authentication failed".to_string();
                send_error(&mut writer, "auth_failed", &message, true)?;
                eprintln!("rejected client: authentication token mismatch (stale app launch?)");
                return Ok(());
            }

            authenticated = true;
            let (mode_w, mode_h) = crate::mode::canonicalize_device_dimensions(&device)
                .map(|(w, h)| (w as i64, h as i64))
                .unwrap_or((0, 0));
            eprintln!(
                "tablet ready: {} (Android {}, SDK {}) display {}x{} @ {} Hz, mode_w={} mode_h={} reported_mode={}x{} rates=[{}] preferred={}, codecs [{}]",
                display_name(&device.manufacturer, &device.model),
                or_unknown(&device.android_release),
                device.sdk,
                device.display_width,
                device.display_height,
                device.refresh_hz,
                mode_w,
                mode_h,
                device.display_mode_width,
                device.display_mode_height,
                device
                    .supported_refresh_rates
                    .iter()
                    .map(|rate| format!("{rate:.2}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                device.preferred_refresh_rate,
                codecs.join(", "),
            );

            let session_id = crate::protocol::random_hex(8);

            // ---- mode negotiation (after hello/auth, before stream_start) ----
            let plan = match controller.prepare_session(&device, config) {
                Ok(plan) => plan,
                Err(error) => {
                    let message = format!("mode negotiation failed: {error:#}");
                    send_error(&mut writer, "mode_unavailable", &message, true)?;
                    eprintln!("rejected client: {message}");
                    return Ok(());
                }
            };

            // ---- input capability negotiation (after auth+plan, before stream_start) ----
            let prepared_input = config
                .input
                .prepare_session(&plan.input_geometry, plan.output_name.as_deref());
            let input_grant = negotiate_input(
                hello_input.as_ref(),
                &prepared_input.availability,
                config.input.config().enabled(),
            );
            let session_pen_mapping = prepared_input.pen_mapping.unwrap_or(PenMapping::Output);
            if input_grant
                .as_ref()
                .is_some_and(|grant| grant.pen || grant.eraser)
            {
                let rect = plan.input_geometry.output;
                eprintln!(
                    "input: pen mapping={} rect={},{},{},{}",
                    session_pen_mapping.as_str(),
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height
                );
            }

            // ---- stream_start ----
            let encode = &plan.encode;
            let fps = encode.fps.max(1);
            eprintln!(
                "stream_start: session={} {}x{}@{} codec=h264 profile=main bitrate={} gop_frames={} color={} source={}",
                session_id,
                encode.width,
                encode.height,
                fps,
                encode.bitrate_bps,
                encode.gop_frames(),
                COLOR_LOG_LABEL,
                plan.source_label,
            );
            send_host_message(
                &mut writer,
                &HostMessage::StreamStart {
                    protocol: PROTOCOL_VERSION,
                    session_id: session_id.clone(),
                    codec: "h264".to_string(),
                    profile: "main".to_string(),
                    width: encode.width,
                    height: encode.height,
                    fps,
                    bitrate: encode.bitrate_bps,
                    gop_frames: encode.gop_frames(),
                    color: ColorInfo::bt709_limited(),
                    source: plan.source_label.clone(),
                    input: input_grant.clone(),
                },
            )?;
            if let Some(grant) = &input_grant {
                eprintln!(
                    "input: session session={} touch={} pen={} eraser={} max_contacts={} keyboard={} gesture={}",
                    session_id,
                    if grant.touch { "on" } else { "off" },
                    if grant.pen { "on" } else { "off" },
                    if grant.eraser { "on" } else { "off" },
                    grant.max_contacts,
                    if grant.keyboard { "on" } else { "off" },
                    if grant.touch { "scroll" } else { "off" },
                );
            }
            let input_pipeline = input_grant
                .as_ref()
                .map(|grant| InputPipeline::new(grant.clone(), Instant::now()));
            let ungranted_logger = RejectLogger::new();

            // ---- ready ----
            let ready_deadline = Instant::now() + READY_TIMEOUT;
            loop {
                match wait_for_client(&rx, stop, ready_deadline)? {
                    None => return Ok(()),
                    Some(ClientEvent::Eof) => {
                        eprintln!("tablet disconnected before ready");
                        return Ok(());
                    }
                    Some(ClientEvent::Error(error)) => bail!("client read error: {error}"),
                    Some(ClientEvent::Line(line)) => {
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        if raw_is_input_line(line) {
                            if let Some(pipeline) = &input_pipeline {
                                pipeline.reject_line(line, "input before ready");
                            } else {
                                ungranted_logger.log_reason("input before ready or not granted");
                            }
                            continue;
                        }
                        match decode_client_line(line) {
                            Ok(ClientMessage::Ready) => break,
                            Ok(ClientMessage::Bye) => {
                                eprintln!("tablet left during setup");
                                return Ok(());
                            }
                            Ok(other) => {
                                eprintln!("ignoring message before ready: {other:?}");
                            }
                            Err(error) => {
                                let message = format!("invalid client message: {error}");
                                send_error(&mut writer, "protocol_error", &message, true)?;
                                bail!("{message}");
                            }
                        }
                    }
                }
            }

            let input_session = match (input_pipeline, input_grant) {
                (Some(pipeline), Some(grant)) => match spawn_input_session(InputSessionConfig {
                    host: &config.input,
                    pipeline,
                    route: input_route.clone(),
                    grant,
                    geometry: plan.input_geometry,
                    pen_mapping: session_pen_mapping,
                    config: config.input.config(),
                    session_id: session_id.clone(),
                }) {
                    Ok(session) => Some(session),
                    Err(error) => {
                        eprintln!("input: backend action unavailable reason={error:#}");
                        None
                    }
                },
                _ => None,
            };

            stream_frames(
                &mut writer,
                &rx,
                config,
                &plan,
                stop,
                &session_id,
                controller,
                stats_writer,
                input_session,
            )
        })();

        // Unblock the reader thread regardless of how the session ended.
        let _ = shutdown_half.shutdown(Shutdown::Both);
        let _ = reader_handle.join();
        session_result
    })();

    let error = result.err();
    let fatal = config.is_live() && authenticated && error.is_some();
    SessionReport {
        authenticated,
        error,
        fatal,
    }
}

/// One-shot startup gate between the first and second rawvideo frame written
/// to FFmpeg. FFmpeg/VAAPI can buffer several captured frames while it
/// initializes and then emit them back-to-back; MPEG-TS `-flush_packets 1`
/// would forward that startup burst to the tablet, overflowing its small
/// decoder queue before the first GOP finishes configuring. Holding the stdin
/// writer after the first frame until that first access unit is on the wire
/// lets the encoder initialize with only one frame queued, so the following
/// frames stay paced by capture (~60 fps). It never delays steady-state frames.
struct EncoderWarmupGate {
    state: Mutex<WarmupGateState>,
    cv: Condvar,
}

struct WarmupGateState {
    released: bool,
    /// Earliest instant the next frame may be written (keeps the first two
    /// frames one frame period apart instead of back-to-back).
    not_before: Option<Instant>,
}

impl Default for EncoderWarmupGate {
    fn default() -> Self {
        Self {
            state: Mutex::new(WarmupGateState {
                released: false,
                not_before: None,
            }),
            cv: Condvar::new(),
        }
    }
}

impl EncoderWarmupGate {
    fn open_after(&self, delay: Duration) {
        let mut state = self.state.lock().unwrap();
        state.released = true;
        state.not_before = Some(Instant::now() + delay);
        self.cv.notify_all();
    }

    fn wait_open(&self, stop: &AtomicBool) {
        let mut state = self.state.lock().unwrap();
        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let now = Instant::now();
            let mut wait = Duration::from_millis(20);
            if state.released {
                match state.not_before {
                    Some(at) if now < at => wait = wait.min(at - now),
                    _ => return,
                }
            }
            let (guard, _) = self.cv.wait_timeout(state, wait).unwrap();
            state = guard;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct QueuedFrame {
    stamp: FrameStamp,
    /// When the capture frame was handed to the encoder stdin writer (just
    /// before `write_all`). The interval to the AU read includes pipe write and
    /// encoder latency.
    handed_at: Instant,
}

struct LatencyStats {
    samples: u64,
    total_ms: f64,
    max_ms: f64,
}

impl LatencyStats {
    fn new() -> Self {
        Self {
            samples: 0,
            total_ms: 0.0,
            max_ms: 0.0,
        }
    }

    fn record(&mut self, ms: f64) {
        self.samples += 1;
        self.total_ms += ms;
        if ms > self.max_ms {
            self.max_ms = ms;
        }
    }

    fn avg_ms(&self) -> f64 {
        if self.samples == 0 {
            0.0
        } else {
            self.total_ms / self.samples as f64
        }
    }

    fn max_ms(&self) -> f64 {
        self.max_ms
    }

    fn reset(&mut self) {
        self.samples = 0;
        self.total_ms = 0.0;
        self.max_ms = 0.0;
    }
}

struct StageLatencies {
    capture: LatencyStats,
    encode: LatencyStats,
    send: LatencyStats,
}

impl StageLatencies {
    fn new() -> Self {
        Self {
            capture: LatencyStats::new(),
            encode: LatencyStats::new(),
            send: LatencyStats::new(),
        }
    }

    fn record(&mut self, capture_ms: f64, encode_ms: f64, send_ms: f64) {
        self.capture.record(capture_ms);
        self.encode.record(encode_ms);
        self.send.record(send_ms);
    }

    fn reset(&mut self) {
        self.capture.reset();
        self.encode.reset();
        self.send.reset();
    }

    fn log_fields(&self) -> String {
        format!(
            "capture_ms_avg={:.2} capture_ms_max={:.2} encode_ms_avg={:.2} encode_ms_max={:.2} send_ms_avg={:.2} send_ms_max={:.2}",
            self.capture.avg_ms(),
            self.capture.max_ms(),
            self.encode.avg_ms(),
            self.encode.max_ms(),
            self.send.avg_ms(),
            self.send.max_ms(),
        )
    }
}

type AuMessage = (std::io::Result<Option<AccessUnit>>, Instant);

/// Small bounded queue between the MPEG-TS reader thread and the media/TCP
/// loop. A catch-up burst is capped to roughly this many frames so the host
/// cannot overrun the tablet's 8-frame decoder queue after a stall.
const AU_QUEUE_CAPACITY: usize = 4;

#[derive(Debug)]
enum AuEvent {
    Message(AuMessage),
    /// One or more queued access units were discarded (in stream order).
    Dropped {
        count: u64,
    },
}

enum AuSlot {
    Au(AccessUnit, Instant),
    /// Tombstone preserving where discarded AUs sat relative to queued AUs so
    /// the media loop can align its capture-timestamp FIFO.
    Dropped(u64),
}

struct AuQueueState {
    slots: VecDeque<AuSlot>,
    live: usize,
    terminal: Option<AuMessage>,
    terminal_taken: bool,
}

struct AuQueue {
    capacity: usize,
    state: Mutex<AuQueueState>,
    cv: Condvar,
    dropped: AtomicU64,
}

fn is_protected_au(au: &AccessUnit) -> bool {
    au.keyframe || au.parameter_sets().next().is_some()
}

fn merge_dropped_slot(slots: &mut VecDeque<AuSlot>, idx: usize) {
    let count = match slots.get(idx) {
        Some(AuSlot::Au(..)) => 1,
        Some(AuSlot::Dropped(count)) => *count,
        None => return,
    };
    slots[idx] = AuSlot::Dropped(count);
    if idx > 0 && matches!(slots.get(idx - 1), Some(AuSlot::Dropped(_))) {
        let removed = match slots.remove(idx) {
            Some(AuSlot::Dropped(count)) => count,
            _ => 0,
        };
        if let Some(AuSlot::Dropped(previous)) = slots.get_mut(idx - 1) {
            *previous += removed;
        }
        return;
    }
    if idx + 1 < slots.len() && matches!(slots.get(idx + 1), Some(AuSlot::Dropped(_))) {
        let next = match slots.remove(idx + 1) {
            Some(AuSlot::Dropped(count)) => count,
            _ => 0,
        };
        if let Some(AuSlot::Dropped(current)) = slots.get_mut(idx) {
            *current += next;
        }
    }
}

fn push_dropped_back(slots: &mut VecDeque<AuSlot>, count: u64) {
    if count == 0 {
        return;
    }
    if let Some(AuSlot::Dropped(previous)) = slots.back_mut() {
        *previous += count;
    } else {
        slots.push_back(AuSlot::Dropped(count));
    }
}

impl AuQueue {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(AuQueueState {
                slots: VecDeque::new(),
                live: 0,
                terminal: None,
                terminal_taken: false,
            }),
            cv: Condvar::new(),
            dropped: AtomicU64::new(0),
        }
    }

    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Never blocks on the consumer. When full, drops the oldest non-keyframe
    /// AU; SPS/PPS and keyframes are protected. A fresh keyframe supersedes
    /// the stale backlog ahead of it (everything is dropped back to that
    /// keyframe), and if only protected frames are queued an incoming
    /// non-keyframe is dropped instead.
    fn push_au(&self, au: AccessUnit, read_at: Instant) {
        let protected = is_protected_au(&au);
        let mut state = self.state.lock().unwrap();
        if state.terminal.is_some() || state.terminal_taken {
            return;
        }
        let mut newly_dropped = 0u64;
        if state.live >= self.capacity {
            if let Some(idx) = state
                .slots
                .iter()
                .position(|slot| matches!(slot, AuSlot::Au(queued, _) if !is_protected_au(queued)))
            {
                // Drop the oldest non-keyframe AU; keyframes/SPS/PPS stay.
                merge_dropped_slot(&mut state.slots, idx);
                state.live -= 1;
                newly_dropped += 1;
            } else if protected {
                // Only protected AUs are queued and a keyframe would have to
                // be dropped: discard everything back to this next keyframe;
                // the client's keyframe-request recovers if needed.
                let mut skip = 0u64;
                let mut live_dropped = 0u64;
                for slot in state.slots.drain(..) {
                    match slot {
                        AuSlot::Dropped(count) => skip += count,
                        AuSlot::Au(..) => {
                            skip += 1;
                            live_dropped += 1;
                        }
                    }
                }
                if skip > 0 {
                    state.slots.push_back(AuSlot::Dropped(skip));
                }
                state.live = 0;
                newly_dropped += live_dropped;
            } else {
                // Queue holds only protected keyframes/parameter sets; discard
                // the incoming non-keyframe so queued keyframes stay decodable.
                push_dropped_back(&mut state.slots, 1);
                self.dropped.fetch_add(1, Ordering::Relaxed);
                self.cv.notify_one();
                return;
            }
        }
        state.live += 1;
        state.slots.push_back(AuSlot::Au(au, read_at));
        if newly_dropped > 0 {
            self.dropped.fetch_add(newly_dropped, Ordering::Relaxed);
        }
        self.cv.notify_one();
    }

    fn finish(&self, message: AuMessage) {
        let mut state = self.state.lock().unwrap();
        if state.terminal.is_none() && !state.terminal_taken {
            state.terminal = Some(message);
            self.cv.notify_all();
        }
    }

    fn recv_timeout(&self, timeout: Duration) -> Result<AuEvent, RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(slot) = state.slots.pop_front() {
                match slot {
                    AuSlot::Dropped(count) => return Ok(AuEvent::Dropped { count }),
                    AuSlot::Au(au, read_at) => {
                        state.live = state.live.saturating_sub(1);
                        return Ok(AuEvent::Message((Ok(Some(au)), read_at)));
                    }
                }
            }
            if let Some(message) = state.terminal.take() {
                state.terminal_taken = true;
                return Ok(AuEvent::Message(message));
            }
            if state.terminal_taken {
                return Err(RecvTimeoutError::Disconnected);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(RecvTimeoutError::Timeout);
            }
            let wait = deadline.saturating_duration_since(now);
            let (guard, _) = self.cv.wait_timeout(state, wait).unwrap();
            state = guard;
        }
    }
}

fn spawn_au_reader(stdout: impl Read + Send + 'static) -> (Arc<AuQueue>, thread::JoinHandle<()>) {
    let queue = Arc::new(AuQueue::new(AU_QUEUE_CAPACITY));
    let reader_queue = queue.clone();
    let handle = thread::spawn(move || {
        let mut reader = crate::mpegts::MpegTsReader::new(stdout);
        loop {
            match reader.next_frame() {
                Ok(Some(payload)) => {
                    let read_at = Instant::now();
                    match parse_access_units(&payload) {
                        Ok(units) => {
                            for au in units {
                                reader_queue.push_au(au, read_at);
                            }
                        }
                        Err(error) => {
                            reader_queue.finish((Err(error), read_at));
                            break;
                        }
                    }
                }
                Ok(None) => {
                    reader_queue.finish((Ok(None), Instant::now()));
                    break;
                }
                Err(error) => {
                    reader_queue.finish((Err(error), Instant::now()));
                    break;
                }
            }
        }
    });
    (queue, handle)
}

fn record_session_metrics<C: SessionController>(controller: &mut C, metrics: &SessionMetrics) {
    if let Err(error) = controller.record_metrics(metrics) {
        eprintln!("stats: failed to update state metrics: {error:#}");
    }
}

/// Wall-clock deadline for a session, anchored at the moment streaming starts.
fn session_deadline(started_at: Instant, limit_seconds: Option<u32>) -> Option<Instant> {
    limit_seconds.map(|seconds| started_at + Duration::from_secs(seconds as u64))
}

fn session_deadline_reached(deadline: Option<Instant>, now: Instant) -> bool {
    deadline.is_some_and(|deadline| now >= deadline)
}

fn pending_client_bye(rx: &Receiver<ClientEvent>) -> bool {
    for _ in 0..512 {
        match rx.try_recv() {
            Ok(ClientEvent::Line(line)) => {
                if decode_client_line(line.trim()).ok() == Some(ClientMessage::Bye) {
                    return true;
                }
            }
            Ok(ClientEvent::Eof) | Ok(ClientEvent::Error(_)) => {}
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return false,
        }
    }
    false
}

fn disconnected_or_bye(rx: &Receiver<ClientEvent>) -> ReleaseReason {
    if pending_client_bye(rx) {
        ReleaseReason::Bye
    } else {
        ReleaseReason::Disconnect
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_frames<C: SessionController>(
    writer: &mut TcpStream,
    rx: &Receiver<ClientEvent>,
    config: &ServerConfig,
    plan: &SessionPlan,
    stop: &AtomicBool,
    session_id: &str,
    controller: &mut C,
    stats_writer: &mut Option<StatsWriter>,
    input_session: Option<InputSession>,
) -> Result<()> {
    let mut input_session = input_session;
    let mut release_reason = ReleaseReason::SessionEnd;
    let ungranted_logger = RejectLogger::new();
    let encode = &plan.encode;
    let fps = encode.fps.max(1);
    let live = plan.capture.is_some();
    let session_started_at = Instant::now();
    let stats_interval = config.stats_interval.max(Duration::from_millis(1));
    let source_label = plan.source_label.clone();

    let mut child = spawn_mpegts_stream_encoder(encode)?;
    let encoder_pid = child.id();
    eprintln!("encoder: started pid={encoder_pid} session={session_id}");
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("ffmpeg stdout was not piped");
        }
    };
    let mut child_guard = ChildGuard::new(child);
    let (au_queue, reader_handle) = spawn_au_reader(stdout);

    // Live capture pipeline: capture thread -> LatestFrame -> stdin writer thread.
    let capture_stop = Arc::new(AtomicBool::new(false));
    let mut capture_handle: Option<CaptureHandle> = None;
    let mut capture_stats: Option<Arc<CaptureStats>> = None;
    let mut capture_status: Option<CaptureStatus> = None;
    let mut sink: Option<Arc<LatestFrame>> = None;
    let mut writer_handle: Option<thread::JoinHandle<()>> = None;
    let timestamps: Arc<Mutex<VecDeque<QueuedFrame>>> = Arc::new(Mutex::new(VecDeque::new()));
    let writer_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let encoder_warmup_gate: Option<Arc<EncoderWarmupGate>> = plan
        .capture
        .as_ref()
        .map(|_| Arc::new(EncoderWarmupGate::default()));

    if let Some(target) = &plan.capture {
        let stdin = child_guard
            .child
            .stdin
            .take()
            .context("rawvideo encoder stdin was not piped")?;
        let frame_sink = Arc::new(LatestFrame::new());
        let stats = Arc::new(CaptureStats::default());
        let handle = spawn_capture(
            target.clone(),
            frame_sink.clone(),
            capture_stop.clone(),
            stats.clone(),
            config.skip_unchanged,
        )
        .context("failed to start live capture")?;
        capture_status = Some(handle.status());
        capture_stats = Some(stats);
        sink = Some(frame_sink.clone());
        capture_handle = Some(handle);

        let writer_sink = frame_sink;
        let writer_stop = capture_stop.clone();
        let writer_timestamps = timestamps.clone();
        let writer_error_slot = writer_error.clone();
        let writer_gate = encoder_warmup_gate.clone();
        let mut encoder_stdin = stdin;
        writer_handle = Some(
            thread::Builder::new()
                .name("vt-encoder-stdin".to_string())
                .spawn(move || {
                    let mut wrote_first = false;
                    while let Some(frame) = writer_sink.take(&writer_stop) {
                        // Push before writing so the output AU can never outrun its
                        // timestamp (no B-frames => strict FIFO mapping). `handed_at`
                        // marks the capture -> encoder-stdin-writer boundary.
                        let handed_at = Instant::now();
                        writer_timestamps.lock().unwrap().push_back(QueuedFrame {
                            stamp: frame.stamp,
                            handed_at,
                        });
                        let write_result = encoder_stdin.write_all(&frame.data);
                        writer_sink.recycle(frame.data);
                        if let Err(error) = write_result {
                            if error.kind() == std::io::ErrorKind::BrokenPipe
                                || writer_stop.load(Ordering::Relaxed)
                            {
                                break;
                            }
                            *writer_error_slot.lock().unwrap() =
                                Some(format!("encoder stdin write failed: {error}"));
                            break;
                        }
                        if !wrote_first {
                            wrote_first = true;
                            if let Some(gate) = &writer_gate {
                                // Wait until the first AU is on the wire so FFmpeg
                                // has finished initializing with only one frame
                                // queued (no startup back-to-back burst).
                                gate.wait_open(&writer_stop);
                            }
                        }
                    }
                })
                .context("failed to spawn encoder stdin writer")?,
        );
    }

    let result = (|| -> Result<()> {
        let mut sent_sps: Option<Vec<u8>> = None;
        let mut sent_pps: Option<Vec<u8>> = None;
        let mut frames_sent: u64 = 0;
        let mut bytes_sent: u64 = 0;
        let mut keyframe_requests: u64 = 0;
        let mut stream_started: Option<Instant> = None;
        let session_deadline = session_deadline(session_started_at, encode.limit_seconds);
        let mut last_rate_log = Instant::now();
        let mut last_rate_frames: u64 = 0;
        let mut last_rate_bytes: u64 = 0;
        let mut last_capture_frames: u64 = 0;
        let mut last_capture_dropped: u64 = 0;
        let mut latency = LatencyStats::new();
        let mut total_latency = LatencyStats::new();
        let mut stage_latency = StageLatencies::new();
        let mut total_stage_latency = StageLatencies::new();
        let mut client_gone = false;

        eprintln!(
            "streaming {}x{}@{} H.264 Main ({}), {:.2} Mbps, GOP {} frames, color={}, source {}",
            encode.width,
            encode.height,
            fps,
            encode.encoder.as_str(),
            encode.bitrate_bps as f64 / 1_000_000.0,
            encode.gop_frames(),
            COLOR_LOG_LABEL,
            source_label,
        );

        loop {
            if stop.load(Ordering::Relaxed) {
                eprintln!("stop requested");
                release_reason = ReleaseReason::Stop;
                break;
            }
            if session_deadline_reached(session_deadline, Instant::now()) {
                eprintln!(
                    "session duration limit reached: wall_clock={} s",
                    encode.limit_seconds.unwrap_or(0)
                );
                break;
            }
            if let Some(status) = &capture_status {
                if let Some(error) = status.error() {
                    bail!("{error}");
                }
            }
            if let Some(error) = writer_error.lock().unwrap().take() {
                bail!("{error}");
            }

            // Drain client control messages without blocking the media path.
            loop {
                match rx.try_recv() {
                    Ok(ClientEvent::Line(line)) => {
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        if raw_is_input_line(line) {
                            if let Some(session) = &input_session {
                                session.ingest_line(line, Instant::now());
                            } else {
                                ungranted_logger.log_reason("input not granted");
                            }
                            continue;
                        }
                        match decode_client_line(line) {
                            Ok(ClientMessage::Stats {
                                shown_fps,
                                decode_avg_ms,
                                decode_max_ms,
                                frames_received,
                                frames_rendered,
                                frames_dropped,
                                codec,
                            }) => {
                                eprintln!(
                                    "tablet: {:.1} fps shown | decode {:.1} ms avg / {:.1} ms max | frames in {} rendered {} dropped {} | {}",
                                    shown_fps, decode_avg_ms, decode_max_ms, frames_received,
                                    frames_rendered, frames_dropped, codec
                                );
                            }
                            Ok(ClientMessage::RequestKeyframe) => {
                                keyframe_requests += 1;
                                eprintln!(
                                    "tablet requested a keyframe (request #{keyframe_requests}); FFmpeg CLI cannot force an IDR yet, next keyframe is due within {} frames",
                                    encode.gop_frames()
                                );
                            }
                            Ok(ClientMessage::Bye) => {
                                eprintln!("tablet closed the session");
                                release_reason = ReleaseReason::Bye;
                                client_gone = true;
                            }
                            Ok(ClientMessage::Input(_)) | Ok(ClientMessage::Key(_)) => {
                                // Handled by the raw-input path above.
                            }
                            Ok(ClientMessage::Hello { .. }) => {
                                eprintln!("ignoring duplicate hello");
                            }
                            Ok(ClientMessage::Ready) => {
                                eprintln!("ignoring unexpected ready");
                            }
                            Err(error) => {
                                ungranted_logger
                                    .log_reason(format!("invalid client message: {error}"));
                            }
                        }
                    }
                    Ok(ClientEvent::Eof) => {
                        eprintln!("tablet disconnected");
                        release_reason = ReleaseReason::Disconnect;
                        client_gone = true;
                    }
                    Ok(ClientEvent::Error(error)) => {
                        eprintln!("client read error: {error}");
                        release_reason = ReleaseReason::Disconnect;
                        client_gone = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        eprintln!("client reader stopped");
                        release_reason = ReleaseReason::Disconnect;
                        client_gone = true;
                    }
                }
                if client_gone {
                    break;
                }
            }
            if client_gone {
                break;
            }

            match au_queue.recv_timeout(Duration::from_millis(50)) {
                Ok(AuEvent::Dropped { count }) => {
                    // Keep the capture-timestamp FIFO aligned with delivered
                    // AUs by discarding timestamps for the dropped backlog.
                    let mut queued = timestamps.lock().unwrap();
                    for _ in 0..count {
                        queued.pop_front();
                    }
                }
                Ok(AuEvent::Message((Ok(Some(au)), au_read_at))) => {
                    let sps_now = au.nals.iter().find(|nal| nal_type(nal) == Some(7)).cloned();
                    let pps_now = au.nals.iter().find(|nal| nal_type(nal) == Some(8)).cloned();
                    match (&sent_sps, &sent_pps) {
                        (None, None) => {
                            let sps =
                                sps_now.context("encoder output did not start with an SPS")?;
                            let pps = pps_now.context("encoder output did not start with a PPS")?;
                            for (msg_type, payload) in [(MSG_SPS, &sps), (MSG_PPS, &pps)] {
                                if config.verbose {
                                    eprintln!(
                                        "nal: sending {} ({} bytes)",
                                        if msg_type == MSG_SPS { "SPS" } else { "PPS" },
                                        payload.len()
                                    );
                                }
                                let packet = encode_media_message(
                                    MediaHeader::new(msg_type, 0, 0),
                                    payload,
                                )?;
                                if let Err(error) = writer.write_all(&packet) {
                                    release_reason = disconnected_or_bye(rx);
                                    return Err(error)
                                        .context("failed to send parameter sets to tablet");
                                }
                                bytes_sent += packet.len() as u64;
                            }
                            sent_sps = Some(sps);
                            sent_pps = Some(pps);
                        }
                        (Some(sps), Some(pps)) => {
                            if let Some(new_sps) = &sps_now {
                                if new_sps != sps {
                                    bail!("encoder changed SPS mid-stream; end the session and reconnect");
                                }
                            }
                            if let Some(new_pps) = &pps_now {
                                if new_pps != pps {
                                    bail!("encoder changed PPS mid-stream; end the session and reconnect");
                                }
                            }
                        }
                        _ => unreachable!("SPS and PPS are always stored together"),
                    }

                    // The protocol promises that the first access unit sent is a keyframe.
                    if frames_sent == 0 && !au.keyframe {
                        eprintln!("waiting for first keyframe (skipping non-IDR access unit)");
                        if live {
                            timestamps.lock().unwrap().pop_front();
                        }
                        continue;
                    }

                    let mut payload = Vec::new();
                    for nal in &au.nals {
                        if matches!(nal_type(nal), Some(7) | Some(8)) {
                            continue;
                        }
                        payload.extend_from_slice(&[0, 0, 0, 1]);
                        payload.extend_from_slice(nal);
                    }
                    if payload.is_empty() {
                        if live {
                            timestamps.lock().unwrap().pop_front();
                        }
                        continue;
                    }

                    let stamp = if live {
                        timestamps.lock().unwrap().pop_front()
                    } else {
                        None
                    };
                    let fallback_pts = (frames_sent as u128 * 1_000_000u128 / fps as u128) as u64;
                    let pts_us = if live {
                        stamp.map(|s| s.stamp.pts_us).unwrap_or(fallback_pts)
                    } else {
                        fallback_pts
                    };
                    if config.verbose {
                        let nal_types: Vec<u8> =
                            au.nals.iter().filter_map(|nal| nal_type(nal)).collect();
                        eprintln!(
                            "frame: index={} pts_us={} keyframe={} payload_bytes={} nals={:?}",
                            frames_sent,
                            pts_us,
                            au.keyframe,
                            payload.len(),
                            nal_types
                        );
                    }
                    let flags = if au.keyframe { FLAG_KEYFRAME } else { 0 };
                    let packet =
                        encode_media_message(MediaHeader::new(MSG_FRAME, flags, pts_us), &payload)?;
                    if let Err(error) = writer.write_all(&packet) {
                        eprintln!("tablet disconnected while sending: {error}");
                        release_reason = disconnected_or_bye(rx);
                        break;
                    }
                    let sent_at = Instant::now();
                    frames_sent += 1;
                    bytes_sent += packet.len() as u64;
                    if frames_sent == 1 {
                        if let Some(gate) = &encoder_warmup_gate {
                            let frame_period = Duration::from_micros(1_000_000 / fps as u64);
                            gate.open_after(frame_period);
                        }
                    }
                    if let Some(frame) = stamp {
                        let latency_ms = sent_at
                            .saturating_duration_since(frame.stamp.captured_at)
                            .as_secs_f64()
                            * 1000.0;
                        latency.record(latency_ms);
                        total_latency.record(latency_ms);
                        let capture_ms = frame
                            .handed_at
                            .saturating_duration_since(frame.stamp.captured_at)
                            .as_secs_f64()
                            * 1000.0;
                        let encode_ms = au_read_at
                            .saturating_duration_since(frame.handed_at)
                            .as_secs_f64()
                            * 1000.0;
                        let send_ms =
                            sent_at.saturating_duration_since(au_read_at).as_secs_f64() * 1000.0;
                        stage_latency.record(capture_ms, encode_ms, send_ms);
                        total_stage_latency.record(capture_ms, encode_ms, send_ms);
                    }
                    if stream_started.is_none() {
                        stream_started = Some(Instant::now());
                        last_rate_log = Instant::now();
                        eprintln!(
                            "started streaming to tablet (first frame: {})",
                            if au.keyframe { "IDR" } else { "non-key" }
                        );
                    }
                }
                Ok(AuEvent::Message((Ok(None), _))) => {
                    if let Some(status) = &capture_status {
                        if let Some(error) = status.error() {
                            bail!("{error}");
                        }
                    }
                    if let Some(error) = writer_error.lock().unwrap().take() {
                        bail!("{error}");
                    }
                    match child_guard.wait() {
                        Ok(status) if status.success() && frames_sent > 0 => {
                            eprintln!("encoder finished after {frames_sent} frames");
                        }
                        Ok(status) if status.success() => {
                            bail!("encoder exited successfully but produced no frames");
                        }
                        Ok(status) => {
                            bail!("encoder exited with {status} after {frames_sent} frames");
                        }
                        Err(error) => bail!("failed to wait for encoder: {error}"),
                    }
                    break;
                }
                Ok(AuEvent::Message((Err(error), _))) => {
                    bail!("reading encoder output: {error}");
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    bail!("encoder output reader stopped unexpectedly");
                }
            }

            // Rate / capture / latency log and stats record every interval,
            // even if frames stall.
            let now = Instant::now();
            let elapsed = now.duration_since(last_rate_log);
            if elapsed >= stats_interval {
                let elapsed_s = elapsed.as_secs_f64().max(1e-9);
                let interval_frames = frames_sent - last_rate_frames;
                let interval_bytes = bytes_sent - last_rate_bytes;
                let send_fps = interval_frames as f64 / elapsed_s;
                let send_mbps = interval_bytes as f64 * 8.0 / elapsed_s / 1_000_000.0;
                let (
                    capture_fps,
                    capture_drops,
                    capture_drops_interval,
                    capture_skipped,
                    lat_avg,
                    lat_max,
                ) = if let (Some(stats), Some(frame_sink)) = (&capture_stats, &sink) {
                    let captured = stats.frames.load(Ordering::Relaxed);
                    let skipped = stats.skipped.load(Ordering::Relaxed);
                    let dropped = frame_sink.dropped();
                    let cap_interval = captured.saturating_sub(last_capture_frames);
                    let drop_interval = dropped.saturating_sub(last_capture_dropped);
                    last_capture_frames = captured;
                    last_capture_dropped = dropped;
                    (
                        cap_interval as f64 / elapsed_s,
                        dropped,
                        drop_interval,
                        skipped,
                        latency.avg_ms(),
                        latency.max_ms(),
                    )
                } else {
                    (0.0, 0, 0, 0, 0.0, 0.0)
                };
                let stage_fields = stage_latency.log_fields();
                eprintln!(
                    "stream: {:.1} fps, {:.2} Mbps, {} frames total, {} keyframe request(s), send_fps={:.2} send_mbps={:.2} capture_fps={:.2} capture_drops={} capture_drops_interval={} capture_skipped={} capture_to_send_avg_ms={:.2} capture_to_send_max_ms={:.2} {} color={} au_queue_dropped={}",
                    send_fps,
                    send_mbps,
                    frames_sent,
                    keyframe_requests,
                    send_fps,
                    send_mbps,
                    capture_fps,
                    capture_drops,
                    capture_drops_interval,
                    capture_skipped,
                    lat_avg,
                    lat_max,
                    stage_fields,
                    COLOR_LOG_LABEL,
                    au_queue.dropped()
                );
                if let Some(input) = &input_session {
                    let snapshot = input.snapshot_interval();
                    eprintln!(
                        "input stats: session={} events={} accepted={} rejected={} dropped={} suppressed_touch={} keys={} scroll_events={} input_latency_avg_ms={:.2} input_latency_max_ms={:.2}",
                        session_id,
                        snapshot.counters.events,
                        snapshot.counters.accepted,
                        snapshot.counters.rejected,
                        snapshot.counters.dropped,
                        snapshot.counters.suppressed_touch,
                        snapshot.counters.keys,
                        snapshot.counters.scroll_events,
                        snapshot.latency_avg_ms,
                        snapshot.latency_max_ms,
                    );
                }
                let metrics = SessionMetrics {
                    timestamp: unix_now_f64(),
                    session_id: session_id.to_string(),
                    capture_fps,
                    capture_drops,
                    send_fps,
                    send_mbps,
                    capture_to_send_avg_ms: lat_avg,
                    capture_to_send_max_ms: lat_max,
                    frames_received_tablet: None,
                };
                if let Some(writer) = stats_writer {
                    if let Err(error) = writer.write(
                        &metrics,
                        "interval",
                        encode.width,
                        encode.height,
                        fps,
                        &source_label,
                        capture_skipped,
                        None,
                    ) {
                        eprintln!("stats: failed to write stats file: {error:#}");
                    }
                }
                record_session_metrics(controller, &metrics);
                latency.reset();
                stage_latency.reset();
                last_rate_log = now;
                last_rate_frames = frames_sent;
                last_rate_bytes = bytes_sent;
            }
        }

        let final_metrics;
        if let Some(started) = stream_started {
            let elapsed = started.elapsed().as_secs_f64();
            let elapsed_safe = elapsed.max(1e-9);
            let send_fps = frames_sent as f64 / elapsed_safe;
            let send_mbps = bytes_sent as f64 * 8.0 / elapsed_safe / 1_000_000.0;
            let (capture_fps, capture_drops, capture_skipped) =
                if let (Some(stats), Some(frame_sink)) = (&capture_stats, &sink) {
                    let capture_elapsed = session_started_at.elapsed().as_secs_f64().max(1e-9);
                    (
                        stats.frames.load(Ordering::Relaxed) as f64 / capture_elapsed,
                        frame_sink.dropped(),
                        stats.skipped.load(Ordering::Relaxed),
                    )
                } else {
                    (0.0, 0, 0)
                };
            let stage_fields = total_stage_latency.log_fields();
            eprintln!(
                "stream summary: {} frames, {:.2} MB sent, {:.1} s, {:.1} fps average, send_fps={:.2} send_mbps={:.2} capture_fps={:.2} capture_drops={} capture_skipped={} capture_to_send_avg_ms={:.2} capture_to_send_max_ms={:.2} {} color={} au_queue_dropped={}",
                frames_sent,
                bytes_sent as f64 / 1_000_000.0,
                elapsed,
                send_fps,
                send_fps,
                send_mbps,
                capture_fps,
                capture_drops,
                capture_skipped,
                total_latency.avg_ms(),
                total_latency.max_ms(),
                stage_fields,
                COLOR_LOG_LABEL,
                au_queue.dropped()
            );
            final_metrics = SessionMetrics {
                timestamp: unix_now_f64(),
                session_id: session_id.to_string(),
                capture_fps,
                capture_drops,
                send_fps,
                send_mbps,
                capture_to_send_avg_ms: total_latency.avg_ms(),
                capture_to_send_max_ms: total_latency.max_ms(),
                frames_received_tablet: None,
            };
            if let Some(writer) = stats_writer {
                if let Err(error) = writer.write(
                    &final_metrics,
                    "summary",
                    encode.width,
                    encode.height,
                    fps,
                    &source_label,
                    capture_skipped,
                    Some((frames_sent, bytes_sent, elapsed, keyframe_requests)),
                ) {
                    eprintln!("stats: failed to write stats file: {error:#}");
                }
            }
        } else {
            eprintln!("stream ended before the first frame was sent");
            final_metrics = SessionMetrics {
                timestamp: unix_now_f64(),
                session_id: session_id.to_string(),
                capture_fps: 0.0,
                capture_drops: 0,
                send_fps: 0.0,
                send_mbps: 0.0,
                capture_to_send_avg_ms: 0.0,
                capture_to_send_max_ms: 0.0,
                frames_received_tablet: None,
            };
            let capture_skipped = capture_stats
                .as_ref()
                .map(|stats| stats.skipped.load(Ordering::Relaxed))
                .unwrap_or(0);
            if let Some(writer) = stats_writer {
                if let Err(error) = writer.write(
                    &final_metrics,
                    "summary",
                    encode.width,
                    encode.height,
                    fps,
                    &source_label,
                    capture_skipped,
                    Some((frames_sent, bytes_sent, 0.0, keyframe_requests)),
                ) {
                    eprintln!("stats: failed to write stats file: {error:#}");
                }
            }
        }
        record_session_metrics(controller, &final_metrics);
        Ok(())
    })();

    // ---- Input teardown first: press-release + summary before video teardown ----
    if let Some(input) = input_session.take() {
        let (contacts, totals) = input.finish(release_reason);
        eprintln!(
            "input: released session={} contacts={} reason={}",
            session_id,
            contacts,
            release_reason.as_str()
        );
        eprintln!(
            "input summary: session={} events={} accepted={} rejected={} dropped={} suppressed_touch={} keys={} scroll_events={} input_latency_avg_ms={:.2} input_latency_max_ms={:.2}",
            session_id,
            totals.counters.events,
            totals.counters.accepted,
            totals.counters.rejected,
            totals.counters.dropped,
            totals.counters.suppressed_touch,
            totals.counters.keys,
            totals.counters.scroll_events,
            totals.latency_avg_ms,
            totals.latency_max_ms,
        );
    }

    // ---- Teardown on every path ----
    capture_stop.store(true, Ordering::SeqCst);
    if let Some(handle) = &mut capture_handle {
        handle.stop();
    }
    if let Some(frame_sink) = &sink {
        frame_sink.close();
    }
    // Kill the encoder so the AU reader and stdin writer unblock promptly.
    child_guard.terminate();

    let reader_join = reader_handle.join();
    let writer_join = writer_handle.map(|handle| handle.join());
    let capture_join = capture_handle.as_mut().map(|handle| handle.stop_and_join());
    eprintln!(
        "encoder: stopped pid={} session={} status={}",
        child_guard.pid(),
        session_id,
        child_guard.status_text()
    );

    let mut final_result = result;
    if reader_join.is_err() {
        final_result = Err(anyhow::anyhow!("encoder output reader thread panicked"));
    }
    if let Some(Err(panic)) = writer_join {
        if final_result.is_ok() {
            final_result = Err(anyhow::anyhow!(
                "encoder stdin writer thread panicked: {panic:?}"
            ));
        }
    }
    if let Some(Err(error)) = capture_join {
        if final_result.is_ok() && !stop.load(Ordering::Relaxed) {
            final_result = Err(error);
        }
    }
    final_result
}

fn display_name(manufacturer: &str, model: &str) -> String {
    match (manufacturer.is_empty(), model.is_empty()) {
        (true, true) => "Android tablet".to_string(),
        (true, false) => model.to_string(),
        (false, true) => manufacturer.to_string(),
        (false, false) => format!("{manufacturer} {model}"),
    }
}

fn or_unknown(value: &str) -> &str {
    if value.is_empty() {
        "unknown"
    } else {
        value
    }
}

/// Convenience for callers that need an `Arc<AtomicBool>` stop flag.
pub fn stop_flag() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_deadline_is_wall_clock_and_unlimited_when_none() {
        let start = Instant::now();
        assert_eq!(session_deadline(start, None), None);
        let deadline = session_deadline(start, Some(3)).expect("deadline");
        assert_eq!(deadline.duration_since(start), Duration::from_secs(3));
        assert!(!session_deadline_reached(
            Some(deadline),
            start + Duration::from_millis(2999)
        ));
        assert!(session_deadline_reached(
            Some(deadline),
            start + Duration::from_secs(3)
        ));
        assert!(session_deadline_reached(
            Some(deadline),
            start + Duration::from_secs(4)
        ));
        assert!(!session_deadline_reached(
            None,
            start + Duration::from_secs(60)
        ));
    }

    #[test]
    fn wait_for_client_enforces_deadline_even_with_queued_events() {
        let (tx, rx) = mpsc::channel();
        tx.send(ClientEvent::Line("\n".to_string())).unwrap();
        let stop = AtomicBool::new(false);

        let expired = Instant::now() - Duration::from_millis(10);
        let error = wait_for_client(&rx, &stop, expired).unwrap_err();
        assert!(error.to_string().contains("timed out"));

        let live = Instant::now() + Duration::from_secs(1);
        assert!(matches!(
            wait_for_client(&rx, &stop, live).unwrap(),
            Some(ClientEvent::Line(_))
        ));
    }

    #[test]
    fn wait_for_client_returns_immediately_when_stopped() {
        let (_tx, rx) = mpsc::channel();
        let stop = AtomicBool::new(true);
        let deadline = Instant::now() + Duration::from_secs(1);
        assert!(wait_for_client(&rx, &stop, deadline).unwrap().is_none());
    }

    #[test]
    fn encoder_warmup_gate_blocks_until_opened_and_aborts_on_stop() {
        let gate = Arc::new(EncoderWarmupGate::default());
        let stop = Arc::new(AtomicBool::new(false));
        let waiter = {
            let gate = gate.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                let started = Instant::now();
                gate.wait_open(&stop);
                started.elapsed()
            })
        };
        thread::sleep(Duration::from_millis(30));
        gate.open_after(Duration::from_millis(15));
        let waited = waiter.join().unwrap();
        assert!(waited >= Duration::from_millis(40));

        let stop = Arc::new(AtomicBool::new(false));
        let waiter = {
            let gate = gate.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                let started = Instant::now();
                gate.wait_open(&stop);
                started.elapsed()
            })
        };
        thread::sleep(Duration::from_millis(20));
        stop.store(true, Ordering::SeqCst);
        let waited = waiter.join().unwrap();
        assert!(waited < Duration::from_millis(500));
    }

    fn test_au(keyframe: bool) -> AccessUnit {
        AccessUnit {
            nals: vec![vec![if keyframe { 0x65 } else { 0x41 }, 0x01]],
            keyframe,
        }
    }

    fn test_parameter_set_au() -> AccessUnit {
        AccessUnit {
            nals: vec![vec![0x67, 0x42], vec![0x68, 0xce]],
            keyframe: false,
        }
    }

    fn recv_message(queue: &AuQueue) -> std::io::Result<Option<AccessUnit>> {
        match queue.recv_timeout(Duration::from_millis(1)).unwrap() {
            AuEvent::Message((result, _)) => result,
            AuEvent::Dropped { .. } => panic!("expected AU message, got drop marker"),
        }
    }

    #[test]
    fn au_queue_drops_oldest_non_keyframe_and_preserves_keyframe() {
        let queue = AuQueue::new(4);
        queue.push_au(test_au(true), Instant::now());
        for _ in 0..3 {
            queue.push_au(test_au(false), Instant::now());
        }
        queue.push_au(test_au(false), Instant::now());
        assert_eq!(queue.dropped(), 1);
        let first = recv_message(&queue).unwrap().unwrap();
        assert!(first.keyframe, "queued keyframe must be preserved");
        assert!(matches!(
            queue.recv_timeout(Duration::from_millis(1)).unwrap(),
            AuEvent::Dropped { count: 1 }
        ));
        for _ in 0..3 {
            assert!(!recv_message(&queue).unwrap().unwrap().keyframe);
        }
    }

    #[test]
    fn au_queue_protects_parameter_sets_and_bounds_live_frames() {
        let queue = AuQueue::new(2);
        queue.push_au(test_parameter_set_au(), Instant::now());
        queue.push_au(test_au(false), Instant::now());
        queue.push_au(test_au(false), Instant::now());
        assert_eq!(queue.dropped(), 1);
        let first = recv_message(&queue).unwrap().unwrap();
        assert_eq!(first.parameter_sets().count(), 2);
        assert!(matches!(
            queue.recv_timeout(Duration::from_millis(1)).unwrap(),
            AuEvent::Dropped { count: 1 }
        ));
        assert!(!recv_message(&queue).unwrap().unwrap().keyframe);
    }

    #[test]
    fn au_queue_fresh_keyframe_evicts_oldest_non_keyframe_only() {
        let queue = AuQueue::new(4);
        for _ in 0..4 {
            queue.push_au(test_au(false), Instant::now());
        }
        queue.push_au(test_au(true), Instant::now());
        assert_eq!(queue.dropped(), 1);
        assert!(matches!(
            queue.recv_timeout(Duration::from_millis(1)).unwrap(),
            AuEvent::Dropped { count: 1 }
        ));
        for _ in 0..3 {
            assert!(!recv_message(&queue).unwrap().unwrap().keyframe);
        }
        assert!(recv_message(&queue).unwrap().unwrap().keyframe);
    }

    #[test]
    fn au_queue_protected_only_full_queue_clears_back_to_next_keyframe() {
        let queue = AuQueue::new(1);
        queue.push_au(test_au(true), Instant::now());
        queue.push_au(test_au(true), Instant::now());
        assert_eq!(queue.dropped(), 1);
        assert!(matches!(
            queue.recv_timeout(Duration::from_millis(1)).unwrap(),
            AuEvent::Dropped { count: 1 }
        ));
        assert!(recv_message(&queue).unwrap().unwrap().keyframe);
    }

    #[test]
    fn au_queue_full_of_protected_frames_drops_incoming_non_keyframe() {
        let queue = AuQueue::new(1);
        queue.push_au(test_au(true), Instant::now());
        queue.push_au(test_au(false), Instant::now());
        assert_eq!(queue.dropped(), 1);
        assert!(recv_message(&queue).unwrap().unwrap().keyframe);
        assert!(matches!(
            queue.recv_timeout(Duration::from_millis(1)).unwrap(),
            AuEvent::Dropped { count: 1 }
        ));
    }

    #[test]
    fn formats_rfc3339_utc_timestamps() {
        assert_eq!(format_unix_utc(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_unix_utc(1_700_000_000.5), "2023-11-14T22:13:20.500Z");
        assert_eq!(format_unix_utc(1_709_164_800.0), "2024-02-29T00:00:00.000Z");
        assert_eq!(format_unix_utc(-1.0), "1970-01-01T00:00:00.000Z");
    }
}
