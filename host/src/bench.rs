//! Device-free encoder latency benchmark.
//!
//! Feeds a synthetic rawvideo stream (default 1920x1200@60, 12 Mbps) through
//! each FFmpeg encoder variant and measures per-frame latency from the start of
//! the encoder stdin write until the corresponding Annex B access unit is read
//! from FFmpeg stdout. It needs no Hyprland, ADB, or tablet.

use crate::annexb::{parse_access_units, AccessUnit};
use crate::encoder::{
    spawn_mpegts_stream_encoder_tuned, EncodeConfig, EncoderKind, EncoderTuning, InputMode,
};
use crate::mpegts::MpegTsReader;
use anyhow::{bail, Context, Result};
use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::process::Child;
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct BenchOptions {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u64,
    pub gop_seconds: u32,
    pub frames: usize,
    pub warmup_frames: usize,
    pub paced: bool,
    pub ffmpeg_bin: String,
    pub vaapi_device: String,
}

#[derive(Debug, Clone)]
pub struct BenchVariant {
    pub name: String,
    pub encoder: EncoderKind,
    pub x264_preset: String,
    pub vaapi_async_depth: Option<u32>,
    pub vaapi_low_power: bool,
}

impl BenchVariant {
    pub fn vaapi(name: &str, async_depth: Option<u32>, low_power: bool) -> Self {
        Self {
            name: name.to_string(),
            encoder: EncoderKind::Vaapi,
            x264_preset: "superfast".to_string(),
            vaapi_async_depth: async_depth,
            vaapi_low_power: low_power,
        }
    }

    pub fn x264(name: &str, preset: &str) -> Self {
        Self {
            name: name.to_string(),
            encoder: EncoderKind::X264,
            x264_preset: preset.to_string(),
            vaapi_async_depth: None,
            vaapi_low_power: false,
        }
    }
}

#[derive(Debug)]
pub struct BenchReport {
    pub variant: String,
    pub frames: usize,
    pub avg_ms: f64,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p90_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub stdin_write_avg_ms: f64,
    pub stdin_write_max_ms: f64,
    pub avg_frame_bytes: usize,
    pub max_frame_bytes: usize,
    pub wall_s: f64,
    pub feed_fps: f64,
    pub cpu_pct: f64,
}

impl BenchReport {
    pub fn log_line(&self) -> String {
        format!(
            "latency-bench: variant={} frames={} avg_ms={:.2} min_ms={:.2} p50_ms={:.2} p90_ms={:.2} p95_ms={:.2} p99_ms={:.2} max_ms={:.2} stdin_write_avg_ms={:.2} stdin_write_max_ms={:.2} avg_frame_bytes={} max_frame_bytes={} wall_s={:.2} feed_fps={:.1} cpu_pct={:.1}",
            self.variant,
            self.frames,
            self.avg_ms,
            self.min_ms,
            self.p50_ms,
            self.p90_ms,
            self.p95_ms,
            self.p99_ms,
            self.max_ms,
            self.stdin_write_avg_ms,
            self.stdin_write_max_ms,
            self.avg_frame_bytes,
            self.max_frame_bytes,
            self.wall_s,
            self.feed_fps,
            self.cpu_pct,
        )
    }
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    fn terminate(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn synthetic_frame(width: u32, height: u32) -> Vec<u8> {
    let stride = width as usize * 4;
    let mut data = vec![0u8; stride * height as usize];
    let w = width.max(1);
    let h = height.max(1);
    for y in 0..height as usize {
        let row = &mut data[y * stride..(y + 1) * stride];
        let gy = ((y as u32 * 255) / h) as u8;
        for x in 0..width as usize {
            let offset = x * 4;
            let gx = ((x as u32 * 255) / w) as u8;
            row[offset] = gx; // B
            row[offset + 1] = gy; // G
            row[offset + 2] = (((x as u32 / 4 + y as u32 / 4) * 7) & 0xff) as u8; // R
            row[offset + 3] = 0;
        }
    }
    data
}

fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (pct / 100.0) * (sorted.len().saturating_sub(1)) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        sorted[lo] + (sorted[hi] - sorted[lo]) * (rank - lo as f64)
    }
}

fn proc_cpu_state(pid: u32) -> Option<(u64, u64, char)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = text.rfind(')')?;
    let rest: Vec<&str> = text[close + 1..].split_whitespace().collect();
    // rest[0] is field 3 (state); field 14 (utime) is rest[11], field 15 (stime) is rest[12].
    let state = rest.first()?.chars().next()?;
    let utime: u64 = rest.get(11)?.parse().ok()?;
    let stime: u64 = rest.get(12)?.parse().ok()?;
    Some((utime, stime, state))
}

fn process_cpu_ticks(pid: u32) -> Option<u64> {
    let (utime, stime, _) = proc_cpu_state(pid)?;
    Some(utime + stime)
}

fn wait_with_timeout(
    guard: &mut ChildGuard,
    timeout: Duration,
) -> Result<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = guard.child.try_wait().context("failed to poll encoder")? {
            guard.reaped = true;
            return Ok(status);
        }
        if Instant::now() >= deadline {
            guard.terminate();
            bail!("encoder did not exit within {:.1}s", timeout.as_secs_f64());
        }
        thread::sleep(Duration::from_millis(5));
    }
}

struct BenchCollector {
    wait_queue: VecDeque<Instant>,
    write_queue: VecDeque<f64>,
    au_index: usize,
    warmup: usize,
    latencies: Vec<f64>,
    write_samples: Vec<f64>,
    frame_bytes_sum: u64,
    max_frame_bytes: usize,
    read_error: Option<String>,
    terminal: bool,
}

impl BenchCollector {
    fn new(warmup: usize, frames: usize) -> Self {
        Self {
            wait_queue: VecDeque::new(),
            write_queue: VecDeque::new(),
            au_index: 0,
            warmup,
            latencies: Vec::with_capacity(frames),
            write_samples: Vec::with_capacity(frames),
            frame_bytes_sum: 0,
            max_frame_bytes: 0,
            read_error: None,
            terminal: false,
        }
    }

    fn drain(&mut self, message: std::io::Result<Option<AccessUnit>>, read_at: Instant) {
        match message {
            Ok(Some(au)) => {
                let write_at = self.wait_queue.pop_front().unwrap_or_else(Instant::now);
                let write_ms = self.write_queue.pop_front().unwrap_or(0.0);
                let au_bytes: usize = au.nals.iter().map(|nal| nal.len() + 4).sum();
                self.frame_bytes_sum += au_bytes as u64;
                self.max_frame_bytes = self.max_frame_bytes.max(au_bytes);
                if self.au_index >= self.warmup {
                    self.latencies
                        .push(read_at.saturating_duration_since(write_at).as_secs_f64() * 1000.0);
                    self.write_samples.push(write_ms);
                }
                self.au_index += 1;
            }
            Ok(None) => {
                self.terminal = true;
            }
            Err(error) => {
                self.read_error = Some(error.to_string());
                self.terminal = true;
            }
        }
    }
}

pub fn run_variant(options: &BenchOptions, variant: &BenchVariant) -> Result<BenchReport> {
    let input = InputMode::RawVideo {
        width: options.width,
        height: options.height,
        fps: options.fps,
        pix_fmt: "bgr0".to_string(),
    };
    let config = EncodeConfig {
        width: options.width,
        height: options.height,
        fps: options.fps,
        bitrate_bps: options.bitrate_bps,
        encoder: variant.encoder,
        input,
        gop_seconds: options.gop_seconds,
        vaapi_device: options.vaapi_device.clone(),
        ffmpeg_bin: options.ffmpeg_bin.clone(),
        limit_seconds: None,
        realtime: false,
    };
    let tuning = EncoderTuning {
        vaapi_async_depth: variant.vaapi_async_depth,
        vaapi_low_power: variant.vaapi_low_power,
        x264_preset: variant.x264_preset.clone(),
    };
    let spawn_at = Instant::now();
    let child = spawn_mpegts_stream_encoder_tuned(&config, &tuning)
        .with_context(|| format!("failed to start encoder variant {}", variant.name))?;
    let pid = child.id();
    let mut guard = ChildGuard::new(child);
    let mut stdin = guard
        .child
        .stdin
        .take()
        .context("rawvideo encoder stdin was not piped")?;
    let stdout = guard
        .child
        .stdout
        .take()
        .context("encoder stdout was not piped")?;

    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut reader = MpegTsReader::new(stdout);
        loop {
            match reader.next_frame() {
                Ok(Some(payload)) => {
                    let read_at = Instant::now();
                    match parse_access_units(&payload) {
                        Ok(units) => {
                            for au in units {
                                if tx.send((Ok(Some(au)), read_at)).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(error) => {
                            let _ = tx.send((Err(error), read_at));
                            break;
                        }
                    }
                }
                Ok(None) => {
                    let _ = tx.send((Ok(None), Instant::now()));
                    break;
                }
                Err(error) => {
                    let _ = tx.send((Err(error), Instant::now()));
                    break;
                }
            }
        }
    });

    let total_frames = options.warmup_frames + options.frames;
    if total_frames == 0 {
        guard.terminate();
        let _ = reader.join();
        bail!("benchmark frames must be greater than zero");
    }
    let frame_period = Duration::from_secs_f64(1.0 / options.fps.max(1) as f64);
    let mut frame = synthetic_frame(options.width, options.height);
    let rotate_bytes = (32 * 4) % frame.len().max(1);
    let frame_bytes = frame.len();
    let mut collector = BenchCollector::new(options.warmup_frames, options.frames);
    let feed_start = Instant::now();
    let mut write_error: Option<String> = None;

    for index in 0..total_frames {
        if index > 0 && rotate_bytes > 0 {
            frame.rotate_left(rotate_bytes);
        }
        if options.paced {
            let target = feed_start + frame_period.mul_f64(index as f64);
            let now = Instant::now();
            if target > now {
                thread::sleep(target - now);
            }
        }
        let write_at = Instant::now();
        collector.wait_queue.push_back(write_at);
        if let Err(error) = stdin.write_all(&frame[..frame_bytes]) {
            collector.write_queue.pop_back();
            collector.wait_queue.pop_back();
            write_error = Some(error.to_string());
            break;
        }
        let write_ms = write_at.elapsed().as_secs_f64() * 1000.0;
        collector.write_queue.push_back(write_ms);

        loop {
            match rx.try_recv() {
                Ok((message, read_at)) => collector.drain(message, read_at),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    collector.terminal = true;
                    break;
                }
            }
        }
        if collector.terminal {
            break;
        }
    }
    let feed_elapsed = feed_start.elapsed().as_secs_f64().max(1e-9);
    let written_frames = collector.au_index + collector.wait_queue.len();
    drop(stdin);

    if let Some(error) = write_error {
        guard.terminate();
        let _ = reader.join();
        bail!("failed writing raw frames to encoder: {error}");
    }

    let drain_deadline = Instant::now() + Duration::from_secs(5);
    while !collector.wait_queue.is_empty() && !collector.terminal {
        let remaining = drain_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            guard.terminate();
            let _ = reader.join();
            bail!(
                "timed out waiting for {} encoder access unit(s)",
                collector.wait_queue.len()
            );
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok((message, read_at)) => collector.drain(message, read_at),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                collector.terminal = true;
            }
        }
    }

    // Wait for the encoder to close stdout and exit so its final CPU time and
    // any trailing access units are visible.
    let reader_deadline = Instant::now() + Duration::from_secs(5);
    while !reader.is_finished() && Instant::now() < reader_deadline {
        thread::sleep(Duration::from_millis(5));
    }
    if !reader.is_finished() {
        guard.terminate();
    }
    let _ = reader.join();
    while let Ok((message, read_at)) = rx.try_recv() {
        collector.drain(message, read_at);
    }

    let cpu_deadline = Instant::now() + Duration::from_secs(2);
    let mut cpu_ticks = None;
    while let Some((utime, stime, state)) = proc_cpu_state(pid) {
        cpu_ticks = Some(utime + stime);
        if state == 'Z' || state == 'X' || Instant::now() >= cpu_deadline {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if cpu_ticks.is_none() {
        cpu_ticks = process_cpu_ticks(pid);
    }

    let status = wait_with_timeout(&mut guard, Duration::from_secs(5))?;
    if let Some(error) = collector.read_error {
        bail!("reading encoder access units failed: {error}");
    }
    if !status.success() {
        bail!("encoder exited with {status}");
    }
    if !collector.wait_queue.is_empty() || collector.au_index != total_frames {
        bail!(
            "encoder produced {} access unit(s), expected {}",
            collector.au_index,
            total_frames
        );
    }
    if collector.latencies.is_empty() {
        bail!("no latency samples collected (frames={})", options.frames);
    }
    let latencies = collector.latencies;
    let write_samples = collector.write_samples;
    let frame_bytes_sum = collector.frame_bytes_sum;
    let max_frame_bytes = collector.max_frame_bytes;

    let wall_s = spawn_at.elapsed().as_secs_f64().max(1e-9);
    let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let clk_tck = if clk_tck > 0 { clk_tck as f64 } else { 100.0 };
    let cpu_pct = cpu_ticks.unwrap_or(0) as f64 / clk_tck / wall_s * 100.0;
    let stdin_write_avg_ms = write_samples.iter().sum::<f64>() / write_samples.len().max(1) as f64;
    let stdin_write_max_ms = write_samples.iter().copied().fold(0.0_f64, f64::max);
    let average = latencies.iter().sum::<f64>() / latencies.len() as f64;
    let min = latencies.iter().copied().fold(f64::INFINITY, f64::min);
    let max = latencies.iter().copied().fold(0.0_f64, f64::max);
    let mut sorted = latencies.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    Ok(BenchReport {
        variant: variant.name.clone(),
        frames: sorted.len(),
        avg_ms: average,
        min_ms: min,
        p50_ms: percentile(&sorted, 50.0),
        p90_ms: percentile(&sorted, 90.0),
        p95_ms: percentile(&sorted, 95.0),
        p99_ms: percentile(&sorted, 99.0),
        max_ms: max,
        stdin_write_avg_ms,
        stdin_write_max_ms,
        avg_frame_bytes: (frame_bytes_sum as usize) / total_frames.max(1),
        max_frame_bytes,
        wall_s,
        feed_fps: written_frames as f64 / feed_elapsed,
        cpu_pct,
    })
}

/// Write a summary of all variants to stderr and return nonzero if any failed.
pub fn run_variants(options: &BenchOptions, variants: &[BenchVariant]) -> Result<Vec<BenchReport>> {
    if options.frames == 0 {
        bail!("frames must be greater than zero");
    }
    let mut reports = Vec::new();
    let mut failures = Vec::new();
    for variant in variants {
        eprintln!(
            "latency-bench: starting variant={} encoder={} x264_preset={} async_depth={} low_power={} size={}x{}@{} bitrate={} gop={} frames={}+{} warmup paced={}",
            variant.name,
            variant.encoder.as_str(),
            variant.x264_preset,
            variant
                .vaapi_async_depth
                .map(|depth| depth.to_string())
                .unwrap_or_else(|| "default".to_string()),
            variant.vaapi_low_power,
            options.width,
            options.height,
            options.fps,
            options.bitrate_bps,
            options.gop_seconds,
            options.frames,
            options.warmup_frames,
            options.paced,
        );
        match run_variant(options, variant) {
            Ok(report) => {
                eprintln!("{}", report.log_line());
                reports.push(report);
            }
            Err(error) => {
                eprintln!("latency-bench: variant={} failed: {error:#}", variant.name);
                failures.push(format!("{}: {error:#}", variant.name));
            }
        }
    }
    if reports.is_empty() && !failures.is_empty() {
        bail!("all benchmark variants failed: {}", failures.join("; "));
    }
    if !failures.is_empty() {
        eprintln!(
            "latency-bench: {} variant(s) failed: {}",
            failures.len(),
            failures.join("; ")
        );
    }
    Ok(reports)
}

/// Parse/write helper for optional CSV output of a report (not required).
pub fn write_reports_csv(path: &Path, reports: &[BenchReport]) -> Result<()> {
    let mut out = String::from(
        "variant,frames,avg_ms,min_ms,p50_ms,p90_ms,p95_ms,p99_ms,max_ms,stdin_write_avg_ms,stdin_write_max_ms,avg_frame_bytes,max_frame_bytes,wall_s,feed_fps,cpu_pct\n",
    );
    for report in reports {
        out.push_str(&format!(
            "{},{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},{:.3},{:.1},{:.1}\n",
            report.variant,
            report.frames,
            report.avg_ms,
            report.min_ms,
            report.p50_ms,
            report.p90_ms,
            report.p95_ms,
            report.p99_ms,
            report.max_ms,
            report.stdin_write_avg_ms,
            report.stdin_write_max_ms,
            report.avg_frame_bytes,
            report.max_frame_bytes,
            report.wall_s,
            report.feed_fps,
            report.cpu_pct,
        ));
    }
    std::fs::write(path, out).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}
