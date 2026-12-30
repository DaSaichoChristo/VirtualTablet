//! Deterministic fake input sink writing the pinned JSONL action log.
//! Never opens `/dev/uinput` or Hyprland IPC.

use crate::input::backend::{
    InputBackend, PointerButton, PreparedBackend, ReleaseReason, TabletAction,
};
use crate::input::geometry::{InputGeometry, PenMapping};
use crate::input::protocol::{InputAvailability, KeyPhase, Modifier};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub fn open_action_log(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create input log directory {}", parent.display())
            })?;
        }
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("failed to open input log {}", path.display()))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to set permissions on input log {}", path.display()))?;
    Ok(file)
}

pub struct FakeBackend {
    writer: BufWriter<File>,
    seq: u64,
    session: String,
}

impl FakeBackend {
    pub fn open(path: &Path) -> Result<Self> {
        let file = open_action_log(path)?;
        Ok(Self {
            writer: BufWriter::new(file),
            seq: 0,
            session: String::new(),
        })
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn write_record(&mut self, mut record: Value) {
        if let Value::Object(map) = &mut record {
            map.insert("seq".to_string(), json!(self.next_seq()));
            map.insert("session".to_string(), json!(self.session));
        } else {
            return;
        }
        if serde_json::to_writer(&mut self.writer, &record).is_err() {
            return;
        }
        let _ = self.writer.write_all(b"\n");
        let _ = self.writer.flush();
    }
}

impl InputBackend for FakeBackend {
    fn capabilities(&self) -> InputAvailability {
        InputAvailability::fake()
    }

    fn prepare_geometry(
        &mut self,
        _geometry: &InputGeometry,
        _output_name: Option<&str>,
    ) -> PreparedBackend {
        PreparedBackend {
            availability: InputAvailability::fake(),
            pen_mapping: Some(PenMapping::Output),
        }
    }

    fn start_session(&mut self, session_id: &str) {
        self.session = session_id.to_string();
    }

    fn pointer_move(&mut self, x: i32, y: i32) -> Result<()> {
        self.write_record(json!({
            "action": "pointer_move",
            "x": x,
            "y": y,
        }));
        Ok(())
    }

    fn pointer_button(&mut self, button: PointerButton, pressed: bool) -> Result<()> {
        self.write_record(json!({
            "action": "pointer_button",
            "button": button.as_str(),
            "pressed": pressed,
        }));
        Ok(())
    }

    fn modifiers(&mut self, keys: &[Modifier], pressed: bool) -> Result<()> {
        let names: Vec<&str> = keys.iter().map(|key| key.as_str()).collect();
        self.write_record(json!({
            "action": "modifiers",
            "keys": names,
            "pressed": pressed,
        }));
        Ok(())
    }

    fn tablet(&mut self, action: &TabletAction) -> Result<()> {
        self.write_record(json!({
            "action": "tablet",
            "tool": action.tool.as_str(),
            "phase": action.phase.as_str(),
            "x": action.x,
            "y": action.y,
            "pressure": action.pressure,
            "tilt_x": action.tilt_x,
            "tilt_y": action.tilt_y,
            "mapping": action.mapping.as_str(),
        }));
        Ok(())
    }

    fn key(&mut self, keycode: u32, phase: KeyPhase, modifiers: &[Modifier]) -> Result<()> {
        let names: Vec<&str> = modifiers.iter().map(|key| key.as_str()).collect();
        self.write_record(json!({
            "action": "key",
            "keycode": keycode,
            "phase": phase.as_str(),
            "modifiers": names,
        }));
        Ok(())
    }

    fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        self.write_record(json!({
            "action": "scroll",
            "dx": dx,
            "dy": dy,
        }));
        Ok(())
    }

    fn release_all(&mut self, reason: ReleaseReason) -> Result<()> {
        self.write_record(json!({
            "action": "release_all",
            "reason": reason.as_str(),
        }));
        Ok(())
    }
}
