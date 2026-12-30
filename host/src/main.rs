use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use vt_host::adb;
use vt_host::bench::{self, BenchOptions, BenchVariant};
use vt_host::capture::{self, CaptureStats, CaptureTarget, LatestFrame};
use vt_host::encoder::{
    record_to_file, spawn_raw_encoder_to_file, EncodeConfig, EncoderKind, InputMode,
};
use vt_host::hyprland::{self, Hyprland};
use vt_host::input::{
    ForceNoInput, InputConfig, InputGeometry, InputHost, InputSink, InputSwitch, PalmRejection,
};
use vt_host::mode::{self, ModePolicy, ResolutionMode, SelectedMode};
use vt_host::protocol::{random_hex, DeviceInfo};
use vt_host::server::{
    self, ServerConfig, SessionController, SessionPlan, DEFAULT_STATS_INTERVAL_SECS,
};
use vt_host::signals;
use vt_host::state::{self, HostLifecycle, HostLock, HostState, SessionMetrics, STATE_VERSION};

#[derive(Debug, Parser)]
#[command(
    name = "vt-host",
    version,
    about = "Virtual Tablet host (M5: keyboard, gestures, and touch/stylus input over the existing video stream)"
)]
struct Cli {
    /// ADB executable to use
    #[arg(long, global = true, default_value = "adb")]
    adb: String,

    /// hyprctl executable to use (also honours VT_HYPRCTL; useful for fake-tool safety tests)
    #[arg(long, global = true)]
    hyprctl: Option<String>,

    /// Override only the state/lock directory (default: $XDG_RUNTIME_DIR/virtualtablet)
    #[arg(long, global = true)]
    runtime_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create a virtual output, capture it and stream to the Android app
    Start(StartArgs),
    /// Show the running host session recorded in the runtime state file
    Status,
    /// Stop a running host and clean up its output/tunnel/state
    Stop,
    /// Encode a test pattern or live Hyprland capture to a raw Annex B .h264 file
    Record(RecordArgs),
    /// Capture N frames from an existing Hyprland output as PPM images (no tablet)
    Capture(CaptureArgs),
    /// Device-free encoder latency benchmark (no Hyprland, ADB, or tablet)
    LatencyBench(LatencyBenchArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SourceKind {
    Hyprland,
    TestPattern,
}

impl SourceKind {
    fn as_str(self) -> &'static str {
        match self {
            SourceKind::Hyprland => "hyprland",
            SourceKind::TestPattern => "test-pattern",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CursorMode {
    On,
    Off,
}

impl CursorMode {
    fn enabled(self) -> bool {
        matches!(self, CursorMode::On)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ModeChoice {
    Auto,
    Native,
    Fixed,
}

impl ModeChoice {
    fn into_resolution_mode(self) -> ResolutionMode {
        match self {
            ModeChoice::Auto => ResolutionMode::Auto,
            ModeChoice::Native => ResolutionMode::Native,
            ModeChoice::Fixed => ResolutionMode::Fixed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum InputChoice {
    Auto,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum InputSinkChoice {
    Auto,
    Fake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum PalmRejectionChoice {
    Pen,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ForceNoInputChoice {
    Touch,
    Pen,
    Keyboard,
    All,
}

impl ForceNoInputChoice {
    fn into_force(self) -> ForceNoInput {
        match self {
            ForceNoInputChoice::Touch => ForceNoInput::Touch,
            ForceNoInputChoice::Pen => ForceNoInput::Pen,
            ForceNoInputChoice::Keyboard => ForceNoInput::Keyboard,
            ForceNoInputChoice::All => ForceNoInput::All,
        }
    }
}

#[derive(Debug, Clone, Args)]
struct VideoArgs {
    #[arg(long, default_value_t = 1920)]
    width: u32,
    #[arg(long, default_value_t = 1200)]
    height: u32,
    #[arg(long, default_value_t = 60)]
    fps: u32,
    /// Target bitrate in bits/s; accepts k/M suffixes (e.g. 12M, 8000k)
    #[arg(long, default_value = "12M", value_parser = parse_bitrate)]
    bitrate: u64,
    /// H.264 encoder backend
    #[arg(long, value_enum, default_value_t = EncoderKind::Vaapi)]
    encoder: EncoderKind,
    /// FFmpeg lavfi test-pattern source name (used with --source test-pattern and record)
    #[arg(long, default_value = "testsrc2")]
    pattern: String,
    /// Keyframe interval in seconds
    #[arg(long, default_value_t = 1)]
    gop_seconds: u32,
    /// VAAPI render node
    #[arg(long, default_value = "/dev/dri/renderD128")]
    vaapi_device: String,
    /// FFmpeg executable
    #[arg(long = "ffmpeg", default_value = "ffmpeg")]
    ffmpeg_bin: String,
}

impl VideoArgs {
    fn validate(&self) -> Result<()> {
        if !(64..=7680).contains(&self.width) || !(64..=4320).contains(&self.height) {
            bail!(
                "unsupported size {}x{} (allowed: width 64..7680, height 64..4320)",
                self.width,
                self.height
            );
        }
        if !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            bail!(
                "width and height must be even for H.264 4:2:0 (got {}x{})",
                self.width,
                self.height
            );
        }
        if !(1..=120).contains(&self.fps) {
            bail!("fps must be between 1 and 120 (got {})", self.fps);
        }
        if !(100_000..=200_000_000).contains(&self.bitrate) {
            bail!(
                "bitrate must be between 100000 and 200000000 bits/s (got {})",
                self.bitrate
            );
        }
        if !(1..=10).contains(&self.gop_seconds) {
            bail!(
                "gop-seconds must be between 1 and 10 (got {})",
                self.gop_seconds
            );
        }
        if self.pattern.is_empty()
            || !self
                .pattern
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            bail!(
                "pattern must be a plain lavfi source name (letters, digits, _ or -); got `{}`",
                self.pattern
            );
        }
        Ok(())
    }

    fn to_encode_config(&self, realtime: bool, limit_seconds: Option<u32>) -> EncodeConfig {
        EncodeConfig {
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate_bps: self.bitrate,
            encoder: self.encoder,
            input: InputMode::TestPattern {
                pattern: self.pattern.clone(),
            },
            gop_seconds: self.gop_seconds,
            vaapi_device: self.vaapi_device.clone(),
            ffmpeg_bin: self.ffmpeg_bin.clone(),
            limit_seconds,
            realtime,
        }
    }

    fn to_raw_encode_config(&self, realtime: bool, limit_seconds: Option<u32>) -> EncodeConfig {
        EncodeConfig {
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate_bps: self.bitrate,
            encoder: self.encoder,
            input: InputMode::RawVideo {
                width: self.width,
                height: self.height,
                fps: self.fps,
                pix_fmt: "bgr0".to_string(),
            },
            gop_seconds: self.gop_seconds,
            vaapi_device: self.vaapi_device.clone(),
            ffmpeg_bin: self.ffmpeg_bin.clone(),
            limit_seconds,
            realtime,
        }
    }

    fn encode_config_for_mode(
        &self,
        selected: &SelectedMode,
        live: bool,
        realtime: bool,
        limit_seconds: Option<u32>,
    ) -> EncodeConfig {
        let mut video = self.clone();
        video.width = selected.width;
        video.height = selected.height;
        video.fps = selected.fps;
        if live {
            video.to_raw_encode_config(realtime, limit_seconds)
        } else {
            video.to_encode_config(realtime, limit_seconds)
        }
    }
}

#[derive(Debug, Args)]
struct StartArgs {
    #[command(flatten)]
    video: VideoArgs,

    /// Video source: real Hyprland headless output capture or synthetic test pattern
    #[arg(long, value_enum, default_value_t = SourceKind::Hyprland)]
    source: SourceKind,

    /// Local TCP port; 0 picks a free port
    #[arg(long, default_value_t = 0)]
    port: u16,

    /// ADB serial to target when several devices are connected
    #[arg(long)]
    device: Option<String>,

    /// Do not use ADB: still create/configure/capture live output and listen on localhost
    #[arg(long)]
    no_adb: bool,

    /// Set up the ADB tunnel but do not launch the tablet app; print the command instead
    #[arg(long)]
    no_launch: bool,

    /// Exit after the first authenticated tablet session ends
    #[arg(long)]
    once: bool,

    /// Limit each session to this many seconds (useful for tests)
    #[arg(long)]
    seconds: Option<u32>,

    /// Resolution mode: auto (tablet native or 1920x1200@60 fallback),
    /// native (require tablet physical mode) or fixed (--width/--height/--fps)
    #[arg(long, value_enum, default_value_t = ModeChoice::Auto)]
    mode: ModeChoice,

    /// Desired refresh rate for auto/native selection
    #[arg(long, default_value_t = mode::DEFAULT_TARGET_FPS)]
    target_fps: u32,

    /// Cap auto/native width without changing fixed mode
    #[arg(long)]
    max_width: Option<u32>,

    /// Cap auto/native height without changing fixed mode
    #[arg(long)]
    max_height: Option<u32>,

    /// Periodic stats/log interval in seconds (integer 1..=3600, default 5)
    #[arg(long, default_value_t = DEFAULT_STATS_INTERVAL_SECS, value_name = "SECONDS")]
    stats_interval: u32,

    /// Write JSON-lines stats (interval records plus final summary) to this path
    /// (opened/truncated 0600 once per host run; never contains the auth token)
    #[arg(long, value_name = "PATH")]
    stats_file: Option<PathBuf>,

    /// Input backend mode: auto probes real backends; off disables all input
    #[arg(long, value_enum, default_value_t = InputChoice::Auto)]
    input: InputChoice,

    /// Input sink: auto uses real backends; fake logs deterministic actions only
    #[arg(long, value_enum, default_value_t = InputSinkChoice::Auto)]
    input_sink: InputSinkChoice,

    /// Required with --input-sink fake: JSONL action log path (created 0600)
    #[arg(long, value_name = "PATH")]
    input_log: Option<PathBuf>,

    /// Host palm rejection policy: pen-priority or off
    #[arg(long, value_enum, default_value_t = PalmRejectionChoice::Pen)]
    palm_rejection: PalmRejectionChoice,

    /// Settling guard after pen up/cancel in milliseconds (0..=2000)
    #[arg(long, default_value_t = 150)]
    palm_guard_ms: u32,

    /// Two-finger scroll deadzone/threshold in logical pixels (0..=10000)
    #[arg(long, default_value_t = 4, value_name = "PX")]
    scroll_threshold_px: u32,

    /// Deterministic test override: force touch, pen, keyboard, or all input
    /// backends unavailable (distinct from --input off; video still streams)
    #[arg(long, value_enum, value_name = "touch|pen|keyboard|all")]
    force_no_input: Option<ForceNoInputChoice>,

    /// Stable Hyprland output name for the virtual display (letters, digits,
    /// _ or -; never a protected physical output such as DP-2)
    #[arg(long, default_value = "vt-tablet", value_name = "NAME")]
    name: String,

    /// Hyprland output fractional scale for the virtual display (1.0..=3.0);
    /// enlarges desktop content without changing the captured stream size.
    /// Omit to reuse the saved scale (default 1.0).
    #[arg(long, value_name = "SCALE")]
    scale: Option<f64>,

    /// Hyprland output position: auto or XxY (e.g. 1920x0); omit to reuse
    /// the saved position (default auto)
    #[arg(long, value_name = "POSITION")]
    position: Option<String>,

    /// Show the stats overlay in the tablet app (hidden by default)
    #[arg(long)]
    show_stats: bool,

    /// Enable extra per-frame/per-NAL tracing on stderr (logs stay concise by default)
    #[arg(long)]
    verbose: bool,

    /// Skip captured frames identical to the last published frame (default true).
    /// Pass --skip-unchanged=false to publish every captured frame.
    #[arg(
        long,
        default_value_t = true,
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true
    )]
    skip_unchanged: bool,
}

#[derive(Debug, Args)]
struct RecordArgs {
    #[command(flatten)]
    video: VideoArgs,

    /// Source: synthetic test pattern (default, no Hyprland needed) or real Hyprland capture
    #[arg(long, value_enum, default_value_t = SourceKind::TestPattern)]
    source: SourceKind,

    /// Attach to an existing Hyprland output (never removed by record)
    #[arg(long)]
    output: Option<String>,

    /// Cursor overlay in live capture frames
    #[arg(long, value_enum, default_value_t = CursorMode::On)]
    cursor: CursorMode,

    /// Disable cursor overlay (alias for --cursor off)
    #[arg(long)]
    no_cursor: bool,

    /// Output Annex B H.264 file
    #[arg(long)]
    out: PathBuf,

    /// Duration to encode in seconds
    #[arg(long, default_value_t = 5)]
    seconds: u32,

    /// Hyprland output fractional scale when creating a temporary output
    /// (1.0..=3.0); ignored with --output
    #[arg(long, default_value_t = 1.0, value_name = "SCALE")]
    scale: f64,
}

#[derive(Debug, Args)]
struct CaptureArgs {
    /// Existing Hyprland output name to capture (never removed)
    #[arg(long)]
    output: String,

    /// Number of frames to capture
    #[arg(long, default_value_t = 1)]
    frames: u32,

    /// Directory for frame-0000.ppm, frame-0001.ppm, ...
    #[arg(long)]
    out_dir: PathBuf,

    /// Cursor overlay in captured frames
    #[arg(long, value_enum, default_value_t = CursorMode::On)]
    cursor: CursorMode,

    /// Disable cursor overlay (alias for --cursor off)
    #[arg(long)]
    no_cursor: bool,

    /// Nominal frame rate recorded in capture target metadata
    #[arg(long, default_value_t = 60)]
    fps: u32,
}

fn is_valid_x264_preset(preset: &str) -> bool {
    matches!(
        preset,
        "ultrafast"
            | "superfast"
            | "veryfast"
            | "faster"
            | "fast"
            | "medium"
            | "slow"
            | "slower"
            | "veryslow"
            | "placebo"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BenchEncoderChoice {
    Both,
    Vaapi,
    X264,
}

#[derive(Debug, Clone, Args)]
struct LatencyBenchArgs {
    #[arg(long, default_value_t = 1920)]
    width: u32,
    #[arg(long, default_value_t = 1200)]
    height: u32,
    #[arg(long, default_value_t = 60)]
    fps: u32,
    /// Target bitrate in bits/s; accepts k/M suffixes (e.g. 12M, 8000k)
    #[arg(long, default_value = "12M", value_parser = parse_bitrate)]
    bitrate: u64,
    /// Keyframe interval in seconds
    #[arg(long, default_value_t = 1)]
    gop_seconds: u32,
    /// Encoder(s) to benchmark
    #[arg(long, value_enum, default_value_t = BenchEncoderChoice::Both)]
    encoder: BenchEncoderChoice,
    /// Number of measured frames per variant
    #[arg(long, default_value_t = 300)]
    frames: u32,
    /// Warmup frames excluded from the distribution
    #[arg(long, default_value_t = 30)]
    warmup: u32,
    /// Feed frames as fast as possible instead of pacing at --fps
    #[arg(long)]
    unpaced: bool,
    /// libx264 preset for x264 variants
    #[arg(long, default_value = "superfast")]
    x264_preset: String,
    /// VAAPI -async_depth (0 omits the option; default 1 matches the host)
    #[arg(long, default_value_t = 1)]
    async_depth: u32,
    /// Request h264_vaapi -low_power 1 (only some platforms support it)
    #[arg(long)]
    low_power: bool,
    /// Run the built-in comparison matrix (VAAPI async_depth/low_power + x264 presets)
    #[arg(long)]
    variants: bool,
    /// VAAPI render node
    #[arg(long, default_value = "/dev/dri/renderD128")]
    vaapi_device: String,
    /// FFmpeg executable
    #[arg(long = "ffmpeg", default_value = "ffmpeg")]
    ffmpeg_bin: String,
    /// Optionally write the summary table as CSV
    #[arg(long)]
    csv: Option<PathBuf>,
}

fn run_latency_bench(args: LatencyBenchArgs) -> Result<()> {
    if !(64..=7680).contains(&args.width) || !(64..=4320).contains(&args.height) {
        bail!(
            "unsupported size {}x{} (allowed: width 64..7680, height 64..4320)",
            args.width,
            args.height
        );
    }
    if !args.width.is_multiple_of(2) || !args.height.is_multiple_of(2) {
        bail!(
            "width and height must be even for H.264 4:2:0 (got {}x{})",
            args.width,
            args.height
        );
    }
    if !(1..=120).contains(&args.fps) {
        bail!("fps must be between 1 and 120 (got {})", args.fps);
    }
    if !(100_000..=200_000_000).contains(&args.bitrate) {
        bail!(
            "bitrate must be between 100000 and 200000000 bits/s (got {})",
            args.bitrate
        );
    }
    if !(1..=10).contains(&args.gop_seconds) {
        bail!(
            "gop-seconds must be between 1 and 10 (got {})",
            args.gop_seconds
        );
    }
    if args.frames == 0 || args.frames > 100_000 {
        bail!("frames must be between 1 and 100000 (got {})", args.frames);
    }
    if args.warmup > 100_000 {
        bail!("warmup must be at most 100000 (got {})", args.warmup);
    }
    if !is_valid_x264_preset(&args.x264_preset) {
        bail!(
            "x264-preset must be one of ultrafast, superfast, veryfast, faster, fast, medium, slow, slower, veryslow, placebo (got `{}`)",
            args.x264_preset
        );
    }
    let async_depth = if args.async_depth == 0 {
        None
    } else {
        Some(args.async_depth)
    };
    let vaapi_variant = |name: String, depth: Option<u32>, low_power: bool| BenchVariant {
        name,
        ..BenchVariant::vaapi("", depth, low_power)
    };
    let depth_name = |depth: Option<u32>| match depth {
        Some(depth) => format!("ad{depth}"),
        None => "default".to_string(),
    };
    let variants: Vec<BenchVariant> = if args.variants {
        let mut list = Vec::new();
        if matches!(
            args.encoder,
            BenchEncoderChoice::Both | BenchEncoderChoice::Vaapi
        ) {
            list.push(BenchVariant::vaapi("vaapi-ad1", Some(1), false));
            list.push(BenchVariant::vaapi("vaapi-ad2", Some(2), false));
            list.push(BenchVariant::vaapi("vaapi-default", None, false));
            list.push(BenchVariant::vaapi("vaapi-ad1-lowpower", Some(1), true));
        }
        if matches!(
            args.encoder,
            BenchEncoderChoice::Both | BenchEncoderChoice::X264
        ) {
            list.push(BenchVariant::x264("x264-superfast", "superfast"));
            list.push(BenchVariant::x264("x264-ultrafast", "ultrafast"));
        }
        list
    } else {
        match args.encoder {
            BenchEncoderChoice::Vaapi => vec![vaapi_variant(
                format!(
                    "vaapi-{}{}",
                    depth_name(async_depth),
                    if args.low_power { "-lowpower" } else { "" }
                ),
                async_depth,
                args.low_power,
            )],
            BenchEncoderChoice::X264 => {
                vec![BenchVariant::x264(
                    &format!("x264-{}", args.x264_preset),
                    &args.x264_preset,
                )]
            }
            BenchEncoderChoice::Both => vec![
                vaapi_variant(
                    format!(
                        "vaapi-{}{}",
                        depth_name(async_depth),
                        if args.low_power { "-lowpower" } else { "" }
                    ),
                    async_depth,
                    args.low_power,
                ),
                BenchVariant::x264(&format!("x264-{}", args.x264_preset), &args.x264_preset),
            ],
        }
    };
    let options = BenchOptions {
        width: args.width,
        height: args.height,
        fps: args.fps,
        bitrate_bps: args.bitrate,
        gop_seconds: args.gop_seconds,
        frames: args.frames as usize,
        warmup_frames: args.warmup as usize,
        paced: !args.unpaced,
        ffmpeg_bin: args.ffmpeg_bin,
        vaapi_device: args.vaapi_device,
    };
    let reports = bench::run_variants(&options, &variants)?;
    if let Some(path) = &args.csv {
        bench::write_reports_csv(path, &reports)?;
    }
    Ok(())
}

fn parse_bitrate(value: &str) -> std::result::Result<u64, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("bitrate is empty".to_string());
    }
    let (number, multiplier) = match value.as_bytes().last() {
        Some(b'k' | b'K') => (&value[..value.len() - 1], 1_000f64),
        Some(b'm' | b'M') => (&value[..value.len() - 1], 1_000_000f64),
        _ => (value, 1f64),
    };
    let parsed: f64 = number
        .parse()
        .map_err(|_| format!("invalid bitrate `{value}` (try 12M or 8000k)"))?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return Err(format!("bitrate must be positive (got `{value}`)"));
    }
    let bits = (parsed * multiplier).round();
    if bits > u64::MAX as f64 {
        return Err(format!("bitrate is too large: `{value}`"));
    }
    Ok(bits as u64)
}

fn main() {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => {
            if code != 0 {
                std::process::exit(code);
            }
        }
        Err(error) => {
            eprintln!("error: {error:#}");
            std::process::exit(1);
        }
    }
}

fn resolve_hyprctl(cli: &Cli) -> Hyprland {
    let bin = cli
        .hyprctl
        .clone()
        .or_else(|| std::env::var("VT_HYPRCTL").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "hyprctl".to_string());
    Hyprland::new(bin)
}

fn run(cli: Cli) -> Result<i32> {
    let hypr = resolve_hyprctl(&cli);
    let runtime_dir = state::resolve_runtime_dir(cli.runtime_dir.as_deref());
    match cli.command {
        Command::Start(args) => run_start(&cli.adb, &hypr, &runtime_dir, args).map(|_| 0),
        Command::Record(args) => run_record(&hypr, args).map(|_| 0),
        Command::Status => run_status(&runtime_dir),
        Command::Stop => run_stop(&cli.adb, &hypr, &runtime_dir),
        Command::Capture(args) => run_capture(&hypr, args).map(|_| 0),
        Command::LatencyBench(args) => run_latency_bench(args).map(|_| 0),
    }
}

fn run_record(hypr: &Hyprland, args: RecordArgs) -> Result<()> {
    args.video.validate()?;
    hyprland::validate_scale(args.scale)?;
    if args.seconds == 0 || args.seconds > 3600 {
        bail!("seconds must be between 1 and 3600 (got {})", args.seconds);
    }
    let cursor_enabled = !args.no_cursor && args.cursor.enabled();
    if args.source == SourceKind::Hyprland {
        return run_record_live(hypr, args, cursor_enabled);
    }
    if args.output.is_some() {
        bail!("--output only applies with --source hyprland");
    }
    let config = args.video.to_encode_config(false, Some(args.seconds));
    println!(
        "encoding {}x{}@{} {} ({}), {:.2} Mbps, {} s -> {}",
        config.width,
        config.height,
        config.fps,
        args.video.pattern,
        config.encoder.as_str(),
        config.bitrate_bps as f64 / 1_000_000.0,
        args.seconds,
        args.out.display()
    );
    record_to_file(&config, &args.out)?;
    let bytes = std::fs::metadata(&args.out)?.len();
    println!(
        "wrote {} ({:.2} MB)",
        args.out.display(),
        bytes as f64 / 1_000_000.0
    );
    println!(
        "inspect with: ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,profile,width,height -of default=nw=1 {}",
        args.out.display()
    );
    Ok(())
}

/// RAII guard for a temporary output created by `record --source hyprland`.
/// Attaching via `--output` never constructs this guard.
struct TempOutputGuard {
    hypr: Hyprland,
    name: String,
    armed: bool,
}

impl TempOutputGuard {
    fn new(hypr: &Hyprland, name: String) -> Self {
        Self {
            hypr: hypr.clone(),
            name,
            armed: true,
        }
    }
}

impl Drop for TempOutputGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        eprintln!("cleanup: removing output {}", self.name);
        if let Err(error) = self.hypr.remove_output(&self.name) {
            eprintln!(
                "warning: failed to remove temporary output {}: {error:#}",
                self.name
            );
        }
        eprintln!("cleanup complete");
    }
}

fn create_temp_output(
    hypr: &Hyprland,
    width: u32,
    height: u32,
    fps: u32,
    scale: f64,
) -> Result<(String, TempOutputGuard)> {
    hyprland::validate_scale(scale)?;
    let name = format!("vt-{}-{}", std::process::id(), random_hex(4));
    hyprland::validate_output_name(&name)?;
    let mode = hyprland::format_mode(width, height, fps);
    hypr.create_output(&name)?;
    eprintln!("output created: {name}");
    let guard = TempOutputGuard::new(hypr, name.clone());
    hypr.configure_output(&name, &mode, scale, hyprland::DEFAULT_POSITION)
        .with_context(|| format!("failed to configure temporary output {name}"))?;
    let monitor = hypr
        .wait_for_mode(&name, width, height, fps, Duration::from_secs(3))
        .with_context(|| format!("temporary output {name} did not reach mode {mode}"))?;
    eprintln!(
        "output configured: {} mode={} scale={} position={}",
        monitor.name,
        mode,
        hyprland::format_scale(scale),
        hyprland::DEFAULT_POSITION
    );
    Ok((name, guard))
}

fn wait_child_timeout(child: &mut Child, timeout: Duration) -> Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().context("failed to poll encoder child")? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let status = child.wait().context("failed to reap encoder child")?;
            bail!(
                "encoder did not exit within {:.1}s (killed: {status})",
                timeout.as_secs_f64()
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn run_record_live(hypr: &Hyprland, args: RecordArgs, cursor_enabled: bool) -> Result<()> {
    signals::install()?;
    let mut temp_guard: Option<TempOutputGuard> = None;
    let (output_name, width, height, fps) = if let Some(name) = args.output.clone() {
        hyprland::validate_monitor_name(&name)?;
        let monitor = hypr.find_monitor(&name)?;
        if args.video.width != monitor.width || args.video.height != monitor.height {
            bail!(
                "existing output `{name}` is {}x{}; pass --width {} --height {} or omit them",
                monitor.width,
                monitor.height,
                monitor.width,
                monitor.height
            );
        }
        eprintln!("record: attaching to existing output {name} (will not remove)");
        (name, monitor.width, monitor.height, args.video.fps)
    } else {
        let (name, guard) = create_temp_output(
            hypr,
            args.video.width,
            args.video.height,
            args.video.fps,
            args.scale,
        )?;
        temp_guard = Some(guard);
        (name, args.video.width, args.video.height, args.video.fps)
    };

    let mut config = args.video.to_raw_encode_config(true, None);
    config.width = width;
    config.height = height;
    config.fps = fps;
    config.input = InputMode::RawVideo {
        width,
        height,
        fps,
        pix_fmt: "bgr0".to_string(),
    };
    let target = CaptureTarget {
        output_name: output_name.clone(),
        width,
        height,
        fps,
        overlay_cursor: cursor_enabled,
    };
    eprintln!(
        "record: source=hyprland output={output_name} cursor={} seconds={} out={}",
        if cursor_enabled { "on" } else { "off" },
        args.seconds,
        args.out.display()
    );

    let mut child = spawn_raw_encoder_to_file(&config, &args.out)?;
    let encoder_pid = child.id();
    eprintln!("encoder: started pid={encoder_pid}");
    let mut stdin = match child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            eprintln!("encoder: stopped pid={encoder_pid} status=error (stdin not piped)");
            bail!("rawvideo encoder stdin was not piped");
        }
    };

    let capture_stop = Arc::new(AtomicBool::new(false));
    let sink = Arc::new(LatestFrame::new());
    let stats = Arc::new(CaptureStats::default());
    let mut capture = match capture::spawn_capture(
        target,
        sink.clone(),
        capture_stop.clone(),
        stats.clone(),
        false,
    ) {
        Ok(handle) => handle,
        Err(error) => {
            let _ = child.kill();
            let status = child.wait().ok();
            eprintln!(
                "encoder: stopped pid={encoder_pid} status={}",
                status
                    .map(|status| status.to_string())
                    .unwrap_or_else(|| "error".to_string())
            );
            return Err(error).context("failed to start live capture");
        }
    };
    let capture_status = capture.status();
    let stop = signals::stop_flag();
    let deadline = Instant::now() + Duration::from_secs(args.seconds as u64);
    let mut frames: u64 = 0;
    let mut record_error: Option<anyhow::Error> = None;

    while !stop.load(Ordering::Relaxed) {
        if let Some(error) = capture_status.error() {
            record_error = Some(anyhow!("{error}"));
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        let Some(frame) = sink.take_with_deadline(stop, Some(deadline)) else {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if let Some(error) = capture_status.error() {
                record_error = Some(anyhow!("{error}"));
            } else if sink.is_closed() && frames == 0 {
                record_error = Some(anyhow!("capture ended before producing a frame"));
            }
            break;
        };
        if let Err(error) = stdin.write_all(&frame.data) {
            if stop.load(Ordering::Relaxed) || error.kind() == std::io::ErrorKind::BrokenPipe {
                if !stop.load(Ordering::Relaxed) {
                    record_error = Some(anyhow!("encoder stdin closed: {error}"));
                }
                break;
            }
            record_error = Some(anyhow!("failed to write frame to encoder: {error}"));
            break;
        }
        sink.recycle(frame.data);
        frames += 1;
    }

    let interrupted = stop.load(Ordering::Relaxed);
    capture_stop.store(true, Ordering::SeqCst);
    capture.stop();
    sink.close();
    drop(stdin);

    let child_result = if record_error.is_some() || interrupted || frames == 0 {
        let _ = child.kill();
        child.wait().context("failed to reap encoder child")
    } else {
        wait_child_timeout(&mut child, Duration::from_secs(5))
    };
    let capture_result = capture.stop_and_join();
    match &child_result {
        Ok(status) => eprintln!("encoder: stopped pid={encoder_pid} status={status}"),
        Err(error) => eprintln!("encoder: stopped pid={encoder_pid} status=error ({error:#})"),
    }
    // Explicitly drop the temp output guard before returning (logs cleanup).
    if let Some(guard) = temp_guard.take() {
        drop(guard);
    }
    if let Err(error) = &capture_result {
        if record_error.is_none() && !interrupted {
            record_error = Some(anyhow!("capture failed: {error:#}"));
        }
    }
    if let Some(error) = record_error {
        return Err(error);
    }
    if interrupted {
        eprintln!("record: interrupted after {frames} frame(s); cleanup complete");
        return Ok(());
    }
    if frames == 0 {
        bail!(
            "capture produced no frames in {}s from output `{output_name}` (static/no-damage output?)",
            args.seconds
        );
    }
    match child_result {
        Ok(status) if status.success() => {}
        Ok(status) => bail!("encoder exited with {status} after {frames} frames"),
        Err(error) => return Err(error),
    }
    let metadata = fs::metadata(&args.out)
        .with_context(|| format!("encoder did not produce {}", args.out.display()))?;
    if metadata.len() == 0 {
        bail!("encoder produced an empty file: {}", args.out.display());
    }
    println!(
        "wrote {} ({} frames, {:.2} MB)",
        args.out.display(),
        frames,
        metadata.len() as f64 / 1_000_000.0
    );
    println!(
        "inspect with: ffprobe -v error -select_streams v:0 -count_frames -show_entries stream=codec_name,profile,width,height,pix_fmt,nb_read_frames,color_range,color_space -of default=nw=1 {}",
        args.out.display()
    );
    Ok(())
}

fn run_capture(hypr: &Hyprland, args: CaptureArgs) -> Result<()> {
    if args.frames == 0 || args.frames > 10_000 {
        bail!("frames must be between 1 and 10000 (got {})", args.frames);
    }
    if !(1..=240).contains(&args.fps) {
        bail!("fps must be between 1 and 240 (got {})", args.fps);
    }
    signals::install()?;
    let monitor = hypr.find_monitor(&args.output)?;
    let cursor_enabled = !args.no_cursor && args.cursor.enabled();
    let target = CaptureTarget {
        output_name: monitor.name.clone(),
        width: monitor.width,
        height: monitor.height,
        fps: args.fps,
        overlay_cursor: cursor_enabled,
    };
    eprintln!(
        "capture: output={} {}x{}@{} cursor={} frames={} out_dir={}",
        monitor.name,
        monitor.width,
        monitor.height,
        args.fps,
        if cursor_enabled { "on" } else { "off" },
        args.frames,
        args.out_dir.display()
    );
    let result =
        capture::capture_frames_to_dir(target, args.frames, &args.out_dir, signals::stop_flag());
    match result {
        Ok(paths) => {
            println!(
                "captured {} frame(s) to {}",
                paths.len(),
                args.out_dir.display()
            );
            Ok(())
        }
        Err(error) if signals::received_signal().is_some() => {
            eprintln!("capture: interrupted; stopping ({error:#})");
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Idle-time ADB link monitor. Restores only this host's exact `tcp:<port>`
/// reverse mapping (never removes other mappings or uses `--remove-all`) and
/// relaunches the app with the same port/token after a cable unplug/replug.
struct AdbLink {
    adb_bin: String,
    serial: String,
    port: u16,
    token: String,
    show_stats: bool,
    launch: bool,
    present: bool,
    needs_restore: bool,
    last_poll: Option<Instant>,
    last_attempt: Option<Instant>,
    restore_error_logged: bool,
}

impl AdbLink {
    fn new(
        adb_bin: &str,
        serial: String,
        port: u16,
        token: String,
        show_stats: bool,
        launch: bool,
    ) -> Self {
        Self {
            adb_bin: adb_bin.to_string(),
            serial,
            port,
            token,
            show_stats,
            launch,
            present: true,
            needs_restore: false,
            last_poll: None,
            last_attempt: None,
            restore_error_logged: false,
        }
    }

    fn log_restore_error(&mut self, message: String) {
        if !self.restore_error_logged {
            eprintln!("{message}");
            self.restore_error_logged = true;
        }
    }

    fn poll(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last_poll {
            if now.duration_since(last) < Duration::from_secs(1) {
                return;
            }
        }
        self.last_poll = Some(now);

        let ready = match adb::list_devices(&self.adb_bin) {
            Ok(devices) => devices
                .iter()
                .any(|device| device.serial == self.serial && device.state == "device"),
            Err(error) => {
                if self.present {
                    eprintln!("device lost: {} (adb unavailable: {error:#})", self.serial);
                    self.present = false;
                    self.needs_restore = true;
                    self.restore_error_logged = false;
                }
                return;
            }
        };

        if self.present && !ready {
            eprintln!("device lost: {}", self.serial);
            self.present = false;
            self.needs_restore = true;
            self.restore_error_logged = false;
        } else if !self.present && ready {
            eprintln!("device returned: {}", self.serial);
            self.present = true;
            self.needs_restore = true;
            self.last_attempt = None;
            self.restore_error_logged = false;
        }

        if !self.present || !self.needs_restore {
            return;
        }
        if let Some(last) = self.last_attempt {
            if now.duration_since(last) < Duration::from_secs(1) {
                return;
            }
        }
        self.last_attempt = Some(now);

        let mapping = format!("tcp:{}", self.port);
        match adb::list_reverse(&self.adb_bin, &self.serial) {
            Ok(remotes) => {
                if !remotes.contains(&mapping) {
                    if let Err(error) = adb::add_reverse(&self.adb_bin, &self.serial, self.port) {
                        self.log_restore_error(format!(
                            "tunnel restore failed: tcp:{} serial={} error={error:#}",
                            self.port, self.serial
                        ));
                        return;
                    }
                }
                eprintln!("tunnel restored: tcp:{} serial={}", self.port, self.serial);
            }
            Err(error) => {
                self.log_restore_error(format!(
                    "tunnel restore failed: tcp:{} serial={} error={error:#}",
                    self.port, self.serial
                ));
                return;
            }
        }

        if self.launch {
            match adb::launch_app(
                &self.adb_bin,
                &self.serial,
                self.port,
                &self.token,
                self.show_stats,
            ) {
                Ok(()) => eprintln!(
                    "app relaunched: {} serial={} tcp:{}",
                    adb::APP_COMPONENT,
                    self.serial,
                    self.port
                ),
                Err(error) => {
                    eprintln!(
                        "app relaunch failed: serial={} error={error:#}",
                        self.serial
                    );
                }
            }
        }
        self.restore_error_logged = false;
        self.needs_restore = false;
    }
}

struct HostSessionController<'a> {
    lifecycle: &'a mut HostLifecycle,
    policy: ModePolicy,
    live: bool,
    adb_link: Option<AdbLink>,
}

impl SessionController for HostSessionController<'_> {
    fn prepare_session(&mut self, device: &DeviceInfo, base: &ServerConfig) -> Result<SessionPlan> {
        let canonical = mode::canonicalize_device_dimensions(device);
        let selected = mode::select_mode(&self.policy, device)?;
        let tablet_mode = canonical
            .map(|(width, height)| format!("{width}x{height}"))
            .unwrap_or_else(|| {
                format!(
                    "{}x{}",
                    device.display_mode_width, device.display_mode_height
                )
            });
        let rates = device
            .supported_refresh_rates
            .iter()
            .map(|rate| format!("{rate:.2}"))
            .collect::<Vec<_>>()
            .join(",");
        let reason = if selected.fallback_reason.is_some() {
            "fallback"
        } else {
            match selected.origin {
                mode::ModeOrigin::Fixed => "fixed",
                mode::ModeOrigin::Native => {
                    let capped = canonical
                        .map(|(width, height)| selected.width < width || selected.height < height)
                        .unwrap_or(false);
                    if capped {
                        "cap"
                    } else {
                        "native"
                    }
                }
                mode::ModeOrigin::AutoFallback => "fallback",
                mode::ModeOrigin::Provisional => "provisional",
            }
        };
        eprintln!(
            "negotiation: requested_mode={} tablet_mode={} rates=[{}] preferred={:.2} target_fps={} caps={}x{} -> chosen={} requested_fps={} reason={} origin={} scale={}",
            self.policy.mode.as_str(),
            tablet_mode,
            rates,
            device.preferred_refresh_rate,
            self.policy.target_fps,
            self.policy
                .max_width
                .map(|value| value.to_string())
                .unwrap_or_else(|| "none".to_string()),
            self.policy
                .max_height
                .map(|value| value.to_string())
                .unwrap_or_else(|| "none".to_string()),
            selected.mode_string(),
            match self.policy.mode {
                ResolutionMode::Fixed => self.policy.fps,
                _ => self.policy.target_fps,
            },
            reason,
            selected.origin.as_str(),
            hyprland::format_scale(self.lifecycle.state.scale),
        );
        if let Some(reason_text) = &selected.fallback_reason {
            eprintln!(
                "mode: fallback {} (policy={}): {}",
                selected.mode_string(),
                self.policy.mode.as_str(),
                reason_text
            );
        } else {
            eprintln!(
                "mode: selected {} (policy={}, origin={})",
                selected.mode_string(),
                self.policy.mode.as_str(),
                selected.origin.as_str()
            );
        }

        let mut encode = base.encode.clone();
        encode.width = selected.width;
        encode.height = selected.height;
        encode.fps = selected.fps;
        if let InputMode::RawVideo { pix_fmt, .. } = encode.input.clone() {
            encode.input = InputMode::RawVideo {
                width: selected.width,
                height: selected.height,
                fps: selected.fps,
                pix_fmt,
            };
        }

        let mut owned_output_name: Option<String> = None;
        let (capture, source_label) = if self.live {
            let desired_mode = hyprland::format_mode(selected.width, selected.height, selected.fps);
            let current_mode = self.lifecycle.state.mode.clone();
            if !self.lifecycle.state.output_created
                || current_mode.as_deref() != Some(desired_mode.as_str())
            {
                eprintln!(
                    "mode: recreating virtual output for {} -> {} (between sessions)",
                    current_mode.as_deref().unwrap_or("none"),
                    desired_mode
                );
                self.lifecycle
                    .replace_output(selected.width, selected.height, selected.fps)?;
            }
            let output_name = self
                .lifecycle
                .state
                .output
                .clone()
                .context("live source has no virtual output recorded in state")?;
            let capture = CaptureTarget {
                output_name: output_name.clone(),
                width: selected.width,
                height: selected.height,
                fps: selected.fps,
                overlay_cursor: true,
            };
            owned_output_name = Some(output_name.clone());
            (Some(capture), format!("hyprland/{output_name}"))
        } else {
            (None, base.source_label.clone())
        };

        let input_geometry = if let Some(name) = &owned_output_name {
            let monitors = self
                .lifecycle
                .hypr()
                .list_monitors()
                .unwrap_or_else(|_| Vec::new());
            let (geometry, mismatch) =
                InputGeometry::resolve_for_output(&monitors, name, selected.width, selected.height);
            if let Some(detail) = mismatch {
                eprintln!("input: geometry mismatch output={} {}", name, detail);
            }
            geometry
        } else {
            InputGeometry::synthetic(selected.width, selected.height)
        };

        Ok(SessionPlan {
            encode,
            capture,
            source_label,
            input_geometry,
            output_name: owned_output_name,
        })
    }

    fn record_metrics(&mut self, metrics: &SessionMetrics) -> Result<()> {
        self.lifecycle.update_metrics(metrics.clone())
    }

    fn service_idle(&mut self) -> Result<()> {
        if let Some(link) = &mut self.adb_link {
            link.poll();
        }
        Ok(())
    }
}

fn run_start(adb_bin: &str, hypr: &Hyprland, dir: &Path, args: StartArgs) -> Result<()> {
    args.video.validate()?;
    hyprland::validate_output_name(&args.name)?;
    if let Some(scale) = args.scale {
        hyprland::validate_scale(scale)?;
    }
    if let Some(position) = &args.position {
        hyprland::validate_position(position)?;
    }
    if let Some(0) = args.seconds {
        bail!("seconds must be greater than zero");
    }
    if !(1..=3600).contains(&args.stats_interval) {
        bail!(
            "--stats-interval must be an integer between 1 and 3600 seconds (got {})",
            args.stats_interval
        );
    }

    let policy = ModePolicy {
        mode: args.mode.into_resolution_mode(),
        width: args.video.width,
        height: args.video.height,
        fps: args.video.fps,
        max_width: args.max_width,
        max_height: args.max_height,
        target_fps: args.target_fps,
    };
    policy.validate()?;
    let force_no_input = match args.force_no_input {
        Some(choice) => choice.into_force(),
        None => match std::env::var("VT_FAKE_NO_INPUT") {
            Ok(value) if !value.is_empty() => ForceNoInput::parse(&value).ok_or_else(|| {
                anyhow::anyhow!(
                    "VT_FAKE_NO_INPUT must be touch, pen, keyboard, or all (got `{value}`)"
                )
            })?,
            _ => ForceNoInput::None,
        },
    };
    let input_config = InputConfig {
        input: match args.input {
            InputChoice::Auto => InputSwitch::Auto,
            InputChoice::Off => InputSwitch::Off,
        },
        sink: match args.input_sink {
            InputSinkChoice::Auto => InputSink::Auto,
            InputSinkChoice::Fake => InputSink::Fake,
        },
        log: args.input_log.clone(),
        palm_rejection: match args.palm_rejection {
            PalmRejectionChoice::Pen => PalmRejection::Pen,
            PalmRejectionChoice::Off => PalmRejection::Off,
        },
        palm_guard_ms: args.palm_guard_ms as u64,
        scroll_threshold_px: args.scroll_threshold_px,
        force_no_input,
    };
    input_config.validate()?;

    signals::install()?;
    let lock = HostLock::acquire(dir)?;
    eprintln!("startup: lock acquired");

    // Recover state left behind by a dead host before creating anything new.
    match state::recover_stale(dir, hypr, adb_bin) {
        Ok(Some(_stale)) => {}
        Ok(None) => {}
        Err(error) => {
            eprintln!("stale state refused: {error:#}");
            return Err(error);
        }
    }
    eprintln!("startup: stale recovery complete");

    // Reuse saved display preferences unless an explicit CLI flag overrides.
    let saved_display = match state::read_state(dir)? {
        Some(saved) => {
            state::validate_state_file(&saved)?;
            if saved.stopped {
                Some((saved.scale, saved.position))
            } else {
                None
            }
        }
        None => None,
    };
    let scale = match args.scale {
        Some(scale) => scale,
        None => saved_display
            .as_ref()
            .map(|(scale, _)| *scale)
            .unwrap_or(1.0),
    };
    let position = match &args.position {
        Some(position) => position.clone(),
        None => saved_display
            .as_ref()
            .map(|(_, position)| position.clone())
            .unwrap_or_else(|| hyprland::DEFAULT_POSITION.to_string()),
    };
    hyprland::validate_scale(scale)?;
    hyprland::validate_position(&position)?;
    eprintln!(
        "display: scale={} position={}{}",
        hyprland::format_scale(scale),
        position,
        if args.scale.is_some() || args.position.is_some() {
            " (cli override)"
        } else if saved_display.is_some() {
            " (saved)"
        } else {
            " (default)"
        }
    );

    // Fail start-up on an unwritable stats path before any output/tunnel/app
    // side effects. The file is opened/truncated with 0600 once per host run.
    if let Some(path) = &args.stats_file {
        server::prepare_stats_file(path)
            .with_context(|| format!("invalid --stats-file {}", path.display()))?;
    }

    // Probe/initialize input after lock/stale/stats prep and before any
    // output/tunnel/ADB side effects. Probe failure degrades to video-only.
    let input_host = Arc::new(InputHost::initialize(input_config)?);

    let listener = bind_listener(args.port)?;
    let port = listener.local_addr()?.port();
    eprintln!("startup: listener bound 127.0.0.1:{port}");
    let token = random_hex(16);
    let live = args.source == SourceKind::Hyprland;
    let provisional = mode::provisional_mode(&policy);
    let encode = args
        .video
        .encode_config_for_mode(&provisional, live, true, args.seconds);

    let pid = std::process::id();
    let output_name = if live { Some(args.name.clone()) } else { None };
    if let Some(name) = &output_name {
        hyprland::validate_output_name(name)?;
    }
    let mode_string = hyprland::format_mode(provisional.width, provisional.height, provisional.fps);
    let initial_state = HostState {
        version: STATE_VERSION,
        pid,
        pid_start_ticks: state::proc_start_ticks(pid)?,
        boot_id: state::boot_id()?,
        output: output_name.clone(),
        mode: if live {
            Some(mode_string.clone())
        } else {
            None
        },
        scale,
        position: position.clone(),
        port,
        serial: None,
        started_at: state::now_unix_secs(),
        source: args.source.as_str().to_string(),
        output_created: false,
        tunnel_added: false,
        stopped: false,
        session: None,
    };
    let mut lifecycle = HostLifecycle::new(
        dir.to_path_buf(),
        lock,
        initial_state,
        adb_bin.to_string(),
        hypr.clone(),
    );

    println!(
        "Virtual Tablet host — M5 keyboard, gestures, and touch/stylus input (v{})",
        env!("CARGO_PKG_VERSION")
    );
    println!(
        "mode-policy: mode={} target_fps={} fixed={}x{}@{} max_width={} max_height={} scale={} position={}",
        policy.mode.as_str(),
        policy.target_fps,
        args.video.width,
        args.video.height,
        args.video.fps,
        args.max_width
            .map(|value| value.to_string())
            .unwrap_or_else(|| "none".to_string()),
        args.max_height
            .map(|value| value.to_string())
            .unwrap_or_else(|| "none".to_string()),
        hyprland::format_scale(scale),
        position,
    );
    println!(
        "video: {}x{}@{} H.264 Main via {} at {:.2} Mbps, GOP {} frames, color={}{}",
        encode.width,
        encode.height,
        encode.fps,
        encode.encoder.as_str(),
        encode.bitrate_bps as f64 / 1_000_000.0,
        encode.gop_frames(),
        server::COLOR_LOG_LABEL,
        match encode.limit_seconds {
            Some(seconds) => format!(", {seconds}s per session"),
            None => String::new(),
        }
    );

    if live {
        let name = output_name.clone().expect("live source has output name");
        lifecycle.create_output(&name, &mode_string)?;
        lifecycle.configure_output(provisional.width, provisional.height, provisional.fps)?;
        let monitor = hypr
            .wait_for_mode(
                &name,
                provisional.width,
                provisional.height,
                provisional.fps,
                Duration::from_secs(3),
            )
            .with_context(|| format!("virtual output {name} did not configure"))?;
        eprintln!(
            "output configured: {} mode={} scale={} position={}",
            monitor.name,
            mode_string,
            hyprland::format_scale(scale),
            position
        );
        println!(
            "virtual output: {} ({}x{}@{:.0}, mode {}, scale {}, position {})",
            monitor.name,
            monitor.width,
            monitor.height,
            monitor.refresh_rate,
            mode_string,
            hyprland::format_scale(scale),
            position
        );
    } else {
        // State is still written before any tunnel/streaming side effects.
        lifecycle.write_state()?;
        println!(
            "source: test-pattern/{} (synthetic, no virtual output)",
            args.video.pattern
        );
    }

    eprintln!(
        "startup: provisional state ready mode={} source={}",
        mode_string,
        args.source.as_str()
    );
    let source_label = if live {
        format!("hyprland/{}", output_name.as_deref().unwrap_or("none"))
    } else {
        format!("test-pattern/{}", args.video.pattern)
    };
    let config = ServerConfig {
        encode: encode.clone(),
        token: token.clone(),
        once: args.once,
        source_label,
        capture: if live {
            Some(CaptureTarget {
                output_name: output_name.clone().expect("live source has output name"),
                width: provisional.width,
                height: provisional.height,
                fps: provisional.fps,
                overlay_cursor: true,
            })
        } else {
            None
        },
        stats_interval: Duration::from_secs(args.stats_interval as u64),
        stats_file: args.stats_file.clone(),
        verbose: args.verbose,
        skip_unchanged: args.skip_unchanged,
        input: input_host.clone(),
    };

    let mut adb_link: Option<AdbLink> = None;
    let setup_result: Result<()> = (|| {
        if args.no_adb {
            if live {
                println!(
                    "mode: no-adb live capture (no ADB; virtual output stays up; serving protocol v1 on localhost)"
                );
            } else {
                println!("mode: no-adb test-pattern (no ADB; serving protocol v1 on localhost)");
            }
            println!("auth token: {token}");
            println!("listening: 127.0.0.1:{port}");
            return Ok(());
        }

        let devices = adb::list_devices(adb_bin)?;
        let device = adb::select_device(&devices, args.device.as_deref())?;
        let serial = device.serial.clone();
        let label = device
            .model
            .clone()
            .unwrap_or_else(|| "Android tablet".to_string());
        lifecycle.add_tunnel(&serial, port)?;
        println!("tablet: {label} ({serial})");
        println!("adb tunnel: tcp:{port} -> tcp:{port}");

        if args.no_launch {
            println!("launch the tablet app with:");
            println!(
                "  {}",
                adb::manual_launch_command(&serial, port, &token, args.show_stats)
            );
        } else {
            adb::launch_app(adb_bin, &serial, port, &token, args.show_stats).with_context(|| {
                "failed to launch the tablet app. Install android/app/build/outputs/apk/debug/app-debug.apk first"
            })?;
            println!("launched: {}", adb::APP_COMPONENT);
        }
        adb_link = Some(AdbLink::new(
            adb_bin,
            serial,
            port,
            token.clone(),
            args.show_stats,
            !args.no_launch,
        ));
        println!("listening: 127.0.0.1:{port} (waiting for tablet; Ctrl-C to stop)");
        Ok(())
    })();

    setup_result?;
    if signals::stop_flag().load(Ordering::Relaxed) {
        eprintln!("stop: requested before streaming started");
        return Ok(());
    }
    eprintln!(
        "startup: ready (waiting for hello; negotiation happens after hello and before stream_start)"
    );

    let server_result = {
        let mut controller = HostSessionController {
            lifecycle: &mut lifecycle,
            policy,
            live,
            adb_link,
        };
        server::run_server_with_controller(listener, &config, signals::stop_flag(), &mut controller)
    };
    // Input backend devices are released/destroyed before M3 output/tunnel/
    // state cleanup runs, then the lock is released.
    drop(config);
    drop(input_host);
    drop(lifecycle);
    server_result
}

fn status_metrics_suffix(metrics: Option<&SessionMetrics>) -> String {
    match metrics {
        Some(metrics) => format!(
            " session_id={} send_fps={:.2} send_mbps={:.2} capture_fps={:.2} capture_drops={} capture_to_send_avg_ms={:.2} capture_to_send_max_ms={:.2} last_summary_at={}",
            metrics.session_id,
            metrics.send_fps,
            metrics.send_mbps,
            metrics.capture_fps,
            metrics.capture_drops,
            metrics.capture_to_send_avg_ms,
            metrics.capture_to_send_max_ms,
            server::format_unix_utc(metrics.timestamp),
        ),
        None => " session_id=- send_fps=- send_mbps=- capture_fps=- capture_drops=- capture_to_send_avg_ms=- capture_to_send_max_ms=- last_summary_at=-".to_string(),
    }
}

fn print_status_line(
    status: &str,
    state: Option<&HostState>,
    stale: bool,
    last_session: Option<&SessionMetrics>,
) {
    let now = state::now_unix_secs();
    let pid = state
        .map(|s| s.pid.to_string())
        .unwrap_or_else(|| "-".to_string());
    let output = state
        .and_then(|s| s.output.clone())
        .unwrap_or_else(|| "-".to_string());
    let mode = state
        .and_then(|s| s.mode.clone())
        .unwrap_or_else(|| "-".to_string());
    let port = state
        .map(|s| s.port.to_string())
        .unwrap_or_else(|| "-".to_string());
    let scale = state
        .map(|s| hyprland::format_scale(s.scale))
        .unwrap_or_else(|| "-".to_string());
    let position = state
        .map(|s| s.position.clone())
        .unwrap_or_else(|| "-".to_string());
    let serial = state
        .and_then(|s| s.serial.clone())
        .unwrap_or_else(|| "-".to_string());
    let started_at = state
        .map(|s| s.started_at.to_string())
        .unwrap_or_else(|| "-".to_string());
    let uptime_s = state.map(|s| now.saturating_sub(s.started_at)).unwrap_or(0);
    let source = state
        .map(|s| s.source.clone())
        .unwrap_or_else(|| "-".to_string());
    let metrics = state.and_then(|s| s.session.as_ref()).or(last_session);
    println!(
        "status: {status} pid={pid} output={output} mode={mode} scale={scale} position={position} port={port} serial={serial} started_at={started_at} uptime_s={uptime_s} source={source} stale={}{}",
        if stale { "yes" } else { "no" },
        status_metrics_suffix(metrics),
    );
}

fn run_status(dir: &Path) -> Result<i32> {
    let lock_held = state::lock_is_held(dir);
    let last_session = state::read_last_session(dir);
    let state = match state::read_state(dir) {
        Ok(state) => state,
        Err(error) => {
            eprintln!("status: refused malformed state: {error:#}");
            print_status_line("refused", None, true, None);
            return Ok(1);
        }
    };

    match (lock_held, state) {
        (true, Some(state)) => {
            if let Err(error) = state::validate_state_file(&state) {
                eprintln!("status: refused invalid state: {error:#}");
                print_status_line("refused", None, true, None);
                return Ok(1);
            }
            let owner = state::lock_owner_pid(dir);
            if owner.is_some_and(|owner| owner != state.pid) {
                eprintln!(
                    "status: lock owner pid {} does not match state pid {}",
                    owner.unwrap(),
                    state.pid
                );
                print_status_line("stale", Some(&state), true, last_session.as_ref());
                return Ok(3);
            }
            print_status_line("running", Some(&state), false, last_session.as_ref());
            Ok(0)
        }
        (true, None) => {
            let owner = state::lock_owner_pid(dir)
                .map(|pid| pid.to_string())
                .unwrap_or_else(|| "-".to_string());
            println!(
                "status: running pid={owner} output=- mode=- scale=- position=- port=- serial=- started_at=- uptime_s=0 source=- stale=no{}",
                status_metrics_suffix(last_session.as_ref())
            );
            Ok(0)
        }
        (false, Some(state)) => {
            if let Err(error) = state::validate_state_file(&state) {
                eprintln!("status: stale state refused: {error:#}");
                print_status_line("refused", None, true, None);
                return Ok(1);
            }
            if state.stopped {
                print_status_line("stopped", Some(&state), false, last_session.as_ref());
                return Ok(3);
            }
            print_status_line("stale", Some(&state), true, last_session.as_ref());
            Ok(3)
        }
        (false, None) => {
            print_status_line("stopped", None, false, last_session.as_ref());
            Ok(3)
        }
    }
}

fn run_stop(adb_bin: &str, hypr: &Hyprland, dir: &Path) -> Result<i32> {
    let state = match state::read_state(dir) {
        Ok(Some(state)) => state,
        Ok(None) => {
            println!("stop: stopped (nothing to stop)");
            return Ok(0);
        }
        Err(error) => {
            eprintln!("stop: refused malformed state: {error:#}");
            return Ok(1);
        }
    };
    if let Err(error) = state::validate_state_file(&state) {
        eprintln!("stop: refused invalid/foreign state: {error:#}");
        return Ok(1);
    }
    if state.stopped && !state::lock_is_held(dir) {
        println!("stop: stopped (nothing to stop)");
        return Ok(0);
    }

    let lock_held = state::lock_is_held(dir);
    if lock_held {
        if !state::state_process_matches(&state) {
            eprintln!(
                "stop: refused: recorded pid {} is not a verified live vt-host (boot_id/start_ticks/cmdline or lock-owner mismatch); not signalling",
                state.pid
            );
            return Ok(1);
        }
        if let Some(owner) = state::lock_owner_pid(dir) {
            if owner != state.pid {
                eprintln!(
                    "stop: refused: lock owner pid {owner} does not match state pid {}",
                    state.pid
                );
                return Ok(1);
            }
        }
        println!(
            "stop: stopping pid={} output={}",
            state.pid,
            state.output.as_deref().unwrap_or("none")
        );
        if let Err(error) = state::send_signal(state.pid, libc::SIGTERM) {
            eprintln!("stop: failed to signal pid {}: {error}", state.pid);
            return Ok(1);
        }
        let stopped = state::wait_until(Duration::from_secs(5), || {
            !state::lock_is_held(dir) && !state::state_process_matches(&state)
        });
        if !stopped && state::state_process_matches(&state) {
            println!(
                "stop: pid {} did not stop after SIGTERM; sending SIGKILL",
                state.pid
            );
            let _ = state::send_signal(state.pid, libc::SIGKILL);
            let killed = state::wait_until(Duration::from_secs(2), || {
                !state::state_process_matches(&state)
            });
            if !killed {
                eprintln!("stop: refused: pid {} survived SIGKILL", state.pid);
                return Ok(1);
            }
        }
    } else {
        // Lock is free: stale state. Never signal a recorded pid here, and if
        // that pid is still alive (reused/foreign), refuse to touch anything.
        if state::pid_process_alive(state.pid) {
            eprintln!(
                "stop: refused: state pid {} is alive but does not hold the host lock (pid reuse or foreign state); not signalling or cleaning up",
                state.pid
            );
            return Ok(1);
        }
        println!(
            "stop: stale state pid={} output={} (host not running); cleaning up",
            state.pid,
            state.output.as_deref().unwrap_or("none")
        );
    }

    if state::lock_is_held(dir) {
        eprintln!("stop: refused: host lock is still held; not touching state/output");
        return Ok(1);
    }
    let lock = match HostLock::acquire(dir) {
        Ok(lock) => lock,
        Err(error) => {
            eprintln!("stop: failed to acquire host lock for cleanup: {error:#}");
            return Ok(1);
        }
    };
    match state::recover_stale(dir, hypr, adb_bin) {
        Ok(Some(cleaned)) => {
            println!(
                "stop: stopped pid={} output={} port={}",
                cleaned.pid,
                cleaned.output.as_deref().unwrap_or("none"),
                cleaned.port
            );
        }
        Ok(None) => {
            println!("stop: stopped (state already cleaned up)");
        }
        Err(error) => {
            eprintln!("stop: cleanup failed: {error:#}");
            drop(lock);
            return Ok(1);
        }
    }
    drop(lock);
    Ok(0)
}

fn bind_listener(port: u16) -> Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", port)).with_context(|| {
        if port == 0 {
            "failed to bind a local TCP port on 127.0.0.1".to_string()
        } else {
            format!("failed to bind 127.0.0.1:{port}; is another host already running? Pass --port 0 for an automatic port")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_suffixed_bitrates() {
        assert_eq!(parse_bitrate("12000000").unwrap(), 12_000_000);
        assert_eq!(parse_bitrate("12M").unwrap(), 12_000_000);
        assert_eq!(parse_bitrate("12.5m").unwrap(), 12_500_000);
        assert_eq!(parse_bitrate("8000k").unwrap(), 8_000_000);
        assert_eq!(parse_bitrate("750K").unwrap(), 750_000);
    }

    #[test]
    fn rejects_bad_bitrates() {
        for value in ["", "fast", "0", "-5M", "M", "1G"] {
            assert!(parse_bitrate(value).is_err(), "should reject {value:?}");
        }
    }

    #[test]
    fn validates_video_dimensions() {
        let mut video = VideoArgs {
            width: 1920,
            height: 1200,
            fps: 60,
            bitrate: 12_000_000,
            encoder: EncoderKind::Vaapi,
            pattern: "testsrc2".to_string(),
            gop_seconds: 1,
            vaapi_device: "/dev/dri/renderD128".to_string(),
            ffmpeg_bin: "ffmpeg".to_string(),
        };
        assert!(video.validate().is_ok());

        video.width = 1921;
        assert!(video.validate().unwrap_err().to_string().contains("even"));
        video.width = 1920;
        video.fps = 0;
        assert!(video.validate().is_err());
        video.fps = 60;
        video.pattern = "testsrc2=foo".to_string();
        assert!(video.validate().is_err());
        video.pattern = "testsrc2".to_string();
        video.gop_seconds = 0;
        assert!(video.validate().is_err());
    }

    #[test]
    fn builds_encode_config_from_video_args() {
        let video = VideoArgs {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate: 8_000_000,
            encoder: EncoderKind::X264,
            pattern: "smptebars".to_string(),
            gop_seconds: 2,
            vaapi_device: "/dev/dri/renderD129".to_string(),
            ffmpeg_bin: "/usr/bin/ffmpeg".to_string(),
        };
        let config = video.to_encode_config(false, Some(4));
        assert_eq!(config.width, 1280);
        assert_eq!(config.encoder, EncoderKind::X264);
        assert_eq!(config.gop_frames(), 60);
        assert!(!config.realtime);
        assert_eq!(config.limit_seconds, Some(4));
        assert_eq!(
            config.input,
            InputMode::TestPattern {
                pattern: "smptebars".to_string()
            }
        );

        let raw = video.to_raw_encode_config(true, None);
        assert_eq!(
            raw.input,
            InputMode::RawVideo {
                width: 1280,
                height: 720,
                fps: 30,
                pix_fmt: "bgr0".to_string()
            }
        );
    }

    #[test]
    fn parses_testability_flags_before_and_after_subcommand() {
        let before = Cli::try_parse_from([
            "vt-host",
            "--runtime-dir",
            "/tmp/vt-isolated",
            "--hyprctl",
            "/tmp/fake-hyprctl",
            "--adb",
            "/tmp/fake-adb",
            "status",
        ])
        .unwrap();
        assert_eq!(
            before.runtime_dir.as_deref(),
            Some(Path::new("/tmp/vt-isolated"))
        );
        assert_eq!(before.hyprctl.as_deref(), Some("/tmp/fake-hyprctl"));
        assert_eq!(before.adb, "/tmp/fake-adb");
        assert!(matches!(before.command, Command::Status));

        let after = Cli::try_parse_from([
            "vt-host",
            "stop",
            "--runtime-dir",
            "/tmp/vt-isolated",
            "--hyprctl",
            "/tmp/fake-hyprctl",
            "--adb",
            "/tmp/fake-adb",
        ])
        .unwrap();
        assert_eq!(
            after.runtime_dir.as_deref(),
            Some(Path::new("/tmp/vt-isolated"))
        );
        assert_eq!(after.hyprctl.as_deref(), Some("/tmp/fake-hyprctl"));
        assert!(matches!(after.command, Command::Stop));
    }

    #[test]
    fn parses_scale_flag_and_defaults() {
        let start = Cli::try_parse_from([
            "vt-host",
            "start",
            "--source",
            "test-pattern",
            "--no-adb",
            "--scale",
            "1.5",
        ])
        .unwrap();
        match start.command {
            Command::Start(args) => assert_eq!(args.scale, Some(1.5)),
            other => panic!("unexpected command {other:?}"),
        }

        let default_start =
            Cli::try_parse_from(["vt-host", "start", "--source", "test-pattern"]).unwrap();
        match default_start.command {
            Command::Start(args) => {
                assert_eq!(args.scale, None);
                assert_eq!(args.position, None);
                assert_eq!(args.name, "vt-tablet");
            }
            other => panic!("unexpected command {other:?}"),
        }

        let named = Cli::try_parse_from([
            "vt-host",
            "start",
            "--name",
            "my-tablet",
            "--position",
            "1920x0",
        ])
        .unwrap();
        match named.command {
            Command::Start(args) => {
                assert_eq!(args.name, "my-tablet");
                assert_eq!(args.position.as_deref(), Some("1920x0"));
            }
            other => panic!("unexpected command {other:?}"),
        }

        let record = Cli::try_parse_from([
            "vt-host",
            "record",
            "--source",
            "hyprland",
            "--out",
            "/tmp/out.h264",
            "--scale",
            "1.25",
        ])
        .unwrap();
        match record.command {
            Command::Record(args) => assert_eq!(args.scale, 1.25),
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn parses_show_stats_flag_and_defaults_to_false() {
        let default_start =
            Cli::try_parse_from(["vt-host", "start", "--source", "test-pattern"]).unwrap();
        match default_start.command {
            Command::Start(args) => assert!(!args.show_stats),
            other => panic!("unexpected command {other:?}"),
        }

        let shown = Cli::try_parse_from([
            "vt-host",
            "start",
            "--source",
            "test-pattern",
            "--show-stats",
        ])
        .unwrap();
        match shown.command {
            Command::Start(args) => assert!(args.show_stats),
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn parses_skip_unchanged_flag_and_defaults_to_true() {
        let default_start =
            Cli::try_parse_from(["vt-host", "start", "--source", "test-pattern"]).unwrap();
        match default_start.command {
            Command::Start(args) => assert!(args.skip_unchanged),
            other => panic!("unexpected command {other:?}"),
        }

        let disabled = Cli::try_parse_from([
            "vt-host",
            "start",
            "--source",
            "test-pattern",
            "--skip-unchanged=false",
        ])
        .unwrap();
        match disabled.command {
            Command::Start(args) => assert!(!args.skip_unchanged),
            other => panic!("unexpected command {other:?}"),
        }

        let explicit = Cli::try_parse_from([
            "vt-host",
            "start",
            "--source",
            "test-pattern",
            "--skip-unchanged",
        ])
        .unwrap();
        match explicit.command {
            Command::Start(args) => assert!(args.skip_unchanged),
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn live_encode_config_omits_dash_t_but_record_keeps_it() {
        use vt_host::encoder::{build_ffmpeg_args, OutputTarget};

        let video = VideoArgs {
            width: 160,
            height: 120,
            fps: 10,
            bitrate: 400_000,
            encoder: EncoderKind::X264,
            pattern: "testsrc2".to_string(),
            gop_seconds: 1,
            vaapi_device: "/dev/dri/renderD128".to_string(),
            ffmpeg_bin: "ffmpeg".to_string(),
        };
        let live = video.to_raw_encode_config(true, Some(3));
        let live_args = build_ffmpeg_args(&live, OutputTarget::StdoutPipe);
        assert!(
            !live_args.iter().any(|arg| arg == "-t"),
            "live rawvideo args must be ended by wall-clock deadline, not -t: {live_args:?}"
        );

        let record = video.to_encode_config(false, Some(3));
        let record_args = build_ffmpeg_args(
            &record,
            OutputTarget::File(Path::new("/tmp/vt-record.h264")),
        );
        let t_index = record_args
            .iter()
            .position(|arg| arg == "-t")
            .expect("record output keeps -t");
        assert_eq!(record_args.get(t_index + 1).map(String::as_str), Some("3"));
    }

    #[test]
    fn parses_record_and_capture_cursor_options() {
        let record = Cli::try_parse_from([
            "vt-host",
            "record",
            "--source",
            "hyprland",
            "--cursor",
            "off",
            "--output",
            "vt-1-deadbeef",
            "--out",
            "/tmp/out.h264",
            "--seconds",
            "2",
        ])
        .unwrap();
        match record.command {
            Command::Record(args) => {
                assert_eq!(args.source, SourceKind::Hyprland);
                assert_eq!(args.cursor, CursorMode::Off);
                assert_eq!(args.output.as_deref(), Some("vt-1-deadbeef"));
            }
            other => panic!("unexpected command {other:?}"),
        }

        let capture = Cli::try_parse_from([
            "vt-host",
            "capture",
            "--output",
            "vt-1-deadbeef",
            "--frames",
            "3",
            "--out-dir",
            "/tmp/frames",
            "--no-cursor",
        ])
        .unwrap();
        match capture.command {
            Command::Capture(args) => {
                assert_eq!(args.output, "vt-1-deadbeef");
                assert_eq!(args.frames, 3);
                assert!(args.no_cursor);
            }
            other => panic!("unexpected command {other:?}"),
        }
    }
}
