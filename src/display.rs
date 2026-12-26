//! Display list and virtual displays.

use crate::proto::Display;

pub fn list() -> Vec<Display> {
    todo!()
}

/// Returns the display id. The display exists until `remove` or process exit.
pub fn add_virtual(_w: u16, _h: u16, _fps: u8, _hidpi: bool) -> Result<u32, String> {
    todo!()
}

pub fn remove_virtual(_id: u32) {
    todo!()
}
