//! Login, viewer replacement, message dispatch, send priority, rate control.

use crate::tunnel::TunnelState;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone)]
pub struct Settings {
    pub server_url: String,
    pub password: String,
    pub fps: u8,
    pub max_kbps: u32,
    pub audio: bool,
    pub files: bool,
    pub clipboard: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Status {
    pub tunnel: TunnelState,
    pub viewer: bool,
}

#[derive(Debug)]
pub enum Command {
    DisconnectViewer,
}

/// Runs the tunnel and all sessions until dropped. The app restarts it to change settings.
pub async fn run(
    _settings: Settings,
    _status: watch::Sender<Status>,
    _commands: mpsc::Receiver<Command>,
) {
    todo!()
}
