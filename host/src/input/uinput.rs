//! Minimal libc ioctl wrapper for ephemeral `/dev/uinput` devices.

use crate::input::backend::{PointerButton, TabletAction};
use crate::input::geometry::PenMapping;
use crate::input::protocol::{InputPhase, InputTool, KeyPhase, Modifier, MAX_EVDEV_KEYCODE};
use anyhow::{bail, Context, Result};
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_PRESSURE: u16 = 0x18;
const ABS_DISTANCE: u16 = 0x19;
const ABS_TILT_X: u16 = 0x1a;
const ABS_TILT_Y: u16 = 0x1b;

const BTN_LEFT: u16 = 0x110;
const BTN_TOOL_PEN: u16 = 0x140;
const BTN_TOOL_RUBBER: u16 = 0x141;
const BTN_TOUCH: u16 = 0x14a;
const BTN_STYLUS: u16 = 0x14b;
const BTN_STYLUS2: u16 = 0x14c;

const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_LEFTALT: u16 = 56;
const KEY_LEFTMETA: u16 = 125;

const INPUT_PROP_DIRECT: u16 = 0x01;
const BUS_USB: u16 = 0x03;
const UINPUT_MAX_NAME_SIZE: usize = 80;

/// libinput derives a tablet's physical size from ABS_X/ABS_Y resolution and
/// ignores tablets whose resolution is zero ("missing tablet capabilities:
/// resolution"). Use a plausible units/mm value so the device is accepted.
const TABLET_RESOLUTION_UNITS_PER_MM: i32 = 10;

// Linux uinput ioctl numbers (asm-generic/x86_64).
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;
const UI_SET_PROPBIT: libc::c_ulong = 0x4004_556e;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; UINPUT_MAX_NAME_SIZE],
    ff_effects_max: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: InputAbsInfo,
}

#[repr(C)]
struct InputEvent {
    time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

const _: () = assert!(std::mem::size_of::<UinputSetup>() == 92);
const _: () = assert!(std::mem::size_of::<UinputAbsSetup>() == 28);
const _: () = assert!(std::mem::size_of::<InputEvent>() == 24);

fn ioctl_int(fd: i32, request: libc::c_ulong, arg: u32) -> Result<()> {
    let result = unsafe { libc::ioctl(fd, request, arg as libc::c_ulong) };
    if result < 0 {
        bail!(
            "ioctl 0x{request:x} failed: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

fn ioctl_ptr<T>(fd: i32, request: libc::c_ulong, arg: &T) -> Result<()> {
    let result = unsafe { libc::ioctl(fd, request, arg as *const T as usize as libc::c_ulong) };
    if result < 0 {
        bail!(
            "ioctl 0x{request:x} failed: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

/// Check `/dev/uinput` writability without creating a device.
pub fn probe_uinput() -> Result<()> {
    let path = Path::new("/dev/uinput");
    match OpenOptions::new().write(true).open(path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!("/dev/uinput missing (uinput module not loaded?)")
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            bail!("/dev/uinput not writable (add user to input group with udev rule)")
        }
        Err(error) => bail!("/dev/uinput not writable: {error}"),
    }
}

struct UinputDevice {
    file: File,
}

impl UinputDevice {
    fn create(name: &str, configure: impl FnOnce(&File) -> Result<()>) -> Result<Self> {
        let mut options = OpenOptions::new();
        options
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
        let file = options
            .open("/dev/uinput")
            .with_context(|| "failed to open /dev/uinput".to_string())?;
        let fd = file.as_raw_fd();
        configure(&file)?;
        let mut setup = UinputSetup {
            id: InputId {
                bustype: BUS_USB,
                vendor: 0x1234,
                product: 0x5678,
                version: 1,
            },
            name: [0u8; UINPUT_MAX_NAME_SIZE],
            ff_effects_max: 0,
        };
        let bytes = name.as_bytes();
        let copy_len = bytes.len().min(UINPUT_MAX_NAME_SIZE - 1);
        setup.name[..copy_len].copy_from_slice(&bytes[..copy_len]);
        ioctl_ptr(fd, UI_DEV_SETUP, &setup)?;
        ioctl_int(fd, UI_DEV_CREATE, 0)?;
        Ok(Self { file })
    }

    fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    fn emit_group(&mut self, events: &[(u16, u16, i32)]) -> Result<()> {
        let mut raw = Vec::with_capacity((events.len() + 1) * std::mem::size_of::<InputEvent>());
        let zero = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        for &(type_, code, value) in events {
            let event = InputEvent {
                time: zero,
                type_,
                code,
                value,
            };
            let ptr = &event as *const InputEvent as *const u8;
            let bytes =
                unsafe { std::slice::from_raw_parts(ptr, std::mem::size_of::<InputEvent>()) };
            raw.extend_from_slice(bytes);
        }
        let sync = InputEvent {
            time: zero,
            type_: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        };
        let ptr = &sync as *const InputEvent as *const u8;
        let bytes = unsafe { std::slice::from_raw_parts(ptr, std::mem::size_of::<InputEvent>()) };
        raw.extend_from_slice(bytes);
        self.file
            .write_all(&raw)
            .context("failed to write uinput events")?;
        Ok(())
    }
}

impl Drop for UinputDevice {
    fn drop(&mut self) {
        unsafe {
            libc::ioctl(self.fd(), UI_DEV_DESTROY, 0);
        }
    }
}

fn set_evbit(fd: i32, ev: u16) -> Result<()> {
    ioctl_int(fd, UI_SET_EVBIT, ev as u32)
}

fn set_keybit(fd: i32, key: u16) -> Result<()> {
    ioctl_int(fd, UI_SET_KEYBIT, key as u32)
}

fn set_relbit(fd: i32, rel: u16) -> Result<()> {
    ioctl_int(fd, UI_SET_RELBIT, rel as u32)
}

fn set_absbit(
    fd: i32,
    abs: u16,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
) -> Result<()> {
    ioctl_int(fd, UI_SET_ABSBIT, abs as u32)?;
    let setup = UinputAbsSetup {
        code: abs,
        absinfo: InputAbsInfo {
            value: 0,
            minimum,
            maximum,
            fuzz,
            flat,
            resolution,
        },
    };
    ioctl_ptr(fd, UI_ABS_SETUP, &setup)
}

fn set_propbit(fd: i32, prop: u16) -> Result<()> {
    ioctl_int(fd, UI_SET_PROPBIT, prop as u32)
}

/// Pixels of scroll travel that produce one `REL_WHEEL`/`REL_HWHEEL` notch.
const SCROLL_PIXELS_PER_TICK: f64 = 32.0;

pub struct UinputMouse {
    device: UinputDevice,
    left_pressed: bool,
    scroll_rem_x: f64,
    scroll_rem_y: f64,
}

impl UinputMouse {
    pub fn create() -> Result<Self> {
        let device = UinputDevice::create("Virtual Tablet Pointer", |file| {
            let fd = file.as_raw_fd();
            set_evbit(fd, EV_SYN)?;
            set_evbit(fd, EV_KEY)?;
            set_evbit(fd, EV_REL)?;
            set_keybit(fd, BTN_LEFT)?;
            for axis in [REL_X, REL_Y, REL_WHEEL, REL_HWHEEL] {
                set_relbit(fd, axis)?;
            }
            Ok(())
        })
        .context("failed to create virtual pointer device")?;
        Ok(Self {
            device,
            left_pressed: false,
            scroll_rem_x: 0.0,
            scroll_rem_y: 0.0,
        })
    }

    pub fn button(&mut self, button: PointerButton, pressed: bool) -> Result<()> {
        match button {
            PointerButton::Left => {
                self.device
                    .emit_group(&[(EV_KEY, BTN_LEFT, i32::from(pressed))])?;
                self.left_pressed = pressed;
            }
        }
        Ok(())
    }

    /// Convert logical-pixel scroll deltas into `REL_WHEEL`/`REL_HWHEEL`
    /// notches, carrying sub-notch remainders until the next event.
    pub fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        self.scroll_rem_x += dx as f64;
        self.scroll_rem_y += dy as f64;
        let wheel_x = (self.scroll_rem_x / SCROLL_PIXELS_PER_TICK).trunc() as i32;
        let wheel_y = (self.scroll_rem_y / SCROLL_PIXELS_PER_TICK).trunc() as i32;
        if wheel_x == 0 && wheel_y == 0 {
            return Ok(());
        }
        self.scroll_rem_x -= wheel_x as f64 * SCROLL_PIXELS_PER_TICK;
        self.scroll_rem_y -= wheel_y as f64 * SCROLL_PIXELS_PER_TICK;
        let mut events = Vec::with_capacity(2);
        if wheel_x != 0 {
            events.push((EV_REL, REL_HWHEEL, wheel_x));
        }
        if wheel_y != 0 {
            events.push((EV_REL, REL_WHEEL, wheel_y));
        }
        self.device.emit_group(&events)
    }

    pub fn release_all(&mut self) -> Result<()> {
        self.scroll_rem_x = 0.0;
        self.scroll_rem_y = 0.0;
        if self.left_pressed {
            self.device.emit_group(&[(EV_KEY, BTN_LEFT, 0)])?;
            self.left_pressed = false;
        }
        Ok(())
    }
}

impl Drop for UinputMouse {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}

fn modifier_key(key: Modifier) -> u16 {
    match key {
        Modifier::Shift => KEY_LEFTSHIFT,
        Modifier::Ctrl => KEY_LEFTCTRL,
        Modifier::Alt => KEY_LEFTALT,
        Modifier::Meta => KEY_LEFTMETA,
    }
}

pub struct UinputKeyboard {
    device: UinputDevice,
    /// Press order is retained so release_all emits key-ups in reverse order.
    pressed: Vec<u16>,
}

impl UinputKeyboard {
    pub fn create() -> Result<Self> {
        let device = UinputDevice::create("Virtual Tablet Keyboard", |file| {
            let fd = file.as_raw_fd();
            set_evbit(fd, EV_SYN)?;
            set_evbit(fd, EV_KEY)?;
            // Full EV_KEY map: all valid evdev keycodes up to KEY_MAX.
            for key in 1..=MAX_EVDEV_KEYCODE as u16 {
                set_keybit(fd, key)?;
            }
            Ok(())
        })
        .context("failed to create virtual keyboard device")?;
        Ok(Self {
            device,
            pressed: Vec::new(),
        })
    }

    fn press(&mut self, code: u16) {
        if !self.pressed.contains(&code) {
            self.pressed.push(code);
        }
    }

    fn release(&mut self, code: u16) {
        if let Some(index) = self.pressed.iter().position(|pressed| *pressed == code) {
            self.pressed.remove(index);
        }
    }

    /// Inject one keyboard event, applying modifier deltas before the key
    /// itself. All changes are delivered as one SYN_REPORT group.
    pub fn key_event(
        &mut self,
        keycode: u32,
        phase: KeyPhase,
        modifiers: &[Modifier],
    ) -> Result<()> {
        if keycode == 0 || keycode > MAX_EVDEV_KEYCODE {
            bail!("invalid evdev keycode {keycode}");
        }
        let keycode = keycode as u16;
        let desired: BTreeSet<u16> = modifiers.iter().map(|key| modifier_key(*key)).collect();
        let current: BTreeSet<u16> = Modifier::ALL
            .iter()
            .map(|key| modifier_key(*key))
            .filter(|code| self.pressed.contains(code))
            .collect();
        let mut events = Vec::new();
        // Release removed modifiers in reverse order of their press order.
        let removed: Vec<u16> = self
            .pressed
            .iter()
            .rev()
            .copied()
            .filter(|code| current.contains(code) && !desired.contains(code))
            .collect();
        for code in removed {
            events.push((EV_KEY, code, 0));
            self.release(code);
        }
        // Press newly active modifiers in canonical order.
        for modifier in Modifier::ALL {
            let code = modifier_key(modifier);
            if desired.contains(&code) && !current.contains(&code) {
                events.push((EV_KEY, code, 1));
                self.press(code);
            }
        }
        match phase {
            KeyPhase::Down => {
                events.push((EV_KEY, keycode, 1));
                self.press(keycode);
            }
            KeyPhase::Up => {
                events.push((EV_KEY, keycode, 0));
                self.release(keycode);
            }
            KeyPhase::Repeat => {
                events.push((EV_KEY, keycode, 2));
            }
        }
        self.device.emit_group(&events)
    }

    pub fn modifiers(&mut self, keys: &[Modifier], pressed: bool) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut events = Vec::with_capacity(keys.len());
        for key in keys {
            let code = modifier_key(*key);
            events.push((EV_KEY, code, i32::from(pressed)));
            if pressed {
                self.press(code);
            } else {
                self.release(code);
            }
        }
        self.device.emit_group(&events)
    }

    pub fn release_all(&mut self) -> Result<()> {
        if self.pressed.is_empty() {
            return Ok(());
        }
        let events: Vec<(u16, u16, i32)> = self
            .pressed
            .iter()
            .rev()
            .map(|code| (EV_KEY, *code, 0))
            .collect();
        self.device.emit_group(&events)?;
        self.pressed.clear();
        Ok(())
    }
}

impl Drop for UinputKeyboard {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}

pub struct UinputTablet {
    device: UinputDevice,
    mapping: PenMapping,
    tool: Option<InputTool>,
    touching: bool,
}

impl UinputTablet {
    pub fn create(max_x: i32, max_y: i32, mapping: PenMapping) -> Result<Self> {
        let max_x = max_x.max(1);
        let max_y = max_y.max(1);
        let device = UinputDevice::create("Virtual Tablet Stylus", |file| {
            let fd = file.as_raw_fd();
            set_evbit(fd, EV_SYN)?;
            set_evbit(fd, EV_KEY)?;
            set_evbit(fd, EV_ABS)?;
            for key in [
                BTN_TOOL_PEN,
                BTN_TOOL_RUBBER,
                BTN_TOUCH,
                BTN_STYLUS,
                BTN_STYLUS2,
            ] {
                set_keybit(fd, key)?;
            }
            set_absbit(fd, ABS_X, 0, max_x, 0, 0, TABLET_RESOLUTION_UNITS_PER_MM)?;
            set_absbit(fd, ABS_Y, 0, max_y, 0, 0, TABLET_RESOLUTION_UNITS_PER_MM)?;
            set_absbit(fd, ABS_PRESSURE, 0, 8192, 0, 0, 0)?;
            set_absbit(fd, ABS_TILT_X, -9000, 9000, 0, 0, 0)?;
            set_absbit(fd, ABS_TILT_Y, -9000, 9000, 0, 0, 0)?;
            set_absbit(fd, ABS_DISTANCE, 0, 63, 0, 0, 0)?;
            set_propbit(fd, INPUT_PROP_DIRECT)?;
            Ok(())
        })
        .context("failed to create virtual tablet device")?;
        Ok(Self {
            device,
            mapping,
            tool: None,
            touching: false,
        })
    }

    pub fn mapping(&self) -> PenMapping {
        self.mapping
    }

    fn tool_button(tool: InputTool) -> u16 {
        match tool {
            InputTool::Eraser => BTN_TOOL_RUBBER,
            _ => BTN_TOOL_PEN,
        }
    }

    fn lift_tool_internal(&mut self) -> Result<()> {
        if let Some(tool) = self.tool {
            self.device.emit_group(&[
                (EV_ABS, ABS_PRESSURE, 0),
                (EV_ABS, ABS_DISTANCE, 0),
                (EV_KEY, BTN_TOUCH, 0),
            ])?;
            self.touching = false;
            self.device
                .emit_group(&[(EV_KEY, Self::tool_button(tool), 0)])?;
            self.tool = None;
        } else if self.touching {
            self.device.emit_group(&[
                (EV_ABS, ABS_PRESSURE, 0),
                (EV_ABS, ABS_DISTANCE, 0),
                (EV_KEY, BTN_TOUCH, 0),
            ])?;
            self.touching = false;
        }
        Ok(())
    }

    pub fn apply(&mut self, action: &TabletAction) -> Result<()> {
        match action.phase {
            InputPhase::Hover => {
                if self.tool.is_some_and(|tool| tool != action.tool) || self.touching {
                    self.lift_tool_internal()?;
                }
                let mut events = Vec::new();
                let entering = self.tool != Some(action.tool);
                if entering {
                    events.push((EV_KEY, Self::tool_button(action.tool), 1));
                    events.push((EV_KEY, BTN_TOUCH, 0));
                }
                events.push((EV_ABS, ABS_X, action.x));
                events.push((EV_ABS, ABS_Y, action.y));
                events.push((EV_ABS, ABS_TILT_X, action.tilt_x));
                events.push((EV_ABS, ABS_TILT_Y, action.tilt_y));
                events.push((EV_ABS, ABS_DISTANCE, 10));
                events.push((EV_ABS, ABS_PRESSURE, 0));
                self.device.emit_group(&events)?;
                self.tool = Some(action.tool);
                self.touching = false;
            }
            InputPhase::Down => {
                if self.tool.is_some_and(|tool| tool != action.tool) {
                    self.lift_tool_internal()?;
                }
                let mut events = Vec::new();
                if self.tool != Some(action.tool) {
                    events.push((EV_KEY, Self::tool_button(action.tool), 1));
                    self.tool = Some(action.tool);
                }
                events.push((EV_ABS, ABS_X, action.x));
                events.push((EV_ABS, ABS_Y, action.y));
                events.push((EV_ABS, ABS_TILT_X, action.tilt_x));
                events.push((EV_ABS, ABS_TILT_Y, action.tilt_y));
                events.push((EV_ABS, ABS_DISTANCE, 0));
                events.push((EV_ABS, ABS_PRESSURE, action.pressure as i32));
                events.push((EV_KEY, BTN_TOUCH, 1));
                self.device.emit_group(&events)?;
                self.touching = true;
            }
            InputPhase::Move => {
                if self.tool != Some(action.tool) {
                    self.tool = Some(action.tool);
                    self.device
                        .emit_group(&[(EV_KEY, Self::tool_button(action.tool), 1)])?;
                }
                let mut events = vec![
                    (EV_ABS, ABS_X, action.x),
                    (EV_ABS, ABS_Y, action.y),
                    (EV_ABS, ABS_TILT_X, action.tilt_x),
                    (EV_ABS, ABS_TILT_Y, action.tilt_y),
                    (EV_ABS, ABS_DISTANCE, 0),
                    (EV_ABS, ABS_PRESSURE, action.pressure as i32),
                ];
                if !self.touching {
                    events.push((EV_KEY, BTN_TOUCH, 1));
                    self.touching = true;
                }
                self.device.emit_group(&events)?;
            }
            InputPhase::Up | InputPhase::Cancel => {
                if self.tool.is_some() || self.touching {
                    self.device.emit_group(&[
                        (EV_ABS, ABS_PRESSURE, 0),
                        (EV_ABS, ABS_DISTANCE, 0),
                        (EV_KEY, BTN_TOUCH, 0),
                    ])?;
                    self.touching = false;
                    if let Some(tool) = self.tool.take() {
                        self.device
                            .emit_group(&[(EV_KEY, Self::tool_button(tool), 0)])?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn release_all(&mut self) -> Result<()> {
        self.lift_tool_internal()
    }
}

impl Drop for UinputTablet {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}
