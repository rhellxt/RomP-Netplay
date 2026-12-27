//! EmulatorJS WebRTC DataChannel `"inputs"` message format and translation to/from
//! `romp_proto::msg::PadState`.
//!
//! Digital indices `0..=15` match Libretro's `RETRO_DEVICE_ID_JOYPAD_*` 1-to-1:
//! 0=B, 1=Y, 2=SELECT, 3=START, 4=UP, 5=DOWN, 6=LEFT, 7=RIGHT,
//! 8=A, 9=X, 10=L, 11=R, 12=L2, 13=R2, 14=L3, 15=R3.
//!
//! Analog stick directions occupy `16..=23` with magnitude `0..=32767`:
//! 16=L+X, 17=L-X, 18=L+Y (down), 19=L-Y (up),
//! 20=R+X, 21=R-X, 22=R+Y (down), 23=R-Y (up).
//!
//! Indices `24..=29` are local EmulatorJS hotkeys (quick save/load, rewind) and are ignored.

use romp_proto::msg::PadState;
use serde::{Deserialize, Serialize};

pub const MAX_PORTS: usize = 8;

/// Messages carried over the `"inputs"` WebRTC DataChannel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DataChannelMessage {
    /// Control signal sent by Host when leaving the room (`{"type": "host-left"}`).
    Control {
        #[serde(rename = "type")]
        kind: String,
    },
    /// Button or analog stick change (`{"player": 1, "index": 8, "value": 1}`).
    Input(InputEvent),
}

impl DataChannelMessage {
    pub fn host_left() -> Self {
        Self::Control {
            kind: "host-left".into(),
        }
    }

    pub fn is_host_left(&self) -> bool {
        matches!(self, Self::Control { kind } if kind == "host-left")
    }
}

/// Literal EmulatorJS input event over the `"inputs"` DataChannel.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InputEvent {
    pub player: u8,
    pub index: u8,
    pub value: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct StickDirections {
    pos: [i16; 4],
    neg: [i16; 4],
}

impl StickDirections {
    fn axis_value(&self, axis: usize) -> i16 {
        let diff = i32::from(self.pos[axis]) - i32::from(self.neg[axis]);
        diff.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
    }
}

/// Accumulates incremental EmulatorJS `InputEvent` updates into full `PadState` snapshots
/// per player port for injection into `romp-runner` via `AppMsg::Pad`.
#[derive(Debug, Clone)]
pub struct RemotePadTracker {
    pads: [PadState; MAX_PORTS],
    sticks: [StickDirections; MAX_PORTS],
}

impl Default for RemotePadTracker {
    fn default() -> Self {
        Self {
            pads: [PadState::default(); MAX_PORTS],
            sticks: [StickDirections::default(); MAX_PORTS],
        }
    }
}

impl RemotePadTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one EmulatorJS input event and returns the updated `(port, PadState)`,
    /// or `None` if the event targets an out-of-range port or a non-gameplay hotkey (`>= 24`).
    pub fn apply(&mut self, event: InputEvent) -> Option<(u8, PadState)> {
        let port = usize::from(event.player);
        if port >= MAX_PORTS {
            return None;
        }
        let pad = &mut self.pads[port];
        match event.index {
            0..=15 => {
                let bit = 1u16 << event.index;
                if event.value != 0.0 {
                    pad.buttons |= bit;
                } else {
                    pad.buttons &= !bit;
                }
                // Mirror L2/R2 analog triggers for cores that read trigger axes.
                if event.index == 12 {
                    pad.axes[4] = if event.value != 0.0 { i16::MAX } else { 0 };
                } else if event.index == 13 {
                    pad.axes[5] = if event.value != 0.0 { i16::MAX } else { 0 };
                }
                Some((event.player, *pad))
            }
            16..=23 => {
                let mag = clamp_magnitude(event.value);
                let stick = &mut self.sticks[port];
                let (axis, positive) = match event.index {
                    16 => (0, true),
                    17 => (0, false),
                    18 => (1, true),
                    19 => (1, false),
                    20 => (2, true),
                    21 => (2, false),
                    22 => (3, true),
                    23 => (3, false),
                    _ => unreachable!(),
                };
                if positive {
                    stick.pos[axis] = mag;
                } else {
                    stick.neg[axis] = mag;
                }
                pad.axes[axis] = stick.axis_value(axis);
                Some((event.player, *pad))
            }
            _ => None,
        }
    }

    /// Clears a port (e.g., when a guest disconnects so no buttons remain stuck).
    pub fn clear_port(&mut self, port: u8) -> Option<(u8, PadState)> {
        let idx = usize::from(port);
        if idx >= MAX_PORTS {
            return None;
        }
        self.pads[idx] = PadState::default();
        self.sticks[idx] = StickDirections::default();
        Some((port, PadState::default()))
    }

    /// Moves players between ports without releasing what they hold. Each entry is where a player was
    /// and where they go; two may swap. Returns the new state of every port involved.
    pub fn move_ports(&mut self, moves: &[(Option<u8>, Option<u8>)]) -> Vec<(u8, PadState)> {
        let valid = |port: Option<u8>| port.filter(|p| usize::from(*p) < MAX_PORTS);
        let mut touched = Vec::new();
        let mut held = Vec::new();
        for &(from, to) in moves {
            let state =
                valid(from).map(|p| (self.pads[usize::from(p)], self.sticks[usize::from(p)]));
            held.push((valid(to), state.unwrap_or_default()));
            touched.extend(valid(from));
            touched.extend(valid(to));
        }
        for &port in &touched {
            self.clear_port(port);
        }
        for (to, (pad, sticks)) in held {
            if let Some(port) = to {
                self.pads[usize::from(port)] = pad;
                self.sticks[usize::from(port)] = sticks;
            }
        }
        touched.sort_unstable();
        touched.dedup();
        touched
            .into_iter()
            .filter_map(|port| Some((port, self.state(port)?)))
            .collect()
    }

    pub fn state(&self, port: u8) -> Option<PadState> {
        self.pads.get(usize::from(port)).copied()
    }
}

/// Computes the minimal set of EmulatorJS `InputEvent` messages representing the delta
/// between two `PadState` snapshots (used by RomP in Guest mode).
pub fn diff_pad_state(player: u8, previous: PadState, current: PadState) -> Vec<InputEvent> {
    let mut events = Vec::new();
    let changed_buttons = previous.buttons ^ current.buttons;
    for index in 0..16u8 {
        let bit = 1u16 << index;
        if changed_buttons & bit != 0 {
            events.push(InputEvent {
                player,
                index,
                value: if current.buttons & bit != 0 { 1.0 } else { 0.0 },
            });
        }
    }

    let axis_indices: [(usize, u8, u8); 4] = [(0, 16, 17), (1, 18, 19), (2, 20, 21), (3, 22, 23)];
    for (axis, pos_idx, neg_idx) in axis_indices {
        let prev = previous.axes[axis];
        let curr = current.axes[axis];
        if prev == curr {
            continue;
        }
        let (prev_pos, prev_neg) = split_axis(prev);
        let (curr_pos, curr_neg) = split_axis(curr);
        if curr_pos != prev_pos {
            events.push(InputEvent {
                player,
                index: pos_idx,
                value: f64::from(curr_pos),
            });
        }
        if curr_neg != prev_neg {
            events.push(InputEvent {
                player,
                index: neg_idx,
                value: f64::from(curr_neg),
            });
        }
    }

    events
}

/// Every button and stick direction of `state`, released ones included, for when the other side may
/// have missed changes.
pub fn full_pad_state(player: u8, state: PadState) -> Vec<InputEvent> {
    let button = |index: u8| f64::from(u8::from(state.buttons & (1 << index) != 0));
    let mut events: Vec<InputEvent> = (0..16u8)
        .map(|index| InputEvent {
            player,
            index,
            value: button(index),
        })
        .collect();
    for (axis, index) in (0..4usize).zip((16u8..).step_by(2)) {
        let (positive, negative) = split_axis(state.axes[axis]);
        for (index, value) in [(index, positive), (index + 1, negative)] {
            events.push(InputEvent {
                player,
                index,
                value: f64::from(value),
            });
        }
    }
    events
}

fn split_axis(value: i16) -> (i16, i16) {
    if value >= 0 {
        (value, 0)
    } else {
        (0, value.saturating_neg())
    }
}

fn clamp_magnitude(value: f64) -> i16 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    value.round().min(f64::from(i16::MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_emulatorjs_input_and_host_left() {
        let msg: DataChannelMessage =
            serde_json::from_str(r#"{"player":1,"index":8,"value":1}"#).unwrap();
        assert_eq!(
            msg,
            DataChannelMessage::Input(InputEvent {
                player: 1,
                index: 8,
                value: 1.0,
            })
        );

        let left: DataChannelMessage = serde_json::from_str(r#"{"type":"host-left"}"#).unwrap();
        assert!(left.is_host_left());
    }

    #[test]
    fn digital_buttons_map_one_to_one_to_libretro_bits() {
        let mut tracker = RemotePadTracker::new();
        let (port, pad) = tracker
            .apply(InputEvent {
                player: 1,
                index: 8, // A
                value: 1.0,
            })
            .unwrap();
        assert_eq!(port, 1);
        assert_eq!(pad.buttons, 1 << 8);

        let (_, pad) = tracker
            .apply(InputEvent {
                player: 1,
                index: 3, // START
                value: 1.0,
            })
            .unwrap();
        assert_eq!(pad.buttons, (1 << 8) | (1 << 3));

        let (_, pad) = tracker
            .apply(InputEvent {
                player: 1,
                index: 8,
                value: 0.0,
            })
            .unwrap();
        assert_eq!(pad.buttons, 1 << 3);
    }

    #[test]
    fn analog_sticks_round_trip_without_getting_stuck() {
        let mut tracker = RemotePadTracker::new();
        let (_, pad) = tracker
            .apply(InputEvent {
                player: 2,
                index: 17, // L Stick Left (-X)
                value: 16383.5,
            })
            .unwrap();
        assert_eq!(pad.axes[0], -16384);

        // Diff from neutral to this state and replay on a second tracker.
        let events = diff_pad_state(2, PadState::default(), pad);
        let mut replay = RemotePadTracker::new();
        for ev in events {
            replay.apply(ev);
        }
        assert_eq!(replay.state(2), Some(pad));

        // Release and verify return to zero.
        let release = diff_pad_state(2, pad, PadState::default());
        for ev in release {
            replay.apply(ev);
        }
        assert_eq!(replay.state(2), Some(PadState::default()));
    }

    #[test]
    fn hotkeys_and_invalid_ports_are_ignored() {
        let mut tracker = RemotePadTracker::new();
        assert!(tracker
            .apply(InputEvent {
                player: 1,
                index: 24, // Quick Save State hotkey
                value: 1.0,
            })
            .is_none());
        assert!(tracker
            .apply(InputEvent {
                player: 9,
                index: 0,
                value: 1.0,
            })
            .is_none());
    }

    fn press(tracker: &mut RemotePadTracker, player: u8, index: u8) {
        tracker.apply(InputEvent {
            player,
            index,
            value: 1.0,
        });
    }

    #[test]
    fn players_change_ports_without_releasing_buttons() {
        let mut tracker = RemotePadTracker::new();
        press(&mut tracker, 1, 0);
        press(&mut tracker, 2, 3);
        // P2 left and P3 took its place.
        let changed = tracker.move_ports(&[(Some(1), None), (Some(2), Some(1))]);
        assert_eq!(changed.len(), 2);
        assert_eq!(tracker.state(1).unwrap().buttons, 1 << 3);
        assert_eq!(tracker.state(2).unwrap().buttons, 0);
        // A swap.
        press(&mut tracker, 2, 5);
        tracker.move_ports(&[(Some(1), Some(2)), (Some(2), Some(1))]);
        assert_eq!(tracker.state(1).unwrap().buttons, 1 << 5);
        assert_eq!(tracker.state(2).unwrap().buttons, 1 << 3);
    }

    #[test]
    fn full_state_overrides_whatever_the_other_side_had() {
        let mut tracker = RemotePadTracker::new();
        press(&mut tracker, 1, 9);
        let mut held = PadState {
            buttons: 1 << 4,
            ..Default::default()
        };
        held.axes[1] = -1200;
        for event in full_pad_state(1, held) {
            tracker.apply(event);
        }
        assert_eq!(tracker.state(1), Some(held));
    }

    #[test]
    fn clear_port_resets_stuck_buttons() {
        let mut tracker = RemotePadTracker::new();
        tracker.apply(InputEvent {
            player: 1,
            index: 0,
            value: 1.0,
        });
        let (_, cleared) = tracker.clear_port(1).unwrap();
        assert_eq!(cleared, PadState::default());
    }
}
