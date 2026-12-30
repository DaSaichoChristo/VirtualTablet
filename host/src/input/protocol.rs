//! M4/M5 input protocol types: client `input` and `key` messages, capability
//! negotiation, and pure validation/clamping.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const INPUT_VERSION: u32 = 1;
pub const MAX_CONTACTS_LIMIT: u32 = 10;
pub const DEFAULT_MAX_CONTACTS: u32 = 10;
pub const COORDINATE_SPACE: &str = "video_content";
/// Largest Linux evdev keycode (`KEY_MAX`).
pub const MAX_EVDEV_KEYCODE: u32 = 0x2ff;

/// Valid Linux evdev keycode: `0..=0x2ff` excluding reserved code 0
/// (`KEY_RESERVED`).
pub fn is_valid_evdev_keycode(keycode: u32) -> bool {
    (1..=MAX_EVDEV_KEYCODE).contains(&keycode)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputTool {
    Touch,
    Pen,
    Eraser,
}

impl InputTool {
    pub fn as_str(self) -> &'static str {
        match self {
            InputTool::Touch => "touch",
            InputTool::Pen => "pen",
            InputTool::Eraser => "eraser",
        }
    }

    pub fn is_pen_like(self) -> bool {
        matches!(self, InputTool::Pen | InputTool::Eraser)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputPhase {
    Hover,
    Down,
    Move,
    Up,
    Cancel,
}

impl InputPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            InputPhase::Hover => "hover",
            InputPhase::Down => "down",
            InputPhase::Move => "move",
            InputPhase::Up => "up",
            InputPhase::Cancel => "cancel",
        }
    }

    pub fn is_move_or_hover(self) -> bool {
        matches!(self, InputPhase::Move | InputPhase::Hover)
    }
}

/// One tablet -> host `input` JSON message (without the `type` tag, which is
/// carried by `ClientMessage::Input`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputMessage {
    pub tool: InputTool,
    pub phase: InputPhase,
    pub contact: u32,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub pressure: f64,
    #[serde(default)]
    pub tilt_x: f64,
    #[serde(default)]
    pub tilt_y: f64,
    #[serde(default)]
    pub timestamp_us: i64,
    #[serde(default)]
    pub modifiers: Vec<String>,
}

/// Normalized/validated input event handed to the pure router.
/// One tablet -> host `key` JSON message (without the `type` tag, which is
/// carried by `ClientMessage::Key`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyMessage {
    pub keycode: u32,
    pub phase: KeyPhase,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub timestamp_us: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyPhase {
    Down,
    Up,
    Repeat,
}

impl KeyPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyPhase::Down => "down",
            KeyPhase::Up => "up",
            KeyPhase::Repeat => "repeat",
        }
    }
}

/// Normalized/validated key event handed to the pure router.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedKey {
    pub keycode: u32,
    pub phase: KeyPhase,
    pub modifiers: Vec<Modifier>,
    pub timestamp_us: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedInput {
    pub tool: InputTool,
    pub phase: InputPhase,
    pub contact: u32,
    pub x: f64,
    pub y: f64,
    pub pressure: f64,
    pub tilt_x: f64,
    pub tilt_y: f64,
    pub timestamp_us: i64,
    pub modifiers: Vec<Modifier>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Modifier {
    Shift,
    Ctrl,
    Alt,
    Meta,
}

impl Modifier {
    pub const ALL: [Modifier; 4] = [
        Modifier::Shift,
        Modifier::Ctrl,
        Modifier::Alt,
        Modifier::Meta,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Modifier::Shift => "shift",
            Modifier::Ctrl => "ctrl",
            Modifier::Alt => "alt",
            Modifier::Meta => "meta",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "shift" => Some(Modifier::Shift),
            "ctrl" => Some(Modifier::Ctrl),
            "alt" => Some(Modifier::Alt),
            "meta" => Some(Modifier::Meta),
            _ => None,
        }
    }
}

impl Serialize for Modifier {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Modifier {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Modifier::parse(&value).ok_or_else(|| serde::de::Error::custom("unknown modifier"))
    }
}

/// Client `hello.input` capability request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputRequest {
    pub version: u32,
    #[serde(default)]
    pub touch: bool,
    #[serde(default)]
    pub pen: bool,
    #[serde(default)]
    pub keyboard: bool,
    #[serde(default = "default_max_contacts")]
    pub max_contacts: u32,
}

fn default_max_contacts() -> u32 {
    DEFAULT_MAX_CONTACTS
}

impl InputRequest {
    /// Tolerant parser used for `hello.input`: malformed values simply mean
    /// the client gets no input grant rather than failing the video session.
    pub fn parse_lenient(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let version_value = object.get("version")?;
        let version = version_value.as_u64()?;
        if version != INPUT_VERSION as u64 {
            return None;
        }
        let touch = object
            .get("touch")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let pen = object.get("pen").and_then(Value::as_bool).unwrap_or(false);
        let keyboard = object
            .get("keyboard")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_contacts = object
            .get("max_contacts")
            .and_then(Value::as_i64)
            .map(|value| value.clamp(1, MAX_CONTACTS_LIMIT as i64) as u32)
            .unwrap_or(DEFAULT_MAX_CONTACTS);
        Some(Self {
            version: INPUT_VERSION,
            touch,
            pen,
            keyboard,
            max_contacts,
        })
    }
}

/// Host `stream_start.input` capability grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputGrant {
    pub version: u32,
    pub touch: bool,
    pub pen: bool,
    pub eraser: bool,
    #[serde(default)]
    pub keyboard: bool,
    pub max_contacts: u32,
    pub coordinate_space: String,
}

impl InputGrant {
    pub fn tool_enabled(&self, tool: InputTool) -> bool {
        match tool {
            InputTool::Touch => self.touch,
            InputTool::Pen => self.pen,
            InputTool::Eraser => self.eraser,
        }
    }

    pub fn any_enabled(&self) -> bool {
        self.touch || self.pen || self.eraser || self.keyboard
    }
}

/// Effective backend availability used for capability negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputAvailability {
    pub touch: bool,
    pub pen: bool,
    pub eraser: bool,
    pub keyboard: bool,
    pub max_contacts: u32,
}

impl InputAvailability {
    pub fn none() -> Self {
        Self {
            touch: false,
            pen: false,
            eraser: false,
            keyboard: false,
            max_contacts: MAX_CONTACTS_LIMIT,
        }
    }

    pub fn fake() -> Self {
        Self {
            touch: true,
            pen: true,
            eraser: true,
            keyboard: true,
            max_contacts: MAX_CONTACTS_LIMIT,
        }
    }
}

/// Negotiate the intersection of the client request and host availability.
pub fn negotiate_input(
    request: Option<&InputRequest>,
    available: &InputAvailability,
    enabled: bool,
) -> Option<InputGrant> {
    if !enabled {
        return None;
    }
    let request = request?;
    if request.version != INPUT_VERSION {
        return None;
    }
    let host_max = available.max_contacts.clamp(1, MAX_CONTACTS_LIMIT);
    let requested_max = request.max_contacts.clamp(1, MAX_CONTACTS_LIMIT);
    let max_contacts = host_max.min(requested_max).max(1);
    let touch = request.touch && available.touch;
    let pen = request.pen && available.pen;
    let eraser = pen && available.eraser;
    let keyboard = request.keyboard && available.keyboard;
    if !touch && !pen && !keyboard {
        return None;
    }
    Some(InputGrant {
        version: INPUT_VERSION,
        touch,
        pen,
        eraser,
        keyboard,
        max_contacts,
        coordinate_space: COORDINATE_SPACE.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRejection {
    pub reason: String,
}

impl InputRejection {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

/// Validate required ranges/limits and clamp coordinates/pressure/tilt.
pub fn validate_input(
    message: &InputMessage,
    grant: &InputGrant,
) -> Result<ValidatedInput, InputRejection> {
    if !grant.tool_enabled(message.tool) {
        return Err(InputRejection::new(format!(
            "tool {} not granted",
            message.tool.as_str()
        )));
    }
    if message.contact >= grant.max_contacts {
        return Err(InputRejection::new(format!(
            "contact {} >= max_contacts {}",
            message.contact, grant.max_contacts
        )));
    }
    if message.tool.is_pen_like() && message.contact != 0 {
        return Err(InputRejection::new(
            "pen/eraser contact must be 0".to_string(),
        ));
    }
    for (name, value) in [
        ("x", message.x),
        ("y", message.y),
        ("pressure", message.pressure),
        ("tilt_x", message.tilt_x),
        ("tilt_y", message.tilt_y),
    ] {
        if !value.is_finite() {
            return Err(InputRejection::new(format!("non-finite {name}")));
        }
    }
    let x = message.x.clamp(0.0, 1.0);
    let y = message.y.clamp(0.0, 1.0);
    let pressure = message.pressure.clamp(0.0, 1.0);
    let tilt_x = message.tilt_x.clamp(-90.0, 90.0);
    let tilt_y = message.tilt_y.clamp(-90.0, 90.0);
    let mut modifiers: Vec<Modifier> = message
        .modifiers
        .iter()
        .filter_map(|name| Modifier::parse(name.as_str()))
        .collect();
    modifiers.sort();
    modifiers.dedup();
    Ok(ValidatedInput {
        tool: message.tool,
        phase: message.phase,
        contact: message.contact,
        x,
        y,
        pressure,
        tilt_x,
        tilt_y,
        timestamp_us: message.timestamp_us,
        modifiers,
    })
}

/// Validate a key message against the granted capability and keycode range.
pub fn validate_key(
    message: &KeyMessage,
    grant: &InputGrant,
) -> Result<ValidatedKey, InputRejection> {
    if !grant.keyboard {
        return Err(InputRejection::new("keyboard not granted"));
    }
    if !is_valid_evdev_keycode(message.keycode) {
        return Err(InputRejection::new(format!(
            "invalid evdev keycode {}",
            message.keycode
        )));
    }
    let mut modifiers: Vec<Modifier> = message
        .modifiers
        .iter()
        .filter_map(|name| Modifier::parse(name.as_str()))
        .collect();
    modifiers.sort();
    modifiers.dedup();
    Ok(ValidatedKey {
        keycode: message.keycode,
        phase: message.phase,
        modifiers,
        timestamp_us: message.timestamp_us,
    })
}

/// Scaling helpers pinned by the M4 contract.
pub fn scale_pressure(pressure: f64) -> u32 {
    let clamped = if pressure.is_finite() {
        pressure.clamp(0.0, 1.0)
    } else {
        0.0
    };
    (clamped * 8192.0).round() as u32
}

pub fn scale_tilt(tilt_deg: f64) -> i32 {
    let clamped = if tilt_deg.is_finite() {
        tilt_deg.clamp(-90.0, 90.0)
    } else {
        0.0
    };
    (clamped * 100.0).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_grant() -> InputGrant {
        InputGrant {
            version: 1,
            touch: true,
            pen: true,
            eraser: true,
            keyboard: true,
            max_contacts: 10,
            coordinate_space: COORDINATE_SPACE.to_string(),
        }
    }

    #[test]
    fn pressure_and_tilt_scale_exactly() {
        assert_eq!(scale_pressure(0.0), 0);
        assert_eq!(scale_pressure(0.25), 2048);
        assert_eq!(scale_pressure(0.5), 4096);
        assert_eq!(scale_pressure(1.0), 8192);
        assert_eq!(scale_pressure(1.5), 8192);
        assert_eq!(scale_tilt(-45.0), -4500);
        assert_eq!(scale_tilt(90.0), 9000);
        assert_eq!(scale_tilt(-120.0), -9000);
    }

    #[test]
    fn negotiation_matrix() {
        let avail = InputAvailability::fake();
        let mut req = InputRequest {
            version: 1,
            touch: true,
            pen: true,
            keyboard: true,
            max_contacts: 10,
        };
        let grant = negotiate_input(Some(&req), &avail, true).unwrap();
        assert!(grant.touch && grant.pen && grant.eraser && grant.keyboard);
        assert_eq!(grant.max_contacts, 10);
        assert_eq!(grant.coordinate_space, "video_content");

        assert!(negotiate_input(Some(&req), &avail, false).is_none());
        assert!(negotiate_input(None, &avail, true).is_none());

        req.version = 2;
        assert!(negotiate_input(Some(&req), &avail, true).is_none());
        req.version = 1;

        req.max_contacts = 0;
        assert_eq!(
            negotiate_input(Some(&req), &avail, true)
                .unwrap()
                .max_contacts,
            1
        );
        req.max_contacts = 99;
        assert_eq!(
            negotiate_input(Some(&req), &avail, true)
                .unwrap()
                .max_contacts,
            10
        );

        req.touch = true;
        req.pen = false;
        let grant = negotiate_input(Some(&req), &avail, true).unwrap();
        assert!(grant.touch);
        assert!(!grant.pen && !grant.eraser);
        assert!(grant.keyboard);

        req.touch = false;
        req.pen = true;
        let partial = InputAvailability {
            touch: false,
            pen: false,
            eraser: false,
            keyboard: false,
            max_contacts: 10,
        };
        assert!(negotiate_input(Some(&req), &partial, true).is_none());

        // Keyboard-only request is grantable when the backend supports it.
        req.touch = false;
        req.pen = false;
        req.keyboard = true;
        let grant = negotiate_input(Some(&req), &avail, true).unwrap();
        assert!(!grant.touch && !grant.pen && grant.keyboard);
        let no_keyboard = InputAvailability {
            keyboard: false,
            ..avail
        };
        assert!(negotiate_input(Some(&req), &no_keyboard, true).is_none());
        req.touch = true;
        let grant = negotiate_input(Some(&req), &no_keyboard, true).unwrap();
        assert!(grant.touch && !grant.keyboard);

        // Keyboard is granted whenever the keyboard backend is available,
        // even when touch/pen/eraser are all unavailable. The grant (and thus
        // stream_start.input) is only omitted when no capability is granted.
        let keyboard_only = InputAvailability {
            touch: false,
            pen: false,
            eraser: false,
            keyboard: true,
            max_contacts: 10,
        };
        let all_tools_request = InputRequest {
            version: 1,
            touch: true,
            pen: true,
            keyboard: true,
            max_contacts: 10,
        };
        let grant = negotiate_input(Some(&all_tools_request), &keyboard_only, true).unwrap();
        assert!(!grant.touch && !grant.pen && !grant.eraser && grant.keyboard);
        assert!(grant.any_enabled());
        assert!(negotiate_input(Some(&all_tools_request), &keyboard_only, false).is_none());
        assert!(
            negotiate_input(Some(&all_tools_request), &InputAvailability::none(), true).is_none()
        );
    }

    #[test]
    fn validation_clamps_and_rejects() {
        let grant = full_grant();
        let msg = InputMessage {
            tool: InputTool::Pen,
            phase: InputPhase::Down,
            contact: 0,
            x: 1.5,
            y: -0.2,
            pressure: 2.0,
            tilt_x: 120.0,
            tilt_y: -120.0,
            timestamp_us: 42,
            modifiers: vec![
                "shift".to_string(),
                "bogus".to_string(),
                "shift".to_string(),
                "ctrl".to_string(),
            ],
        };
        let valid = validate_input(&msg, &grant).unwrap();
        assert_eq!((valid.x, valid.y), (1.0, 0.0));
        assert_eq!(valid.pressure, 1.0);
        assert_eq!((valid.tilt_x, valid.tilt_y), (90.0, -90.0));
        assert_eq!(valid.modifiers, vec![Modifier::Shift, Modifier::Ctrl]);

        let bad_contact = InputMessage {
            contact: 1,
            ..msg.clone()
        };
        assert!(validate_input(&bad_contact, &grant).is_err());

        let too_high = InputMessage {
            tool: InputTool::Touch,
            contact: 10,
            ..msg.clone()
        };
        assert!(validate_input(&too_high, &grant).is_err());

        let nan = InputMessage { x: f64::NAN, ..msg };
        assert!(validate_input(&nan, &grant).is_err());

        let no_eraser = InputGrant {
            eraser: false,
            ..grant
        };
        let eraser = InputMessage {
            tool: InputTool::Eraser,
            contact: 0,
            ..bad_contact
        };
        assert!(validate_input(&eraser, &no_eraser).is_err());
    }

    #[test]
    fn key_validation_checks_evdev_range_and_grant() {
        let grant = full_grant();
        let down = KeyMessage {
            keycode: 30,
            phase: KeyPhase::Down,
            modifiers: vec![
                "shift".to_string(),
                "shift".to_string(),
                "bogus".to_string(),
                "ctrl".to_string(),
            ],
            timestamp_us: 123,
        };
        let valid = validate_key(&down, &grant).unwrap();
        assert_eq!(valid.keycode, 30);
        assert_eq!(valid.phase, KeyPhase::Down);
        assert_eq!(valid.modifiers, vec![Modifier::Shift, Modifier::Ctrl]);
        assert_eq!(valid.timestamp_us, 123);

        assert!(validate_key(
            &KeyMessage {
                keycode: 0,
                ..down.clone()
            },
            &grant
        )
        .is_err());
        assert!(validate_key(
            &KeyMessage {
                keycode: MAX_EVDEV_KEYCODE + 1,
                ..down.clone()
            },
            &grant
        )
        .is_err());
        assert!(validate_key(
            &KeyMessage {
                keycode: MAX_EVDEV_KEYCODE,
                ..down.clone()
            },
            &grant
        )
        .is_ok());
        let no_keyboard = InputGrant {
            keyboard: false,
            ..grant
        };
        assert!(validate_key(&down, &no_keyboard).is_err());
    }

    #[test]
    fn lenient_request_parsing() {
        let value: Value = serde_json::from_str(
            r#"{"version":1,"touch":true,"pen":true,"keyboard":true,"max_contacts":99}"#,
        )
        .unwrap();
        let req = InputRequest::parse_lenient(&value).unwrap();
        assert_eq!(req.max_contacts, 10);
        assert!(req.keyboard);
        let value: Value = serde_json::from_str(r#"{"version":1,"touch":true}"#).unwrap();
        let req = InputRequest::parse_lenient(&value).unwrap();
        assert!(!req.keyboard);
        let value: Value = serde_json::from_str(r#"{"version":2,"touch":true}"#).unwrap();
        assert!(InputRequest::parse_lenient(&value).is_none());
        let value: Value = serde_json::from_str(r#"{"touch":true}"#).unwrap();
        assert!(InputRequest::parse_lenient(&value).is_none());
        let value: Value = serde_json::from_str(r#"{"version":1,"touch":"yes"}"#).unwrap();
        let req = InputRequest::parse_lenient(&value).unwrap();
        assert!(!req.touch);
    }
}
