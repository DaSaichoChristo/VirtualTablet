//! M4/M5 touch/stylus/keyboard/gesture input subsystem.

pub mod backend;
pub mod fake;
pub mod geometry;
pub mod host;
pub mod protocol;
pub mod pump;
pub mod queue;
pub mod real;
pub mod router;
pub mod uinput;

pub use backend::{
    BackendAction, InputBackend, PointerButton, PreparedBackend, ReleaseReason, TabletAction,
};
pub use fake::{open_action_log, FakeBackend};
pub use geometry::{
    content_rect, map_pointer, map_tablet, map_tablet_layout, map_tablet_output_local,
    normalize_view_point, normalize_view_point_clamped, ContentRect, InputGeometry, LayoutBounds,
    PenMapping, Rect, Size,
};
pub use host::{
    log_backend_line, ForceNoInput, InputConfig, InputHost, InputSink, InputSwitch, PalmRejection,
};
pub use protocol::{
    is_valid_evdev_keycode, negotiate_input, scale_pressure, scale_tilt, validate_input,
    validate_key, InputAvailability, InputGrant, InputMessage, InputPhase, InputRequest, InputTool,
    KeyMessage, KeyPhase, Modifier, ValidatedInput, ValidatedKey, COORDINATE_SPACE, INPUT_VERSION,
    MAX_CONTACTS_LIMIT, MAX_EVDEV_KEYCODE,
};
pub use pump::{spawn_input_session, InputSession, InputSessionConfig};
pub use queue::{
    parse_input_line, raw_is_input_line, InputCounters, InputEvent, InputPipeline, InputRoute,
    InputSessionStats, InputSnapshot, ParsedInputLine, RejectLogger, INPUT_QUEUE_CAPACITY,
};
pub use router::{InputRouter, PalmPolicy, PalmRejectionMode, RouterContext};
