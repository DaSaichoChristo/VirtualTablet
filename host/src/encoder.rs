//! H.264 encoding through a supervised FFmpeg child process.
//!
//! FFmpeg handles the hardware/software encoder details (VAAPI or libx264).
//! For M1 it produces the synthetic test pattern; in M2 the same encoder setup
//! can be fed captured frames instead. Keeping the encoder behind this module
//! means moving encoding in-process later would not affect the server/protocol.

use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use std::path::Path;
use std::process::{Child, Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EncoderKind {
    Vaapi,
    X264,
    /// Software libx264 with the `ultrafast` preset (lower latency, higher CPU).
    #[value(name = "x264-ultrafast")]
    X264Ultrafast,
}

impl EncoderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EncoderKind::Vaapi => "vaapi",
            EncoderKind::X264 => "x264",
            EncoderKind::X264Ultrafast => "x264-ultrafast",
        }
    }
}

/// Where the encoder gets its video frames from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputMode {
    /// Synthetic lavfi source (M1 and `--source test-pattern`).
    TestPattern { pattern: String },
    /// Raw packed video frames written to FFmpeg's stdin (`pipe:0`).
    RawVideo {
        width: u32,
        height: u32,
        fps: u32,
        pix_fmt: String,
    },
}

impl Default for InputMode {
    fn default() -> Self {
        Self::TestPattern {
            pattern: "testsrc2".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct EncodeConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u64,
    pub encoder: EncoderKind,
    pub input: InputMode,
    pub gop_seconds: u32,
    pub vaapi_device: String,
    pub ffmpeg_bin: String,
    /// Limit the encoded duration (seconds). `None` means unlimited.
    pub limit_seconds: Option<u32>,
    /// Pace the synthetic input to real time (use `false` for fast file recording).
    pub realtime: bool,
}

/// Optional encoder tuning knobs used by the latency benchmark (the default
/// matches the production host: VAAPI async_depth 1, no low-power, x264
/// superfast + zerolatency).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderTuning {
    pub vaapi_async_depth: Option<u32>,
    pub vaapi_low_power: bool,
    pub x264_preset: String,
}

impl Default for EncoderTuning {
    fn default() -> Self {
        Self {
            vaapi_async_depth: Some(1),
            vaapi_low_power: false,
            x264_preset: "superfast".to_string(),
        }
    }
}

impl EncodeConfig {
    pub fn gop_frames(&self) -> u32 {
        self.fps.saturating_mul(self.gop_seconds.max(1)).max(1)
    }
}

impl Default for EncodeConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1200,
            fps: 60,
            bitrate_bps: 12_000_000,
            encoder: EncoderKind::Vaapi,
            input: InputMode::default(),
            gop_seconds: 1,
            vaapi_device: "/dev/dri/renderD128".to_string(),
            ffmpeg_bin: "ffmpeg".to_string(),
            limit_seconds: None,
            realtime: true,
        }
    }
}

pub enum OutputTarget<'a> {
    StdoutPipe,
    File(&'a Path),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFraming {
    /// Raw Annex B H.264 (used for files and the legacy `spawn_stream_encoder`).
    AnnexB,
    /// MPEG-TS with explicit PES lengths so each access unit is available as
    /// soon as it is encoded, without waiting for the next frame's AUD.
    MpegTs,
}

/// Build the FFmpeg argument vector (without the executable name).
///
/// The output is always H.264 with AUD NALs, Main profile, no B-frames and a
/// short GOP. By default the output is raw Annex B; live streaming uses
/// `StreamFraming::MpegTs` for lower latency.
pub fn build_ffmpeg_args(config: &EncodeConfig, output: OutputTarget<'_>) -> Vec<String> {
    build_ffmpeg_args_with_framing(config, output, StreamFraming::AnnexB)
}

pub fn build_ffmpeg_args_with_framing(
    config: &EncodeConfig,
    output: OutputTarget<'_>,
    framing: StreamFraming,
) -> Vec<String> {
    build_ffmpeg_args_tuned(config, output, framing, &EncoderTuning::default())
}

/// Cap the encoder VBV buffer for MPEG-TS live framing so a single encoded
/// access unit stays below the 16-bit PES length limit (65535 bytes including
/// the PES header). 400 kbit = 50 KB leaves a wide margin below the ~65.5 KB
/// limit, so FFmpeg always writes an explicit PES length and never needs the
/// ambiguous length-0 PES fallback on the live path.
const MPEGTS_PES_SAFE_BUF_BITS: u64 = 400_000;

pub fn build_ffmpeg_args_tuned(
    config: &EncodeConfig,
    output: OutputTarget<'_>,
    framing: StreamFraming,
    tuning: &EncoderTuning,
) -> Vec<String> {
    let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
    let bufsize_bps = if matches!(framing, StreamFraming::MpegTs) {
        config.bitrate_bps.min(MPEGTS_PES_SAFE_BUF_BITS)
    } else {
        config.bitrate_bps
    };
    if !matches!(config.input, InputMode::RawVideo { .. }) {
        // In rawvideo mode stdin is the media input, so FFmpeg must not be told
        // to ignore stdin.
        args.push("-nostdin".into());
    }
    if matches!(output, OutputTarget::File(_)) {
        args.push("-y".into());
    }
    match &config.input {
        InputMode::TestPattern { pattern } => {
            if config.realtime {
                // `-re` defaults to a ~0.5 s initial burst, which reaches the
                // tablet before its decoder is configured and overflows the
                // client queue under low-latency MPEG-TS framing. A tiny
                // non-zero initial burst suppresses that startup dump (passing
                // literal 0 leaves FFmpeg's default burst in place on n9.x).
                args.push("-re".into());
                args.push("-readrate_initial_burst".into());
                args.push("0.001".into());
            }
            args.extend([
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                format!(
                    "{}={}",
                    pattern,
                    input_options(config.width, config.height, config.fps)
                ),
            ]);
        }
        InputMode::RawVideo {
            width,
            height,
            fps,
            pix_fmt,
        } => {
            args.extend([
                "-f".into(),
                "rawvideo".into(),
                "-pix_fmt".into(),
                pix_fmt.clone(),
                "-video_size".into(),
                format!("{width}x{height}"),
                "-framerate".into(),
                fps.to_string(),
                "-i".into(),
                "pipe:0".into(),
            ]);
        }
    }

    match config.encoder {
        EncoderKind::Vaapi => {
            args.extend([
                "-vaapi_device".into(),
                config.vaapi_device.clone(),
                "-vf".into(),
                "format=nv12,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709,hwupload".into(),
                "-c:v".into(),
                "h264_vaapi".into(),
                "-profile:v".into(),
                "main".into(),
                "-b:v".into(),
                config.bitrate_bps.to_string(),
                "-maxrate".into(),
                config.bitrate_bps.to_string(),
                "-bufsize".into(),
                bufsize_bps.to_string(),
                "-rc_mode".into(),
                "CBR".into(),
            ]);
            if let Some(depth) = tuning.vaapi_async_depth {
                args.extend(["-async_depth".into(), depth.to_string()]);
            }
            if tuning.vaapi_low_power {
                args.extend(["-low_power".into(), "1".into()]);
            }
            args.extend([
                "-g".into(),
                config.gop_frames().to_string(),
                "-bf".into(),
                "0".into(),
                "-aud".into(),
                "1".into(),
            ]);
        }
        EncoderKind::X264 | EncoderKind::X264Ultrafast => {
            let x264_preset = match config.encoder {
                EncoderKind::X264Ultrafast => "ultrafast",
                _ => tuning.x264_preset.as_str(),
            };
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                x264_preset.to_string(),
                "-tune".into(),
                "zerolatency".into(),
            ]);
            if x264_preset == "ultrafast" {
                // The ultrafast preset disables CABAC, which silently drops
                // the stream to Constrained Baseline instead of the advertised
                // Main profile. Keep CABAC on (measured ~0-1% slower, ~11% CPU).
                args.extend(["-x264-params".into(), "cabac=1".into()]);
            }
            args.extend([
                "-profile:v".into(),
                "main".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-vf".into(),
                "setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709".into(),
                "-b:v".into(),
                config.bitrate_bps.to_string(),
                "-maxrate".into(),
                config.bitrate_bps.to_string(),
                "-bufsize".into(),
                bufsize_bps.to_string(),
                "-g".into(),
                config.gop_frames().to_string(),
                "-bf".into(),
                "0".into(),
                "-aud".into(),
                "1".into(),
            ]);
        }
    }

    // Live streaming output (stdout pipe) is bounded by the server's
    // wall-clock session deadline. Passing `-t` to FFmpeg would make it stop
    // after `seconds * fps` encoded frames, which ends early or late whenever
    // the real capture rate differs from the nominal FPS. File/record output
    // keeps `-t` as a safety bound.
    if matches!(output, OutputTarget::File(_)) {
        if let Some(seconds) = config.limit_seconds {
            args.push("-t".into());
            args.push(seconds.to_string());
        }
    }
    match framing {
        StreamFraming::AnnexB => {
            args.extend(["-f".into(), "h264".into()]);
        }
        StreamFraming::MpegTs => {
            args.extend([
                "-flush_packets".into(),
                "1".into(),
                "-f".into(),
                "mpegts".into(),
                "-omit_video_pes_length".into(),
                "0".into(),
            ]);
        }
    }
    match output {
        OutputTarget::StdoutPipe => args.push("pipe:1".into()),
        OutputTarget::File(path) => args.push(path.to_string_lossy().into_owned()),
    }
    args
}

fn input_options(width: u32, height: u32, fps: u32) -> String {
    // A test pattern generator accepts size=WxH:rate=FPS. Keep the generic
    // `key=value` form so other lavfi sources with the same two options work.
    format!("size={width}x{height}:rate={fps}")
}

/// Start an encoder whose raw Annex B H.264 output is available on `child.stdout`.
pub fn spawn_stream_encoder(config: &EncodeConfig) -> Result<Child> {
    spawn_stream_encoder_with_framing(config, StreamFraming::AnnexB, &EncoderTuning::default())
}

/// Start an encoder whose low-latency MPEG-TS H.264 output is available on
/// `child.stdout` (see `crate::mpegts::MpegTsReader`).
pub fn spawn_mpegts_stream_encoder(config: &EncodeConfig) -> Result<Child> {
    spawn_mpegts_stream_encoder_tuned(config, &EncoderTuning::default())
}

/// Like `spawn_mpegts_stream_encoder` with explicit benchmark/tuning options.
pub fn spawn_mpegts_stream_encoder_tuned(
    config: &EncodeConfig,
    tuning: &EncoderTuning,
) -> Result<Child> {
    spawn_stream_encoder_with_framing(config, StreamFraming::MpegTs, tuning)
}

fn spawn_stream_encoder_with_framing(
    config: &EncodeConfig,
    framing: StreamFraming,
    tuning: &EncoderTuning,
) -> Result<Child> {
    let args = build_ffmpeg_args_tuned(config, OutputTarget::StdoutPipe, framing, tuning);
    let stdin = if matches!(config.input, InputMode::RawVideo { .. }) {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let child = Command::new(&config.ffmpeg_bin)
        .args(&args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("failed to start `{}` for H.264 encoding", config.ffmpeg_bin))?;
    if matches!(config.input, InputMode::RawVideo { .. }) {
        enlarge_rawvideo_stdin_pipe(&child);
    }
    Ok(child)
}

/// Best-effort enlargement of FFmpeg's rawvideo stdin pipe. The default 64 KiB
/// pipe forces ~140 wakeups/writes for a 1920x1200 BGRX frame; a larger pipe
/// cuts context switches on the capture -> encoder path without changing data.
#[cfg(target_os = "linux")]
fn enlarge_rawvideo_stdin_pipe(child: &Child) {
    use std::os::fd::AsRawFd;
    let Some(stdin) = child.stdin.as_ref() else {
        return;
    };
    for size in [1_048_576, 524_288, 262_144, 131_072] {
        let rc = unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETPIPE_SZ, size) };
        if rc > 0 {
            break;
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn enlarge_rawvideo_stdin_pipe(_child: &Child) {}

/// Start a rawvideo-input encoder whose Annex B H.264 output goes to a file.
/// The returned child has a piped stdin that the caller must feed and close.
pub fn spawn_raw_encoder_to_file(config: &EncodeConfig, out_path: &Path) -> Result<Child> {
    if !matches!(config.input, InputMode::RawVideo { .. }) {
        bail!("spawn_raw_encoder_to_file requires rawvideo input");
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    match std::fs::remove_file(out_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to remove stale {}", out_path.display()))
        }
    }
    let args = build_ffmpeg_args(config, OutputTarget::File(out_path));
    let child = Command::new(&config.ffmpeg_bin)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("failed to start `{}` for H.264 encoding", config.ffmpeg_bin))?;
    Ok(child)
}

/// Encode directly to an Annex B `.h264` file, without real-time pacing.
pub fn record_to_file(config: &EncodeConfig, out_path: &Path) -> Result<()> {
    if !matches!(config.input, InputMode::TestPattern { .. }) {
        bail!("record-to-file requires the synthetic test-pattern input");
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    let args = build_ffmpeg_args(config, OutputTarget::File(out_path));
    let status = Command::new(&config.ffmpeg_bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("failed to start `{}` for H.264 encoding", config.ffmpeg_bin))?;
    if !status.success() {
        bail!("ffmpeg exited with {status}");
    }
    let metadata = std::fs::metadata(out_path)
        .with_context(|| format!("encoder did not produce {}", out_path.display()))?;
    if metadata.len() == 0 {
        bail!("encoder produced an empty file: {}", out_path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    }

    #[test]
    fn vaapi_args_are_low_latency_and_aud_delimited() {
        let config = EncodeConfig {
            limit_seconds: Some(5),
            realtime: true,
            ..EncodeConfig::default()
        };
        let args = build_ffmpeg_args(&config, OutputTarget::StdoutPipe);
        assert_eq!(arg_value(&args, "-c:v"), Some("h264_vaapi"));
        assert_eq!(
            arg_value(&args, "-vaapi_device"),
            Some("/dev/dri/renderD128")
        );
        assert_eq!(arg_value(&args, "-profile:v"), Some("main"));
        assert_eq!(arg_value(&args, "-bf"), Some("0"));
        assert_eq!(arg_value(&args, "-aud"), Some("1"));
        assert_eq!(arg_value(&args, "-g"), Some("60"));
        assert_eq!(arg_value(&args, "-rc_mode"), Some("CBR"));
        let vf = arg_value(&args, "-vf").unwrap();
        assert!(vf.contains("format=nv12"));
        assert!(vf
            .contains("setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"));
        assert!(vf.ends_with(",hwupload"));
        assert!(
            !args.iter().any(|arg| arg == "-t"),
            "live pipe output must not use frame-count duration limit: {args:?}"
        );
        assert_eq!(
            &args[args.len() - 3..],
            ["-f".to_string(), "h264".to_string(), "pipe:1".to_string()]
        );
        assert!(args.contains(&"-re".to_string()));
        assert_eq!(arg_value(&args, "-readrate_initial_burst"), Some("0.001"));
        assert!(args.contains(&"testsrc2=size=1920x1200:rate=60".to_string()));
        assert_eq!(arg_value(&args, "-async_depth"), Some("1"));
        assert!(!args.contains(&"-y".to_string()));
    }

    #[test]
    fn x264_args_use_zerolatency_and_can_write_files() {
        let config = EncodeConfig {
            encoder: EncoderKind::X264,
            width: 1280,
            height: 720,
            fps: 30,
            gop_seconds: 2,
            limit_seconds: Some(3),
            realtime: false,
            ..EncodeConfig::default()
        };
        let path = Path::new("/tmp/vt-test.h264");
        let args = build_ffmpeg_args(&config, OutputTarget::File(path));
        assert_eq!(arg_value(&args, "-c:v"), Some("libx264"));
        assert_eq!(arg_value(&args, "-tune"), Some("zerolatency"));
        assert_eq!(arg_value(&args, "-profile:v"), Some("main"));
        assert_eq!(arg_value(&args, "-preset"), Some("superfast"));
        assert_eq!(arg_value(&args, "-x264-params"), None);
        let vf = arg_value(&args, "-vf").unwrap();
        assert!(vf
            .contains("setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"));
        assert_eq!(arg_value(&args, "-g"), Some("60"));
        assert!(!args.iter().any(|a| a.contains("vaapi")));
        assert!(!args.contains(&"-re".to_string()));
        assert!(args.contains(&"-y".to_string()));
        assert_eq!(arg_value(&args, "-t"), Some("3"));
        assert_eq!(args.last().map(String::as_str), Some("/tmp/vt-test.h264"));
        assert!(args.contains(&"testsrc2=size=1280x720:rate=30".to_string()));
    }

    #[test]
    fn rawvideo_args_read_stdin_without_nostdin() {
        let config = EncodeConfig {
            encoder: EncoderKind::X264,
            input: InputMode::RawVideo {
                width: 1920,
                height: 1200,
                fps: 60,
                pix_fmt: "bgr0".to_string(),
            },
            realtime: true,
            limit_seconds: Some(5),
            ..EncodeConfig::default()
        };
        let args = build_ffmpeg_args(&config, OutputTarget::StdoutPipe);
        assert!(!args.contains(&"-nostdin".to_string()));
        assert!(
            !args.iter().any(|arg| arg == "-t"),
            "rawvideo live stream must not pass -t: {args:?}"
        );
        assert!(!args.contains(&"-re".to_string()));
        assert_eq!(arg_value(&args, "-readrate_initial_burst"), None);
        assert_eq!(arg_value(&args, "-f"), Some("rawvideo"));
        assert_eq!(arg_value(&args, "-pix_fmt"), Some("bgr0"));
        assert_eq!(arg_value(&args, "-video_size"), Some("1920x1200"));
        assert_eq!(arg_value(&args, "-framerate"), Some("60"));
        assert_eq!(arg_value(&args, "-i"), Some("pipe:0"));
        assert_eq!(arg_value(&args, "-c:v"), Some("libx264"));
        assert_eq!(arg_value(&args, "-bf"), Some("0"));
        assert_eq!(arg_value(&args, "-aud"), Some("1"));
        // `-y` belongs before the input options for files.
        let file_args = build_ffmpeg_args(&config, OutputTarget::File(Path::new("/tmp/x.h264")));
        let y = file_args.iter().position(|a| a == "-y").unwrap();
        let input = file_args.iter().position(|a| a == "-i").unwrap();
        assert!(y < input);
        assert_eq!(arg_value(&file_args, "-t"), Some("5"));
    }

    #[test]
    fn mpegts_framing_and_tuning_are_configurable_without_changing_defaults() {
        let config = EncodeConfig::default();
        let default_args = build_ffmpeg_args(&config, OutputTarget::StdoutPipe);
        assert!(default_args.contains(&"h264".to_string()));
        assert!(!default_args.contains(&"mpegts".to_string()));
        assert_eq!(arg_value(&default_args, "-async_depth"), Some("1"));

        let tuning = EncoderTuning {
            vaapi_async_depth: Some(2),
            vaapi_low_power: true,
            x264_preset: "ultrafast".to_string(),
        };
        let mpegts = build_ffmpeg_args_tuned(
            &config,
            OutputTarget::StdoutPipe,
            StreamFraming::MpegTs,
            &tuning,
        );
        assert!(mpegts.windows(2).any(|w| w[0] == "-f" && w[1] == "mpegts"));
        assert_eq!(mpegts.last().map(String::as_str), Some("pipe:1"));
        assert_eq!(arg_value(&mpegts, "-omit_video_pes_length"), Some("0"));
        assert_eq!(arg_value(&mpegts, "-flush_packets"), Some("1"));
        // Keep every live AU under the 16-bit MPEG-TS PES length limit.
        assert_eq!(
            arg_value(&mpegts, "-bufsize"),
            Some(MPEGTS_PES_SAFE_BUF_BITS.to_string().as_str())
        );
        assert_eq!(arg_value(&mpegts, "-async_depth"), Some("2"));
        assert_eq!(arg_value(&mpegts, "-low_power"), Some("1"));

        let x264 = EncodeConfig {
            encoder: EncoderKind::X264,
            ..EncodeConfig::default()
        };
        let x264_args = build_ffmpeg_args_tuned(
            &x264,
            OutputTarget::StdoutPipe,
            StreamFraming::MpegTs,
            &tuning,
        );
        assert_eq!(arg_value(&x264_args, "-preset"), Some("ultrafast"));
        assert_eq!(arg_value(&x264_args, "-tune"), Some("zerolatency"));
        assert!(x264_args
            .windows(2)
            .any(|w| w[0] == "-f" && w[1] == "mpegts"));
        assert_eq!(x264_args.last().map(String::as_str), Some("pipe:1"));
    }

    #[test]
    fn x264_ultrafast_encoder_forces_ultrafast_preset_on_live_mpegts() {
        let config = EncodeConfig {
            encoder: EncoderKind::X264Ultrafast,
            limit_seconds: Some(5),
            ..EncodeConfig::default()
        };
        let args = build_ffmpeg_args_tuned(
            &config,
            OutputTarget::StdoutPipe,
            StreamFraming::MpegTs,
            &EncoderTuning::default(),
        );
        assert_eq!(arg_value(&args, "-c:v"), Some("libx264"));
        assert_eq!(arg_value(&args, "-preset"), Some("ultrafast"));
        assert_eq!(arg_value(&args, "-tune"), Some("zerolatency"));
        assert_eq!(arg_value(&args, "-profile:v"), Some("main"));
        assert_eq!(arg_value(&args, "-x264-params"), Some("cabac=1"));
        assert_eq!(arg_value(&args, "-bf"), Some("0"));
        assert_eq!(arg_value(&args, "-aud"), Some("1"));
        assert_eq!(arg_value(&args, "-g"), Some("60"));
        assert_eq!(
            arg_value(&args, "-bufsize"),
            Some(MPEGTS_PES_SAFE_BUF_BITS.to_string().as_str())
        );
        assert!(!args.iter().any(|arg| arg.contains("vaapi")));
        assert!(args.windows(2).any(|w| w[0] == "-f" && w[1] == "mpegts"));
        assert_eq!(arg_value(&args, "-omit_video_pes_length"), Some("0"));
        assert_eq!(args.last().map(String::as_str), Some("pipe:1"));
        assert_eq!(EncoderKind::X264Ultrafast.as_str(), "x264-ultrafast");
    }

    #[test]
    fn encoder_kind_cli_names_remain_stable() {
        use clap::ValueEnum;
        assert_eq!(
            EncoderKind::Vaapi.to_possible_value().unwrap().get_name(),
            "vaapi"
        );
        assert_eq!(
            EncoderKind::X264.to_possible_value().unwrap().get_name(),
            "x264"
        );
        assert_eq!(
            EncoderKind::X264Ultrafast
                .to_possible_value()
                .unwrap()
                .get_name(),
            "x264-ultrafast"
        );
    }

    #[test]
    fn default_gop_is_one_second() {
        let config = EncodeConfig {
            fps: 24,
            gop_seconds: 2,
            ..EncodeConfig::default()
        };
        assert_eq!(config.gop_frames(), 48);
    }
}
