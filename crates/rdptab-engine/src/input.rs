//! Per-tab RDP `FastPath` input state wrapper around `ironrdp_input::Database`.
//!
//! Tracks pressed keys and mouse buttons independently per tab so switching tabs
//! or losing focus cleanly releases all held inputs on the previous remote session.

use std::fmt;

use ironrdp_pdu::input::fast_path::FastPathInputEvent;
use smallvec::SmallVec;

pub use ironrdp_input::{
    MouseButton, MousePosition, Operation as InputOp, Scancode, WheelRotations,
};

/// Standard PC/AT Set-1 scancode for Left Control.
pub const SCANCODE_LCTRL: Scancode = Scancode::from_u8(false, 0x1D);
/// Standard PC/AT Set-1 scancode for Left Alt.
pub const SCANCODE_LALT: Scancode = Scancode::from_u8(false, 0x38);
/// Standard PC/AT Set-1 extended scancode for Delete.
pub const SCANCODE_DELETE: Scancode = Scancode::from_u8(true, 0x53);

/// Per-tab input state tracker producing deduplicated `FastPathInputEvent` batches.
#[derive(Default)]
pub struct TabInputState {
    db: ironrdp_input::Database,
}

impl fmt::Debug for TabInputState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TabInputState")
            .field("mouse_position", &self.db.mouse_position())
            .finish_non_exhaustive()
    }
}

impl TabInputState {
    /// Creates an empty per-tab input tracker.
    pub fn new() -> Self {
        Self {
            db: ironrdp_input::Database::new(),
        }
    }

    /// Applies high-level operations and returns only the `FastPath` state deltas to transmit.
    pub fn apply(
        &mut self,
        ops: impl IntoIterator<Item = InputOp>,
    ) -> SmallVec<[FastPathInputEvent; 2]> {
        self.db.apply(ops)
    }

    /// Releases every currently pressed key and mouse button on the remote session.
    pub fn release_all(&mut self) -> SmallVec<[FastPathInputEvent; 2]> {
        self.db.release_all()
    }

    /// Returns whether `scancode` is currently tracked as pressed on this tab.
    pub fn is_key_pressed(&self, scancode: Scancode) -> bool {
        self.db.is_key_pressed(scancode)
    }

    /// Builds a self-contained `Ctrl+Alt+Del` press+release sequence.
    pub fn ctrl_alt_del_sequence() -> SmallVec<[FastPathInputEvent; 2]> {
        let mut temp = ironrdp_input::Database::new();
        temp.apply([
            InputOp::KeyPressed(SCANCODE_LCTRL),
            InputOp::KeyPressed(SCANCODE_LALT),
            InputOp::KeyPressed(SCANCODE_DELETE),
            InputOp::KeyReleased(SCANCODE_DELETE),
            InputOp::KeyReleased(SCANCODE_LALT),
            InputOp::KeyReleased(SCANCODE_LCTRL),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_all_emits_release_events_for_held_keys() {
        let mut state = TabInputState::new();
        let sc = Scancode::from_u8(false, 0x1E); // A
        let press = state.apply([InputOp::KeyPressed(sc)]);
        assert_eq!(press.len(), 1);
        assert!(state.is_key_pressed(sc));

        let released = state.release_all();
        assert_eq!(released.len(), 1);
        assert!(!state.is_key_pressed(sc));
        assert!(state.release_all().is_empty());
    }

    #[test]
    fn ctrl_alt_del_sequence_emits_six_fastpath_events() {
        let seq = TabInputState::ctrl_alt_del_sequence();
        assert_eq!(seq.len(), 6);
    }
}
