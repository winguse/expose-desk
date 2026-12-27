//! Screen and audio capture and encoding.

mod audio;
mod capture;
mod mute;
mod video;

use crate::proto::{HostMsg, StreamRequest};
pub use mute::Mute;
use objc2_core_graphics::CGPreflightScreenCaptureAccess;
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
pub struct Stream(Arc<capture::Engine>);

impl Stream {
    /// Sends `VideoConfig`, `VideoFrame`, `AudioConfig` and `AudioFrame` to `out`. Never blocks on `out`:
    /// if it is full, drop the encoded frame and force a keyframe.
    /// Sends `Notice` if capture fails later. Returns an error if the permission is missing.
    pub fn start(
        request: &StreamRequest,
        out: mpsc::Sender<HostMsg>,
        gate: Arc<Gate>,
    ) -> Result<Stream, String> {
        if !CGPreflightScreenCaptureAccess() {
            return Err("The Screen Recording permission is missing on the Mac".into());
        }
        let engine = capture::Engine::new(request, out, gate);
        engine.start();
        Ok(Stream(engine))
    }
    pub fn request_keyframe(&self) {
        self.0.retry(true);
    }
    pub fn set_kbps(&self, kbps: u32) {
        self.0.set_kbps(kbps);
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.0.stop();
    }
}
