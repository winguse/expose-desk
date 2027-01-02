//! Menu bar item and window. See "Window" in `spec/app.md`.

mod arrangement;
mod hotkey;
pub mod preview;

use super::engine::Snapshot;
use crate::access::{time_text, Client, Desk, Invite, Life, Shows, Until, CODE_LIFE, LIVES, SIDES};
use crate::config::{self, Kind, Values, KEYS};
use crate::control::DeskEdit;
use crate::control::{Call, Request};
use crate::privacy;
use crate::tunnel::TunnelState;
use crate::{display, windows};
use arrangement::Arrangement;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    define_class, msg_send, sel, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::*;
use objc2_application_services::{kAXTrustedCheckOptionPrompt, AXIsProcessTrustedWithOptions};
use objc2_core_foundation::{kCFBooleanTrue, CFBoolean, CFDictionary, CFString};
use objc2_core_graphics::CGRequestScreenCaptureAccess;
use objc2_foundation::{
    ns_string, NSArray, NSDate, NSEdgeInsets, NSNotification, NSObject, NSPoint, NSRect, NSSize,
    NSString, NSTimer, NSURL,
};
use qrcodegen::{QrCode, QrCodeEcc};
use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::null_mut;
use std::ptr::NonNull;
use std::thread::JoinHandle;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

/// The smallest width of the window.
const WIDTH: f64 = 600.0;
const TABS: [&str; 4] = ["General", "Connection", "Clients", "Displays"];
const ICONS: [&str; 4] = ["gearshape", "network", "person.2", "display.2"];
const SETTINGS_TAB: usize = 1;
/// Height of the picture of the displays.
const ARRANGEMENT: f64 = 180.0;
/// Width of the text fields.
const FIELD: f64 = 320.0;
/// Width and height of the QR code.
const QR: f64 = 168.0;
/// Indices into `KEYS`.
const EXPOSE_ENABLED: usize = 0;
const SERVER: usize = 1;
const PUBLIC_URL: usize = 2;
const VIEWER_URL: usize = 3;
const LOCAL_MODE: usize = 4;
const LOCAL_PORT: usize = 5;
const LOCAL_MTLS: usize = 6;
const LIMITS_RANGE: std::ops::Range<usize> = 7..9;
const ALLOW_START: usize = 9;
const STOPPED: &str = "exclamationmark.triangle";
/// Seconds between the changes of the menu bar icon while a viewer is connected.
const FLASH: f64 = 0.8;
/// Seconds between new QR codes. A code is valid for twice this time, so that a person who scans it
/// has time to connect.
const NEW_CODE: f64 = CODE_LIFE.as_secs() as f64 / 2.0;

struct Ui {
    window: Retained<NSWindow>,
    symbol: Retained<NSImageView>,
    status: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    qr: Retained<NSImageView>,
    link: Retained<NSTextField>,
    show: Retained<NSButton>,
    copy: Retained<NSButton>,
    toolbar: Retained<NSToolbar>,
    /// The view that scrolls, with all pages.
    content: Retained<NSStackView>,
    pages: [Retained<NSStackView>; 4],
    arrangement: Retained<Arrangement>,
    /// The rights of the next client: control and the time limit.
    invite_control: Retained<NSButton>,
    invite_life: Retained<NSPopUpButton>,
    clients: Retained<NSStackView>,
    desks: Retained<NSStackView>,
    /// Same order as `KEYS`. On/off settings are check boxes.
    fields: Vec<Field>,
    show_server: Retained<NSButton>,
    viewer_kind: Retained<NSPopUpButton>,
    viewer_preview: Retained<NSTextField>,
    public_kind: Retained<NSPopUpButton>,
    public_preview: Retained<NSTextField>,
    local_kind: Retained<NSPopUpButton>,
    local_preview: Retained<NSTextField>,
    expose_server_row: Retained<NSStackView>,
    expose_public_row: Retained<NSStackView>,
    local_port_row: Retained<NSStackView>,
    local_mtls_row: Retained<NSStackView>,
    local_self_row: Retained<NSStackView>,
    local_san_input: Retained<NSTextView>,
    local_cert_info: Retained<NSTextField>,
    local_custom_row: Retained<NSStackView>,
    local_custom_info: Retained<NSTextField>,
    local_mtls_certs_row: Retained<NSStackView>,
    /// Why the last Save was rejected.
    invalid: Retained<NSTextField>,
    screen: Permission,
    control: Permission,
    menu: Retained<NSMenu>,
    menu_status: Retained<NSMenuItem>,
    menu_pause: Retained<NSMenuItem>,
}

enum Field {
    Text(Retained<NSTextField>),
    Switch(Retained<NSSwitch>),
    /// Records the hot key.
    Key(Retained<NSButton>),
}

/// A client, the time when its access ends, and the button that sets it.
type End = (u32, Retained<NSDatePicker>, Retained<NSButton>);

struct Permission {
    symbol: Retained<NSImageView>,
    detail: Retained<NSTextField>,
}

impl Permission {
    fn show(&self, allowed: bool, missing: &str) {
        let (symbol, color, text) = if allowed {
            (
                "checkmark.circle.fill",
                NSColor::systemGreenColor(),
                "Allowed",
            )
        } else {
            ("xmark.circle.fill", NSColor::systemRedColor(), missing)
        };
        self.symbol.setImage(symbol_image(symbol, 18.0).as_deref());
        self.symbol.setContentTintColor(Some(&color));
        self.detail.setStringValue(&NSString::from_str(text));
    }
}

struct Ivars {
    calls: UnboundedSender<Call>,
    network: RefCell<Option<JoinHandle<()>>>,
    ui: OnceCell<Ui>,
    item: OnceCell<Retained<NSStatusItem>>,
    /// Flashes the menu bar icon while a viewer is connected.
    flash: RefCell<Option<Retained<NSTimer>>>,
    editor: OnceCell<Retained<Editor>>,
    hotkey: OnceCell<hotkey::HotKey>,
    /// The monitor of the keys, while the user records the hot key.
    recording: RefCell<Option<Retained<AnyObject>>>,
    snapshot: RefCell<Snapshot>,
    /// Makes new QR codes while the window shows them.
    codes: RefCell<Option<Retained<NSTimer>>>,
    /// The end of access of each client: the time, and the button that sets it.
    ends: RefCell<Vec<End>>,
    server_shown: Cell<bool>,
    public_is_custom: Cell<bool>,
    background: bool,
}

thread_local! {
    /// Set only on the main thread. NSApplication does not retain its delegate.
    static DELEGATE: OnceCell<Retained<Delegate>> = const { OnceCell::new() };
}

pub fn start(
    mtm: MainThreadMarker,
    calls: UnboundedSender<Call>,
    network: JoinHandle<()>,
    background: bool,
) {
    let delegate = Delegate::new(mtm, calls, Some(network), background);
    let app = NSApplication::sharedApplication(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    DELEGATE.with(|d| d.set(delegate).ok());
}

/// Sends new data to the window. Can run on each thread.
pub fn show(snapshot: Snapshot) {
    DispatchQueue::main().exec_async(move || {
        DELEGATE.with(|d| {
            if let Some(delegate) = d.get() {
                delegate.update(snapshot);
            }
        })
    });
}

/// Quits the app. Can run on each thread.
pub fn quit() {
    DispatchQueue::main().exec_async(|| {
        let mtm = MainThreadMarker::new().expect("main queue");
        NSApplication::sharedApplication(mtm).terminate(None);
    });
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Delegate` does not implement `Drop`.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    // SAFETY: the protocol has no safety requirements.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the method signatures are correct.
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _: &NSNotification) {
            let ui = self.build();
            let item =
                NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
            item.setMenu(Some(&ui.menu));
            self.ivars().item.set(item).ok();
            self.ivars().ui.set(ui).ok();
            self.show_clients(&[], &[]);
            self.show_desks(&[], &[]);
            self.show_server(false);
            let app = NSApplication::sharedApplication(self.mtm());
            app.setMainMenu(Some(&main_menu(self.mtm())));
            self.refresh();
            if !self.ivars().background {
                self.send(Request::Start(Values::new()));
                self.open_window();
            }
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _: &NSApplication, _: bool) -> bool {
            self.open_window();
            false
        }

        #[unsafe(method(applicationDidChangeScreenParameters:))]
        fn screens_changed(&self, _: &NSNotification) {
            if let Some(ui) = self.ivars().ui.get() {
                ui.arrangement.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _: &NSNotification) {
            // The session must release pressed keys and virtual displays before the process ends.
            self.send(Request::Stop);
            if let Some(network) = self.ivars().network.take() {
                let _ = network.join();
            }
            windows::put_back(false);
            // Puts the brightness back.
            let _ = privacy::set(false);
        }
    }

    // SAFETY: the method signature is correct.
    unsafe impl NSWindowDelegate for Delegate {
        /// The user can change the permissions while another app is active.
        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            self.refresh();
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _: &NSNotification) {
            self.stop_recording();
        }

        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _: &NSNotification) {
            self.stop_recording();
            // A field that the user edits now saves its text.
            if let Some(ui) = self.ivars().ui.get() {
                ui.window.makeFirstResponder(None);
            }
            self.show_code(false);
        }

        #[unsafe(method_id(windowWillReturnFieldEditor:toObject:))]
        fn field_editor(
            &self,
            _: &NSWindow,
            client: Option<&AnyObject>,
        ) -> Option<Retained<AnyObject>> {
            let _ = client;
            let editor = self.ivars().editor.get_or_init(|| Editor::new(self.mtm()));
            Some(editor.clone().into())
        }
    }

    // SAFETY: the method signatures are correct.
    unsafe impl NSToolbarDelegate for Delegate {
        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item(
            &self,
            _: &NSToolbar,
            identifier: &NSString,
            _: bool,
        ) -> Option<Retained<NSToolbarItem>> {
            self.tab_item(identifier)
        }

        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn default_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            tab_identifiers()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            tab_identifiers()
        }

        #[unsafe(method_id(toolbarSelectableItemIdentifiers:))]
        fn selectable_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            tab_identifiers()
        }
    }

    // SAFETY: all actions have the signature of an AppKit action.
    impl Delegate {
        #[unsafe(method(openWindow:))]
        fn open_action(&self, _: Option<&AnyObject>) {
            self.open_window();
        }

        #[unsafe(method(togglePause:))]
        fn toggle_pause_action(&self, _: Option<&AnyObject>) {
            let paused = self.ivars().snapshot.borrow().paused;
            self.send(if paused {
                Request::Resume
            } else {
                Request::Pause
            });
        }

        #[unsafe(method(renameClient:))]
        fn rename_client_action(&self, field: &NSTextField) {
            let name = field.stringValue().to_string();
            self.send(Request::Rename(field.tag() as u32, name));
        }

        #[unsafe(method(showClient:))]
        fn show_client_action(&self, popup: &NSPopUpButton) {
            let tag = popup.selectedItem().map_or(0, |i| i.tag());
            let shows = match u8::try_from(tag) {
                // A virtual display has the negative of its serial number.
                _ if tag < 0 => Shows::Desk(tag.unsigned_abs() as u32),
                Ok(side) if usize::from(side) < SIDES.len() => Shows::New(side),
                _ => Shows::Display((tag as usize - SIDES.len()) as u32),
            };
            self.send(Request::Shows(popup.tag() as u32, shows));
        }

        #[unsafe(method(addDesk:))]
        fn add_desk_action(&self, _: Option<&AnyObject>) {
            self.send(Request::Desk(DeskEdit::Add));
        }

        #[unsafe(method(removeDesk:))]
        fn remove_desk_action(&self, button: &NSButton) {
            self.send(Request::Desk(DeskEdit::Remove(button.tag() as u32)));
        }

        #[unsafe(method(showTab:))]
        fn show_tab_action(&self, item: &NSToolbarItem) {
            let name = item.itemIdentifier().to_string();
            if let Some(tab) = TABS.iter().position(|t| *t == name) {
                self.select_tab(tab);
            }
        }

        #[unsafe(method(renameDesk:))]
        fn rename_desk_action(&self, field: &NSTextField) {
            let name = field.stringValue().to_string();
            self.send(Request::RenameDesk(field.tag() as u32, name));
        }

        /// "Until a time" only shows the time. **Set** then uses it, so a time that is half typed
        /// removes nothing.
        #[unsafe(method(endClient:))]
        fn end_client_action(&self, popup: &NSPopUpButton) {
            let id = popup.tag() as u32;
            let until = match popup.indexOfSelectedItem() {
                0 => Some(Until::Session),
                2 => Some(Until::Revoked),
                _ => None,
            };
            for (_, time, set) in self.ivars().ends.borrow().iter().filter(|e| e.0 == id) {
                time.setHidden(until.is_some());
                set.setHidden(until.is_some());
            }
            if let Some(until) = until {
                self.send(Request::Until(id, until));
            }
        }

        #[unsafe(method(setClientEnd:))]
        fn set_client_end_action(&self, button: &NSButton) {
            let id = button.tag() as u32;
            for (_, time, _) in self.ivars().ends.borrow().iter().filter(|e| e.0 == id) {
                let at = time.dateValue().timeIntervalSince1970().max(0.0) as u64;
                self.send(Request::Until(id, Until::At(at)));
            }
        }

        #[unsafe(method(followDesk:))]
        fn follow_desk_action(&self, popup: &NSPopUpButton) {
            let id = popup.selectedItem().map_or(0, |i| i.tag() as u32);
            self.send(Request::Desk(DeskEdit::Follows(popup.tag() as u32, id)));
        }

        #[unsafe(method(toggleLink:))]
        fn toggle_link_action(&self, _: Option<&AnyObject>) {
            let hidden = self.ivars().codes.borrow().is_none();
            self.show_code(hidden);
        }

        /// Copies a link with a new one-time code, or a passwordless URL in mTLS-only mode.
        #[unsafe(method(copyLink:))]
        fn copy_link_action(&self, _: Option<&AnyObject>) {
            if self.mtls_only() {
                if let Some(origin) = self.ivars().snapshot.borrow().link.clone() {
                    let viewer = self.value("viewer-url");
                    let url = self.plain_link(&origin, &viewer);
                    copy(&url);
                }
                return;
            }
            let (reply, link) = oneshot::channel();
            let request = Request::Link(self.invite());
            let _ = self.ivars().calls.send((request, Some(reply)));
            std::thread::spawn(move || {
                if let Ok(Ok(link)) = link.blocking_recv() {
                    DispatchQueue::main().exec_async(move || copy(&link));
                }
            });
        }

        /// Hide drops a change that is not saved.
        #[unsafe(method(toggleServer:))]
        fn toggle_server_action(&self, _: Option<&AnyObject>) {
            self.show_server(!self.ivars().server_shown.get());
        }

        /// A new QR code for the new rights.
        #[unsafe(method(changeInvite:))]
        fn change_invite_action(&self, _: Option<&AnyObject>) {
            if self.ivars().codes.borrow().is_some() {
                self.show_code(true);
            }
        }

        #[unsafe(method(toggleClient:))]
        fn toggle_client_action(&self, button: &NSButton) {
            let control = button.state() == NSControlStateValueOn;
            self.send(Request::Allow(button.tag() as u32, control));
        }

        #[unsafe(method(revokeClient:))]
        fn revoke_client_action(&self, button: &NSButton) {
            self.send(Request::Revoke(button.tag() as u32));
        }

        #[unsafe(method(saveSettings:))]
        fn save_action(&self, _: Option<&AnyObject>) {
            self.sync_connection_controls();
            self.save();
        }

        #[unsafe(method(connectionChanged:))]
        fn connection_changed_action(&self, _: Option<&AnyObject>) {
            self.apply_connection_dropdowns();
            self.sync_connection_controls();
            self.save();
            self.fit_window();
        }

        #[unsafe(method(exportLeafCrt:))]
        fn export_leaf_crt_action(&self, _: Option<&AnyObject>) {
            let (cert_pem, _info) = match crate::local::load_export_cert_pem() {
                Ok(v) => v,
                Err(e) => return self.show_error(&e),
            };
            let Some(path) =
                self.pick_save_path(&format!("{}.crt", crate::local::local_hostname()))
            else {
                return;
            };
            if let Err(e) = std::fs::write(&path, cert_pem) {
                self.show_error(&format!("Cannot save certificate: {e}"));
            }
            self.sync_connection_controls();
        }

        #[unsafe(method(exportMobileconfig:))]
        fn export_mobileconfig_action(&self, _: Option<&AnyObject>) {
            let (cert_pem, info) = match crate::local::load_export_cert_pem() {
                Ok(v) => v,
                Err(e) => return self.show_error(&e),
            };
            let xml = match crate::local::export_mobileconfig(&cert_pem, &info.hostname) {
                Ok(v) => v,
                Err(e) => return self.show_error(&e),
            };
            let Some(path) =
                self.pick_save_path(&format!("{}.mobileconfig", crate::local::local_hostname()))
            else {
                return;
            };
            if let Err(e) = std::fs::write(&path, xml) {
                self.show_error(&format!("Cannot save .mobileconfig: {e}"));
            }
            self.sync_connection_controls();
        }

        #[unsafe(method(regenerateLeaf:))]
        fn regenerate_leaf_action(&self, _: Option<&AnyObject>) {
            let Some(ui) = self.ivars().ui.get() else {
                return;
            };
            let text = ui.local_san_input.string().to_string();
            let entries = crate::local::parse_san_entries(&text);
            if let Err(e) = crate::local::regenerate_leaf_with_sans(&entries) {
                self.show_error(&e);
            } else {
                self.clear_error();
                self.send(Request::Restart);
            }
            self.sync_connection_controls();
            self.fit_window();
        }

        #[unsafe(method(importCustomCert:))]
        fn import_custom_cert_action(&self, _: Option<&AnyObject>) {
            let Some(cert_path) = self.pick_open_path("Choose certificate PEM (cert.pem)") else {
                return;
            };
            let Some(key_path) = self.pick_open_path("Choose private key PEM (key.pem)") else {
                return;
            };
            if let Err(e) = crate::local::import_custom_cert(&cert_path, &key_path) {
                self.show_error(&e);
            } else {
                self.clear_error();
                self.send(Request::Restart);
            }
            self.sync_connection_controls();
            self.fit_window();
        }

        #[unsafe(method(exportClientP12:))]
        fn export_client_p12_action(&self, _: Option<&AnyObject>) {
            let Some((label, password, validity_days, as_mobileconfig)) = self.prompt_client_cert()
            else {
                return;
            };
            let (entry, key_pem) = match crate::local::create_client_cert(&label, validity_days) {
                Ok(v) => v,
                Err(e) => return self.show_error(&e),
            };
            let safe_name = label.replace(['/', '\\', ' '], "_");
            let default_name = if as_mobileconfig {
                format!("{safe_name}.mobileconfig")
            } else {
                format!("{safe_name}.p12")
            };
            let Some(path) = self.pick_save_path(&default_name) else {
                let _ = crate::local::revoke_client_cert(&entry.id);
                return;
            };
            let export_res = if as_mobileconfig {
                crate::local::export_pkcs12_bytes(&entry.cert_pem, &key_pem, &entry.label, &password)
                    .and_then(|p12_bytes| {
                        let ca_pem = crate::local::load_export_cert_pem()
                            .ok()
                            .map(|(pem, _)| pem);
                        let host = crate::local::local_hostname();
                        crate::local::export_client_mobileconfig(
                            ca_pem.as_deref(),
                            &p12_bytes,
                            &entry.label,
                            &host,
                        )
                    })
                    .and_then(|xml| {
                        std::fs::write(&path, xml)
                            .map_err(|e| format!("Cannot save .mobileconfig: {e}"))
                    })
            } else {
                crate::local::export_pkcs12(
                    &entry.cert_pem,
                    &key_pem,
                    &entry.label,
                    &password,
                    &path,
                )
            };
            // `key_pem` is dropped here and never stored anywhere, so the .p12 cannot be re-exported.
            drop(key_pem);
            if let Err(e) = export_res {
                let _ = crate::local::revoke_client_cert(&entry.id);
                self.show_error(&e);
            } else {
                self.clear_error();
                self.send(Request::EnsureMtls(entry.label));
                self.send(Request::Restart);
            }
            self.sync_connection_controls();
            self.fit_window();
        }

        #[unsafe(method(recordHotkey:))]
        fn record_hotkey_action(&self, _: Option<&AnyObject>) {
            self.record_hotkey();
        }

        #[unsafe(method(openScreenSettings:))]
        fn screen_settings_action(&self, _: Option<&AnyObject>) {
            // Adds the app to the list in System Settings.
            CGRequestScreenCaptureAccess();
            open_privacy_settings("Privacy_ScreenCapture");
        }

        #[unsafe(method(openControlSettings:))]
        fn control_settings_action(&self, _: Option<&AnyObject>) {
            // SAFETY: the dictionary has the documented key and value types.
            unsafe {
                let options = CFDictionary::<CFString, CFBoolean>::from_slices(
                    &[kAXTrustedCheckOptionPrompt],
                    &[kCFBooleanTrue.unwrap()],
                );
                AXIsProcessTrustedWithOptions(Some(options.as_opaque()));
            }
            open_privacy_settings("Privacy_Accessibility");
        }
    }
);

define_class!(
    // SAFETY: the override has the documented signature, and `TopClip` does not implement `Drop`.
    /// Content that is not as high as the window stays at the top.
    #[unsafe(super = NSClipView)]
    #[thread_kind = MainThreadOnly]
    struct TopClip;

    impl TopClip {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

define_class!(
    // SAFETY: the override has the documented signature, and `Editor` does not implement `Drop`.
    /// Edits the text fields. The server URL is a secret, so all copied text is concealed.
    #[unsafe(super = NSTextView)]
    #[thread_kind = MainThreadOnly]
    struct Editor;

    impl Editor {
        /// AppKit calls this for copy, cut, drag and services.
        #[unsafe(method(writeSelectionToPasteboard:types:))]
        fn write_selection(&self, board: &NSPasteboard, types: &NSArray<NSString>) -> bool {
            // SAFETY: this is the signature of the method in NSTextView.
            let written: bool =
                unsafe { msg_send![super(self), writeSelectionToPasteboard: board, types: types] };
            conceal(board);
            written
        }
    }
);

impl Editor {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: this is the correct signature of `init`.
        let editor: Retained<Self> = unsafe { msg_send![Self::alloc(mtm), init] };
        editor.setFieldEditor(true);
        editor.setAllowsUndo(true);
        // No spelling, quote or dash changes in a URL.
        editor.setEnabledTextCheckingTypes(0);
        editor
    }
}

fn copy(text: &str) {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    // SAFETY: this is an AppKit constant.
    board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    conceal(&board);
}

/// Clipboard managers and our own clipboard sync must not store the secret.
fn conceal(board: &NSPasteboard) {
    let concealed = ns_string!("org.nspasteboard.ConcealedType");
    // SAFETY: there is no owner.
    unsafe { board.addTypes_owner(&NSArray::from_slice(&[concealed]), None) };
    board.setString_forType(ns_string!(""), concealed);
}

impl Delegate {
    fn new(
        mtm: MainThreadMarker,
        calls: UnboundedSender<Call>,
        network: Option<JoinHandle<()>>,
        background: bool,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            calls,
            network: RefCell::new(network),
            ui: OnceCell::new(),
            item: OnceCell::new(),
            flash: RefCell::new(None),
            editor: OnceCell::new(),
            hotkey: OnceCell::new(),
            recording: RefCell::new(None),
            snapshot: RefCell::default(),
            codes: RefCell::new(None),
            ends: RefCell::default(),
            server_shown: Cell::new(false),
            public_is_custom: Cell::new(false),
            background,
        });
        // SAFETY: this is the correct signature of `init`.
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, request: Request) {
        // Fails only when the engine stopped, and then the app quits.
        let _ = self.ivars().calls.send((request, None));
    }

    fn open_window(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        // `activate` can fail for an app that has only a menu bar item.
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        if !ui.window.isVisible() {
            self.fit_window();
        }
        ui.window.makeKeyAndOrderFront(None);
    }

    fn update(&self, snapshot: Snapshot) {
        let old = self.ivars().snapshot.replace(snapshot);
        // Keep text that the user types now, if only the status changed.
        if old.values != self.ivars().snapshot.borrow().values {
            self.fill_fields();
            self.set_hotkey();
        }
        // Without a server, the user must enter it first.
        let loaded = old.values.is_none() && self.ivars().snapshot.borrow().values.is_some();
        if loaded && self.value("server").is_empty() {
            self.select_tab(SETTINGS_TAB);
        }
        let snapshot = self.ivars().snapshot.borrow();
        let viewers = |s: &Snapshot| s.status.map_or(0, |s| s.viewers);
        let connected = viewers(&snapshot) > viewers(&old);
        let lists = (old.clients != snapshot.clients || old.desks != snapshot.desks)
            .then(|| (snapshot.clients.clone(), snapshot.desks.clone()));
        let shown = self.ivars().codes.borrow().is_some();
        // A new session does not know the old codes.
        if shown && snapshot.link.is_some() && snapshot.code.is_none() {
            self.send(Request::Code(self.invite()));
        }
        drop(snapshot);
        if let Some((clients, desks)) = lists {
            self.show_clients(&clients, &desks);
            self.show_desks(&desks, &clients);
        }
        if shown && connected {
            // The code is used, and the viewer must not see a new one.
            self.show_code(false);
        } else {
            self.refresh();
        }
    }

    /// The hot key that the user set, or the default.
    fn hotkey(&self) -> String {
        let value = self.value("hotkey");
        if value.is_empty() {
            let key = config::find("hotkey").expect("a setting");
            return key.default.into();
        }
        value
    }

    /// Registers the key that disconnects all and pauses.
    fn set_hotkey(&self) {
        // `preview` has no engine, and must not take a key of the system.
        if self.ivars().network.borrow().is_none() {
            return;
        }
        let hotkey = self
            .ivars()
            .hotkey
            .get_or_init(|| hotkey::HotKey::new(self.ivars().calls.clone()));
        let wanted = config::parse_hotkey(&self.hotkey());
        if let (Err(text), Some(ui)) = (hotkey.set(wanted), self.ivars().ui.get()) {
            ui.invalid.setStringValue(&NSString::from_str(&text));
            ui.invalid.setHidden(false);
        }
    }

    /// The next key press becomes the hot key.
    fn record_hotkey(&self) {
        if self.ivars().recording.borrow().is_some() {
            return self.stop_recording();
        }
        // Or the old key would pause while the user types it.
        if let Some(hotkey) = self.ivars().hotkey.get() {
            let _ = hotkey.set(None);
        }
        let pressed = RcBlock::new(|event: NonNull<NSEvent>| {
            // SAFETY: the event is valid during the call.
            let event = unsafe { event.as_ref() };
            DELEGATE.with(|d| d.get().map(|d| d.recorded(event)));
            // Nothing else gets the key.
            null_mut::<NSEvent>()
        });
        // SAFETY: the block returns null, and it runs on the main thread.
        let monitor = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &pressed)
        };
        self.ivars().recording.replace(monitor);
        self.show_hotkey();
    }

    fn recorded(&self, event: &NSEvent) {
        const ESCAPE: u16 = 53;
        const DELETE: u16 = 51;
        let flags = event.modifierFlags();
        let held = [
            NSEventModifierFlags::Control,
            NSEventModifierFlags::Option,
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Command,
        ];
        let mut text = String::new();
        for (flag, (name, _)) in held.into_iter().zip(config::HOTKEY_MODIFIERS) {
            if flags.contains(flag) {
                text = text + name + "+";
            }
        }
        let value = match event.keyCode() {
            ESCAPE if text.is_empty() => None,
            DELETE if text.is_empty() => Some("none".into()),
            code => {
                let name = config::key_name(code.into()).unwrap_or_default();
                let text = text + &name;
                // Wait for a key that can be a hot key.
                if config::parse_hotkey(&text).is_none() {
                    return;
                }
                Some(text)
            }
        };
        if let Some(value) = value {
            self.send(Request::Set(Values::from([("hotkey", value)])));
        }
        self.stop_recording();
    }

    fn stop_recording(&self) {
        let Some(monitor) = self.ivars().recording.take() else {
            return;
        };
        // SAFETY: `monitor` is from `addLocalMonitor…`, and is removed once.
        unsafe { NSEvent::removeMonitor(&monitor) };
        self.set_hotkey();
        self.show_hotkey();
    }

    /// The title of the button that records.
    fn show_hotkey(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let title = if self.ivars().recording.borrow().is_some() {
            "Type keys (⌫ none, Esc cancel)".into()
        } else {
            hotkey::symbols(&self.hotkey()).unwrap_or_else(|| "Record Hot Key".into())
        };
        for field in &ui.fields {
            if let Field::Key(button) = field {
                button.setTitle(&NSString::from_str(&title));
            }
        }
    }

    fn invite(&self) -> Invite {
        let ui = self
            .ivars()
            .ui
            .get()
            .expect("the controls are in the window");
        let on = |b: &NSButton| b.state() == NSControlStateValueOn;
        Invite {
            control: on(&ui.invite_control),
            life: LIVES
                .get(ui.invite_life.indexOfSelectedItem() as usize)
                .map_or_else(Default::default, |l| l.2),
        }
    }

    fn select_tab(&self, tab: usize) {
        self.stop_recording();
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let name = NSString::from_str(TABS[tab]);
        ui.toolbar.setSelectedItemIdentifier(Some(&name));
        // As other settings windows of macOS.
        ui.window.setTitle(&name);
        for (i, page) in ui.pages.iter().enumerate() {
            page.setHidden(i != tab);
        }
        self.fit_window();
    }

    /// Gives the window the height of its page, if the screen is high enough. The top and width stay.
    fn fit_window(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        ui.content.layoutSubtreeIfNeeded();
        let screen =
            NSScreen::mainScreen(self.mtm()).map_or(800.0, |s| s.visibleFrame().size.height);
        let height = ui.content.fittingSize().height.min(screen - 100.0);
        let width = ui
            .window
            .contentView()
            .map_or(WIDTH, |v| v.frame().size.width);
        let content = NSRect::new(NSPoint::ZERO, NSSize::new(width, height));
        let mut frame = ui.window.frameRectForContentRect(content);
        let old = ui.window.frame();
        frame.origin = NSPoint::new(
            old.origin.x,
            old.origin.y + old.size.height - frame.size.height,
        );
        ui.window
            .setFrame_display_animate(frame, true, ui.window.isVisible());
    }

    /// When the access of a client ends, and the controls that change it.
    fn end_row(&self, client: &Client) -> Retained<NSStackView> {
        let mtm = self.mtm();
        let popup = NSPopUpButton::new(mtm);
        for title in ["For this session", "Until a time", "Until revoked"] {
            popup.addItemWithTitle(&NSString::from_str(title));
        }
        let selected = match client.life {
            Life::Session => 0,
            Life::For(_) => 1,
            Life::Long => 2,
        };
        popup.selectItemAtIndex(selected);
        popup.setTag(client.id as isize);
        popup.setAccessibilityLabel(Some(ns_string!("Access of this client")));
        // SAFETY: `Delegate` implements the action, and lives until exit.
        unsafe {
            popup.setTarget(Some(self));
            popup.setAction(Some(sel!(endClient:)));
        }
        let time = NSDatePicker::new(mtm);
        time.setDatePickerStyle(NSDatePickerStyle::TextFieldAndStepper);
        time.setDatePickerElements(
            NSDatePickerElementFlags::YearMonthDay | NSDatePickerElementFlags::HourMinute,
        );
        let at = client.expires.map_or_else(
            || NSDate::dateWithTimeIntervalSinceNow(3600.0),
            |at| NSDate::dateWithTimeIntervalSince1970(at as f64),
        );
        time.setDateValue(&at);
        time.setAccessibilityLabel(Some(ns_string!("End of access")));
        let set = self.button(ns_string!("Set"), sel!(setClientEnd:));
        set.setTag(client.id as isize);
        set.setAccessibilityLabel(Some(ns_string!("Set the end of access")));
        time.setHidden(selected != 1);
        set.setHidden(selected != 1);
        let line = row(&[&popup, &time, &set], mtm);
        self.ivars().ends.borrow_mut().push((client.id, time, set));
        line
    }

    /// The button of a tab in the toolbar.
    fn tab_item(&self, identifier: &NSString) -> Option<Retained<NSToolbarItem>> {
        let name = identifier.to_string();
        let tab = TABS.iter().position(|t| *t == name)?;
        let item =
            NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(self.mtm()), identifier);
        item.setLabel(identifier);
        item.setImage(symbol_image(ICONS[tab], 18.0).as_deref());
        // SAFETY: `Delegate` implements the action, and lives until exit.
        unsafe {
            item.setTarget(Some(self));
            item.setAction(Some(sel!(showTab:)));
        }
        Some(item)
    }

    /// What a view only client can show, with the tag of each item.
    fn shows_popup(&self, client: &Client, desks: &[Desk]) -> Retained<NSPopUpButton> {
        let popup = NSPopUpButton::new(self.mtm());
        let menu = popup.menu().expect("a popup has a menu");
        let add = |title: String, tag: isize| {
            add_item(&menu, &title, None, "", None).setTag(tag);
        };
        for (side, name) in SIDES.iter().enumerate() {
            add(format!("New display, {name}"), side as isize);
        }
        for d in desks {
            add(d.name(), -(d.serial as isize));
        }
        let copies = SIDES.len() as isize;
        add("Copy of the main display".into(), copies);
        for d in display::list().iter().filter(|d| !d.is_virtual) {
            add(format!("Copy of {}", d.name), copies + d.id as isize);
        }
        let selected = match client.shows {
            Shows::New(side) => isize::from(side),
            Shows::Desk(serial) => -(serial as isize),
            Shows::Display(id) => copies + id as isize,
        };
        popup.selectItemWithTag(selected);
        popup.setTag(client.id as isize);
        popup.setToolTip(Some(ns_string!("What this client shows in view mode")));
        popup.setAccessibilityLabel(Some(ns_string!("Display of this client")));
        // SAFETY: `Delegate` implements the action, and lives until exit.
        unsafe {
            popup.setTarget(Some(self));
            popup.setAction(Some(sel!(showClient:)));
        }
        popup
    }

    fn show_clients(&self, clients: &[Client], desks: &[Desk]) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let mtm = self.mtm();
        for view in ui.clients.arrangedSubviews() {
            view.removeFromSuperview();
        }
        self.ivars().ends.borrow_mut().clear();
        if clients.is_empty() {
            let none = secondary(ns_string!("No client has access."), mtm);
            add_row(&ui.clients, &row(&[&none], mtm), mtm);
        }
        let mtls_certs = crate::local::load_client_certs().unwrap_or_default();
        for client in clients {
            let name = self.name_field(&client.name, client.id, sel!(renameClient:));
            name.setAccessibilityLabel(Some(ns_string!("Name of the client")));
            let state = if client.connected {
                "● Connected"
            } else {
                "Not connected"
            };
            let mtls_cert = client
                .mtls_fingerprint
                .as_deref()
                .and_then(|fp| mtls_certs.iter().find(|c| c.fingerprint == fp));
            let end = if let Some(cert) = mtls_cert {
                let short = &cert.fingerprint[..cert.fingerprint.len().min(11)];
                format!(", cert {short}…, expires {}", cert.expires)
            } else {
                match client.expires {
                    Some(at) => format!(", until {}", time_text(at)),
                    None => String::new(),
                }
            };
            let info = secondary(&NSString::from_str(&format!("{state}{end}")), mtm);
            // SAFETY: as in `shows_popup`.
            let control = unsafe {
                NSButton::checkboxWithTitle_target_action(
                    ns_string!("Control"),
                    Some(self),
                    Some(sel!(toggleClient:)),
                    mtm,
                )
            };
            control.setState(if client.control {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            let revoke = self.button(ns_string!("Revoke"), sel!(revokeClient:));
            for button in [&control, &revoke] {
                button.setTag(client.id as isize);
            }
            let title = row(&[&name, &info, &revoke], mtm);
            title.setDistribution(NSStackViewDistribution::Fill);
            let rights = if mtls_cert.is_some() {
                row(&[&self.shows_popup(client, desks), &control], mtm)
            } else {
                let ends = NSTextField::labelWithString(ns_string!("Access"), mtm);
                let end = self.end_row(client);
                row(
                    &[&self.shows_popup(client, desks), &control, &ends, &end],
                    mtm,
                )
            };
            let line = column(&[&title, &rights], 6.0, mtm);
            add_row(&ui.clients, &line, mtm);
            for view in [&title, &rights] {
                view.widthAnchor()
                    .constraintEqualToAnchor_constant(&line.widthAnchor(), -2.0 * ROW)
                    .setActive(true);
            }
        }
    }

    /// A name that the user can change. It applies when the field loses the focus.
    fn name_field(&self, name: &str, tag: u32, action: Sel) -> Retained<NSTextField> {
        let field = NSTextField::textFieldWithString(&NSString::from_str(name), self.mtm());
        field.setTag(tag as isize);
        stretch(&field, 160.0);
        field
            .cell()
            .expect("text field")
            .setSendsActionOnEndEditing(true);
        // SAFETY: `Delegate` implements the action, and lives until exit.
        unsafe {
            field.setTarget(Some(self));
            field.setAction(Some(action));
        }
        field
    }

    fn show_desks(&self, desks: &[Desk], clients: &[Client]) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let mtm = self.mtm();
        ui.arrangement.setNeedsDisplay(true);
        for view in ui.desks.arrangedSubviews() {
            view.removeFromSuperview();
        }
        if desks.is_empty() {
            let none = secondary(ns_string!("No virtual display."), mtm);
            add_row(&ui.desks, &row(&[&none], mtm), mtm);
        }
        for desk in desks {
            let name = self.name_field(&desk.name(), desk.serial, sel!(renameDesk:));
            name.setAccessibilityLabel(Some(ns_string!("Name of the virtual display")));
            let size = format!("{} × {}", desk.w, desk.h);
            let size = secondary(&NSString::from_str(&size), mtm);
            let follows = NSPopUpButton::new(mtm);
            follows.setTag(desk.serial as isize);
            follows.setToolTip(Some(ns_string!("Size")));
            follows.setAccessibilityLabel(Some(ns_string!("Size")));
            // SAFETY: `Delegate` implements the action, and lives until exit.
            unsafe {
                follows.setTarget(Some(self));
                follows.setAction(Some(sel!(followDesk:)));
            }
            let menu = follows.menu().expect("a popup has a menu");
            add_item(&menu, "Fixed size", None, "", None).setTag(0);
            for client in clients {
                let title = format!("Size of {}", client.name);
                add_item(&menu, &title, None, "", None).setTag(client.id as isize);
            }
            // A client that is gone shows as a fixed size.
            if !follows.selectItemWithTag(desk.follows as isize) {
                follows.selectItemWithTag(0);
            }
            set_width(&follows, 190.0);
            let remove = self.button(ns_string!("Remove"), sel!(removeDesk:));
            remove.setTag(desk.serial as isize);
            let line = row(&[&name, &size, &follows, &remove], mtm);
            line.setDistribution(NSStackViewDistribution::Fill);
            add_row(&ui.desks, &line, mtm);
        }
    }

    /// Shows the QR code, with a new one-time code at regular times.
    fn show_code(&self, shown: bool) {
        if let Some(timer) = self.ivars().codes.take() {
            timer.invalidate();
        }
        if shown {
            let invite = self.invite();
            self.send(Request::Code(invite));
            let calls = self.ivars().calls.clone();
            let renew = RcBlock::new(move |_: NonNull<NSTimer>| {
                let _ = calls.send((Request::Code(invite), None));
            });
            // SAFETY: the timer runs the block on this thread.
            let timer = unsafe {
                NSTimer::scheduledTimerWithTimeInterval_repeats_block(NEW_CODE, true, &renew)
            };
            self.ivars().codes.replace(Some(timer));
        }
        self.refresh();
    }

    /// True when the currently selected QR link hits the local HTTPS mTLS listener (no password/code used).
    fn mtls_only(&self) -> bool {
        let local_mode = crate::local::Mode::parse(&self.value("local-mode"));
        let mtls_on = self.value("local-mtls") == "on";
        if !(local_mode.is_https() && mtls_on) {
            return false;
        }
        let expose_on = self.value("expose-enabled") == "on";
        if !expose_on {
            return true;
        }
        let expose_url = config::derive_public_url(&self.value("server"));
        let current_public = self.value("public-url");
        if current_public.is_empty() {
            return false;
        }
        !expose_url.is_some_and(|u| u.trim_end_matches('/') == current_public.trim_end_matches('/'))
    }

    /// Link without any one-time code or password (used when mTLS authenticates the device).
    fn plain_link(&self, origin: &str, viewer_url: &str) -> String {
        if viewer_url.is_empty() {
            return origin.to_string();
        }
        let ws_base = origin
            .trim_end_matches('/')
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let ws = format!("{ws_base}/ws");
        let mut encoded = String::with_capacity(ws.len() * 3);
        for b in ws.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                encoded.push(b as char);
            } else {
                encoded.push_str(&format!("%{b:02X}"));
            }
        }
        let base = viewer_url.split('#').next().unwrap_or(viewer_url);
        format!("{base}#ws={encoded}")
    }

    fn value(&self, key: &str) -> String {
        let snapshot = self.ivars().snapshot.borrow();
        let values = snapshot.values.as_ref();
        values.and_then(|v| v.get(key)).cloned().unwrap_or_default()
    }

    fn fill_fields(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        for (key, field) in KEYS.iter().zip(&ui.fields) {
            let value = self.value(key.name);
            let checked = if value.is_empty() {
                key.default
            } else {
                &value
            };
            match field {
                Field::Text(field) => field.setStringValue(&NSString::from_str(&value)),
                Field::Switch(switch) => switch.setState(if checked == "off" {
                    NSControlStateValueOff
                } else {
                    NSControlStateValueOn
                }),
                Field::Key(_) => {}
            }
        }
        self.show_server(false);
        self.load_connection_dropdowns();
        self.sync_connection_controls();
        self.show_hotkey();
    }

    fn load_connection_dropdowns(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let viewer_val = self.value("viewer-url");
        let viewer_idx = if viewer_val.is_empty() {
            0
        } else if viewer_val == config::DEFAULT_VIEWER_URL {
            1
        } else {
            2
        };
        ui.viewer_kind.selectItemAtIndex(viewer_idx);

        let public_val = self.value("public-url");
        ui.public_kind
            .selectItemAtIndex(if public_val.is_empty() { 0 } else { 1 });

        let local_idx = match self.value("local-mode").as_str() {
            "http" => 1,
            "self-signed" => 2,
            "custom" => 3,
            _ => 0,
        };
        ui.local_kind.selectItemAtIndex(local_idx);
    }

    fn link_choices(&self) -> Vec<(String, String)> {
        let mut choices = Vec::new();
        let expose_on = self.value("expose-enabled") == "on";
        if expose_on {
            if let Some(url) = config::derive_public_url(&self.value("server")) {
                choices.push((format!("expose-rs ({url})"), url));
            }
        }
        let local_mode = crate::local::Mode::parse(&self.value("local-mode"));
        let port = self.value("local-port").parse::<u16>().unwrap_or(8443);
        match local_mode {
            crate::local::Mode::Http => {
                let url = format!("http://127.0.0.1:{port}/");
                choices.push((format!("Local HTTP ({url})"), url));
            }
            crate::local::Mode::SelfSigned => {
                let sans = crate::local::load_or_create_leaf()
                    .map(|(_, _, info)| info.sans)
                    .unwrap_or_else(|_| crate::local::default_san_entries());
                for san in sans {
                    let url = if san.contains(':') {
                        format!("https://[{san}]:{port}/")
                    } else {
                        format!("https://{san}:{port}/")
                    };
                    if !choices.iter().any(|(_, u)| u == &url) {
                        choices.push((san, url));
                    }
                }
            }
            crate::local::Mode::Custom => {
                let sans = crate::local::load_custom_cert()
                    .ok()
                    .flatten()
                    .map(|(pem, _, _)| crate::local::cert_sans(&pem))
                    .unwrap_or_else(crate::local::default_san_entries);
                for san in sans {
                    let url = if san.contains(':') {
                        format!("https://[{san}]:{port}/")
                    } else {
                        format!("https://{san}:{port}/")
                    };
                    if !choices.iter().any(|(_, u)| u == &url) {
                        choices.push((san, url));
                    }
                }
            }
            crate::local::Mode::Off => {}
        }
        choices.push(("Custom".to_string(), String::new()));
        choices
    }

    fn apply_connection_dropdowns(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        if let Field::Text(field) = &ui.fields[VIEWER_URL] {
            match ui.viewer_kind.indexOfSelectedItem() {
                0 => field.setStringValue(ns_string!("")),
                1 => field.setStringValue(&NSString::from_str(config::DEFAULT_VIEWER_URL)),
                _ => {}
            }
        }
        let choices = self.link_choices();
        let pub_idx = ui.public_kind.indexOfSelectedItem();
        let is_custom = pub_idx as usize + 1 == choices.len();
        self.ivars().public_is_custom.set(is_custom);
        if let Field::Text(field) = &ui.fields[PUBLIC_URL] {
            if !is_custom {
                if let Some((_, url)) = choices.get(pub_idx as usize) {
                    let value = if pub_idx == 0 && self.value("expose-enabled") == "on" {
                        ""
                    } else {
                        url.as_str()
                    };
                    field.setStringValue(&NSString::from_str(value));
                }
            }
        }
        if let Field::Text(field) = &ui.fields[LOCAL_MODE] {
            let mode = match ui.local_kind.indexOfSelectedItem() {
                1 => "http",
                2 => "self-signed",
                3 => "custom",
                _ => "off",
            };
            field.setStringValue(&NSString::from_str(mode));
        }
    }

    fn sync_connection_controls(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let expose_on = matches!(
            &ui.fields[EXPOSE_ENABLED],
            Field::Switch(s) if s.state() == NSControlStateValueOn
        );
        ui.expose_server_row.setHidden(!expose_on);
        ui.expose_public_row.setHidden(false);

        let choices = self.link_choices();
        let current_public = self.value("public-url");
        ui.public_kind.removeAllItems();
        for (label, _) in &choices {
            ui.public_kind.addItemWithTitle(&NSString::from_str(label));
        }
        let custom_idx = choices.len().saturating_sub(1);
        let selected = if self.ivars().public_is_custom.get() {
            custom_idx
        } else if current_public.is_empty() {
            0
        } else {
            choices
                .iter()
                .position(|(_, u)| {
                    !u.is_empty() && u.trim_end_matches('/') == current_public.trim_end_matches('/')
                })
                .unwrap_or(custom_idx)
        };
        ui.public_kind.selectItemAtIndex(selected as isize);
        let public_custom = selected == custom_idx;
        if let Field::Text(field) = &ui.fields[PUBLIC_URL] {
            field.setHidden(!public_custom);
            if public_custom {
                field.setPlaceholderString(Some(ns_string!("https://example.com/")));
            }
        }
        ui.public_preview.setHidden(public_custom);
        let preview_url = choices
            .get(selected)
            .map(|(_, u)| u.as_str())
            .filter(|u| !u.is_empty())
            .unwrap_or("Enable a connection under Connection first");
        ui.public_preview
            .setStringValue(&NSString::from_str(preview_url));

        let viewer_idx = ui.viewer_kind.indexOfSelectedItem();
        let viewer_custom = viewer_idx == 2;
        if let Field::Text(field) = &ui.fields[VIEWER_URL] {
            field.setHidden(!viewer_custom);
        }
        ui.viewer_preview.setHidden(viewer_custom);
        let viewer_text = if viewer_idx == 1 {
            config::DEFAULT_VIEWER_URL
        } else {
            "Same origin as connection"
        };
        ui.viewer_preview
            .setStringValue(&NSString::from_str(viewer_text));

        let local_idx = ui.local_kind.indexOfSelectedItem();
        let local_mode = match local_idx {
            1 => crate::local::Mode::Http,
            2 => crate::local::Mode::SelfSigned,
            3 => crate::local::Mode::Custom,
            _ => crate::local::Mode::Off,
        };
        let port = match &ui.fields[LOCAL_PORT] {
            Field::Text(f) => f.stringValue().to_string().parse().unwrap_or(8443),
            _ => 8443,
        };
        ui.local_port_row
            .setHidden(local_mode == crate::local::Mode::Off);
        ui.local_mtls_row.setHidden(!local_mode.is_https());
        ui.local_self_row
            .setHidden(local_mode != crate::local::Mode::SelfSigned);
        ui.local_custom_row
            .setHidden(local_mode != crate::local::Mode::Custom);
        let mtls_on = local_mode.is_https()
            && matches!(
                &ui.fields[LOCAL_MTLS],
                Field::Switch(s) if s.state() == NSControlStateValueOn
            );
        ui.local_mtls_certs_row.setHidden(!mtls_on);

        if local_mode == crate::local::Mode::SelfSigned {
            let text = match crate::local::load_or_create_leaf() {
                Ok((_, _, info)) => {
                    if ui.local_san_input.string().is_empty() {
                        ui.local_san_input
                            .setString(&NSString::from_str(&info.sans.join("\n")));
                    }
                    format!(
                        "SAN: {}\nSHA-256: {}",
                        info.sans.join(", "),
                        info.fingerprint
                    )
                }
                Err(e) => {
                    if ui.local_san_input.string().is_empty() {
                        let defaults = crate::local::default_san_entries().join("\n");
                        ui.local_san_input.setString(&NSString::from_str(&defaults));
                    }
                    format!("Certificate error: {e}")
                }
            };
            ui.local_cert_info
                .setStringValue(&NSString::from_str(&text));
        }

        if local_mode == crate::local::Mode::Custom {
            let text = match crate::local::load_custom_cert() {
                Ok(Some((_, _, fp))) => format!("Stored in Keychain\nSHA-256: {fp}"),
                Ok(None) => "No custom certificate imported yet.".to_string(),
                Err(e) => format!("Certificate error: {e}"),
            };
            ui.local_custom_info
                .setStringValue(&NSString::from_str(&text));
        }

        let show_preview = !local_mode.is_https();
        ui.local_preview.setHidden(!show_preview);
        if show_preview {
            let local_text = crate::local::local_origin(local_mode, port)
                .unwrap_or_else(|| "Disabled (no listening port)".to_string());
            ui.local_preview
                .setStringValue(&NSString::from_str(&local_text));
        }
    }

    fn show_error(&self, message: &str) {
        if let Some(ui) = self.ivars().ui.get() {
            ui.invalid.setStringValue(&NSString::from_str(message));
            ui.invalid.setHidden(false);
        }
    }

    fn clear_error(&self) {
        if let Some(ui) = self.ivars().ui.get() {
            ui.invalid.setStringValue(ns_string!(""));
            ui.invalid.setHidden(true);
        }
    }

    fn pick_save_path(&self, default_name: &str) -> Option<std::path::PathBuf> {
        let mtm = self.mtm();
        let panel = NSSavePanel::savePanel(mtm);
        panel.setNameFieldStringValue(&NSString::from_str(default_name));
        if panel.runModal() == NSModalResponseOK {
            panel
                .URL()
                .and_then(|u| u.path())
                .map(|p| std::path::PathBuf::from(p.to_string()))
        } else {
            None
        }
    }

    fn pick_open_path(&self, prompt: &str) -> Option<std::path::PathBuf> {
        let mtm = self.mtm();
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setMessage(Some(&NSString::from_str(prompt)));
        panel.setAllowsMultipleSelection(false);
        if panel.runModal() == NSModalResponseOK {
            panel
                .URL()
                .and_then(|u| u.path())
                .map(|p| std::path::PathBuf::from(p.to_string()))
        } else {
            None
        }
    }

    fn prompt_client_cert(&self) -> Option<(String, String, u32, bool)> {
        let mtm = self.mtm();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(ns_string!("New mTLS Client Certificate"));
        alert.setInformativeText(ns_string!(
            "Choose a device name, expiry (fixed after creation), and export password. The private key is not saved and cannot be exported again."
        ));
        alert.addButtonWithTitle(ns_string!("Export .mobileconfig (CA + .p12)…"));
        alert.addButtonWithTitle(ns_string!("Export .p12 Only…"));
        alert.addButtonWithTitle(ns_string!("Cancel"));

        let name_field = NSTextField::new(mtm);
        name_field.setPlaceholderString(Some(ns_string!("Device name (e.g. iPhone)")));
        set_width(&name_field, 280.0);
        let expiry_popup = NSPopUpButton::new(mtm);
        let options: [(&str, u32); 5] = [
            ("Valid for 7 days", 7),
            ("Valid for 30 days", 30),
            ("Valid for 90 days", 90),
            ("Valid for 1 year", 365),
            ("Valid for 2 years", 730),
        ];
        for (title, _) in options {
            expiry_popup.addItemWithTitle(&NSString::from_str(title));
        }
        expiry_popup.selectItemAtIndex(3);
        set_width(&expiry_popup, 280.0);
        let pass_field = NSSecureTextField::new(mtm);
        pass_field.setPlaceholderString(Some(ns_string!("Export password")));
        set_width(&pass_field, 280.0);
        let accessory = column(&[&name_field, &expiry_popup, &pass_field], 8.0, mtm);
        accessory.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(280.0, 90.0)));
        alert.setAccessoryView(Some(&accessory));

        let response = alert.runModal();
        let as_mobileconfig = if response == NSAlertFirstButtonReturn {
            true
        } else if response == NSAlertSecondButtonReturn {
            false
        } else {
            return None;
        };
        let label = name_field.stringValue().to_string().trim().to_string();
        let pass = pass_field.stringValue().to_string();
        if label.is_empty() || pass.is_empty() {
            self.show_error("Device name and export password are required.");
            return None;
        }
        let idx = (expiry_popup.indexOfSelectedItem().max(0) as usize).min(options.len() - 1);
        Some((label, pass, options[idx].1, as_mobileconfig))
    }

    /// Shows the full URL in an editable field, or the masked URL. An empty field is always editable.
    fn show_server(&self, shown: bool) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let server = self.value("server");
        let editable = shown || server.is_empty();
        self.ivars().server_shown.set(editable);
        let Field::Text(field) = &ui.fields[SERVER] else {
            unreachable!("the server is text");
        };
        if !editable {
            ui.window.makeFirstResponder(None);
        }
        let text = if editable {
            server.clone()
        } else {
            config::mask_server(&server)
        };
        field.setStringValue(&NSString::from_str(&text));
        field.setEditable(editable);
        field.setSelectable(editable);
        ui.show_server.setEnabled(!server.is_empty());
        set_show_title(&ui.show_server, shown, "the server URL");
    }

    fn save(&self) {
        let ui = self.ivars().ui.get().expect("the field is in the window");
        let mut changes = Values::new();
        for (i, (key, field)) in KEYS.iter().zip(&ui.fields).enumerate() {
            if i == SERVER && !self.ivars().server_shown.get() {
                continue;
            }
            let (value, default) = match field {
                Field::Text(field) => (field.stringValue().to_string(), ""),
                Field::Switch(s) if s.state() == NSControlStateValueOn => {
                    ("on".into(), key.default)
                }
                Field::Switch(_) => ("off".into(), key.default),
                // It saves when it records.
                Field::Key(_) => continue,
            };
            if let Err(e) = config::check(key.name, &value) {
                ui.invalid.setStringValue(&NSString::from_str(&e));
                ui.invalid.setHidden(false);
                return;
            }
            let old = self.value(key.name);
            if value != if old.is_empty() { default } else { &old } {
                changes.insert(key.name, value);
            }
        }
        ui.invalid.setStringValue(ns_string!(""));
        ui.invalid.setHidden(true);
        if !changes.is_empty() {
            self.send(Request::Set(changes));
        }
    }

    /// Shows the snapshot and the permissions.
    fn refresh(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let no_server =
            self.ivars().snapshot.borrow().values.is_some() && self.value("server").is_empty();
        let snapshot = self.ivars().snapshot.borrow();
        let viewers = snapshot.status.map_or(0, |s| s.viewers);
        let viewer = viewers > 0;
        let paused = snapshot.paused;
        let tunnel = snapshot.status.map(|s| s.tunnel);
        let connected = format!("{viewers} connected");
        let (symbol, color, status, detail) = match tunnel {
            _ if viewer => (
                "eye.fill",
                NSColor::systemBlueColor(),
                connected.as_str(),
                "",
            ),
            Some(TunnelState::Online) => (
                "display",
                NSColor::systemGreenColor(),
                "Online, no viewer",
                "Scan the QR code with another device to see this Mac.",
            ),
            Some(TunnelState::Connecting) => (
                "ellipsis.circle",
                NSColor::systemOrangeColor(),
                "Connecting",
                "The app tries until the server answers. If this takes long, check the server URL.",
            ),
            None if paused => (
                "pause.circle",
                NSColor::systemOrangeColor(),
                "Paused",
                "Nobody can connect. Select Resume in the menu.",
            ),
            None if no_server => (STOPPED, NSColor::systemOrangeColor(), "Server not set", ""),
            None => (
                STOPPED,
                NSColor::systemRedColor(),
                "Stopped",
                "Check the server URL under Connection.",
            ),
        };
        let detail = snapshot.error.as_deref().unwrap_or(detail);
        let status = NSString::from_str(status);
        ui.symbol.setImage(symbol_image(symbol, 26.0).as_deref());
        ui.symbol.setContentTintColor(Some(&color));
        ui.status.setStringValue(&status);
        ui.detail.setStringValue(&NSString::from_str(detail));
        ui.detail.setHidden(detail.is_empty());
        ui.menu_status.setTitle(&status);
        ui.menu_pause.setTitle(if paused {
            ns_string!("Resume")
        } else {
            ns_string!("Disconnect All and Pause")
        });
        // The menu shows the hot key. The key does not resume.
        let key = (!paused).then(|| self.hotkey());
        let (key, modifiers) = key
            .and_then(|k| hotkey::menu_key(&k))
            .unwrap_or_else(|| (String::new(), NSEventModifierFlags::empty()));
        ui.menu_pause.setKeyEquivalent(&NSString::from_str(&key));
        ui.menu_pause.setKeyEquivalentModifierMask(modifiers);
        if let Some(button) = self.ivars().item.get().and_then(|i| i.button(self.mtm())) {
            button.setAppearsDisabled(!viewer && tunnel != Some(TunnelState::Online));
            let mut flash = self.ivars().flash.borrow_mut();
            if !viewer {
                if let Some(timer) = flash.take() {
                    timer.invalidate();
                }
                button.setImage(Some(&menu_image(tunnel.is_some(), 17.0)));
            } else if flash.is_none() {
                *flash = Some(flash_pointer(button.clone()));
            }
            let text = NSString::from_str(&format!("expose-desk: {status}"));
            button.setToolTip(Some(&text));
            button.setAccessibilityLabel(Some(&text));
        }

        let link = snapshot.link.as_deref();
        let mtls_only = self.mtls_only();
        ui.invite_control.setHidden(mtls_only);
        ui.invite_life.setHidden(mtls_only);
        ui.show.setHidden(mtls_only);
        let (shown, image, note) = if mtls_only {
            let viewer = self.value("viewer-url");
            let plain = link.map(|origin| self.plain_link(origin, &viewer));
            let img = plain.as_deref().and_then(qr_image);
            let msg = if plain.is_some() {
                "mTLS only: no password or one-time code in this QR. Open with a device that has a trusted .p12 certificate."
            } else {
                "No link. Enable the local HTTPS server under Connection."
            };
            (plain.is_some(), img, msg)
        } else {
            let shown = link.is_some() && self.ivars().codes.borrow().is_some();
            let img = snapshot
                .code
                .as_deref()
                .filter(|_| shown)
                .and_then(qr_image);
            let msg = match link {
                Some(_) if shown => "Each code works once, for 30 seconds at most.",
                Some(_) => "A copied link works once, for 10 minutes. Keep it secret.",
                None if no_server => {
                    "Enter the URL of your expose-rs server under Connection. \
                     The QR code comes here."
                }
                None => "No link. The tunnel is stopped.",
            };
            (shown, img, msg)
        };
        ui.link.setStringValue(&NSString::from_str(note));
        ui.qr.setAccessibilityLabel(Some(if image.is_some() {
            if mtls_only {
                ns_string!("QR code for mTLS login")
            } else {
                ns_string!("QR code with a one-time code")
            }
        } else {
            ns_string!("QR code, hidden")
        }));
        let image = image.or_else(|| symbol_image("qrcode", 110.0));
        ui.qr.setImage(image.as_deref());
        set_show_title(&ui.show, shown, "the QR code");
        ui.show.setEnabled(link.is_some());
        ui.copy.setEnabled(link.is_some());

        let screen = "Missing: the viewer cannot see the screen";
        let control = "Missing: the viewer cannot use mouse and keyboard";
        ui.arrangement.setNeedsDisplay(true);
        ui.screen.show(super::can_record_screen(), screen);
        ui.control.show(super::can_control(), control);
    }

    fn button(&self, title: &NSString, action: Sel) -> Retained<NSButton> {
        // SAFETY: `Delegate` implements all actions that this file uses, and lives until exit.
        unsafe {
            NSButton::buttonWithTitle_target_action(title, Some(self), Some(action), self.mtm())
        }
    }

    fn permission_row(&self, name: &str, action: Sel) -> (Permission, Retained<NSStackView>) {
        let mtm = self.mtm();
        let symbol = NSImageView::new(mtm);
        // The text next to it has the same information.
        symbol.setAccessibilityElement(false);
        let detail = secondary(ns_string!(""), mtm);
        let title = NSTextField::labelWithString(&NSString::from_str(name), mtm);
        let text = column(&[&title, &detail], 2.0, mtm);
        let button = self.button(ns_string!("Open Settings"), action);
        let label = format!("Open System Settings for {name}");
        button.setAccessibilityLabel(Some(&NSString::from_str(&label)));
        let row = row(&[&symbol, &text], mtm);
        row.addView_inGravity(&button, NSStackViewGravity::Trailing);
        (Permission { symbol, detail }, row)
    }

    /// The control of each setting in `KEYS`, and the button that shows the server URL.
    fn form(&self) -> (Vec<Field>, Retained<NSButton>) {
        let mtm = self.mtm();
        let show_server = self.button(ns_string!("Show"), sel!(toggleServer:));
        let field = |(i, key): (usize, &config::Key)| {
            let name = NSString::from_str(key.label);
            if key.kind == Kind::OnOff {
                let switch = NSSwitch::new(mtm);
                switch.setControlSize(NSControlSize::Mini);
                switch.setState(NSControlStateValueOn);
                switch.setAccessibilityLabel(Some(&name));
                // SAFETY: `Delegate` implements the action, and lives until exit.
                unsafe {
                    switch.setTarget(Some(self));
                    switch.setAction(Some(sel!(saveSettings:)));
                }
                return Field::Switch(switch);
            }
            if key.name == "hotkey" {
                let button = self.button(ns_string!("Record Hot Key"), sel!(recordHotkey:));
                button.setAccessibilityLabel(Some(&name));
                return Field::Key(button);
            }
            let field = NSTextField::new(mtm);
            field.setAccessibilityLabel(Some(&name));
            field.setPlaceholderString(Some(&NSString::from_str(key.default)));
            // Long text scrolls in one line.
            field.setLineBreakMode(NSLineBreakMode::ByClipping);
            let cell = field.cell().expect("text field");
            cell.setScrollable(true);
            cell.setSendsActionOnEndEditing(true);
            // SAFETY: as above.
            unsafe {
                field.setTarget(Some(self));
                field.setAction(Some(sel!(saveSettings:)));
            }
            if i == SERVER {
                field.setPlaceholderString(Some(ns_string!("wss://host/token")));
            }
            if key.name.ends_with("url") || i == SERVER {
                stretch(&field, FIELD - 70.0);
            } else {
                set_width(&field, 90.0);
            }
            Field::Text(field)
        };
        (KEYS.iter().enumerate().map(field).collect(), show_server)
    }

    fn build(&self) -> Ui {
        let mtm = self.mtm();
        let title = |text: &NSString| {
            let title = NSTextField::labelWithString(text, mtm);
            title.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
            title
        };

        let symbol = NSImageView::new(mtm);
        symbol.setAccessibilityElement(false);
        set_width(&symbol, 24.0);
        let status = NSTextField::labelWithString(ns_string!(""), mtm);
        status.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        let detail = wrapping(500.0, mtm);
        let header = row(&[&symbol, &column(&[&status, &detail], 2.0, mtm)], mtm);

        let qr = NSImageView::new(mtm);
        qr.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        set_width(&qr, QR);
        qr.heightAnchor()
            .constraintEqualToConstant(QR)
            .setActive(true);
        let link = wrapping(300.0, mtm);
        link.setMaximumNumberOfLines(3);
        let show = self.button(ns_string!("Show"), sel!(toggleLink:));
        let copy = self.button(ns_string!("Copy"), sel!(copyLink:));
        copy.setAccessibilityLabel(Some(ns_string!("Copy the link")));
        // SAFETY: `Delegate` implements the action, and lives until exit.
        let invite_control = unsafe {
            NSButton::checkboxWithTitle_target_action(
                ns_string!("Can control"),
                Some(self),
                Some(sel!(changeInvite:)),
                mtm,
            )
        };
        let invite_life = NSPopUpButton::new(mtm);
        for (_, title, _) in LIVES {
            invite_life.addItemWithTitle(&NSString::from_str(title));
        }
        // SAFETY: as above.
        unsafe {
            invite_life.setTarget(Some(self));
            invite_life.setAction(Some(sel!(changeInvite:)));
        }
        let rights = column(
            &[
                &invite_control,
                &invite_life,
                &link,
                &row(&[&show, &copy], mtm),
            ],
            10.0,
            mtm,
        );
        let invite = row(&[&qr, &rights], mtm);
        invite.setSpacing(16.0);
        invite.setAlignment(NSLayoutAttribute::CenterY);
        // A row does not get the height of its highest view.
        invite
            .heightAnchor()
            .constraintGreaterThanOrEqualToConstant(QR + 2.0 * ROW)
            .setActive(true);
        let access = column(&[], 0.0, mtm);
        add_row(&access, &invite, mtm);

        let (fields, show_server) = self.form();
        let control_of = |i: usize| -> Retained<NSView> {
            match &fields[i] {
                Field::Text(field) => field.clone().into_super().into_super(),
                Field::Switch(switch) => switch.clone().into_super().into_super(),
                Field::Key(button) => button.clone().into_super().into_super(),
            }
        };
        let settings = |keys: std::ops::Range<usize>| {
            let group = column(&[], 0.0, mtm);
            for i in keys {
                let label = NSTextField::labelWithString(&NSString::from_str(KEYS[i].label), mtm);
                let control = control_of(i);
                let line = row(&[&label, &control], mtm);
                if i == SERVER {
                    line.addArrangedSubview(&show_server);
                }
                line.setDistribution(NSStackViewDistribution::Fill);
                // A URL field gets the free width. Without one, the label does.
                if !(KEYS[i].name.ends_with("url") || i == SERVER) {
                    label.setContentHuggingPriority_forOrientation(
                        1.0,
                        NSLayoutConstraintOrientation::Horizontal,
                    );
                }
                add_row(&group, &line, mtm);
            }
            group
        };
        let make_popup = |items: &[&str], label: &str| -> Retained<NSPopUpButton> {
            let popup = NSPopUpButton::new(mtm);
            for item in items {
                popup.addItemWithTitle(&NSString::from_str(item));
            }
            popup.setAccessibilityLabel(Some(&NSString::from_str(label)));
            // SAFETY: selector matches `connection_changed_action`.
            unsafe {
                popup.setTarget(Some(self));
                popup.setAction(Some(sel!(connectionChanged:)));
            }
            popup
        };
        let preview_label = || -> Retained<NSTextField> {
            let l = NSTextField::labelWithString(ns_string!(""), mtm);
            l.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            l.setTextColor(Some(&NSColor::secondaryLabelColor()));
            l.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
            l
        };

        let viewer_kind = make_popup(&["Built-in", "GitHub Pages", "Custom"], "Viewer page");
        let viewer_preview = preview_label();
        let viewer_input = control_of(VIEWER_URL);
        let viewer_card = column(&[], 0.0, mtm);
        let viewer_top = row(
            &[
                &NSTextField::labelWithString(ns_string!("Source"), mtm),
                &viewer_kind,
            ],
            mtm,
        );
        add_row(&viewer_card, &viewer_top, mtm);
        add_row(
            &viewer_card,
            &row(&[&viewer_preview, &viewer_input], mtm),
            mtm,
        );

        let tunnel_card = column(&[], 0.0, mtm);
        let expose_label = NSTextField::labelWithString(ns_string!("Enable expose-rs tunnel"), mtm);
        expose_label.setContentHuggingPriority_forOrientation(
            1.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        add_row(
            &tunnel_card,
            &row(&[&expose_label, &control_of(EXPOSE_ENABLED)], mtm),
            mtm,
        );
        let expose_server_row = row(
            &[
                &NSTextField::labelWithString(ns_string!("Server URL"), mtm),
                &control_of(SERVER),
                &show_server,
            ],
            mtm,
        );
        add_row(&tunnel_card, &expose_server_row, mtm);
        let link_label = NSTextField::labelWithString(ns_string!("Link address"), mtm);
        let public_kind = make_popup(&["Custom"], "Link address");
        let public_preview = preview_label();
        public_preview.setContentHuggingPriority_forOrientation(
            1.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let public_input = control_of(PUBLIC_URL);
        let expose_public_row = row(
            &[&link_label, &public_kind, &public_preview, &public_input],
            mtm,
        );
        expose_public_row.setDistribution(NSStackViewDistribution::Fill);
        expose_public_row.setSpacing(8.0);
        add_row(&access, &expose_public_row, mtm);

        let local_kind = make_popup(
            &[
                "Off",
                "Localhost HTTP (127.0.0.1)",
                "LAN HTTPS (Self-signed)",
                "LAN HTTPS (Custom cert)",
            ],
            "Local server mode",
        );
        let local_preview = preview_label();
        let local_card = column(&[], 0.0, mtm);
        add_row(
            &local_card,
            &row(
                &[
                    &NSTextField::labelWithString(ns_string!("Mode"), mtm),
                    &local_kind,
                ],
                mtm,
            ),
            mtm,
        );
        add_row(&local_card, &row(&[&local_preview], mtm), mtm);
        let port_label = NSTextField::labelWithString(ns_string!("Local port"), mtm);
        port_label.setContentHuggingPriority_forOrientation(
            1.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let local_port_row = row(&[&port_label, &control_of(LOCAL_PORT)], mtm);
        add_row(&local_card, &local_port_row, mtm);
        let mtls_label =
            NSTextField::labelWithString(ns_string!("Require client certificate (mTLS)"), mtm);
        mtls_label.setContentHuggingPriority_forOrientation(
            1.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let local_mtls_row = row(&[&mtls_label, &control_of(LOCAL_MTLS)], mtm);
        add_row(&local_card, &local_mtls_row, mtm);

        let san_label =
            NSTextField::labelWithString(ns_string!("Domains & IPs (one per line)"), mtm);
        san_label.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        san_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let local_san_input = NSTextView::new(mtm);
        local_san_input.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(11.0, 0.0)));
        local_san_input.setRichText(false);
        local_san_input.setAutomaticQuoteSubstitutionEnabled(false);
        local_san_input.setAutomaticDashSubstitutionEnabled(false);
        local_san_input.setString(&NSString::from_str(
            &crate::local::default_san_entries().join("\n"),
        ));
        let san_scroll = NSScrollView::new(mtm);
        san_scroll.setHasVerticalScroller(true);
        san_scroll.setBorderType(NSBorderType::BezelBorder);
        san_scroll.setDocumentView(Some(&local_san_input));
        san_scroll
            .heightAnchor()
            .constraintEqualToConstant(76.0)
            .setActive(true);
        san_scroll
            .widthAnchor()
            .constraintGreaterThanOrEqualToConstant(360.0)
            .setActive(true);
        let local_cert_info = wrapping(520.0, mtm);
        local_cert_info.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        local_cert_info.setTextColor(Some(&NSColor::secondaryLabelColor()));
        local_cert_info.setSelectable(true);
        let btn_crt = self.button(ns_string!("Export .crt…"), sel!(exportLeafCrt:));
        let btn_profile = self.button(
            ns_string!("Export .mobileconfig…"),
            sel!(exportMobileconfig:),
        );
        let btn_regen = self.button(ns_string!("Regenerate"), sel!(regenerateLeaf:));
        let local_trust_guide = wrapping(520.0, mtm);
        local_trust_guide.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        local_trust_guide.setTextColor(Some(&NSColor::secondaryLabelColor()));
        local_trust_guide.setStringValue(ns_string!(
            "About this certificate:\n\
             • Why a CA: Safari/iOS only trusts a CA:TRUE root anchor. This one-time CA has pathlen:0 and X.509 Name Constraints locked to the domains/IPs above, and its private key is discarded immediately after signing (never saved or exported). It cannot sign certificates for any other domain.\n\
             • Regenerate: creates a brand-new CA each time, so every device must install and trust the new file again (delete the old profile to avoid duplicates).\n\
             • iPhone / iPad: install the .mobileconfig in Settings → General → VPN & Device Management, then enable full trust in Settings → General → About → Certificate Trust Settings, and reopen Safari.\n\
             • macOS (Safari & Chrome): double-click the .crt to add it to Keychain Access, double-click the certificate → expand Trust → set Secure Sockets Layer (SSL) to Always Trust, then restart Safari."
        ));
        let local_self_row = column(
            &[
                &san_label,
                &san_scroll,
                &local_cert_info,
                &row(&[&btn_crt, &btn_profile, &btn_regen], mtm),
                &local_trust_guide,
            ],
            10.0,
            mtm,
        );
        add_row(&local_card, &local_self_row, mtm);

        let local_custom_info = wrapping(520.0, mtm);
        local_custom_info.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        local_custom_info.setTextColor(Some(&NSColor::secondaryLabelColor()));
        local_custom_info.setSelectable(true);
        let btn_import = self.button(
            ns_string!("Import cert.pem / key.pem…"),
            sel!(importCustomCert:),
        );
        let local_custom_row = column(&[&local_custom_info, &row(&[&btn_import], mtm)], 6.0, mtm);
        add_row(&local_card, &local_custom_row, mtm);

        let btn_new_p12 = self.button(
            ns_string!("New mTLS Client Cert (.p12)…"),
            sel!(exportClientP12:),
        );
        let local_mtls_guide = wrapping(520.0, mtm);
        local_mtls_guide.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        local_mtls_guide.setTextColor(Some(&NSColor::secondaryLabelColor()));
        local_mtls_guide.setStringValue(ns_string!(
            "About mTLS (client certificates):\n\
             • No QR code needed: once a device has a trusted client certificate, it authenticates during the TLS handshake and enters directly — no password or QR scan required.\n\
             • Fixed expiry: the validity period is embedded in the certificate when generated and cannot be changed afterward.\n\
             • iPhone / iPad: click New mTLS Client Cert (.p12)… and choose Export .mobileconfig (CA + .p12)… (or .p12 only), AirDrop it to the device, install it in Settings (enter the export password), then open your local HTTPS URL.\n\
             • macOS: double-click the .p12 to import into Keychain Access (enter the export password), then select it when Safari or Chrome prompts.\n\
             • Revoke: click Revoke on the row to remove the certificate, disconnect the device, and block it immediately."
        ));
        let local_mtls_certs_row =
            column(&[&row(&[&btn_new_p12], mtm), &local_mtls_guide], 10.0, mtm);
        let local_mtls_hint = wrapping(520.0, mtm);
        local_mtls_hint.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        local_mtls_hint.setTextColor(Some(&NSColor::secondaryLabelColor()));
        local_mtls_hint.setStringValue(ns_string!(
            "Manage mTLS client certificates under the Clients tab."
        ));
        add_row(&local_card, &row(&[&local_mtls_hint], mtm), mtm);

        let limits = settings(LIMITS_RANGE);
        let allow = settings(ALLOW_START..KEYS.len());
        let invalid = wrapping(500.0, mtm);
        invalid.setTextColor(Some(&NSColor::systemRedColor()));
        invalid.setHidden(true);

        let (screen, screen_row) =
            self.permission_row("Screen Recording", sel!(openScreenSettings:));
        let (control, control_row) =
            self.permission_row("Accessibility", sel!(openControlSettings:));
        let permissions = column(&[], 0.0, mtm);
        for line in [&screen_row, &control_row] {
            add_row(&permissions, line, mtm);
        }

        let clients = column(&[], 0.0, mtm);
        let arrangement = Arrangement::new(mtm, self.ivars().calls.clone());
        arrangement
            .heightAnchor()
            .constraintEqualToConstant(ARRANGEMENT)
            .setActive(true);
        arrangement.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::DuringViewResize);
        arrangement.setToolTip(Some(ns_string!("Drag a display to move it")));
        let map = column(&[&arrangement], 0.0, mtm);
        let desks = column(&[], 0.0, mtm);
        let add = self.button(ns_string!("Add Display"), sel!(addDesk:));
        add.setAccessibilityLabel(Some(ns_string!("Add a virtual display")));

        let clients_section = column(&[&clients, &local_mtls_certs_row], 10.0, mtm);
        clients
            .widthAnchor()
            .constraintEqualToAnchor(&clients_section.widthAnchor())
            .setActive(true);
        local_mtls_certs_row
            .widthAnchor()
            .constraintEqualToAnchor_constant(&clients_section.widthAnchor(), -2.0 * ROW)
            .setActive(true);
        let [access, clients_card, map_card, desks_card] =
            [&access, &clients_section, &map, &desks].map(|content| card(content, mtm));
        let [tunnel_card, viewer_card, local_card, limits, allow, permissions] = [
            &tunnel_card,
            &viewer_card,
            &local_card,
            &limits,
            &allow,
            &permissions,
        ]
        .map(|content| card(content, mtm));
        let page = |views: &[&NSView]| {
            let page = column(views, 8.0, mtm);
            for view in views {
                if view.isKindOfClass(NSBox::class()) {
                    view.widthAnchor()
                        .constraintEqualToAnchor(&page.widthAnchor())
                        .setActive(true);
                }
            }
            page.setHidden(true);
            page
        };
        let viewer_title = title(ns_string!("Viewer Page"));
        let tunnel_title = title(ns_string!("Expose Tunnel"));
        let local_title = title(ns_string!("Local Server"));
        let clients_title = title(ns_string!("Clients with access"));
        let desks_title = title(ns_string!("Virtual displays"));
        let permissions_title = title(ns_string!("Permissions"));
        let pages = [
            page(&[&limits, &allow, &permissions_title, &permissions]),
            page(&[
                &viewer_title,
                &viewer_card,
                &tunnel_title,
                &tunnel_card,
                &local_title,
                &local_card,
            ]),
            page(&[&access, &clients_title, &clients_card]),
            page(&[&map_card, &desks_title, &desks_card, &add]),
        ];
        pages[1].setCustomSpacing_afterView(16.0, &viewer_card);
        pages[1].setCustomSpacing_afterView(16.0, &tunnel_card);
        pages[2].setCustomSpacing_afterView(16.0, &access);
        pages[3].setCustomSpacing_afterView(16.0, &map_card);
        pages[0].setHidden(false);
        arrangement
            .widthAnchor()
            .constraintEqualToAnchor_constant(&map.widthAnchor(), -2.0 * ROW)
            .setActive(true);
        map.setEdgeInsets(insets(ROW));

        let invalid_row = row(&[&invalid], mtm);
        let content = column(
            &[
                &header,
                &invalid_row,
                &pages[0],
                &pages[1],
                &pages[2],
                &pages[3],
            ],
            12.0,
            mtm,
        );
        content.setEdgeInsets(insets(20.0));
        for view in [
            &header,
            &invalid_row,
            &pages[0],
            &pages[1],
            &pages[2],
            &pages[3],
        ] {
            view.widthAnchor()
                .constraintEqualToAnchor_constant(&content.widthAnchor(), -40.0)
                .setActive(true);
        }

        // The content scrolls if the screen is not high enough.
        let shown = NSSize::new(WIDTH, content.fittingSize().height.max(300.0));
        let scroll = NSScrollView::new(mtm);
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        // SAFETY: this is the correct signature of `init`.
        let clip: Retained<TopClip> = unsafe { msg_send![TopClip::alloc(mtm), init] };
        clip.setDrawsBackground(false);
        scroll.setContentView(&clip);
        scroll.setDocumentView(Some(&content));
        content.setTranslatesAutoresizingMaskIntoConstraints(false);
        let visible = scroll.contentView();
        content
            .leadingAnchor()
            .constraintEqualToAnchor(&visible.leadingAnchor())
            .setActive(true);
        content
            .trailingAnchor()
            .constraintEqualToAnchor(&visible.trailingAnchor())
            .setActive(true);
        content
            .topAnchor()
            .constraintEqualToAnchor(&visible.topAnchor())
            .setActive(true);

        // SAFETY: the window is not released when it closes, see below.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, shown),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        // SAFETY: `Retained` owns the window.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(TABS[0]));
        let toolbar = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), ns_string!("settings"));
        toolbar.setDelegate(Some(ProtocolObject::from_ref(self)));
        toolbar.setDisplayMode(NSToolbarDisplayMode::IconAndLabel);
        toolbar.setSelectedItemIdentifier(Some(&NSString::from_str(TABS[0])));
        window.setToolbar(Some(&toolbar));
        window.setToolbarStyle(NSWindowToolbarStyle::Preference);
        window.setContentView(Some(&scroll));
        window.setContentSize(shown);
        window.setContentMinSize(NSSize::new(WIDTH, 300.0));
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        window.setAutorecalculatesKeyViewLoop(true);
        if let Field::Text(server) = &fields[SERVER] {
            window.setInitialFirstResponder(Some(server));
        }
        window.center();

        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let menu_status = add_item(&menu, "", None, "", None);
        menu_status.setEnabled(false);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let action = |title, action| add_item(&menu, title, Some(action), "", Some(self));
        let menu_pause = action("Disconnect All and Pause", sel!(togglePause:));
        action("Preferences…", sel!(openWindow:));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add_item(&menu, "Quit", Some(sel!(terminate:)), "", None);

        Ui {
            window,
            symbol,
            status,
            detail,
            qr,
            link,
            show,
            copy,
            toolbar,
            content,
            pages,
            arrangement,
            invite_control,
            invite_life,
            clients,
            desks,
            fields,
            show_server,
            viewer_kind,
            viewer_preview,
            public_kind,
            public_preview,
            local_kind,
            local_preview,
            expose_server_row,
            expose_public_row,
            local_port_row,
            local_mtls_row,
            local_self_row,
            local_san_input,
            local_cert_info,
            local_custom_row,
            local_custom_info,
            local_mtls_certs_row,
            invalid,
            screen,
            control,
            menu,
            menu_status,
            menu_pause,
        }
    }
}

fn row(views: &[&NSView], mtm: MainThreadMarker) -> Retained<NSStackView> {
    NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm)
}

fn column(views: &[&NSView], spacing: f64, mtm: MainThreadMarker) -> Retained<NSStackView> {
    let column = row(views, mtm);
    column.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    column.setAlignment(NSLayoutAttribute::Leading);
    column.setSpacing(spacing);
    column
}

/// The space at the sides of a row in a card.
const ROW: f64 = 12.0;

/// Adds a row to the content of a card, with a line between two rows.
fn add_row(group: &NSStackView, line: &NSStackView, mtm: MainThreadMarker) {
    let full = |view: &NSView, inset: f64| {
        group.addArrangedSubview(view);
        view.widthAnchor()
            .constraintEqualToAnchor_constant(&group.widthAnchor(), -inset)
            .setActive(true);
    };
    if !group.arrangedSubviews().is_empty() {
        let separator = NSBox::new(mtm);
        separator.setBoxType(NSBoxType::Separator);
        full(&separator, 2.0 * ROW);
        group.setAlignment(NSLayoutAttribute::CenterX);
    }
    line.setEdgeInsets(NSEdgeInsets {
        top: 8.0,
        left: ROW,
        bottom: 8.0,
        right: ROW,
    });
    full(line, 0.0);
}

/// A rounded area behind a group of rows, as in System Settings.
fn card(content: &NSStackView, mtm: MainThreadMarker) -> Retained<NSBox> {
    let card = NSBox::new(mtm);
    card.setBoxType(NSBoxType::Custom);
    card.setTitlePosition(NSTitlePosition::NoTitle);
    card.setContentViewMargins(NSSize::ZERO);
    card.setCornerRadius(8.0);
    card.setBorderColor(&NSColor::separatorColor());
    card.setFillColor(&NSColor::quaternarySystemFillColor());
    content.setTranslatesAutoresizingMaskIntoConstraints(false);
    card.addSubview(content);
    for edge in [
        content
            .topAnchor()
            .constraintEqualToAnchor(&card.topAnchor()),
        content
            .bottomAnchor()
            .constraintEqualToAnchor(&card.bottomAnchor()),
    ] {
        edge.setActive(true);
    }
    for edge in [
        content
            .leadingAnchor()
            .constraintEqualToAnchor(&card.leadingAnchor()),
        content
            .trailingAnchor()
            .constraintEqualToAnchor(&card.trailingAnchor()),
    ] {
        edge.setActive(true);
    }
    card
}

fn tab_identifiers() -> Retained<NSArray<NSString>> {
    NSArray::from_retained_slice(&TABS.map(NSString::from_str))
}

fn insets(all: f64) -> NSEdgeInsets {
    NSEdgeInsets {
        top: all,
        left: all,
        bottom: all,
        right: all,
    }
}

/// The view gets the free width of its row, and at least `min`.
fn stretch(view: &NSView, min: f64) {
    view.widthAnchor()
        .constraintGreaterThanOrEqualToConstant(min)
        .setActive(true);
    view.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
}

fn set_width(view: &NSView, width: f64) {
    view.widthAnchor()
        .constraintEqualToConstant(width)
        .setActive(true);
}

fn secondary(text: &NSString, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(text, mtm);
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label
}

/// Secondary text in one or more lines.
fn wrapping(_width: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label.setPreferredMaxLayoutWidth(0.0);
    label.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    label.setSelectable(false);
    label
}

fn set_show_title(button: &NSButton, shown: bool, what: &str) {
    let title = if shown { "Hide" } else { "Show" };
    button.setTitle(&NSString::from_str(title));
    let label = format!("{title} {what}");
    button.setAccessibilityLabel(Some(&NSString::from_str(&label)));
}

fn symbol_image(name: &str, size: f64) -> Option<Retained<NSImage>> {
    // SAFETY: this is an AppKit constant.
    let weight = unsafe { NSFontWeightRegular };
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?
        .imageWithSymbolConfiguration(
            &NSImageSymbolConfiguration::configurationWithPointSize_weight(size, weight),
        )
}

/// Shows the app icon with and without its pointer, until the timer is invalidated.
fn flash_pointer(button: Retained<NSStatusBarButton>) -> Retained<NSTimer> {
    let images = [true, false].map(|pointer| menu_image(pointer, 17.0));
    button.setImage(Some(&images[0]));
    let shown = Cell::new(0);
    let change = RcBlock::new(move |_: NonNull<NSTimer>| {
        shown.set(1 - shown.get());
        button.setImage(Some(&images[shown.get()]));
    });
    // SAFETY: the timer runs the block on this thread, the main thread.
    unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(FLASH, true, &change) }
}

/// The shape of the app icon.
fn menu_image(with_pointer: bool, height: f64) -> Retained<NSImage> {
    // Position and size of the shape in packaging/icon.svg.
    const LEFT: f64 = 234.0;
    const TOP: f64 = 222.0;
    const WIDTH: f64 = 556.0;
    const HEIGHT: f64 = 614.0;
    let scale = height / HEIGHT;
    let draw = RcBlock::new(move |_: NSRect| {
        let at = |x: f64, y: f64| NSPoint::new((x - LEFT) * scale, (y - TOP) * scale);
        NSColor::blackColor().set();
        let arch = NSBezierPath::new();
        arch.setLineWidth(76.0 * scale);
        arch.setLineCapStyle(NSLineCapStyle::Round);
        arch.moveToPoint(at(272.0, 744.0));
        arch.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle(
            at(512.0, 500.0),
            240.0 * scale,
            180.0,
            360.0,
        );
        arch.lineToPoint(at(752.0, 744.0));
        arch.stroke();
        let pointer = NSBezierPath::new();
        pointer.moveToPoint(at(400.0, 414.0));
        for (x, y) in [
            (400.0, 786.0),
            (490.0, 704.0),
            (549.0, 836.0),
            (626.0, 801.0),
            (568.0, 673.0),
            (692.0, 663.0),
        ] {
            pointer.lineToPoint(at(x, y));
        }
        pointer.closePath();
        if with_pointer {
            pointer.fill();
        }
        Bool::YES
    });
    let size = NSSize::new(WIDTH * scale, height);
    let image = NSImage::imageWithSize_flipped_drawingHandler(size, true, &draw);
    // macOS gives a template image the correct color in light and dark menu bars.
    image.setTemplate(true);
    image
}

fn add_item(
    menu: &NSMenu,
    title: &str,
    action: Option<Sel>,
    shortcut: &str,
    target: Option<&Delegate>,
) -> Retained<NSMenuItem> {
    // SAFETY: the target implements the action. Without a target, AppKit finds the receiver.
    unsafe {
        let item = menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str(title),
            action,
            &NSString::from_str(shortcut),
        );
        if let Some(target) = target {
            item.setTarget(Some(target));
        }
        item
    }
}

/// Not visible in a menu bar app, but its shortcuts work in the window.
fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let main = NSMenu::new(mtm);
    let submenu = |title: &str, items: &[(&str, Sel, &str)]| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for (title, action, shortcut) in items {
            add_item(&menu, title, Some(*action), shortcut, None);
        }
        add_item(&main, title, None, "", None).setSubmenu(Some(&menu));
    };
    submenu(
        "expose-desk",
        &[
            ("Close Window", sel!(performClose:), "w"),
            ("Quit", sel!(terminate:), "q"),
        ],
    );
    submenu(
        "Edit",
        &[
            ("Undo", sel!(undo:), "z"),
            ("Redo", sel!(redo:), "Z"),
            ("Cut", sel!(cut:), "x"),
            ("Copy", sel!(copy:), "c"),
            ("Paste", sel!(paste:), "v"),
            ("Select All", sel!(selectAll:), "a"),
        ],
    );
    main
}

fn open_privacy_settings(page: &str) {
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{page}");
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// `None` if the link is too long for a QR code.
fn qr_image(link: &str) -> Option<Retained<NSImage>> {
    const BORDER: i32 = 4;
    let qr = QrCode::encode_text(link, QrCodeEcc::Medium).ok()?;
    let modules = qr.size() + 2 * BORDER;
    // A multiple of half a point, so that the modules have sharp edges on a Retina display.
    let scale = (2.0 * QR / f64::from(modules)).floor() / 2.0;
    let size = f64::from(modules) * scale;
    let draw = RcBlock::new(move |all: NSRect| {
        NSColor::whiteColor().setFill();
        NSBezierPath::fillRect(all);
        NSColor::blackColor().setFill();
        for y in 0..modules {
            for x in 0..modules {
                if qr.get_module(x - BORDER, y - BORDER) {
                    let origin = NSPoint::new(f64::from(x) * scale, f64::from(y) * scale);
                    NSBezierPath::fillRect(NSRect::new(origin, NSSize::new(scale, scale)));
                }
            }
        }
        Bool::YES
    });
    let size = NSSize::new(size, size);
    Some(NSImage::imageWithSize_flipped_drawingHandler(
        size, true, &draw,
    ))
}

#[cfg(test)]
mod tests {
    use objc2::ClassType;

    /// In debug builds, objc2 compares the methods with the protocols at registration.
    #[test]
    fn delegate_class_is_valid() {
        super::Delegate::class();
    }
}
