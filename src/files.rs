//! File transfer in both directions.

use crate::proto::{Common, HostMsg};
use tokio::sync::mpsc;

/// Cancels transfers and deletes partial files on drop.
pub struct Files {}

impl Files {
    /// `out` has a small capacity. The session drains it only when no video waits.
    pub fn new(_out: mpsc::Sender<HostMsg>) -> Files {
        todo!()
    }
    /// Handles the `File*` messages. Ignores others.
    pub fn handle(&mut self, _msg: Common) {
        todo!()
    }
    /// Sends the files that are on the Mac clipboard.
    pub fn send_copied(&mut self) {
        todo!()
    }
}
