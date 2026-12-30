//! CLI input configuration and host-run-scoped backend owner.

use crate::input::backend::{InputBackend, PreparedBackend};
use crate::input::fake::FakeBackend;
use crate::input::geometry::InputGeometry;
use crate::input::protocol::{InputAvailability, MAX_CONTACTS_LIMIT};
use crate::input::real::RealBackend;
use anyhow::{bail, Result};
use std::path::Path;
use std::sync::Mutex;

/// Deterministic backend-unavailability override for tests. Distinct from
/// `--input off`: the host still negotiates/probes normally and video streams,
/// but the selected backend capability is reported unavailable and omitted
/// from the grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ForceNoInput {
    #[default]
    None,
    Touch,
    Pen,
    Keyboard,
    All,
}

impl ForceNoInput {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "touch" => Some(ForceNoInput::Touch),
            "pen" => Some(ForceNoInput::Pen),
            "keyboard" => Some(ForceNoInput::Keyboard),
            "all" => Some(ForceNoInput::All),
            "none" => Some(ForceNoInput::None),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ForceNoInput::None => "none",
            ForceNoInput::Touch => "touch",
            ForceNoInput::Pen => "pen",
            ForceNoInput::Keyboard => "keyboard",
            ForceNoInput::All => "all",
        }
    }

    pub fn blocks_touch(self) -> bool {
        matches!(self, ForceNoInput::Touch | ForceNoInput::All)
    }

    pub fn blocks_pen(self) -> bool {
        matches!(self, ForceNoInput::Pen | ForceNoInput::All)
    }

    pub fn blocks_keyboard(self) -> bool {
        matches!(self, ForceNoInput::Keyboard | ForceNoInput::All)
    }

    pub fn apply(self, availability: InputAvailability) -> InputAvailability {
        let mut out = availability;
        if self.blocks_touch() {
            out.touch = false;
        }
        if self.blocks_pen() {
            out.pen = false;
            out.eraser = false;
        }
        if self.blocks_keyboard() {
            out.keyboard = false;
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSwitch {
    Auto,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSink {
    Auto,
    Fake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PalmRejection {
    Pen,
    Off,
}

#[derive(Debug, Clone)]
pub struct InputConfig {
    pub input: InputSwitch,
    pub sink: InputSink,
    pub log: Option<std::path::PathBuf>,
    pub palm_rejection: PalmRejection,
    pub palm_guard_ms: u64,
    pub scroll_threshold_px: u32,
    pub force_no_input: ForceNoInput,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            input: InputSwitch::Auto,
            sink: InputSink::Auto,
            log: None,
            palm_rejection: PalmRejection::Pen,
            palm_guard_ms: 150,
            scroll_threshold_px: 4,
            force_no_input: ForceNoInput::None,
        }
    }
}

impl InputConfig {
    pub fn disabled() -> Self {
        Self {
            input: InputSwitch::Off,
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.palm_guard_ms > 2000 {
            bail!(
                "--palm-guard-ms must be between 0 and 2000 (got {})",
                self.palm_guard_ms
            );
        }
        if self.scroll_threshold_px > 10_000 {
            bail!(
                "--scroll-threshold-px must be between 0 and 10000 (got {})",
                self.scroll_threshold_px
            );
        }
        if self.sink == InputSink::Fake && self.log.is_none() {
            bail!("--input-sink fake requires --input-log PATH");
        }
        Ok(())
    }

    pub fn enabled(&self) -> bool {
        self.input == InputSwitch::Auto
    }
}

struct DisabledBackend;

impl InputBackend for DisabledBackend {
    fn capabilities(&self) -> InputAvailability {
        InputAvailability::none()
    }

    fn pointer_move(&mut self, _x: i32, _y: i32) -> Result<()> {
        Ok(())
    }

    fn pointer_button(
        &mut self,
        _button: crate::input::backend::PointerButton,
        _pressed: bool,
    ) -> Result<()> {
        Ok(())
    }

    fn modifiers(
        &mut self,
        _keys: &[crate::input::protocol::Modifier],
        _pressed: bool,
    ) -> Result<()> {
        Ok(())
    }

    fn tablet(&mut self, _action: &crate::input::backend::TabletAction) -> Result<()> {
        Ok(())
    }

    fn key(
        &mut self,
        _keycode: u32,
        _phase: crate::input::protocol::KeyPhase,
        _modifiers: &[crate::input::protocol::Modifier],
    ) -> Result<()> {
        Ok(())
    }

    fn scroll(&mut self, _dx: i32, _dy: i32) -> Result<()> {
        Ok(())
    }

    fn release_all(&mut self, _reason: crate::input::backend::ReleaseReason) -> Result<()> {
        Ok(())
    }
}

pub struct InputHost {
    config: InputConfig,
    backend: Mutex<Box<dyn InputBackend + Send>>,
}

impl std::fmt::Debug for InputHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputHost")
            .field("config", &self.config)
            .finish()
    }
}

pub fn log_backend_line(availability: &InputAvailability, status: &str, reason: &str) {
    let reason = reason.replace(['\n', '\r'], " ");
    let keyboard = if status == "disabled" {
        "off"
    } else if availability.keyboard {
        "on"
    } else {
        "unavailable"
    };
    let gesture = if status != "disabled" && availability.touch {
        "scroll"
    } else {
        "off"
    };
    eprintln!(
        "input: backend touch={} pen={} eraser={} keyboard={} gesture={} max_contacts={} status={} reason={}",
        if availability.touch {
            "hyprland-pointer"
        } else {
            "unavailable"
        },
        if availability.pen {
            "uinput-tablet"
        } else {
            "unavailable"
        },
        if availability.eraser { "yes" } else { "no" },
        keyboard,
        gesture,
        MAX_CONTACTS_LIMIT,
        status,
        reason,
    );
}

impl InputHost {
    /// Initialize the host-run-scoped input backend. Probe failures degrade
    /// to video-only; only invalid fake-sink log paths return an error.
    pub fn initialize(config: InputConfig) -> Result<Self> {
        config.validate()?;
        if config.sink == InputSink::Fake {
            // Create/truncate the fake action log with 0600 even when input is
            // explicitly off, so flag preflight is deterministic.
            if let Some(path) = &config.log {
                let _ = crate::input::fake::open_action_log(path)?;
            }
        }
        if !config.enabled() {
            log_backend_line(&InputAvailability::none(), "disabled", "--input off");
            return Ok(Self {
                config,
                backend: Mutex::new(Box::new(DisabledBackend)),
            });
        }
        match config.sink {
            InputSink::Fake => {
                let path = config
                    .log
                    .as_ref()
                    .expect("validated fake sink requires input log");
                let fake = FakeBackend::open(path)?;
                let availability = config.force_no_input.apply(InputAvailability::fake());
                let ready = availability.touch || availability.pen || availability.keyboard;
                let reason = if config.force_no_input != ForceNoInput::None {
                    format!(
                        "fake-sink force-no-input={}",
                        config.force_no_input.as_str()
                    )
                } else {
                    "fake-sink".to_string()
                };
                log_backend_line(
                    &availability,
                    if ready { "ready" } else { "unavailable" },
                    &reason,
                );
                Ok(Self {
                    config,
                    backend: Mutex::new(Box::new(fake)),
                })
            }
            InputSink::Auto => {
                let real = RealBackend::probe_with_force(config.force_no_input);
                let availability = config.force_no_input.apply(real.capabilities());
                let reason = real.reason();
                let ready = availability.touch || availability.pen || availability.keyboard;
                log_backend_line(
                    &availability,
                    if ready { "ready" } else { "unavailable" },
                    &reason,
                );
                Ok(Self {
                    config,
                    backend: Mutex::new(Box::new(real)),
                })
            }
        }
    }

    pub fn disabled() -> Self {
        Self {
            config: InputConfig::disabled(),
            backend: Mutex::new(Box::new(DisabledBackend)),
        }
    }

    pub fn fake_for_tests(path: &Path) -> Result<Self> {
        let fake = FakeBackend::open(path)?;
        let config = InputConfig {
            input: InputSwitch::Auto,
            sink: InputSink::Fake,
            log: Some(path.to_path_buf()),
            ..InputConfig::default()
        };
        Ok(Self {
            config,
            backend: Mutex::new(Box::new(fake)),
        })
    }

    pub fn config(&self) -> &InputConfig {
        &self.config
    }

    pub fn prepare_session(
        &self,
        geometry: &InputGeometry,
        output_name: Option<&str>,
    ) -> PreparedBackend {
        let mut backend = self.backend.lock().unwrap();
        let mut prepared = backend.prepare_geometry(geometry, output_name);
        prepared.availability = self.config.force_no_input.apply(prepared.availability);
        if !prepared.availability.pen {
            prepared.pen_mapping = None;
        }
        prepared
    }

    pub fn backend(&self) -> &Mutex<Box<dyn InputBackend + Send>> {
        &self.backend
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn force_no_input_masks_only_the_selected_backends() {
        let fake = InputAvailability::fake();
        assert_eq!(ForceNoInput::None.apply(fake), fake);

        let touch = ForceNoInput::Touch.apply(fake);
        assert!(!touch.touch && touch.pen && touch.eraser && touch.keyboard);
        assert_eq!(touch.max_contacts, MAX_CONTACTS_LIMIT);

        let pen = ForceNoInput::Pen.apply(fake);
        assert!(pen.touch && !pen.pen && !pen.eraser && pen.keyboard);

        let keyboard = ForceNoInput::Keyboard.apply(fake);
        assert!(keyboard.touch && keyboard.pen && keyboard.eraser && !keyboard.keyboard);

        let all = ForceNoInput::All.apply(fake);
        assert!(!all.touch && !all.pen && !all.eraser && !all.keyboard);
    }

    #[test]
    fn force_parsing_is_explicit() {
        assert_eq!(ForceNoInput::parse("touch"), Some(ForceNoInput::Touch));
        assert_eq!(ForceNoInput::parse("pen"), Some(ForceNoInput::Pen));
        assert_eq!(
            ForceNoInput::parse("keyboard"),
            Some(ForceNoInput::Keyboard)
        );
        assert_eq!(ForceNoInput::parse("all"), Some(ForceNoInput::All));
        assert_eq!(ForceNoInput::parse("none"), Some(ForceNoInput::None));
        assert_eq!(ForceNoInput::parse(""), None);
        assert_eq!(ForceNoInput::parse("bogus"), None);
    }
}
