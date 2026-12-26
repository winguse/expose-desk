//! Clipboard text.

use tokio::sync::mpsc;

/// Sends new clipboard text to `out` until dropped. Does not send text that came from `set`,
/// text above `MAX_CLIPBOARD`, or items that a password manager marks as concealed.
pub async fn watch(_out: mpsc::Sender<String>) {
    todo!()
}

pub fn set(_text: &str) {
    todo!()
}
