//! CLI input configuration and host-run-scoped backend owner.

use crate::input::backend::{InputBackend, PreparedBackend};
use crate::input::fake::FakeBackend;
use crate::input::geometry::InputGeometry;
use crate::input::protocol::{InputAvailability, MAX_CONTACTS_LIMIT};
use crate::input::real::RealBackend;
use anyhow::{bail, Result};
use std::path::Path;
use std::sync::Mutex;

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
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            input: InputSwitch::Auto,
            sink: InputSink::Auto,
            log: None,
            palm_rejection: PalmRejection::Pen,
            palm_guard_ms: 150,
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
    eprintln!(
        "input: backend touch={} pen={} eraser={} max_contacts={} status={} reason={}",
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
                log_backend_line(&InputAvailability::fake(), "ready", "fake-sink");
                Ok(Self {
                    config,
                    backend: Mutex::new(Box::new(fake)),
                })
            }
            InputSink::Auto => {
                let real = RealBackend::probe();
                let availability = real.capabilities();
                let reason = real.reason();
                let ready = availability.touch || availability.pen;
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
        backend.prepare_geometry(geometry, output_name)
    }

    pub fn backend(&self) -> &Mutex<Box<dyn InputBackend + Send>> {
        &self.backend
    }
}
