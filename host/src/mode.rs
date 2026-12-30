//! Resolution and refresh-rate negotiation from tablet capabilities (M3).
//!
//! The selection itself is pure and side-effect free so it can be unit tested
//! without Hyprland, ADB or a tablet. `server` calls it after the client's
//! `hello` (authenticated) and before `stream_start`; the host then recreates
//! the virtual output between sessions if the negotiated mode changed.

use crate::protocol::DeviceInfo;
use anyhow::{bail, Result};

pub const FALLBACK_WIDTH: u32 = 1920;
pub const FALLBACK_HEIGHT: u32 = 1200;
pub const FALLBACK_FPS: u32 = 60;
pub const DEFAULT_TARGET_FPS: u32 = 60;

pub const MIN_WIDTH: u32 = 64;
pub const MAX_WIDTH: u32 = 7680;
pub const MIN_HEIGHT: u32 = 64;
pub const MAX_HEIGHT: u32 = 4320;
pub const MIN_FPS: u32 = 1;
pub const MAX_FPS: u32 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionMode {
    Auto,
    Native,
    Fixed,
}

impl ResolutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ResolutionMode::Auto => "auto",
            ResolutionMode::Native => "native",
            ResolutionMode::Fixed => "fixed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModePolicy {
    pub mode: ResolutionMode,
    /// Fixed-mode width (also the CLI default width).
    pub width: u32,
    /// Fixed-mode height (also the CLI default height).
    pub height: u32,
    /// Fixed-mode refresh rate.
    pub fps: u32,
    /// Cap for auto/native selections; never applied to fixed mode.
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    /// Desired refresh rate for auto/native selection.
    pub target_fps: u32,
}

impl Default for ModePolicy {
    fn default() -> Self {
        Self {
            mode: ResolutionMode::Auto,
            width: FALLBACK_WIDTH,
            height: FALLBACK_HEIGHT,
            fps: FALLBACK_FPS,
            max_width: None,
            max_height: None,
            target_fps: DEFAULT_TARGET_FPS,
        }
    }
}

impl ModePolicy {
    pub fn validate(&self) -> Result<()> {
        validate_dimensions(self.width, self.height)?;
        validate_fps(self.fps, "--fps")?;
        if let Some(max_width) = self.max_width {
            if !(MIN_WIDTH..=MAX_WIDTH).contains(&max_width) || !max_width.is_multiple_of(2) {
                bail!(
                    "--max-width must be an even value in {MIN_WIDTH}..={MAX_WIDTH} (got {max_width})"
                );
            }
        }
        if let Some(max_height) = self.max_height {
            if !(MIN_HEIGHT..=MAX_HEIGHT).contains(&max_height) || !max_height.is_multiple_of(2) {
                bail!(
                    "--max-height must be an even value in {MIN_HEIGHT}..={MAX_HEIGHT} (got {max_height})"
                );
            }
        }
        validate_fps(self.target_fps, "--target-fps")?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeOrigin {
    Fixed,
    /// Native tablet physical dimensions were used (with optional caps).
    Native,
    /// Auto could not use tablet dimensions and fell back to 1920x1200@60.
    AutoFallback,
    /// Provisional mode used before any client hello has been received.
    Provisional,
}

impl ModeOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            ModeOrigin::Fixed => "fixed",
            ModeOrigin::Native => "native",
            ModeOrigin::AutoFallback => "fallback",
            ModeOrigin::Provisional => "provisional",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedMode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub origin: ModeOrigin,
    pub fallback_reason: Option<String>,
}

impl SelectedMode {
    pub fn mode_string(&self) -> String {
        format!("{}x{}@{}", self.width, self.height, self.fps)
    }
}

pub fn validate_dimensions(width: u32, height: u32) -> Result<()> {
    if !(MIN_WIDTH..=MAX_WIDTH).contains(&width) || !(MIN_HEIGHT..=MAX_HEIGHT).contains(&height) {
        bail!(
            "unsupported size {width}x{height} (allowed: width {MIN_WIDTH}..{MAX_WIDTH}, height {MIN_HEIGHT}..{MAX_HEIGHT})"
        );
    }
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        bail!("width and height must be even for H.264 4:2:0 (got {width}x{height})");
    }
    Ok(())
}

pub fn validate_fps(fps: u32, flag: &str) -> Result<()> {
    if !(MIN_FPS..=MAX_FPS).contains(&fps) {
        bail!("{flag} must be between {MIN_FPS} and {MAX_FPS} (got {fps})");
    }
    Ok(())
}

/// Canonicalize a tablet-reported physical mode to landscape orientation
/// (`max(w,h) x min(w,h)`) and validate the even/range constraints. Unknown
/// (0), odd, or out-of-range values are not usable.
pub fn canonicalize_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    let (long, short) = (width.max(height), width.min(height));
    validate_dimensions(long, short)
        .ok()
        .map(|()| (long, short))
}

/// Validate a tablet-reported physical mode as a landscape-canonical mode.
pub fn valid_device_dimensions(width: u32, height: u32) -> bool {
    canonicalize_dimensions(width, height).is_some()
}

/// Canonical landscape `(width, height)` from a hello's optional DeviceInfo
/// physical-mode fields. Returns `None` when the fields are missing/invalid.
pub fn canonicalize_device_dimensions(device: &DeviceInfo) -> Option<(u32, u32)> {
    canonicalize_dimensions(device.display_mode_width, device.display_mode_height)
}

fn cap_dimensions(width: u32, height: u32, policy: &ModePolicy) -> (u32, u32) {
    // Caps are upper bounds only: never enlarge a panel mode to the cap.
    let capped_width = policy
        .max_width
        .map_or(width, |max_width| width.min(max_width));
    let capped_height = policy
        .max_height
        .map_or(height, |max_height| height.min(max_height));
    (capped_width, capped_height)
}

fn rate_from_f64(rate: f64) -> Option<u32> {
    if !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    let rounded = rate.round();
    if (MIN_FPS as f64..=MAX_FPS as f64).contains(&rounded) {
        Some(rounded as u32)
    } else {
        None
    }
}

fn preferred_refresh(device: &DeviceInfo) -> Option<u32> {
    rate_from_f64(device.preferred_refresh_rate)
}

fn current_refresh(device: &DeviceInfo) -> Option<u32> {
    rate_from_f64(device.refresh_hz)
}

/// Pick supported refresh rate closest to `target_fps`; ties prefer 60 Hz,
/// then `preferred_refresh_rate`, then the lower rate.
///
/// If `supported_refresh_rates` is empty or contains no valid rate (finite,
/// positive, 1..=120), fall back to the tablet's current `refresh_hz`, then
/// `preferred_refresh_rate`, then `target_fps`.
pub fn select_refresh_rate(device: &DeviceInfo, target_fps: u32) -> (u32, &'static str) {
    let mut candidates: Vec<u32> = device
        .supported_refresh_rates
        .iter()
        .copied()
        .filter_map(rate_from_f64)
        .collect();
    candidates.sort_unstable();
    candidates.dedup();

    let preferred = preferred_refresh(device);
    if candidates.is_empty() {
        if let Some(current) = current_refresh(device) {
            return (current, "refresh_hz");
        }
        if let Some(preferred) = preferred {
            return (preferred, "preferred_refresh_rate");
        }
        return (target_fps.clamp(MIN_FPS, MAX_FPS), "target_fps");
    }

    let target = target_fps as f64;
    let chosen = candidates
        .into_iter()
        .min_by(|a, b| {
            let key = |rate: u32| {
                let distance = (rate as f64 - target).abs();
                (
                    distance,
                    if rate == 60 { 0u8 } else { 1u8 },
                    if Some(rate) == preferred { 0u8 } else { 1u8 },
                    rate,
                )
            };
            key(*a)
                .0
                .total_cmp(&key(*b).0)
                .then_with(|| key(*a).1.cmp(&key(*b).1))
                .then_with(|| key(*a).2.cmp(&key(*b).2))
                .then_with(|| key(*a).3.cmp(&key(*b).3))
        })
        .expect("non-empty candidate list");
    let source = if chosen == 60 {
        "supported_refresh_rates (closest to target, 60 Hz tie preference)"
    } else {
        "supported_refresh_rates"
    };
    (chosen, source)
}

fn native_dimensions(device: &DeviceInfo) -> Option<(u32, u32)> {
    canonicalize_device_dimensions(device)
}

/// Resolve the mode for a hello. On `native`, invalid/missing tablet physical
/// dimensions are an error; on `auto` they fall back to 1920x1200@60.
pub fn select_mode(policy: &ModePolicy, device: &DeviceInfo) -> Result<SelectedMode> {
    policy.validate()?;
    match policy.mode {
        ResolutionMode::Fixed => Ok(SelectedMode {
            width: policy.width,
            height: policy.height,
            fps: policy.fps,
            origin: ModeOrigin::Fixed,
            fallback_reason: None,
        }),
        ResolutionMode::Auto => match native_dimensions(device) {
            Some((width, height)) => {
                let (width, height) = cap_dimensions(width, height, policy);
                let (fps, _) = select_refresh_rate(device, policy.target_fps);
                Ok(SelectedMode {
                    width,
                    height,
                    fps,
                    origin: ModeOrigin::Native,
                    fallback_reason: None,
                })
            }
            None => {
                let (width, height) = cap_dimensions(FALLBACK_WIDTH, FALLBACK_HEIGHT, policy);
                Ok(SelectedMode {
                    width,
                    height,
                    fps: FALLBACK_FPS,
                    origin: ModeOrigin::AutoFallback,
                    fallback_reason: Some(format!(
                        "tablet reported no valid physical mode ({}x{}); using fallback {}x{}@{}",
                        device.display_mode_width,
                        device.display_mode_height,
                        width,
                        height,
                        FALLBACK_FPS
                    )),
                })
            }
        },
        ResolutionMode::Native => {
            let Some((width, height)) = native_dimensions(device) else {
                bail!(
                    "native mode requires valid tablet physical dimensions (display_mode_width/display_mode_height); tablet reported {}x{} (need even dimensions in {}..{} x {}..{})",
                    device.display_mode_width,
                    device.display_mode_height,
                    MIN_WIDTH,
                    MAX_WIDTH,
                    MIN_HEIGHT,
                    MAX_HEIGHT
                );
            };
            let (width, height) = cap_dimensions(width, height, policy);
            let (fps, _) = select_refresh_rate(device, policy.target_fps);
            Ok(SelectedMode {
                width,
                height,
                fps,
                origin: ModeOrigin::Native,
                fallback_reason: None,
            })
        }
    }
}

/// Mode created at startup before a tablet says hello. Fixed modes are exact;
/// auto/native start with the capped 1920x1200@60 fallback and are replaced
/// after negotiation if needed.
pub fn provisional_mode(policy: &ModePolicy) -> SelectedMode {
    match policy.mode {
        ResolutionMode::Fixed => SelectedMode {
            width: policy.width,
            height: policy.height,
            fps: policy.fps,
            origin: ModeOrigin::Fixed,
            fallback_reason: None,
        },
        ResolutionMode::Auto | ResolutionMode::Native => {
            let (width, height) = cap_dimensions(FALLBACK_WIDTH, FALLBACK_HEIGHT, policy);
            SelectedMode {
                width,
                height,
                fps: FALLBACK_FPS,
                origin: ModeOrigin::Provisional,
                fallback_reason: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(width: u32, height: u32, rates: &[f64], preferred: f64) -> DeviceInfo {
        DeviceInfo {
            manufacturer: "XP-Pen".to_string(),
            model: "MNP1095".to_string(),
            android_release: "14".to_string(),
            sdk: 34,
            display_width: 1200,
            display_height: 1920,
            refresh_hz: 90.0,
            display_mode_width: width,
            display_mode_height: height,
            supported_refresh_rates: rates.to_vec(),
            preferred_refresh_rate: preferred,
        }
    }

    #[test]
    fn fixed_mode_uses_exact_requested_values_and_ignores_device_and_caps() {
        let policy = ModePolicy {
            mode: ResolutionMode::Fixed,
            width: 1280,
            height: 720,
            fps: 30,
            max_width: Some(640),
            max_height: Some(480),
            target_fps: 90,
        };
        let selected = select_mode(&policy, &device(1920, 1200, &[60.0, 90.0], 60.0)).unwrap();
        assert_eq!(
            (selected.width, selected.height, selected.fps),
            (1280, 720, 30)
        );
        assert_eq!(selected.origin, ModeOrigin::Fixed);
        assert!(selected.fallback_reason.is_none());
    }

    #[test]
    fn auto_uses_valid_native_dimensions_and_caps_them() {
        let policy = ModePolicy::default();
        let selected = select_mode(&policy, &device(1920, 1200, &[60.0, 90.0], 60.0)).unwrap();
        assert_eq!(
            (selected.width, selected.height, selected.fps),
            (1920, 1200, 60)
        );
        assert_eq!(selected.origin, ModeOrigin::Native);

        let capped = ModePolicy {
            max_width: Some(1600),
            max_height: Some(1000),
            ..ModePolicy::default()
        };
        let selected = select_mode(&capped, &device(1920, 1200, &[60.0, 90.0], 60.0)).unwrap();
        assert_eq!((selected.width, selected.height), (1600, 1000));
        assert_eq!(selected.origin, ModeOrigin::Native);

        // Caps larger than the panel must never upscale it.
        let generous = ModePolicy {
            max_width: Some(3840),
            max_height: Some(2160),
            ..ModePolicy::default()
        };
        let selected = select_mode(&generous, &device(1920, 1200, &[60.0], 60.0)).unwrap();
        assert_eq!((selected.width, selected.height), (1920, 1200));
    }

    #[test]
    fn tablet_physical_dimensions_are_canonicalized_to_landscape() {
        assert_eq!(canonicalize_dimensions(1200, 1920), Some((1920, 1200)));
        assert_eq!(canonicalize_dimensions(1920, 1200), Some((1920, 1200)));
        assert_eq!(canonicalize_dimensions(0, 1920), None);
        assert_eq!(canonicalize_dimensions(1200, 1921), None);

        let policy = ModePolicy::default();
        let portrait = device(1200, 1920, &[60.0, 90.0], 60.0);
        let selected = select_mode(&policy, &portrait).unwrap();
        assert_eq!(
            (selected.width, selected.height, selected.fps),
            (1920, 1200, 60)
        );
        assert_eq!(selected.origin, ModeOrigin::Native);
    }

    #[test]
    fn native_requires_valid_even_tablet_dimensions() {
        let policy = ModePolicy {
            mode: ResolutionMode::Native,
            ..ModePolicy::default()
        };
        for (width, height) in [
            (0, 0),
            (1920, 0),
            (0, 1200),
            (1921, 1200),
            (1920, 1201),
            (32, 32),
        ] {
            let error = select_mode(&policy, &device(width, height, &[60.0], 60.0)).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("native mode requires valid tablet physical dimensions"),
                "{error}"
            );
        }
        let selected = select_mode(&policy, &device(1920, 1200, &[60.0, 90.0], 60.0)).unwrap();
        assert_eq!(
            (selected.width, selected.height, selected.fps),
            (1920, 1200, 60)
        );
    }

    #[test]
    fn auto_falls_back_to_1920x1200_at_60_when_native_is_invalid() {
        let policy = ModePolicy::default();
        for (width, height) in [(0, 0), (1921, 1200), (1920, 1200)] {
            let mut dev = device(width, height, &[90.0], 90.0);
            if width == 1920 && height == 1200 {
                // Make the mode explicitly unusable to exercise fallback too.
                dev.display_mode_height = 0;
            }
            let selected = select_mode(&policy, &dev).unwrap();
            assert_eq!(
                (selected.width, selected.height, selected.fps),
                (1920, 1200, 60)
            );
            assert_eq!(selected.origin, ModeOrigin::AutoFallback);
            assert!(selected.fallback_reason.is_some());
        }
    }

    #[test]
    fn auto_fallback_respects_caps() {
        let policy = ModePolicy {
            max_width: Some(1280),
            max_height: Some(800),
            ..ModePolicy::default()
        };
        let selected = select_mode(&policy, &device(0, 0, &[], 0.0)).unwrap();
        assert_eq!(
            (selected.width, selected.height, selected.fps),
            (1280, 800, 60)
        );
        assert_eq!(selected.origin, ModeOrigin::AutoFallback);
    }

    #[test]
    fn refresh_choice_is_closest_to_target_and_prefers_60_on_ties() {
        let mut dev = device(1920, 1200, &[90.0, 60.0], 90.0);
        assert_eq!(
            select_refresh_rate(&dev, 60),
            (
                60,
                "supported_refresh_rates (closest to target, 60 Hz tie preference)"
            )
        );
        assert_eq!(
            select_refresh_rate(&dev, 75).0,
            60,
            "tie between 60 and 90 should prefer 60"
        );
        assert_eq!(select_refresh_rate(&dev, 80).0, 90);
        assert_eq!(select_refresh_rate(&dev, 90).0, 90);

        dev.supported_refresh_rates = vec![90.0, 120.0];
        assert_eq!(select_refresh_rate(&dev, 60).0, 90);
        let prefix = select_refresh_rate(&dev, 60);
        assert!(!prefix.1.contains("60 Hz"));
        // Target 105 is tied between 90 and 120; no 60 and preferred=90 wins.
        assert_eq!(select_refresh_rate(&dev, 105).0, 90);
    }

    #[test]
    fn refresh_falls_back_to_current_refresh_then_preferred_then_target() {
        let mut dev = device(1920, 1200, &[], 90.0);
        dev.refresh_hz = 75.0;
        assert_eq!(select_refresh_rate(&dev, 60), (75, "refresh_hz"));
        dev.refresh_hz = 0.0;
        assert_eq!(
            select_refresh_rate(&dev, 60),
            (90, "preferred_refresh_rate")
        );
        dev.preferred_refresh_rate = 0.0;
        assert_eq!(select_refresh_rate(&dev, 60), (60, "target_fps"));

        // Invalid / out-of-range lists are treated the same as an empty list.
        dev.preferred_refresh_rate = 120.0;
        dev.refresh_hz = 90.0;
        dev.supported_refresh_rates = vec![f64::NAN, 0.0, -60.0, 999.0];
        assert_eq!(select_refresh_rate(&dev, 60), (90, "refresh_hz"));
    }

    #[test]
    fn target_fps_changes_auto_native_selection() {
        let policy = ModePolicy {
            target_fps: 90,
            ..ModePolicy::default()
        };
        let selected = select_mode(&policy, &device(1920, 1200, &[60.0, 90.0], 60.0)).unwrap();
        assert_eq!(selected.fps, 90);
    }

    #[test]
    fn policy_validation_rejects_bad_caps_and_target_fps() {
        assert!(ModePolicy::default().validate().is_ok());
        assert!(ModePolicy {
            max_width: Some(1921),
            ..ModePolicy::default()
        }
        .validate()
        .is_err());
        assert!(ModePolicy {
            max_height: Some(32),
            ..ModePolicy::default()
        }
        .validate()
        .is_err());
        assert!(ModePolicy {
            target_fps: 121,
            ..ModePolicy::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn provisional_mode_is_fixed_or_capped_fallback() {
        let fixed = ModePolicy {
            mode: ResolutionMode::Fixed,
            width: 800,
            height: 600,
            fps: 30,
            ..ModePolicy::default()
        };
        assert_eq!(provisional_mode(&fixed).mode_string(), "800x600@30");
        assert_eq!(provisional_mode(&fixed).origin, ModeOrigin::Fixed);
        let auto = ModePolicy {
            max_width: Some(1280),
            ..ModePolicy::default()
        };
        let provisional = provisional_mode(&auto);
        assert_eq!(provisional.mode_string(), "1280x1200@60");
        assert_eq!(provisional.origin, ModeOrigin::Provisional);
    }
}
