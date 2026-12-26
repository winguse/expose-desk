//! Clipboard text.

use crate::proto::MAX_CLIPBOARD;
use objc2::rc::{autoreleasepool, Retained};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use objc2_foundation::NSString;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use tokio::sync::mpsc;

/// macOS has no notification. One check only reads a counter.
const POLL: Duration = Duration::from_millis(500);

/// Markers from nspasteboard.org.
const PRIVATE_TYPES: [&str; 2] = [
    "org.nspasteboard.ConcealedType",
    "org.nspasteboard.TransientType",
];

/// The `changeCount` that the last `set` made.
static OWN_CHANGE: AtomicIsize = AtomicIsize::new(-1);

#[cfg(not(test))]
pub(crate) fn general() -> Retained<NSPasteboard> {
    NSPasteboard::generalPasteboard()
}

/// Unit tests must never use the real clipboard.
#[cfg(test)]
pub(crate) fn general() -> Retained<NSPasteboard> {
    NSPasteboard::pasteboardWithName(&NSString::from_str("expose-desk-test"))
}

/// Sends new clipboard text to `out` until dropped. Does not send text that came from `set`,
/// text above `MAX_CLIPBOARD`, or items that a password manager marks as concealed.
pub async fn watch(out: mpsc::Sender<String>) {
    let count = || autoreleasepool(|_| general().changeCount());
    let mut seen = count();
    loop {
        tokio::time::sleep(POLL).await;
        let now = count();
        if now == seen {
            continue;
        }
        seen = now;
        if now == OWN_CHANGE.load(Relaxed) {
            continue;
        }
        // The app that owns the text can be slow to supply it.
        let text = tokio::task::spawn_blocking(|| autoreleasepool(|_| read(&general()))).await;
        if let Ok(Some(text)) = text {
            if out.send(text).await.is_err() {
                return;
            }
        }
    }
}

pub fn set(text: &str) {
    autoreleasepool(|_| OWN_CHANGE.store(write(&general(), text), Relaxed));
}

/// Returns the new `changeCount`.
fn write(board: &NSPasteboard, text: &str) -> isize {
    let count = board.clearContents();
    // SAFETY: AppKit sets this constant at load.
    board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    count
}

fn read(board: &NSPasteboard) -> Option<String> {
    let types = board.types()?;
    if PRIVATE_TYPES
        .iter()
        .any(|t| types.containsObject(&NSString::from_str(t)))
    {
        return None;
    }
    // SAFETY: AppKit sets this constant at load.
    let text = board.stringForType(unsafe { NSPasteboardTypeString })?;
    // UTF-8 is never shorter than UTF-16 units, so this avoids a copy of a very large text.
    if text.length() > MAX_CLIPBOARD {
        return None;
    }
    let text = text.to_string();
    (!text.is_empty() && text.len() <= MAX_CLIPBOARD).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_writes() {
        let board = NSPasteboard::pasteboardWithUniqueName();
        let count = write(&board, "héllo 😀\n");
        assert_eq!(board.changeCount(), count);
        assert_eq!(read(&board).as_deref(), Some("héllo 😀\n"));
        write(&board, "");
        assert_eq!(read(&board), None);
    }

    #[test]
    fn skips_private_items() {
        for marker in PRIVATE_TYPES {
            let board = NSPasteboard::pasteboardWithUniqueName();
            write(&board, "secret");
            board.setString_forType(&NSString::from_str(""), &NSString::from_str(marker));
            assert_eq!(read(&board), None);
        }
    }

    #[test]
    fn skips_text_above_the_limit() {
        let board = NSPasteboard::pasteboardWithUniqueName();
        write(&board, &"a".repeat(MAX_CLIPBOARD));
        assert_eq!(read(&board).map(|t| t.len()), Some(MAX_CLIPBOARD));
        write(&board, &"a".repeat(MAX_CLIPBOARD + 1));
        assert_eq!(read(&board), None);
        write(&board, &"é".repeat(MAX_CLIPBOARD / 2 + 1));
        assert_eq!(read(&board), None);
    }

    #[tokio::test]
    async fn watch_sends_new_text_but_no_echo() {
        write(&general(), "old");
        let (tx, mut rx) = mpsc::channel(1);
        let steps = async {
            tokio::time::sleep(POLL * 2).await;
            set("from viewer");
            tokio::time::sleep(POLL * 2).await;
            write(&general(), "from mac");
            assert_eq!(rx.recv().await.as_deref(), Some("from mac"));
            assert!(rx.try_recv().is_err());
        };
        tokio::select! {
            _ = watch(tx) => panic!("watch ended"),
            _ = steps => {}
        }
    }
}
