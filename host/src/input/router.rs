//! Pure input router: no syscalls, I/O, sockets, or threads.
//!
//! Consumes validated input events with an injected monotonic clock (ms) and
//! produces backend-neutral actions plus rejection/suppression counters.

use crate::input::backend::{BackendAction, PointerButton, ReleaseReason, TabletAction};
use crate::input::geometry::{map_pointer, map_tablet, InputGeometry, PenMapping};
use crate::input::protocol::{
    scale_pressure, scale_tilt, InputGrant, InputPhase, InputTool, Modifier, ValidatedInput,
};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PalmRejectionMode {
    Pen,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PalmPolicy {
    pub mode: PalmRejectionMode,
    pub guard_ms: u64,
}

impl Default for PalmPolicy {
    fn default() -> Self {
        Self {
            mode: PalmRejectionMode::Pen,
            guard_ms: 150,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RouterContext {
    pub geometry: InputGeometry,
    pub grant: InputGrant,
    pub palm: PalmPolicy,
    pub pen_mapping: PenMapping,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RouterCounters {
    pub accepted: u64,
    pub rejected: u64,
    pub suppressed_touch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PenMarker {
    x: i32,
    y: i32,
    tilt_x: i32,
    tilt_y: i32,
}

pub struct InputRouter {
    ctx: RouterContext,
    touch_contacts: BTreeSet<u32>,
    primary: Option<u32>,
    gesture_active: bool,
    pointer_down: bool,
    held_modifiers: Vec<Modifier>,
    pen_tool: Option<InputTool>,
    pen_contact: bool,
    pen_marker: Option<PenMarker>,
    last_pen_end_ms: Option<u64>,
    counters: RouterCounters,
}

impl InputRouter {
    pub fn new(ctx: RouterContext) -> Self {
        Self {
            ctx,
            touch_contacts: BTreeSet::new(),
            primary: None,
            gesture_active: false,
            pointer_down: false,
            held_modifiers: Vec::new(),
            pen_tool: None,
            pen_contact: false,
            pen_marker: None,
            last_pen_end_ms: None,
            counters: RouterCounters::default(),
        }
    }

    pub fn counters(&self) -> RouterCounters {
        self.counters
    }

    pub fn active_contact_count(&self) -> usize {
        self.touch_contacts.len() + usize::from(self.pen_tool.is_some())
    }

    pub fn handle(&mut self, now_ms: u64, input: ValidatedInput) -> Vec<BackendAction> {
        match input.tool {
            InputTool::Touch => self.handle_touch(now_ms, input),
            InputTool::Pen | InputTool::Eraser => self.handle_pen(now_ms, input),
        }
    }

    /// Release every contact/tool and emit `release_all`.
    pub fn release_all(&mut self, reason: ReleaseReason) -> Vec<BackendAction> {
        self.touch_contacts.clear();
        self.primary = None;
        self.gesture_active = false;
        self.pointer_down = false;
        self.held_modifiers.clear();
        self.pen_tool = None;
        self.pen_contact = false;
        self.pen_marker = None;
        self.last_pen_end_ms = None;
        vec![BackendAction::ReleaseAll { reason }]
    }

    fn reject(&mut self) -> Vec<BackendAction> {
        self.counters.rejected += 1;
        Vec::new()
    }

    fn palm_active(&self, now_ms: u64) -> bool {
        if self.ctx.palm.mode == PalmRejectionMode::Off {
            return false;
        }
        if self.pen_tool.is_some() {
            return true;
        }
        self.last_pen_end_ms
            .is_some_and(|end| now_ms < end.saturating_add(self.ctx.palm.guard_ms))
    }

    fn handle_touch(&mut self, now_ms: u64, input: ValidatedInput) -> Vec<BackendAction> {
        if input.phase == InputPhase::Hover {
            return self.reject();
        }
        if self.palm_active(now_ms) {
            self.counters.accepted += 1;
            if matches!(input.phase, InputPhase::Down | InputPhase::Move) {
                self.counters.suppressed_touch += 1;
            }
            return Vec::new();
        }
        match input.phase {
            InputPhase::Down => {
                self.counters.accepted += 1;
                let mut actions = Vec::new();
                if self.touch_contacts.contains(&input.contact) {
                    actions.extend(self.release_touch_contact(input.contact));
                }
                self.touch_contacts.insert(input.contact);
                if self.primary.is_none() && !self.gesture_active {
                    self.primary = Some(input.contact);
                    self.gesture_active = true;
                    let (gx, gy) = map_pointer(self.ctx.geometry.output, input.x, input.y);
                    actions.push(BackendAction::PointerMove { x: gx, y: gy });
                    if !input.modifiers.is_empty() {
                        self.held_modifiers = input.modifiers.clone();
                        actions.push(BackendAction::Modifiers {
                            keys: input.modifiers.clone(),
                            pressed: true,
                        });
                    }
                    self.pointer_down = true;
                    actions.push(BackendAction::PointerButton {
                        button: PointerButton::Left,
                        pressed: true,
                    });
                }
                actions
            }
            InputPhase::Move => {
                if !self.touch_contacts.contains(&input.contact) {
                    return self.reject();
                }
                self.counters.accepted += 1;
                if self.primary == Some(input.contact) {
                    let (gx, gy) = map_pointer(self.ctx.geometry.output, input.x, input.y);
                    vec![BackendAction::PointerMove { x: gx, y: gy }]
                } else {
                    Vec::new()
                }
            }
            InputPhase::Up => {
                if !self.touch_contacts.contains(&input.contact) {
                    return self.reject();
                }
                self.counters.accepted += 1;
                self.release_touch_contact(input.contact)
            }
            InputPhase::Cancel => {
                // Cancel is always safe to send/receive at any point.
                self.counters.accepted += 1;
                if self.touch_contacts.contains(&input.contact) {
                    self.release_touch_contact(input.contact)
                } else {
                    Vec::new()
                }
            }
            InputPhase::Hover => unreachable!(),
        }
    }

    fn release_touch_contact(&mut self, contact: u32) -> Vec<BackendAction> {
        self.touch_contacts.remove(&contact);
        let mut actions = Vec::new();
        if self.primary == Some(contact) {
            if self.pointer_down {
                self.pointer_down = false;
                actions.push(BackendAction::PointerButton {
                    button: PointerButton::Left,
                    pressed: false,
                });
            }
            if !self.held_modifiers.is_empty() {
                let keys = std::mem::take(&mut self.held_modifiers);
                actions.push(BackendAction::Modifiers {
                    keys,
                    pressed: false,
                });
            }
            self.primary = None;
        }
        if self.touch_contacts.is_empty() {
            self.gesture_active = false;
        }
        actions
    }

    fn cancel_touch_for_palm(&mut self) -> Vec<BackendAction> {
        let mut actions = Vec::new();
        if self.pointer_down {
            self.pointer_down = false;
            actions.push(BackendAction::PointerButton {
                button: PointerButton::Left,
                pressed: false,
            });
        }
        if !self.held_modifiers.is_empty() {
            let keys = std::mem::take(&mut self.held_modifiers);
            actions.push(BackendAction::Modifiers {
                keys,
                pressed: false,
            });
        }
        self.touch_contacts.clear();
        self.primary = None;
        self.gesture_active = false;
        actions
    }

    fn mapped_xy(&self, x: f64, y: f64) -> (i32, i32) {
        map_tablet(self.ctx.pen_mapping, &self.ctx.geometry, x, y)
    }

    fn tablet_action_from_input(
        &self,
        tool: InputTool,
        phase: InputPhase,
        input: &ValidatedInput,
        pressure: f64,
    ) -> BackendAction {
        let (x, y) = self.mapped_xy(input.x, input.y);
        BackendAction::Tablet(TabletAction {
            tool,
            phase,
            x,
            y,
            pressure: scale_pressure(pressure),
            tilt_x: scale_tilt(input.tilt_x),
            tilt_y: scale_tilt(input.tilt_y),
            mapping: self.ctx.pen_mapping,
        })
    }

    fn tablet_cancel_marker(&self, tool: InputTool) -> BackendAction {
        let marker = self.pen_marker.unwrap_or(PenMarker {
            x: 0,
            y: 0,
            tilt_x: 0,
            tilt_y: 0,
        });
        Self::tablet_cancel_from_marker(self.ctx.pen_mapping, marker, tool)
    }

    fn tablet_cancel_from_marker(
        mapping: PenMapping,
        marker: PenMarker,
        tool: InputTool,
    ) -> BackendAction {
        BackendAction::Tablet(TabletAction {
            tool,
            phase: InputPhase::Cancel,
            x: marker.x,
            y: marker.y,
            pressure: 0,
            tilt_x: marker.tilt_x,
            tilt_y: marker.tilt_y,
            mapping,
        })
    }

    fn cancel_pen_tool(&mut self, now_ms: u64) -> Vec<BackendAction> {
        let Some(old_tool) = self.pen_tool.take() else {
            return Vec::new();
        };
        let marker = self.pen_marker.take().unwrap_or(PenMarker {
            x: 0,
            y: 0,
            tilt_x: 0,
            tilt_y: 0,
        });
        self.pen_contact = false;
        self.last_pen_end_ms = Some(now_ms);
        vec![Self::tablet_cancel_from_marker(
            self.ctx.pen_mapping,
            marker,
            old_tool,
        )]
    }

    fn handle_pen(&mut self, now_ms: u64, input: ValidatedInput) -> Vec<BackendAction> {
        let tool = input.tool;
        let phase = input.phase;

        // Validate stateful phase transitions before mutating any state.
        match phase {
            InputPhase::Move | InputPhase::Up => {
                if self.pen_tool != Some(tool) || !self.pen_contact {
                    return self.reject();
                }
            }
            InputPhase::Hover | InputPhase::Down | InputPhase::Cancel => {}
        }

        self.counters.accepted += 1;

        let mut actions = if self.ctx.palm.mode == PalmRejectionMode::Pen {
            self.cancel_touch_for_palm()
        } else {
            Vec::new()
        };

        if phase == InputPhase::Cancel {
            if self.pen_tool.is_some() {
                actions.extend(self.cancel_pen_tool(now_ms));
            }
            return actions;
        }

        if self.pen_tool.is_some_and(|active_tool| active_tool != tool) {
            actions.extend(self.cancel_pen_tool(now_ms));
        }

        match phase {
            InputPhase::Hover => {
                if self.pen_contact {
                    // Invalid hover during contact: lift the old contact first.
                    if let Some(old) = self.pen_tool.take() {
                        actions.push(self.tablet_cancel_marker(old));
                    }
                    self.pen_contact = false;
                    self.pen_marker = None;
                }
                let (x, y) = self.mapped_xy(input.x, input.y);
                let tilt_x = scale_tilt(input.tilt_x);
                let tilt_y = scale_tilt(input.tilt_y);
                actions.push(self.tablet_action_from_input(tool, phase, &input, 0.0));
                self.pen_tool = Some(tool);
                self.pen_contact = false;
                self.pen_marker = Some(PenMarker {
                    x,
                    y,
                    tilt_x,
                    tilt_y,
                });
            }
            InputPhase::Down => {
                if self.pen_contact && self.pen_tool == Some(tool) {
                    actions.push(self.tablet_cancel_marker(tool));
                }
                let (x, y) = self.mapped_xy(input.x, input.y);
                let tilt_x = scale_tilt(input.tilt_x);
                let tilt_y = scale_tilt(input.tilt_y);
                actions.push(self.tablet_action_from_input(tool, phase, &input, input.pressure));
                self.pen_tool = Some(tool);
                self.pen_contact = true;
                self.pen_marker = Some(PenMarker {
                    x,
                    y,
                    tilt_x,
                    tilt_y,
                });
            }
            InputPhase::Move => {
                let (x, y) = self.mapped_xy(input.x, input.y);
                let tilt_x = scale_tilt(input.tilt_x);
                let tilt_y = scale_tilt(input.tilt_y);
                actions.push(self.tablet_action_from_input(tool, phase, &input, input.pressure));
                self.pen_marker = Some(PenMarker {
                    x,
                    y,
                    tilt_x,
                    tilt_y,
                });
            }
            InputPhase::Up => {
                let (x, y) = self.mapped_xy(input.x, input.y);
                let tilt_x = scale_tilt(input.tilt_x);
                let tilt_y = scale_tilt(input.tilt_y);
                actions.push(self.tablet_action_from_input(tool, phase, &input, 0.0));
                self.pen_marker = Some(PenMarker {
                    x,
                    y,
                    tilt_x,
                    tilt_y,
                });
                self.pen_tool = None;
                self.pen_contact = false;
                self.last_pen_end_ms = Some(now_ms);
            }
            InputPhase::Cancel => unreachable!(),
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::geometry::Size;
    use crate::input::protocol::{negotiate_input, InputAvailability, InputRequest};

    fn ctx(palm: PalmPolicy) -> RouterContext {
        let geometry = InputGeometry::synthetic(1920, 1200);
        let request = InputRequest {
            version: 1,
            touch: true,
            pen: true,
            max_contacts: 10,
        };
        let grant = negotiate_input(Some(&request), &InputAvailability::fake(), true).unwrap();
        RouterContext {
            geometry,
            grant,
            palm,
            pen_mapping: PenMapping::Output,
        }
    }

    fn ev(tool: InputTool, phase: InputPhase, contact: u32, x: f64, y: f64) -> ValidatedInput {
        ValidatedInput {
            tool,
            phase,
            contact,
            x,
            y,
            pressure: 0.5,
            tilt_x: 0.0,
            tilt_y: 0.0,
            timestamp_us: 0,
            modifiers: Vec::new(),
        }
    }

    #[test]
    fn touch_down_move_up_sequence() {
        let mut router = InputRouter::new(ctx(PalmPolicy::default()));
        let actions = router.handle(0, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5));
        assert_eq!(
            actions,
            vec![
                BackendAction::PointerMove { x: 960, y: 600 },
                BackendAction::PointerButton {
                    button: PointerButton::Left,
                    pressed: true
                }
            ]
        );
        let actions = router.handle(10, ev(InputTool::Touch, InputPhase::Move, 0, 0.25, 0.75));
        assert_eq!(actions, vec![BackendAction::PointerMove { x: 480, y: 900 }]);
        let actions = router.handle(20, ev(InputTool::Touch, InputPhase::Up, 0, 0.25, 0.75));
        assert_eq!(
            actions,
            vec![BackendAction::PointerButton {
                button: PointerButton::Left,
                pressed: false
            }]
        );
        assert_eq!(router.active_contact_count(), 0);
    }

    #[test]
    fn modifiers_are_pressed_before_button_and_released_after() {
        let mut router = InputRouter::new(ctx(PalmPolicy::default()));
        let mut down = ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5);
        down.modifiers = vec![Modifier::Ctrl, Modifier::Shift];
        let actions = router.handle(0, down);
        assert_eq!(
            actions,
            vec![
                BackendAction::PointerMove { x: 960, y: 600 },
                BackendAction::Modifiers {
                    keys: vec![Modifier::Ctrl, Modifier::Shift],
                    pressed: true
                },
                BackendAction::PointerButton {
                    button: PointerButton::Left,
                    pressed: true
                },
            ]
        );
        let actions = router.handle(1, ev(InputTool::Touch, InputPhase::Up, 0, 0.5, 0.5));
        assert_eq!(
            actions,
            vec![
                BackendAction::PointerButton {
                    button: PointerButton::Left,
                    pressed: false
                },
                BackendAction::Modifiers {
                    keys: vec![Modifier::Ctrl, Modifier::Shift],
                    pressed: false
                },
            ]
        );
    }

    #[test]
    fn primary_only_multi_touch_and_remaining_contacts_ignored() {
        let mut router = InputRouter::new(ctx(PalmPolicy::default()));
        let _ = router.handle(0, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5));
        assert!(router
            .handle(1, ev(InputTool::Touch, InputPhase::Down, 1, 0.2, 0.2))
            .is_empty());
        assert!(router
            .handle(2, ev(InputTool::Touch, InputPhase::Move, 1, 0.3, 0.3))
            .is_empty());
        let actions = router.handle(3, ev(InputTool::Touch, InputPhase::Up, 0, 0.5, 0.5));
        assert_eq!(
            actions,
            vec![BackendAction::PointerButton {
                button: PointerButton::Left,
                pressed: false
            }]
        );
        // Remaining contact is ignored until it lifts; a new down does not
        // become a ghost primary while it is still active.
        assert!(router
            .handle(4, ev(InputTool::Touch, InputPhase::Down, 2, 0.4, 0.4))
            .is_empty());
        assert!(router
            .handle(5, ev(InputTool::Touch, InputPhase::Up, 1, 0.3, 0.3))
            .is_empty());
        assert!(router
            .handle(6, ev(InputTool::Touch, InputPhase::Up, 2, 0.4, 0.4))
            .is_empty());
        let actions = router.handle(7, ev(InputTool::Touch, InputPhase::Down, 3, 0.5, 0.5));
        assert_eq!(actions.len(), 2);
        assert_eq!(router.counters().rejected, 0);
    }

    #[test]
    fn duplicate_down_releases_old_and_unknown_events_reject() {
        let mut router = InputRouter::new(ctx(PalmPolicy::default()));
        let _ = router.handle(0, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5));
        let actions = router.handle(1, ev(InputTool::Touch, InputPhase::Down, 0, 0.1, 0.1));
        assert_eq!(
            actions,
            vec![
                BackendAction::PointerButton {
                    button: PointerButton::Left,
                    pressed: false
                },
                BackendAction::PointerMove { x: 192, y: 120 },
                BackendAction::PointerButton {
                    button: PointerButton::Left,
                    pressed: true
                },
            ]
        );
        assert!(router
            .handle(2, ev(InputTool::Touch, InputPhase::Move, 7, 0.5, 0.5))
            .is_empty());
        assert!(router
            .handle(3, ev(InputTool::Touch, InputPhase::Up, 7, 0.5, 0.5))
            .is_empty());
        assert_eq!(router.counters().rejected, 2);
        assert!(router
            .handle(4, ev(InputTool::Touch, InputPhase::Cancel, 99, 0.5, 0.5))
            .is_empty());
        assert_eq!(router.counters().rejected, 2);
    }

    #[test]
    fn palm_rejection_suppresses_touch_and_guards_after_pen() {
        let palm = PalmPolicy {
            mode: PalmRejectionMode::Pen,
            guard_ms: 150,
        };
        let mut router = InputRouter::new(ctx(palm));
        let _ = router.handle(0, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5));
        // Pen hover cancels the active touch and suppresses touch afterwards.
        let actions = router.handle(10, ev(InputTool::Pen, InputPhase::Hover, 0, 0.2, 0.2));
        assert_eq!(
            actions,
            vec![
                BackendAction::PointerButton {
                    button: PointerButton::Left,
                    pressed: false
                },
                BackendAction::Tablet(TabletAction {
                    tool: InputTool::Pen,
                    phase: InputPhase::Hover,
                    x: 384,
                    y: 240,
                    pressure: 0,
                    tilt_x: 0,
                    tilt_y: 0,
                    mapping: PenMapping::Output,
                }),
            ]
        );
        assert!(router
            .handle(20, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5))
            .is_empty());
        let down = router.handle(30, ev(InputTool::Pen, InputPhase::Down, 0, 0.2, 0.2));
        assert_eq!(down.len(), 1);
        let up = router.handle(40, ev(InputTool::Pen, InputPhase::Up, 0, 0.2, 0.2));
        assert_eq!(up.len(), 1);
        // Within 150 ms guard after pen up: suppressed.
        assert!(router
            .handle(100, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5))
            .is_empty());
        // After the guard: touch works again.
        let touch = router.handle(200, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5));
        assert_eq!(touch.len(), 2);
        assert_eq!(router.counters().suppressed_touch, 2);
    }

    #[test]
    fn palm_off_never_suppresses() {
        let mut router = InputRouter::new(ctx(PalmPolicy {
            mode: PalmRejectionMode::Off,
            guard_ms: 200,
        }));
        let _ = router.handle(0, ev(InputTool::Pen, InputPhase::Hover, 0, 0.2, 0.2));
        let actions = router.handle(1, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5));
        assert_eq!(actions.len(), 2);
        assert_eq!(router.counters().suppressed_touch, 0);
    }

    #[test]
    fn pen_sequences_and_tool_switch() {
        let mut router = InputRouter::new(ctx(PalmPolicy::default()));
        let mut down = ev(InputTool::Pen, InputPhase::Down, 0, 0.25, 0.75);
        down.pressure = 0.25;
        down.tilt_x = -45.0;
        let actions = router.handle(0, down);
        assert_eq!(
            actions,
            vec![BackendAction::Tablet(TabletAction {
                tool: InputTool::Pen,
                phase: InputPhase::Down,
                x: 480,
                y: 900,
                pressure: 2048,
                tilt_x: -4500,
                tilt_y: 0,
                mapping: PenMapping::Output,
            })]
        );
        let actions = router.handle(1, ev(InputTool::Eraser, InputPhase::Hover, 0, 0.5, 0.5));
        assert_eq!(actions.len(), 2);
        assert!(matches!(
            &actions[0],
            BackendAction::Tablet(TabletAction {
                tool: InputTool::Pen,
                phase: InputPhase::Cancel,
                pressure: 0,
                ..
            })
        ));
        assert!(matches!(
            &actions[1],
            BackendAction::Tablet(TabletAction {
                tool: InputTool::Eraser,
                phase: InputPhase::Hover,
                pressure: 0,
                ..
            })
        ));
        // Move for a hover (not down) is rejected.
        assert!(router
            .handle(2, ev(InputTool::Eraser, InputPhase::Move, 0, 0.5, 0.5))
            .is_empty());
        let eraser_down = router.handle(3, ev(InputTool::Eraser, InputPhase::Down, 0, 0.5, 0.5));
        assert!(matches!(
            &eraser_down[0],
            BackendAction::Tablet(TabletAction {
                tool: InputTool::Eraser,
                phase: InputPhase::Down,
                ..
            })
        ));
        let cancel = router.handle(4, ev(InputTool::Eraser, InputPhase::Cancel, 0, 0.5, 0.5));
        assert!(matches!(
            &cancel[0],
            BackendAction::Tablet(TabletAction {
                tool: InputTool::Eraser,
                phase: InputPhase::Cancel,
                pressure: 0,
                ..
            })
        ));
        assert_eq!(router.counters().rejected, 1);
    }

    #[test]
    fn release_all_clears_contacts() {
        let mut router = InputRouter::new(ctx(PalmPolicy::default()));
        let _ = router.handle(0, ev(InputTool::Touch, InputPhase::Down, 0, 0.5, 0.5));
        let _ = router.handle(1, ev(InputTool::Pen, InputPhase::Down, 0, 0.5, 0.5));
        assert!(router.active_contact_count() >= 1);
        let actions = router.release_all(ReleaseReason::Disconnect);
        assert_eq!(
            actions,
            vec![BackendAction::ReleaseAll {
                reason: ReleaseReason::Disconnect
            }]
        );
        assert_eq!(router.active_contact_count(), 0);
    }

    #[test]
    fn tablet_size_mismatch_uses_pen_size() {
        let mut c = ctx(PalmPolicy::default());
        c.geometry.pen_size = Size {
            width: 1280,
            height: 800,
        };
        let mut router = InputRouter::new(c);
        let actions = router.handle(0, ev(InputTool::Pen, InputPhase::Hover, 0, 0.5, 0.5));
        match &actions[0] {
            BackendAction::Tablet(action) => assert_eq!((action.x, action.y), (640, 400)),
            other => panic!("unexpected action {other:?}"),
        }
    }
}
