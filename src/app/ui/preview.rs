//! Draws the window into PNG files. The window never comes on the screen. For `examples/window_shot.rs`.

use super::*;
use crate::access::Life;
use crate::session::Status;
use objc2_foundation::NSDictionary;
use std::path::Path;

const LINK: &str = "https://desk.example.com/#q7Rk2mZx9LpT4vWcY1sNfA";

/// Must run on the main thread.
pub fn render(dir: &Path) {
    let mtm = MainThreadMarker::new().expect("main thread");
    for (name, pointer) in [("full", true), ("arch", false)] {
        let tiff = menu_image(pointer, 68.0).TIFFRepresentation();
        std::fs::write(
            dir.join(format!("menu-{name}.tiff")),
            tiff.expect("TIFF").to_vec(),
        )
        .expect("write");
    }
    let online = |viewer| {
        Some(Status {
            tunnel: TunnelState::Online,
            viewers: usize::from(viewer),
        })
    };
    let connecting = Some(Status {
        tunnel: TunnelState::Connecting,
        viewers: 0,
    });
    let error = "Set the server URL first: wss://host/token";
    let keychain = "Keychain error -25293: The user name or passphrase you entered is not correct.";
    for (name, status, server, error, shown) in [
        ("setup", None, "", Some(error), false),
        (
            "online",
            online(false),
            "wss://desk.example.com/s3cret-token",
            None,
            false,
        ),
        (
            "viewer",
            online(true),
            "wss://desk.example.com/s3cret-token",
            None,
            true,
        ),
        (
            "connecting",
            connecting,
            "wss://host:8443/s3cret/desk.example.com",
            None,
            false,
        ),
        (
            "error",
            None,
            "wss://desk.example.com/s3cret-token",
            Some(keychain),
            false,
        ),
    ] {
        let viewer = status.is_some_and(|s| s.viewers > 0);
        let (calls, _) = tokio::sync::mpsc::unbounded_channel();
        let delegate = Delegate::new(mtm, calls, None, true);
        delegate.ivars().ui.set(delegate.build()).ok();
        delegate.update(Snapshot {
            status,
            desks: if viewer {
                let mut desk = Desk::new((1180, 776, 60), true);
                desk.serial = 1;
                vec![desk]
            } else {
                Vec::new()
            },
            clients: if viewer {
                [("session_20261231_1100", false), ("Office iPad", true)]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (name, control))| Client {
                        id: i as u32,
                        name: name.into(),
                        control,
                        life: Life::For(3600),
                        expires: Some(1_800_000_000),
                        shows: Shows::default(),
                        connected: i == 0,
                        mtls_fingerprint: None,
                    })
                    .collect()
            } else {
                Vec::new()
            },
            link: status.map(|_| LINK.into()),
            code: status.map(|_| LINK.into()),
            paused: false,
            values: Some([("server", server.into())].into()),
            error: error.map(Into::into),
        });
        if !viewer {
            delegate.show_clients(&[], &[]);
            delegate.show_desks(&[], &[]);
        }
        delegate.show_server(shown);
        delegate.show_code(shown);
        let ui = delegate.ivars().ui.get().expect("set above");
        if name == "error" {
            ui.invalid.setStringValue(ns_string!(
                "server must be wss://host/token or wss://host/token/domain"
            ));
            ui.screen
                .show(false, "Missing: the viewer cannot see the screen");
            check_editor(ui);
        }
        let tabs: &[usize] = match name {
            "viewer" => &[0, 1, 2],
            "setup" | "error" => &[SETTINGS_TAB],
            _ => &[1], // Clients, with the QR code
        };
        for &tab in tabs {
            delegate.select_tab(tab);
            let suffix = if name == "viewer" {
                format!("-{}", TABS[tab].to_lowercase())
            } else {
                String::new()
            };
            for (mode, appearance) in unsafe {
                // SAFETY: these are AppKit constants.
                [
                    ("light", NSAppearanceNameAqua),
                    ("dark", NSAppearanceNameDarkAqua),
                ]
            } {
                ui.window
                    .setAppearance(NSAppearance::appearanceNamed(appearance).as_deref());
                ui.window.layoutIfNeeded();
                // The frame of the window also draws the title bar and the background.
                // SAFETY: the content view of a window has a superview.
                let frame = unsafe { ui.window.contentView().and_then(|v| v.superview()) }
                    .expect("window frame");
                let bitmap = frame
                    .bitmapImageRepForCachingDisplayInRect(frame.bounds())
                    .expect("bitmap");
                frame.cacheDisplayInRect_toBitmapImageRep(frame.bounds(), &bitmap);
                // SAFETY: there are no properties.
                let png = unsafe {
                    bitmap.representationUsingType_properties(
                        NSBitmapImageFileType::PNG,
                        &NSDictionary::new(),
                    )
                };
                std::fs::write(
                    dir.join(format!("{name}{suffix}-{mode}.png")),
                    png.expect("PNG").to_vec(),
                )
                .expect("write");
            }
        }
    }
}

/// Text from the server field must have the concealed marker. Uses a private pasteboard.
fn check_editor(ui: &Ui) {
    let Field::Text(server) = &ui.fields[SERVER] else {
        unreachable!("the server is text");
    };
    // SAFETY: the client is a text field of this window.
    let editor = unsafe { ui.window.fieldEditor_forObject(true, Some(server)) };
    let editor = editor.and_then(|e| e.downcast::<Editor>().ok());
    let editor = editor.expect("own editor");
    editor.setString(ns_string!("wss://host/token"));
    // SAFETY: there is no sender.
    unsafe { editor.selectAll(None) };
    let board = NSPasteboard::pasteboardWithUniqueName();
    // SAFETY: this is an AppKit constant.
    let text = unsafe { NSPasteboardTypeString };
    assert!(editor.writeSelectionToPasteboard_types(&board, &editor.writablePasteboardTypes()));
    let copied = board.stringForType(text).map(|s| s.to_string());
    assert_eq!(copied.as_deref(), Some("wss://host/token"));
    let types = board.types().expect("types");
    assert!(types.containsObject(ns_string!("org.nspasteboard.ConcealedType")));
    editor.setString(ns_string!(""));
}
