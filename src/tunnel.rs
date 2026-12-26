//! expose-client protocol. See "Tunnel rules" in `spec/architecture.md`.

use tokio::{io::DuplexStream, sync::mpsc};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TunnelState {
    Connecting,
    Online,
}

/// Runs until dropped. Sends one stream to `streams` for each visitor connection.
pub async fn run(
    _server_url: String,
    _streams: mpsc::Sender<DuplexStream>,
    _state: impl Fn(TunnelState),
) {
    todo!()
}
