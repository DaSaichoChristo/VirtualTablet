//! Wire protocol v1 for Virtual Tablet.
//!
//! Transport: one TCP connection over `adb reverse` (host listener on 127.0.0.1).
//! Client -> host: newline-delimited UTF-8 JSON messages.
//! Host -> client: 16-byte little-endian binary frames containing JSON control
//! messages or H.264 NAL units / access units.

pub use crate::input::protocol::{InputGrant, InputMessage, InputRequest, KeyMessage, KeyPhase};
use anyhow::{bail, Result};
use rand::RngCore;
use serde::{Deserialize, Deserializer, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

pub const MSG_SPS: u8 = 1;
pub const MSG_PPS: u8 = 2;
pub const MSG_FRAME: u8 = 3;
pub const MSG_JSON: u8 = 16;

pub const FLAG_KEYFRAME: u8 = 1;

pub const MEDIA_HEADER_SIZE: usize = 16;
pub const MAX_MEDIA_PAYLOAD: usize = 16 * 1024 * 1024;
pub const MAX_JSON_LINE: usize = 64 * 1024;
pub const MAX_CLIENT_LINE: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaHeader {
    /// One of the `MSG_*` constants.
    pub msg_type: u8,
    /// Type-specific flags; bit 0 marks a keyframe for `MSG_FRAME`.
    pub flags: u8,
    /// Presentation timestamp in microseconds (host clock; 0 for config).
    pub pts_us: u64,
}

impl MediaHeader {
    pub fn new(msg_type: u8, flags: u8, pts_us: u64) -> Self {
        Self {
            msg_type,
            flags,
            pts_us,
        }
    }

    pub fn encode(&self) -> [u8; MEDIA_HEADER_SIZE] {
        let mut out = [0u8; MEDIA_HEADER_SIZE];
        out[0] = self.msg_type;
        out[1] = self.flags;
        // bytes 2..4 are reserved and must be zero
        out[4..8].copy_from_slice(&(0u32).to_le_bytes());
        // The length field is written by `encode_media_message`.
        out[8..16].copy_from_slice(&self.pts_us.to_le_bytes());
        out
    }
}

/// Encode a complete host -> client media message (header + payload).
pub fn encode_media_message(header: MediaHeader, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > MAX_MEDIA_PAYLOAD {
        bail!(
            "media payload too large: {} bytes (max {})",
            payload.len(),
            MAX_MEDIA_PAYLOAD
        );
    }
    let mut packet = Vec::with_capacity(MEDIA_HEADER_SIZE + payload.len());
    packet.extend_from_slice(&header.encode());
    packet[4..8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    packet.extend_from_slice(payload);
    Ok(packet)
}

/// Decode and validate a 16-byte media header.
pub fn decode_media_header(buf: &[u8; MEDIA_HEADER_SIZE]) -> Result<(MediaHeader, usize)> {
    let msg_type = buf[0];
    let flags = buf[1];
    let reserved = u16::from_le_bytes([buf[2], buf[3]]);
    let length = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    let pts_us = u64::from_le_bytes([
        buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
    ]);
    if msg_type == 0 {
        bail!("invalid message type 0");
    }
    if reserved != 0 {
        bail!("reserved header bytes must be zero");
    }
    if length > MAX_MEDIA_PAYLOAD {
        bail!(
            "media payload too large: {} bytes (max {})",
            length,
            MAX_MEDIA_PAYLOAD
        );
    }
    Ok((
        MediaHeader {
            msg_type,
            flags,
            pts_us,
        },
        length,
    ))
}

/// Encode a host -> client JSON control message as a `MSG_JSON` payload.
/// The returned bytes are complete with the 16-byte media header.
pub fn encode_host_message(message: &HostMessage) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(message)?;
    encode_media_message(MediaHeader::new(MSG_JSON, 0, 0), &payload)
}

/// Encode a client -> host JSON message as one newline-terminated line.
pub fn encode_client_line(message: &ClientMessage) -> Result<String> {
    let mut line = serde_json::to_string(message)?;
    if line.len() + 1 > MAX_CLIENT_LINE {
        bail!("client message too long: {} bytes", line.len());
    }
    line.push('\n');
    Ok(line)
}

pub fn decode_client_line(line: &str) -> Result<ClientMessage> {
    if line.len() > MAX_CLIENT_LINE {
        bail!("client message too long: {} bytes", line.len());
    }
    Ok(serde_json::from_str(line)?)
}

/// Cryptographically random lowercase hex string (e.g. session id or auth token).
pub fn random_hex(byte_count: usize) -> String {
    let mut bytes = vec![0u8; byte_count];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello {
        protocol: u32,
        /// Missing tokens default to empty so the host answers `auth_failed`.
        #[serde(default)]
        token: String,
        #[serde(default)]
        device: DeviceInfo,
        #[serde(default)]
        codecs: Vec<String>,
        /// Optional M4 input capability request (top-level `hello.input`).
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_input_request"
        )]
        input: Option<InputRequest>,
    },
    Ready,
    RequestKeyframe,
    Stats {
        shown_fps: f64,
        decode_avg_ms: f64,
        decode_max_ms: f64,
        frames_received: u64,
        frames_rendered: u64,
        frames_dropped: u64,
        #[serde(default)]
        codec: String,
    },
    Bye,
    /// M4 touch/stylus input (newline JSON, flat fields plus `type:"input"`).
    Input(InputMessage),
    /// M5 keyboard input (newline JSON, flat fields plus `type:"key"`).
    Key(KeyMessage),
}

fn deserialize_input_request<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<InputRequest>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(InputRequest::parse_lenient(&value))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct DeviceInfo {
    #[serde(default)]
    pub manufacturer: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub android_release: String,
    #[serde(default)]
    pub sdk: u32,
    #[serde(default)]
    pub display_width: u32,
    #[serde(default)]
    pub display_height: u32,
    #[serde(default)]
    pub refresh_hz: f64,
    /// Physical panel mode width in pixels (landscape orientation), if known.
    #[serde(default)]
    pub display_mode_width: u32,
    /// Physical panel mode height in pixels (landscape orientation), if known.
    #[serde(default)]
    pub display_mode_height: u32,
    /// Refresh rates advertised by the panel, if known.
    #[serde(default)]
    pub supported_refresh_rates: Vec<f64>,
    /// Refresh rate the client would prefer for this stream.
    #[serde(default)]
    pub preferred_refresh_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ColorInfo {
    pub primaries: String,
    pub transfer: String,
    pub matrix: String,
    pub range: String,
}

impl ColorInfo {
    /// SDR BT.709 limited range, matching the H.264 stream the encoder emits.
    pub fn bt709_limited() -> Self {
        Self {
            primaries: "bt709".to_string(),
            transfer: "bt709".to_string(),
            matrix: "bt709".to_string(),
            range: "tv".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum HostMessage {
    StreamStart {
        protocol: u32,
        session_id: String,
        codec: String,
        profile: String,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u64,
        gop_frames: u32,
        color: ColorInfo,
        source: String,
        /// Optional M4 input grant (only when the client requested it and the
        /// host can provide at least one tool).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<InputGrant>,
    },
    Error {
        code: String,
        message: String,
        #[serde(default)]
        fatal: bool,
    },
    Info {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_header_round_trip() {
        let header = MediaHeader::new(MSG_FRAME, FLAG_KEYFRAME, 0x0102_0304_0506_0708);
        let payload = vec![0xAB; 1000];
        let packet = encode_media_message(header, &payload).unwrap();
        assert_eq!(packet.len(), MEDIA_HEADER_SIZE + payload.len());

        let mut raw = [0u8; MEDIA_HEADER_SIZE];
        raw.copy_from_slice(&packet[..MEDIA_HEADER_SIZE]);
        let (decoded, length) = decode_media_header(&raw).unwrap();
        assert_eq!(decoded, header);
        assert_eq!(length, payload.len());
        assert_eq!(&packet[MEDIA_HEADER_SIZE..], payload.as_slice());
    }

    #[test]
    fn media_header_rejects_oversized_payload() {
        let mut packet =
            encode_media_message(MediaHeader::new(MSG_FRAME, 0, 0), &[1, 2, 3]).unwrap();
        let too_big = (MAX_MEDIA_PAYLOAD as u32 + 1).to_le_bytes();
        packet[4..8].copy_from_slice(&too_big);
        let mut raw = [0u8; MEDIA_HEADER_SIZE];
        raw.copy_from_slice(&packet[..MEDIA_HEADER_SIZE]);
        assert!(decode_media_header(&raw).is_err());
    }

    #[test]
    fn media_header_rejects_reserved_nonzero() {
        let mut raw = MediaHeader::new(MSG_FRAME, 0, 0).encode();
        raw[2] = 1;
        assert!(decode_media_header(&raw).is_err());
    }

    #[test]
    fn client_messages_round_trip() {
        let messages = vec![
            ClientMessage::Hello {
                protocol: 1,
                token: "deadbeef".to_string(),
                device: DeviceInfo {
                    manufacturer: "XP-Pen".to_string(),
                    model: "MNP1095".to_string(),
                    android_release: "14".to_string(),
                    sdk: 34,
                    display_width: 1200,
                    display_height: 1920,
                    refresh_hz: 90.0,
                    display_mode_width: 1920,
                    display_mode_height: 1200,
                    supported_refresh_rates: vec![60.0, 90.0],
                    preferred_refresh_rate: 60.0,
                },
                codecs: vec!["h264".to_string()],
                input: None,
            },
            ClientMessage::Ready,
            ClientMessage::RequestKeyframe,
            ClientMessage::Stats {
                shown_fps: 59.94,
                decode_avg_ms: 20.1,
                decode_max_ms: 26.9,
                frames_received: 525,
                frames_rendered: 525,
                frames_dropped: 0,
                codec: "c2.mtk.avc.decoder".to_string(),
            },
            ClientMessage::Bye,
            ClientMessage::Input(InputMessage {
                tool: crate::input::protocol::InputTool::Pen,
                phase: crate::input::protocol::InputPhase::Down,
                contact: 0,
                x: 0.25,
                y: 0.75,
                pressure: 0.42,
                tilt_x: -12.5,
                tilt_y: 8.0,
                timestamp_us: 123457000,
                modifiers: vec!["shift".to_string()],
            }),
            ClientMessage::Key(KeyMessage {
                keycode: 30,
                phase: KeyPhase::Down,
                modifiers: vec!["shift".to_string()],
                timestamp_us: 123456,
            }),
            ClientMessage::Key(KeyMessage {
                keycode: 30,
                phase: KeyPhase::Up,
                modifiers: Vec::new(),
                timestamp_us: 123556,
            }),
        ];

        for original in messages {
            let line = encode_client_line(&original).unwrap();
            assert!(line.ends_with('\n'));
            assert_eq!(decode_client_line(line.trim_end()).unwrap(), original);
        }
    }

    #[test]
    fn client_json_uses_snake_case_type_names() {
        let line = encode_client_line(&ClientMessage::Ready).unwrap();
        assert_eq!(line, "{\"type\":\"ready\"}\n");
        let parsed: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(parsed["type"], "ready");

        let line = encode_client_line(&ClientMessage::RequestKeyframe).unwrap();
        assert_eq!(line, "{\"type\":\"request_keyframe\"}\n");
    }

    #[test]
    fn hello_tolerates_missing_optional_fields() {
        let parsed = decode_client_line(r#"{"type":"hello","protocol":1,"token":"aa"}"#).unwrap();
        assert_eq!(
            parsed,
            ClientMessage::Hello {
                protocol: 1,
                token: "aa".to_string(),
                device: DeviceInfo::default(),
                codecs: Vec::new(),
                input: None,
            }
        );
    }

    #[test]
    fn hello_missing_token_defaults_to_empty_for_auth_failure() {
        let parsed = decode_client_line(r#"{"type":"hello","protocol":1}"#).unwrap();
        assert_eq!(
            parsed,
            ClientMessage::Hello {
                protocol: 1,
                token: String::new(),
                device: DeviceInfo::default(),
                codecs: Vec::new(),
                input: None,
            }
        );
    }

    #[test]
    fn hello_round_trips_m3_device_capabilities() {
        let line = encode_client_line(&ClientMessage::Hello {
            protocol: PROTOCOL_VERSION,
            token: "aa".to_string(),
            device: DeviceInfo {
                manufacturer: "XP-Pen".to_string(),
                model: "MNP1095".to_string(),
                android_release: "14".to_string(),
                sdk: 34,
                display_width: 1200,
                display_height: 1920,
                refresh_hz: 90.0,
                display_mode_width: 1920,
                display_mode_height: 1200,
                supported_refresh_rates: vec![60.0, 90.0],
                preferred_refresh_rate: 60.0,
            },
            codecs: vec!["h264".to_string()],
            input: None,
        })
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(value["device"]["display_mode_width"], 1920);
        assert_eq!(value["device"]["display_mode_height"], 1200);
        assert_eq!(value["device"]["supported_refresh_rates"][1], 90.0);
        assert_eq!(value["device"]["preferred_refresh_rate"], 60.0);

        let decoded = decode_client_line(line.trim_end()).unwrap();
        let ClientMessage::Hello { device, .. } = decoded else {
            panic!("expected hello");
        };
        assert_eq!(device.display_mode_width, 1920);
        assert_eq!(device.display_mode_height, 1200);
        assert_eq!(device.supported_refresh_rates, vec![60.0, 90.0]);
        assert_eq!(device.preferred_refresh_rate, 60.0);
    }

    #[test]
    fn host_messages_round_trip() {
        let start = HostMessage::StreamStart {
            protocol: PROTOCOL_VERSION,
            session_id: "abc123".to_string(),
            codec: "h264".to_string(),
            profile: "main".to_string(),
            width: 1920,
            height: 1200,
            fps: 60,
            bitrate: 12_000_000,
            gop_frames: 60,
            color: ColorInfo::bt709_limited(),
            source: "test-pattern".to_string(),
            input: None,
        };
        let packet = encode_host_message(&start).unwrap();
        let mut raw = [0u8; MEDIA_HEADER_SIZE];
        raw.copy_from_slice(&packet[..MEDIA_HEADER_SIZE]);
        let (header, length) = decode_media_header(&raw).unwrap();
        assert_eq!(header.msg_type, MSG_JSON);
        assert_eq!(length, packet.len() - MEDIA_HEADER_SIZE);
        let parsed: HostMessage = serde_json::from_slice(&packet[MEDIA_HEADER_SIZE..]).unwrap();
        assert_eq!(parsed, start);

        let error = HostMessage::Error {
            code: "auth_failed".to_string(),
            message: "bad token".to_string(),
            fatal: true,
        };
        let packet = encode_host_message(&error).unwrap();
        let parsed: HostMessage = serde_json::from_slice(&packet[MEDIA_HEADER_SIZE..]).unwrap();
        assert_eq!(parsed, error);
    }

    #[test]
    fn random_hex_has_requested_length_and_charset() {
        let value = random_hex(16);
        assert_eq!(value.len(), 32);
        assert!(value.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(random_hex(16), random_hex(16));
    }

    #[test]
    fn hello_input_and_stream_start_input_round_trip() {
        let hello = ClientMessage::Hello {
            protocol: PROTOCOL_VERSION,
            token: "aa".to_string(),
            device: DeviceInfo::default(),
            codecs: vec!["h264".to_string()],
            input: Some(InputRequest {
                version: 1,
                touch: true,
                pen: true,
                keyboard: true,
                max_contacts: 7,
            }),
        };
        let line = encode_client_line(&hello).unwrap();
        let value: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(value["type"], "hello");
        assert_eq!(value["input"]["version"], 1);
        assert_eq!(value["input"]["keyboard"], true);
        assert_eq!(value["input"]["max_contacts"], 7);
        assert_eq!(decode_client_line(line.trim_end()).unwrap(), hello);

        // Invalid hello.input is ignored rather than failing the hello.
        let raw =
            r#"{"type":"hello","protocol":1,"token":"aa","input":{"version":"bad","touch":true}}"#;
        let parsed = decode_client_line(raw).unwrap();
        match parsed {
            ClientMessage::Hello { input, .. } => assert!(input.is_none()),
            other => panic!("expected hello, got {other:?}"),
        }

        let grant = InputGrant {
            version: 1,
            touch: true,
            pen: true,
            eraser: true,
            keyboard: true,
            max_contacts: 5,
            coordinate_space: "video_content".to_string(),
        };
        let start = HostMessage::StreamStart {
            protocol: PROTOCOL_VERSION,
            session_id: "abc123".to_string(),
            codec: "h264".to_string(),
            profile: "main".to_string(),
            width: 1920,
            height: 1200,
            fps: 60,
            bitrate: 12_000_000,
            gop_frames: 60,
            color: ColorInfo::bt709_limited(),
            source: "test-pattern".to_string(),
            input: Some(grant),
        };
        let packet = encode_host_message(&start).unwrap();
        let parsed: HostMessage = serde_json::from_slice(&packet[MEDIA_HEADER_SIZE..]).unwrap();
        assert_eq!(parsed, start);

        // StreamStart without input omits the field entirely.
        let start_none = HostMessage::StreamStart {
            protocol: PROTOCOL_VERSION,
            session_id: "abc".to_string(),
            codec: "h264".to_string(),
            profile: "main".to_string(),
            width: 320,
            height: 240,
            fps: 10,
            bitrate: 400_000,
            gop_frames: 10,
            color: ColorInfo::bt709_limited(),
            source: "test-pattern".to_string(),
            input: None,
        };
        let packet = encode_host_message(&start_none).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&packet[MEDIA_HEADER_SIZE..]).unwrap();
        assert!(value.get("input").is_none());
    }

    #[test]
    fn stream_start_keyboard_only_grant_emits_input_object() {
        let grant = InputGrant {
            version: 1,
            touch: false,
            pen: false,
            eraser: false,
            keyboard: true,
            max_contacts: 10,
            coordinate_space: "video_content".to_string(),
        };
        let start = HostMessage::StreamStart {
            protocol: PROTOCOL_VERSION,
            session_id: "kbonly".to_string(),
            codec: "h264".to_string(),
            profile: "main".to_string(),
            width: 320,
            height: 240,
            fps: 10,
            bitrate: 400_000,
            gop_frames: 10,
            color: ColorInfo::bt709_limited(),
            source: "test-pattern".to_string(),
            input: Some(grant.clone()),
        };
        let packet = encode_host_message(&start).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&packet[MEDIA_HEADER_SIZE..]).unwrap();
        assert_eq!(value["type"], "stream_start");
        assert_eq!(value["input"]["version"], 1);
        assert_eq!(value["input"]["touch"], false);
        assert_eq!(value["input"]["pen"], false);
        assert_eq!(value["input"]["eraser"], false);
        assert_eq!(value["input"]["keyboard"], true);
        assert_eq!(value["input"]["coordinate_space"], "video_content");
        let parsed: HostMessage = serde_json::from_value(value).unwrap();
        assert_eq!(parsed, start);
    }

    #[test]
    fn input_message_round_trip_and_defaults() {
        let raw = r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.25}"#;
        let parsed = decode_client_line(raw).unwrap();
        match parsed {
            ClientMessage::Input(message) => {
                assert_eq!(message.pressure, 0.0);
                assert_eq!(message.tilt_x, 0.0);
                assert_eq!(message.tilt_y, 0.0);
                assert_eq!(message.timestamp_us, 0);
                assert!(message.modifiers.is_empty());
            }
            other => panic!("expected input, got {other:?}"),
        }
        let line = encode_client_line(&ClientMessage::Input(InputMessage {
            tool: crate::input::protocol::InputTool::Pen,
            phase: crate::input::protocol::InputPhase::Hover,
            contact: 0,
            x: 0.25,
            y: 0.75,
            pressure: 0.0,
            tilt_x: -12.5,
            tilt_y: 8.0,
            timestamp_us: 123456900,
            modifiers: Vec::new(),
        }))
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(value["type"], "input");
        assert_eq!(value["tool"], "pen");
        assert_eq!(value["phase"], "hover");
        assert_eq!(
            decode_client_line(line.trim_end()).unwrap(),
            decode_client_line(line.trim_end()).unwrap()
        );
    }

    #[test]
    fn key_message_round_trip_and_defaults() {
        let raw = r#"{"type":"key","keycode":30,"phase":"down","modifiers":["shift"],"timestamp_us":123456}"#;
        let parsed = decode_client_line(raw).unwrap();
        assert_eq!(
            parsed,
            ClientMessage::Key(KeyMessage {
                keycode: 30,
                phase: KeyPhase::Down,
                modifiers: vec!["shift".to_string()],
                timestamp_us: 123456,
            })
        );
        let raw = r#"{"type":"key","keycode":30,"phase":"up"}"#;
        let parsed = decode_client_line(raw).unwrap();
        match parsed {
            ClientMessage::Key(message) => {
                assert_eq!(message.keycode, 30);
                assert_eq!(message.phase, KeyPhase::Up);
                assert!(message.modifiers.is_empty());
                assert_eq!(message.timestamp_us, 0);
            }
            other => panic!("expected key, got {other:?}"),
        }
        let line = encode_client_line(&ClientMessage::Key(KeyMessage {
            keycode: 30,
            phase: KeyPhase::Repeat,
            modifiers: vec!["ctrl".to_string()],
            timestamp_us: 9,
        }))
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(value["type"], "key");
        assert_eq!(value["phase"], "repeat");
        assert_eq!(
            decode_client_line(line.trim_end()).unwrap(),
            decode_client_line(line.trim_end()).unwrap()
        );
    }

    #[test]
    fn json_control_type_is_stable() {
        let packet = encode_host_message(&HostMessage::Info {
            message: "hello".to_string(),
        })
        .unwrap();
        assert_eq!(packet[0], MSG_JSON);
        assert_eq!(packet[1], 0);
        // {"type":"info","message":"hello"} is 31 bytes.
        let length = u32::from_le_bytes([packet[4], packet[5], packet[6], packet[7]]);
        assert_eq!(length as usize, packet.len() - MEDIA_HEADER_SIZE);
    }
}
