//! Mouse, scroll, keyboard and text through CGEvent.

use crate::proto::ViewerMsg;

/// Releases all pressed keys and buttons on drop.
pub struct Input {}

impl Input {
    /// `display` is the real display id, never 0.
    pub fn new(_display: u32) -> Input {
        todo!()
    }
    pub fn set_display(&mut self, _display: u32) {
        todo!()
    }
    /// Handles the `0x20` to `0x25` messages. Ignores others.
    pub fn handle(&mut self, _msg: &ViewerMsg) {
        todo!()
    }
}
