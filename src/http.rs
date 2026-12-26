//! Minimal HTTP/1.1 for one visitor stream: embedded files, and upgrade of `/ws`.

use tokio::io::DuplexStream;
use tokio_tungstenite::WebSocketStream;

/// Serves files. Returns the WebSocket if the visitor upgrades `/ws`.
pub async fn serve(_stream: DuplexStream) -> Option<WebSocketStream<DuplexStream>> {
    todo!()
}
