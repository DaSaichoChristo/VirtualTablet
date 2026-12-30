//! Backend-neutral input actions and the `InputBackend` trait.

use crate::input::geometry::{InputGeometry, PenMapping};
use crate::input::protocol::InputAvailability;
use crate::input::protocol::{InputPhase, InputTool, KeyPhase, Modifier};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButton {
    Left,
}

impl PointerButton {
    pub fn as_str(self) -> &'static str {
        match self {
            PointerButton::Left => "left",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseReason {
    SessionEnd,
    Disconnect,
    Bye,
    Stop,
    Superseded,
}

impl ReleaseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ReleaseReason::SessionEnd => "session_end",
            ReleaseReason::Disconnect => "disconnect",
            ReleaseReason::Bye => "bye",
            ReleaseReason::Stop => "stop",
            ReleaseReason::Superseded => "superseded",
        }
    }
}

/// High-level tablet sample delivered to the uinput tablet backend (or logged
/// by the fake sink). Values are already mapped/scaled to device units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabletAction {
    pub tool: InputTool,
    pub phase: InputPhase,
    pub x: i32,
    pub y: i32,
    pub pressure: u32,
    pub tilt_x: i32,
    pub tilt_y: i32,
    pub mapping: PenMapping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendAction {
    PointerMove {
        x: i32,
        y: i32,
    },
    PointerButton {
        button: PointerButton,
        pressed: bool,
    },
    Modifiers {
        keys: Vec<Modifier>,
        pressed: bool,
    },
    Tablet(TabletAction),
    Key {
        keycode: u32,
        phase: KeyPhase,
        modifiers: Vec<Modifier>,
    },
    Scroll {
        dx: i32,
        dy: i32,
    },
    ReleaseAll {
        reason: ReleaseReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedBackend {
    pub availability: InputAvailability,
    pub pen_mapping: Option<PenMapping>,
}

/// Host-run-scoped input backend. Implementations must be fail-safe: errors
/// are logged by the caller and never terminate the video session.
pub trait InputBackend: Send {
    fn capabilities(&self) -> InputAvailability;

    /// Prepare devices/geometry for a session. Default is capability-neutral.
    fn prepare_geometry(
        &mut self,
        geometry: &InputGeometry,
        output_name: Option<&str>,
    ) -> PreparedBackend {
        let _ = (geometry, output_name);
        PreparedBackend {
            availability: self.capabilities(),
            pen_mapping: None,
        }
    }

    fn start_session(&mut self, _session_id: &str) {}

    fn pointer_move(&mut self, x: i32, y: i32) -> Result<()>;

    fn pointer_button(&mut self, button: PointerButton, pressed: bool) -> Result<()>;

    fn modifiers(&mut self, keys: &[Modifier], pressed: bool) -> Result<()>;

    fn tablet(&mut self, action: &TabletAction) -> Result<()>;

    fn key(&mut self, keycode: u32, phase: KeyPhase, modifiers: &[Modifier]) -> Result<()>;

    fn scroll(&mut self, dx: i32, dy: i32) -> Result<()>;

    fn release_all(&mut self, reason: ReleaseReason) -> Result<()>;
}
