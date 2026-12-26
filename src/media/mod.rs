//! Screen and audio capture and encoding.

use crate::proto::{HostMsg, StreamRequest};
use std::sync::{
    atomic::{AtomicBool, AtomicU32},
    Arc,
};
use tokio::sync::mpsc;

/// Shared by the session (writes `closed`) and the capture queue (writes `skipped`).
#[derive(Default)]
pub struct Gate {
    /// While true, skip captured frames before encoding.
    pub closed: AtomicBool,
    pub skipped: AtomicU32,
}

/// A running stream. Capture stops on drop.
pub struct Stream {}

impl Stream {
    /// Sends `VideoConfig`, `VideoFrame`, `AudioConfig` and `AudioFrame` to `out`. Never blocks on `out`:
    /// if it is full, drop the encoded frame and force a keyframe.
    pub fn start(
        _request: &StreamRequest,
        _out: mpsc::Sender<HostMsg>,
        _gate: Arc<Gate>,
    ) -> Result<Stream, String> {
        todo!()
    }
    pub fn request_keyframe(&self) {
        todo!()
    }
    pub fn set_kbps(&self, _kbps: u32) {
        todo!()
    }
}
