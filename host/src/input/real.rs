//! Real input backends: persistent-style Hyprland IPC (no hyprctl process per
//! event) plus uinput virtual mouse/keyboard, and the uinput virtual tablet.

use crate::hyprland;
use crate::input::backend::{
    InputBackend, PointerButton, PreparedBackend, ReleaseReason, TabletAction,
};
use crate::input::geometry::{InputGeometry, PenMapping};
use crate::input::host::ForceNoInput;
use crate::input::protocol::{InputAvailability, KeyPhase, Modifier};
use crate::input::uinput::{probe_uinput, UinputKeyboard, UinputMouse, UinputTablet};
use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

const IPC_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct HyprlandIpc {
    socket_path: PathBuf,
}

impl HyprlandIpc {
    pub fn discover() -> Result<Self> {
        let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .ok()
            .filter(|value| !value.is_empty())
            .context("HYPRLAND_INSTANCE_SIGNATURE is not set")?;
        let runtime = std::env::var("XDG_RUNTIME_DIR")
            .ok()
            .filter(|value| !value.is_empty())
            .context("XDG_RUNTIME_DIR is not set")?;
        let socket_path = Path::new(&runtime)
            .join("hypr")
            .join(signature)
            .join(".socket.sock");
        if !socket_path.exists() {
            bail!("Hyprland IPC socket not found at {}", socket_path.display());
        }
        Ok(Self { socket_path })
    }

    /// Read-only capability probe; never moves the cursor.
    pub fn probe() -> Result<Self> {
        let ipc = Self::discover()?;
        let response = ipc.request("repl return type(hl.dsp.cursor.move)")?;
        if !response.trim().contains("function") {
            bail!(
                "Hyprland cursor move dispatcher unavailable (probe returned `{}`)",
                response.trim()
            );
        }
        Ok(ipc)
    }

    fn request(&self, request: &str) -> Result<String> {
        let mut stream = UnixStream::connect(&self.socket_path).with_context(|| {
            format!(
                "failed to connect to Hyprland IPC socket {}",
                self.socket_path.display()
            )
        })?;
        stream.set_read_timeout(Some(IPC_TIMEOUT)).ok();
        stream.set_write_timeout(Some(IPC_TIMEOUT)).ok();
        stream
            .write_all(request.as_bytes())
            .context("failed to write Hyprland IPC request")?;
        stream.flush().ok();
        let mut response = String::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    response.push_str(&String::from_utf8_lossy(&buffer[..read]));
                    if response.len() > 64 * 1024 {
                        bail!("Hyprland IPC response too large");
                    }
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(error) => return Err(error).context("failed to read Hyprland IPC response"),
            }
        }
        Ok(response)
    }

    /// Hyprland 0.57.2 Lua dispatcher: `hl.dsp.cursor.move({ x = X, y = Y })`.
    pub fn cursor_move(&self, x: i32, y: i32) -> Result<()> {
        let request = format!("dispatch hl.dsp.cursor.move({{ x = {x}, y = {y} }})");
        let response = self.request(&request)?;
        let trimmed = response.trim();
        if trimmed != "ok" {
            bail!(
                "Hyprland cursor move failed at ({x},{y}): {}",
                if trimmed.is_empty() {
                    "empty response"
                } else {
                    trimmed
                }
            );
        }
        Ok(())
    }

    /// Associate the uinput tablet with an owned output (runtime-only config).
    pub fn associate_tablet_output(&self, device_name: &str, output: &str) -> Result<()> {
        hyprland::validate_output_name(output)?;
        if device_name.contains('"') || device_name.contains('\\') {
            bail!("invalid tablet device name");
        }
        let request =
            format!("eval hl.device({{ name = \"{device_name}\", output = \"{output}\" }})");
        let response = self.request(&request)?;
        let trimmed = response.trim();
        if trimmed != "ok" {
            bail!(
                "Hyprland tablet output association failed: {}",
                if trimmed.is_empty() {
                    "empty response"
                } else {
                    trimmed
                }
            );
        }
        Ok(())
    }
}

pub struct HyprlandPointerBackend {
    ipc: HyprlandIpc,
    mouse: UinputMouse,
}

impl HyprlandPointerBackend {
    fn create(ipc: HyprlandIpc) -> Result<Self> {
        let mouse = UinputMouse::create()?;
        Ok(Self { ipc, mouse })
    }

    fn move_cursor(&mut self, x: i32, y: i32) -> Result<()> {
        self.ipc.cursor_move(x, y)
    }

    fn button(&mut self, button: PointerButton, pressed: bool) -> Result<()> {
        self.mouse.button(button, pressed)
    }

    fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        self.mouse.scroll(dx, dy)
    }

    fn release_all(&mut self) -> Result<()> {
        self.mouse.release_all()
    }
}

impl Drop for HyprlandPointerBackend {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}

pub struct UinputTabletBackend {
    tablet: UinputTablet,
}

impl UinputTabletBackend {
    fn apply(&mut self, action: &TabletAction) -> Result<()> {
        self.tablet.apply(action)
    }

    fn release_all(&mut self) -> Result<()> {
        self.tablet.release_all()
    }
}

impl Drop for UinputTabletBackend {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}

struct TabletKey {
    mapping: PenMapping,
    max_x: i32,
    max_y: i32,
}

pub struct RealBackend {
    ipc: Option<HyprlandIpc>,
    uinput_ok: bool,
    hypr_reason: Option<String>,
    uinput_reason: Option<String>,
    capabilities: InputAvailability,
    pointer: Option<HyprlandPointerBackend>,
    /// Single shared uinput keyboard for touch modifiers and keyboard input.
    keyboard: Option<UinputKeyboard>,
    tablet: Option<UinputTabletBackend>,
    tablet_key: Option<TabletKey>,
    force: ForceNoInput,
}

impl RealBackend {
    /// Probe `/dev/uinput` and Hyprland IPC without creating devices or moving
    /// the cursor.
    pub fn probe() -> Self {
        Self::probe_with_force(ForceNoInput::None)
    }

    /// Probe with deterministic test overrides. Forced-unavailable backends
    /// are skipped/masked and never create devices.
    pub fn probe_with_force(force: ForceNoInput) -> Self {
        if force == ForceNoInput::All {
            return Self {
                ipc: None,
                uinput_ok: false,
                hypr_reason: None,
                uinput_reason: None,
                capabilities: InputAvailability::none(),
                pointer: None,
                keyboard: None,
                tablet: None,
                tablet_key: None,
                force,
            };
        }
        let (uinput_ok, uinput_reason) = match probe_uinput() {
            Ok(()) => (true, None),
            Err(error) => (false, Some(format!("{error:#}"))),
        };
        let (ipc, hypr_reason) = match HyprlandIpc::probe() {
            Ok(ipc) => (Some(ipc), None),
            Err(error) => (None, Some(format!("{error:#}"))),
        };
        let touch = uinput_ok && ipc.is_some() && !force.blocks_touch();
        let pen = uinput_ok && !force.blocks_pen();
        let keyboard = uinput_ok && !force.blocks_keyboard();
        let capabilities = InputAvailability {
            touch,
            pen,
            eraser: pen,
            keyboard,
            max_contacts: crate::input::protocol::MAX_CONTACTS_LIMIT,
        };
        Self {
            ipc,
            uinput_ok,
            hypr_reason,
            uinput_reason,
            capabilities,
            pointer: None,
            keyboard: None,
            tablet: None,
            tablet_key: None,
            force,
        }
    }

    pub fn reason(&self) -> String {
        let mut reasons = Vec::new();
        if self.force != ForceNoInput::None {
            reasons.push(format!(
                "forced unavailable by --force-no-input {}",
                self.force.as_str()
            ));
        }
        if let Some(reason) = &self.uinput_reason {
            reasons.push(reason.clone());
        }
        if let Some(reason) = &self.hypr_reason {
            if self.capabilities.pen || self.capabilities.keyboard {
                reasons.push(format!("touch unavailable: {reason}"));
            } else {
                reasons.push(reason.clone());
            }
        }
        if reasons.is_empty() {
            if self.capabilities.touch || self.capabilities.pen || self.capabilities.keyboard {
                "ready".to_string()
            } else {
                "no input backend available".to_string()
            }
        } else {
            reasons.join("; ")
        }
    }

    fn ensure_keyboard(&mut self) -> bool {
        if self.keyboard.is_some() {
            return true;
        }
        match UinputKeyboard::create() {
            Ok(keyboard) => {
                self.keyboard = Some(keyboard);
                self.capabilities.keyboard = !self.force.blocks_keyboard();
                true
            }
            Err(error) => {
                self.capabilities.keyboard = false;
                self.uinput_reason = Some(format!("{error:#}"));
                false
            }
        }
    }

    fn ensure_tablet(&mut self, mapping: PenMapping, max_x: i32, max_y: i32) -> bool {
        let needs_recreate = match &self.tablet_key {
            Some(key) => key.mapping != mapping || key.max_x != max_x || key.max_y != max_y,
            None => true,
        };
        if needs_recreate {
            // Release/destroy the old device before creating its replacement.
            self.tablet = None;
            self.tablet_key = None;
            match UinputTablet::create(max_x, max_y, mapping) {
                Ok(tablet) => {
                    self.tablet = Some(UinputTabletBackend { tablet });
                    self.tablet_key = Some(TabletKey {
                        mapping,
                        max_x,
                        max_y,
                    });
                    self.capabilities.pen = !self.force.blocks_pen();
                    self.capabilities.eraser = self.capabilities.pen;
                    true
                }
                Err(error) => {
                    self.capabilities.pen = false;
                    self.capabilities.eraser = false;
                    self.uinput_reason = Some(format!("{error:#}"));
                    false
                }
            }
        } else {
            self.tablet.is_some()
        }
    }
}

impl InputBackend for RealBackend {
    fn capabilities(&self) -> InputAvailability {
        self.capabilities
    }

    fn prepare_geometry(
        &mut self,
        geometry: &InputGeometry,
        output_name: Option<&str>,
    ) -> PreparedBackend {
        if !self.force.blocks_touch() && self.capabilities.touch && self.pointer.is_none() {
            if let Some(ipc) = self.ipc.clone() {
                match HyprlandPointerBackend::create(ipc) {
                    Ok(pointer) => self.pointer = Some(pointer),
                    Err(error) => {
                        self.capabilities.touch = false;
                        self.hypr_reason = Some(format!("{error:#}"));
                    }
                }
            } else {
                self.capabilities.touch = false;
            }
        }

        // One shared keyboard device serves touch modifiers and key messages.
        if self.uinput_ok
            && (self.capabilities.keyboard || self.pointer.is_some())
            && !self.ensure_keyboard()
        {
            self.capabilities.keyboard = false;
        }

        let mut pen_mapping = None;
        if self.uinput_ok && !self.force.blocks_pen() {
            let output_assoc = output_name.and_then(|output| {
                self.ipc
                    .as_ref()
                    .map(|ipc| (ipc.clone(), output.to_string()))
            });
            let mut chose_output = false;
            if let Some((ipc, output)) = output_assoc {
                let out_max_x = geometry.pen_size.width.max(1) as i32 - 1;
                let out_max_y = geometry.pen_size.height.max(1) as i32 - 1;
                // Create the device before associating it so Hyprland's
                // runtime device rule applies to a live input device.
                if self.ensure_tablet(PenMapping::Output, out_max_x, out_max_y)
                    && ipc
                        // Hyprland normalizes input device names to lowercase
                        // with spaces replaced by dashes; hl.device matches
                        // against that normalized name, not the uinput name.
                        .associate_tablet_output("virtual-tablet-stylus", &output)
                        .is_ok()
                {
                    chose_output = true;
                    pen_mapping = Some(PenMapping::Output);
                }
            }
            if !chose_output
                && self.uinput_ok
                && !self.force.blocks_pen()
                && self.ensure_tablet(
                    PenMapping::Layout,
                    geometry.layout.span_x(),
                    geometry.layout.span_y(),
                )
            {
                pen_mapping = Some(PenMapping::Layout);
            }
        }

        PreparedBackend {
            availability: self.capabilities,
            pen_mapping,
        }
    }

    fn start_session(&mut self, _session_id: &str) {}

    fn pointer_move(&mut self, x: i32, y: i32) -> Result<()> {
        let pointer = self
            .pointer
            .as_mut()
            .context("touch pointer backend is unavailable")?;
        pointer.move_cursor(x, y)
    }

    fn pointer_button(&mut self, button: PointerButton, pressed: bool) -> Result<()> {
        let pointer = self
            .pointer
            .as_mut()
            .context("touch pointer backend is unavailable")?;
        pointer.button(button, pressed)
    }

    fn modifiers(&mut self, keys: &[Modifier], pressed: bool) -> Result<()> {
        let keyboard = self
            .keyboard
            .as_mut()
            .context("touch modifier backend is unavailable")?;
        keyboard.modifiers(keys, pressed)
    }

    fn tablet(&mut self, action: &TabletAction) -> Result<()> {
        let tablet = self
            .tablet
            .as_mut()
            .context("tablet backend is unavailable")?;
        tablet.apply(action)
    }

    fn key(&mut self, keycode: u32, phase: KeyPhase, modifiers: &[Modifier]) -> Result<()> {
        let keyboard = self
            .keyboard
            .as_mut()
            .context("keyboard backend is unavailable")?;
        keyboard.key_event(keycode, phase, modifiers)
    }

    fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        let pointer = self
            .pointer
            .as_mut()
            .context("touch pointer backend is unavailable")?;
        pointer.scroll(dx, dy)
    }

    fn release_all(&mut self, _reason: ReleaseReason) -> Result<()> {
        let mut first_error = None;
        if let Some(pointer) = self.pointer.as_mut() {
            if let Err(error) = pointer.release_all() {
                first_error = Some(error);
            }
        }
        if let Some(keyboard) = self.keyboard.as_mut() {
            if let Err(error) = keyboard.release_all() {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        if let Some(tablet) = self.tablet.as_mut() {
            if let Err(error) = tablet.release_all() {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        if let Some(error) = first_error {
            Err(error)
        } else {
            Ok(())
        }
    }
}
