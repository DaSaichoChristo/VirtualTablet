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
}

impl EncoderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EncoderKind::Vaapi => "vaapi",
            EncoderKind::X264 => "x264",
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

/// Build the FFmpeg argument vector (without the executable name).
///
/// The output is always raw Annex B H.264 with AUD NALs, Main profile, no
/// B-frames and a short GOP.
pub fn build_ffmpeg_args(config: &EncodeConfig, output: OutputTarget<'_>) -> Vec<String> {
    let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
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
                args.push("-re".into());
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
                config.bitrate_bps.to_string(),
                "-rc_mode".into(),
                "CBR".into(),
                "-async_depth".into(),
                "1".into(),
                "-g".into(),
                config.gop_frames().to_string(),
                "-bf".into(),
                "0".into(),
                "-aud".into(),
                "1".into(),
            ]);
        }
        EncoderKind::X264 => {
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "superfast".into(),
                "-tune".into(),
                "zerolatency".into(),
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
                config.bitrate_bps.to_string(),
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
    args.extend(["-f".into(), "h264".into()]);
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

/// Start an encoder whose raw H.264 output is available on `child.stdout`.
pub fn spawn_stream_encoder(config: &EncodeConfig) -> Result<Child> {
    let args = build_ffmpeg_args(config, OutputTarget::StdoutPipe);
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
    Ok(child)
}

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
    fn default_gop_is_one_second() {
        let config = EncodeConfig {
            fps: 24,
            gop_seconds: 2,
            ..EncodeConfig::default()
        };
        assert_eq!(config.gop_frames(), 48);
    }
}
