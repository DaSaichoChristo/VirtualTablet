//! Hyprland virtual-output lifecycle via `hyprctl`.
//!
//! All commands are executed as argument vectors (never through a shell) and
//! every output name / mode string is validated before it is interpolated into
//! the `hyprctl eval` Lua snippet. The binary path is configurable so safety
//! tests can inject a fake `hyprctl` that logs every invocation.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// Default stable name for the host-owned virtual output.
pub const DEFAULT_OUTPUT_NAME: &str = "vt-tablet";
/// Prefix kept for the unique temporary output used by `record`.
pub const OUTPUT_PREFIX: &str = "vt-";
/// Maximum length of a configurable output name.
pub const MAX_OUTPUT_NAME_LEN: usize = 64;
/// Physical outputs that must never be claimed or removed by the host.
pub const PROTECTED_OUTPUT_NAMES: &[&str] = &["DP-2", "DP-3", "DP-5"];
/// Common physical connector prefixes (case-insensitive) that are also refused.
const PHYSICAL_OUTPUT_PREFIXES: &[&str] = &["DP-", "HDMI-A-", "EDP-", "DVI-", "VGA-", "LVDS-"];

/// Default Hyprland position for a newly created virtual output.
pub const DEFAULT_POSITION: &str = "auto";

/// Allowed range for the Hyprland output scale (`--scale`).
pub const MIN_SCALE: f64 = 1.0;
pub const MAX_SCALE: f64 = 3.0;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub width: u32,
    pub height: u32,
    #[serde(rename = "refreshRate")]
    pub refresh_rate: f64,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default = "default_scale")]
    pub scale: f64,
    #[serde(default)]
    pub transform: u32,
}

fn default_scale() -> f64 {
    1.0
}

/// True when `name` names a protected physical output (or a connector-shaped
/// physical output name). Virtual outputs must never masquerade as these.
pub fn is_protected_output_name(name: &str) -> bool {
    if PROTECTED_OUTPUT_NAMES
        .iter()
        .any(|protected| protected.eq_ignore_ascii_case(name))
    {
        return true;
    }
    let upper = name.to_ascii_uppercase();
    PHYSICAL_OUTPUT_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

/// Validate a host-owned output name (stable `--name` or temporary record
/// output). Names must match `^[a-zA-Z0-9_-]+$`, be 1..=64 characters, and must
/// never collide with a protected physical output (e.g. `DP-2`, `DP-3`, `DP-5`).
pub fn validate_output_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("output name must not be empty");
    }
    if name.len() > MAX_OUTPUT_NAME_LEN {
        bail!("output name `{name}` is too long (max {MAX_OUTPUT_NAME_LEN} characters)");
    }
    if let Some(bad) = name
        .bytes()
        .find(|b| !(b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-'))
    {
        bail!(
            "output name `{name}` contains unsupported character `{}` (allowed: letters, digits, _ or -)",
            bad as char
        );
    }
    if is_protected_output_name(name) {
        bail!(
            "output name `{name}` is a protected physical output; choose a virtual output name such as `{DEFAULT_OUTPUT_NAME}`"
        );
    }
    Ok(())
}

/// Extract the pid field from a legacy generated `vt-<pid>-<hex>` name.
pub fn output_name_pid(name: &str) -> Option<u32> {
    validate_output_name(name).ok()?;
    let rest = name.strip_prefix(OUTPUT_PREFIX)?;
    let (pid_part, hex_part) = rest.split_once('-')?;
    if hex_part.len() < 8
        || !hex_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    pid_part.parse().ok()
}

/// Validate an arbitrary existing monitor name (used only for read-only
/// `capture`/`record --output` attachment, never for removal).
pub fn validate_monitor_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 {
        bail!("monitor name must be 1..64 characters");
    }
    if let Some(bad) = name
        .bytes()
        .find(|b| !(b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.'))
    {
        bail!(
            "monitor name `{name}` contains unsupported character `{}`",
            bad as char
        );
    }
    Ok(())
}

/// Validate a mode string of the form `WIDTHxHEIGHT@FPS`.
pub fn validate_mode(mode: &str) -> Result<()> {
    let Some((size, fps)) = mode.split_once('@') else {
        bail!("mode `{mode}` must look like 1920x1200@60");
    };
    let Some((width, height)) = size.split_once('x') else {
        bail!("mode `{mode}` must look like 1920x1200@60");
    };
    if fps.is_empty()
        || width.is_empty()
        || height.is_empty()
        || !fps.bytes().all(|b| b.is_ascii_digit())
        || !width.bytes().all(|b| b.is_ascii_digit())
        || !height.bytes().all(|b| b.is_ascii_digit())
    {
        bail!("mode `{mode}` must contain only decimal numbers (e.g. 1920x1200@60)");
    }
    let width: u32 = width
        .parse()
        .with_context(|| format!("bad mode width in `{mode}`"))?;
    let height: u32 = height
        .parse()
        .with_context(|| format!("bad mode height in `{mode}`"))?;
    let fps: u32 = fps
        .parse()
        .with_context(|| format!("bad mode fps in `{mode}`"))?;
    if !(64..=7680).contains(&width) || !(64..=4320).contains(&height) {
        bail!("mode `{mode}` has unsupported dimensions (width 64..7680, height 64..4320)");
    }
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        bail!("mode `{mode}` dimensions must be even");
    }
    if !(1..=240).contains(&fps) {
        bail!("mode `{mode}` has unsupported refresh rate (1..240)");
    }
    Ok(())
}

pub fn format_mode(width: u32, height: u32, fps: u32) -> String {
    format!("{width}x{height}@{fps}")
}

/// Validate a requested Hyprland output scale.
pub fn validate_scale(scale: f64) -> Result<()> {
    if !scale.is_finite() || !(MIN_SCALE..=MAX_SCALE).contains(&scale) {
        bail!(
            "scale must be a finite number between {MIN_SCALE:.1} and {MAX_SCALE:.1} (got {scale})"
        );
    }
    Ok(())
}

/// Format a validated scale for logs and Lua. `1.0` prints as `1` (keeping the
/// existing `scale=1` log contract), while fractional scales keep their decimal
/// value (e.g. `1.5`, `1.25`).
pub fn format_scale(scale: f64) -> String {
    if scale.fract() == 0.0 {
        format!("{}", scale as i64)
    } else {
        format!("{scale}")
    }
}

/// Validate a persisted/CLI position: `"auto"` or `"<x>x<y>"` (signed integers).
pub fn validate_position(position: &str) -> Result<()> {
    if position == DEFAULT_POSITION {
        return Ok(());
    }
    let Some((x, y)) = position.split_once('x') else {
        bail!("position `{position}` must be `auto` or `XxY` (e.g. 1920x0 or -1920x0)");
    };
    if x.is_empty()
        || y.is_empty()
        || !is_signed_decimal(x)
        || !is_signed_decimal(y)
        || x.parse::<i32>().is_err()
        || y.parse::<i32>().is_err()
    {
        bail!(
            "position `{position}` must be `auto` or `XxY` with integer coordinates (e.g. 1920x0)"
        );
    }
    Ok(())
}

fn is_signed_decimal(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Format monitor coordinates as the persisted `XxY` position string.
pub fn format_position(x: i32, y: i32) -> String {
    format!("{x}x{y}")
}

/// Build the `hl.monitor` Lua snippet used by `hyprctl eval`.
pub fn monitor_lua(name: &str, mode: &str, scale: f64, position: &str) -> Result<String> {
    validate_output_name(name)?;
    validate_mode(mode)?;
    validate_scale(scale)?;
    validate_position(position)?;
    // All values were validated above; no untrusted text reaches the Lua eval.
    Ok(format!(
        "hl.monitor({{ output = \"{name}\", mode = \"{mode}\", position = \"{position}\", scale = {} }})",
        format_scale(scale)
    ))
}

pub fn parse_monitors(json: &str) -> Result<Vec<Monitor>> {
    let monitors: Vec<Monitor> =
        serde_json::from_str(json).context("failed to parse `hyprctl -j monitors` JSON")?;
    Ok(monitors)
}

/// Handle to a `hyprctl` executable (normally `hyprctl` in `PATH`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hyprland {
    bin: String,
}

impl Default for Hyprland {
    fn default() -> Self {
        Self::new("hyprctl")
    }
}

impl Hyprland {
    pub fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into() }
    }

    pub fn bin(&self) -> &str {
        &self.bin
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let output = Command::new(&self.bin)
            .args(args)
            .output()
            .with_context(|| format!("failed to run `{}`; is Hyprland running?", self.bin))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{}\n{}", stdout.trim(), stderr.trim());
        let combined_trimmed = combined.trim();
        if !output.status.success() {
            bail!(
                "`{} {}` failed ({}): {}",
                Path::new(&self.bin)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("hyprctl"),
                args.join(" "),
                output.status,
                combined_trimmed
            );
        }
        let lower = combined_trimmed.to_ascii_lowercase();
        if lower.starts_with("error")
            || lower.contains("\nerror")
            || lower.contains("output not found")
            || lower.contains("invalid")
            || lower.contains("failed")
        {
            bail!(
                "`{} {}` reported an error: {}",
                self.bin,
                args.join(" "),
                combined_trimmed
            );
        }
        Ok(combined_trimmed.to_string())
    }

    pub fn list_monitors(&self) -> Result<Vec<Monitor>> {
        let output = Command::new(&self.bin)
            .args(["-j", "monitors"])
            .output()
            .with_context(|| {
                format!(
                    "failed to run `{} -j monitors`; is Hyprland running?",
                    self.bin
                )
            })?;
        if !output.status.success() {
            bail!(
                "`{} -j monitors` failed ({}): {}",
                self.bin,
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        parse_monitors(&String::from_utf8_lossy(&output.stdout))
    }

    pub fn output_exists(&self, name: &str) -> Result<bool> {
        Ok(self.list_monitors()?.iter().any(|m| m.name == name))
    }

    pub fn find_monitor(&self, name: &str) -> Result<Monitor> {
        validate_monitor_name(name)?;
        self.list_monitors()?
            .into_iter()
            .find(|m| m.name == name)
            .with_context(|| {
                format!("Hyprland output `{name}` was not found in `hyprctl -j monitors`")
            })
    }

    pub fn create_output(&self, name: &str) -> Result<()> {
        validate_output_name(name)?;
        self.run(&["output", "create", "headless", name])?;
        Ok(())
    }

    pub fn configure_output(
        &self,
        name: &str,
        mode: &str,
        scale: f64,
        position: &str,
    ) -> Result<()> {
        let lua = monitor_lua(name, mode, scale, position)?;
        self.run(&["eval", &lua])?;
        Ok(())
    }

    pub fn remove_output(&self, name: &str) -> Result<()> {
        validate_output_name(name)?;
        match self.run(&["output", "remove", name]) {
            Ok(_) => Ok(()),
            Err(error) => {
                let text = format!("{error:#}").to_ascii_lowercase();
                if text.contains("output not found") {
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Poll until an output with `name` appears in `hyprctl -j monitors`.
    pub fn wait_for_output(&self, name: &str, timeout: Duration) -> Result<Monitor> {
        validate_output_name(name)?;
        let deadline = Instant::now() + timeout;
        loop {
            let last_error = match self.list_monitors() {
                Ok(monitors) => {
                    if let Some(monitor) = monitors.into_iter().find(|m| m.name == name) {
                        return Ok(monitor);
                    }
                    None
                }
                Err(error) => Some(error),
            };
            if Instant::now() >= deadline {
                let detail = last_error.map(|e| format!(": {e:#}")).unwrap_or_default();
                bail!(
                    "Hyprland output `{name}` did not appear within {:.1}s{detail}",
                    timeout.as_secs_f64()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Poll until `name` exists and reports the requested dimensions and refresh rate.
    pub fn wait_for_mode(
        &self,
        name: &str,
        width: u32,
        height: u32,
        fps: u32,
        timeout: Duration,
    ) -> Result<Monitor> {
        validate_output_name(name)?;
        let mode = format_mode(width, height, fps);
        validate_mode(&mode)?;
        let deadline = Instant::now() + timeout;
        let mut last_seen: Option<Monitor> = None;
        loop {
            if let Ok(monitors) = self.list_monitors() {
                if let Some(monitor) = monitors.into_iter().find(|m| m.name == name) {
                    let refresh_ok = (monitor.refresh_rate - fps as f64).abs() <= 0.5;
                    if monitor.width == width && monitor.height == height && refresh_ok {
                        return Ok(monitor);
                    }
                    last_seen = Some(monitor);
                }
            }
            if Instant::now() >= deadline {
                match last_seen {
                    Some(m) => bail!(
                        "Hyprland output `{name}` did not reach mode {mode} within {:.1}s (currently {}x{}@{:.2})",
                        timeout.as_secs_f64(),
                        m.width,
                        m.height,
                        m.refresh_rate
                    ),
                    None => bail!(
                        "Hyprland output `{name}` did not reach mode {mode} within {:.1}s (output not listed)",
                        timeout.as_secs_f64()
                    ),
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_stable_output_names_and_rejects_protected_physical_outputs() {
        for name in [
            "vt-tablet",
            "vt-1234-abcd1234",
            "vt-0-00000000",
            "tablet",
            "My_Tablet-2",
        ] {
            assert!(validate_output_name(name).is_ok(), "{name}");
        }
        for name in [
            "",
            "vt tablet",
            "vt;tablet",
            "vt/tablet",
            "vt\"tablet",
            "vt-tablet!",
            "vt-tablet.2",
            "DP-2",
            "DP-3",
            "DP-5",
            "dp-2",
            "DP-1",
            "eDP-1",
            "HDMI-A-1",
            "DVI-D-1",
            "VGA-1",
        ] {
            assert!(
                validate_output_name(name).is_err(),
                "should reject {name:?}"
            );
        }
        let long = "a".repeat(MAX_OUTPUT_NAME_LEN + 1);
        assert!(validate_output_name(&long).is_err());
        assert_eq!(output_name_pid("vt-4242-deadbeef"), Some(4242));
        assert_eq!(output_name_pid("vt-4242"), None);
        assert_eq!(output_name_pid("vt-tablet"), None);
    }

    #[test]
    fn validates_mode_strings() {
        for mode in ["1920x1200@60", "1280x720@30", "3840x2160@120"] {
            assert!(validate_mode(mode).is_ok(), "{mode}");
        }
        for mode in [
            "",
            "1920x1200",
            "1920x1200@",
            "1920x1200@60.5",
            "@60",
            "1920@60",
            "1921x1200@60",
            "1920x1201@60",
            "1920x1200@0",
            "1920x1200@241",
            "1920x1200@60;foo",
            "0x0@60",
            "99999x1200@60",
            "-1920x1200@60",
            "1920X1200@60",
        ] {
            assert!(validate_mode(mode).is_err(), "should reject {mode:?}");
        }
        assert_eq!(format_mode(1920, 1200, 60), "1920x1200@60");
        assert!(validate_mode(&format_mode(1920, 1200, 60)).is_ok());
    }

    #[test]
    fn parses_monitors_json() {
        let json = r#"[
            {"id":1,"name":"DP-2","width":1920,"height":1080,"refreshRate":60.0},
            {"id":4,"name":"vt-123-abcdef12","width":1920,"height":1200,"refreshRate":60.00000,"scale":1}
        ]"#;
        let monitors = parse_monitors(json).unwrap();
        assert_eq!(monitors.len(), 2);
        assert_eq!(monitors[0].name, "DP-2");
        assert_eq!(monitors[1].width, 1920);
        assert_eq!(monitors[1].height, 1200);
        assert_eq!(monitors[1].refresh_rate, 60.0);
        assert!(parse_monitors("not json").is_err());
    }

    #[test]
    fn validates_scales() {
        for scale in [1.0, 1.25, 1.5, 2.0, 2.5, 3.0] {
            assert!(validate_scale(scale).is_ok(), "{scale}");
        }
        for scale in [
            0.0,
            -1.0,
            0.999,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            3.0001,
            10.0,
        ] {
            assert!(validate_scale(scale).is_err(), "should reject {scale}");
        }
        assert_eq!(format_scale(1.0), "1");
        assert_eq!(format_scale(1.5), "1.5");
        assert_eq!(format_scale(1.25), "1.25");
    }

    #[test]
    fn monitor_lua_includes_requested_scale_and_position() {
        let lua = monitor_lua("vt-tablet", "1920x1200@60", 1.5, "auto").unwrap();
        assert_eq!(
            lua,
            "hl.monitor({ output = \"vt-tablet\", mode = \"1920x1200@60\", position = \"auto\", scale = 1.5 })"
        );
        let lua_pos = monitor_lua("vt-tablet", "1920x1200@60", 2.0, "1920x-100").unwrap();
        assert_eq!(
            lua_pos,
            "hl.monitor({ output = \"vt-tablet\", mode = \"1920x1200@60\", position = \"1920x-100\", scale = 2 })"
        );
        let lua_one = monitor_lua("vt-tablet", "1920x1200@60", 1.0, "auto").unwrap();
        assert!(lua_one.contains("scale = 1 }"), "{lua_one}");
        assert!(monitor_lua("vt-tablet", "1920x1200@60", 0.5, "auto").is_err());
        assert!(monitor_lua("vt-tablet", "1920x1200@60", 4.0, "auto").is_err());
        assert!(monitor_lua("DP-2", "1920x1200@60", 1.5, "auto").is_err());
        assert!(monitor_lua("vt-tablet", "1920x1200@60", 1.5, "1920;rm").is_err());
        assert!(monitor_lua("vt-tablet", "1920x1200@60", 1.5, "auto\" }); evil").is_err());
    }

    #[test]
    fn validates_positions() {
        for position in ["auto", "0x0", "1920x0", "-1920x0", "-1920x-100", "0x1080"] {
            assert!(validate_position(position).is_ok(), "{position}");
        }
        for position in [
            "",
            "left",
            "1920",
            "1920x",
            "x0",
            "1920x0x1",
            "1920X0",
            "1920,0",
            "1920xabc",
            "1920;rm",
            "999999999999x0",
        ] {
            assert!(
                validate_position(position).is_err(),
                "should reject {position:?}"
            );
        }
        assert_eq!(format_position(1920, -100), "1920x-100");
    }

    #[test]
    fn validates_read_only_monitor_names() {
        for name in ["DP-2", "vt-123-abcd1234", "HDMI_A-1", "eDP-1"] {
            assert!(validate_monitor_name(name).is_ok(), "{name}");
        }
        for name in ["", "DP 2", "DP-2;rm", "DP-2/1", "a".repeat(65).as_str()] {
            assert!(
                validate_monitor_name(name).is_err(),
                "should reject {name:?}"
            );
        }
    }
}
