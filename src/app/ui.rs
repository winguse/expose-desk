//! Menu bar item and window. See "Window" in `spec/app.md`.

pub mod preview;

use super::engine::Snapshot;
use crate::access::{time_text, Client, Desk, Invite, Shows, CODE_LIFE, LIVES, SIDES};
use crate::config::{self, Kind, Values, KEYS};
use crate::control::DeskEdit;
use crate::control::{Call, Request};
use crate::privacy;
use crate::tunnel::TunnelState;
use crate::{display, windows};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::*;
use objc2_application_services::{kAXTrustedCheckOptionPrompt, AXIsProcessTrustedWithOptions};
use objc2_core_foundation::{kCFBooleanTrue, CFBoolean, CFDictionary, CFString};
use objc2_core_graphics::CGRequestScreenCaptureAccess;
use objc2_foundation::{
    ns_string, NSArray, NSEdgeInsets, NSNotification, NSObject, NSPoint, NSRect, NSSize, NSString,
    NSTimer, NSURL,
};
use qrcodegen::{QrCode, QrCodeEcc};
use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::NonNull;
use std::thread::JoinHandle;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

/// Width of the text fields.
const FIELD: f64 = 330.0;
/// Width and height of the QR code.
const QR: f64 = 280.0;
/// Index of the server in `KEYS`. This field shows a masked value.
const SERVER: usize = 0;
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
    /// The rights of the next client: control, other viewers stay, and the time limit.
    invite_control: Retained<NSButton>,
    invite_multiple: Retained<NSButton>,
    invite_life: Retained<NSPopUpButton>,
    clients: Retained<NSStackView>,
    desks: Retained<NSStackView>,
    /// Same order as `KEYS`. On/off settings are check boxes.
    fields: Vec<Field>,
    show_server: Retained<NSButton>,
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
    Check(Retained<NSButton>),
}

fn desk_name(desk: &Desk) -> String {
    format!("Virtual {}, {} × {}", desk.serial, desk.w, desk.h)
}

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
    snapshot: RefCell<Snapshot>,
    /// Makes new QR codes while the window shows them.
    codes: RefCell<Option<Retained<NSTimer>>>,
    server_shown: Cell<bool>,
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

        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _: &NSNotification) {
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

        #[unsafe(method(sideDesk:))]
        fn side_desk_action(&self, popup: &NSPopUpButton) {
            let side = popup.indexOfSelectedItem() as u8;
            self.send(Request::Desk(DeskEdit::Side(popup.tag() as u32, side)));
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

        /// Copies a link with a new one-time code.
        #[unsafe(method(copyLink:))]
        fn copy_link_action(&self, _: Option<&AnyObject>) {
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
            self.save();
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
            snapshot: RefCell::default(),
            codes: RefCell::new(None),
            server_shown: Cell::new(false),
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
        ui.window.makeKeyAndOrderFront(None);
    }

    fn update(&self, snapshot: Snapshot) {
        let old = self.ivars().snapshot.replace(snapshot);
        // Keep text that the user types now, if only the status changed.
        if old.values != self.ivars().snapshot.borrow().values {
            self.fill_fields();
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

    fn invite(&self) -> Invite {
        let ui = self
            .ivars()
            .ui
            .get()
            .expect("the controls are in the window");
        let on = |b: &NSButton| b.state() == NSControlStateValueOn;
        Invite {
            control: on(&ui.invite_control),
            multiple: on(&ui.invite_multiple),
            life: LIVES
                .get(ui.invite_life.indexOfSelectedItem() as usize)
                .map_or_else(Default::default, |l| l.2),
        }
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
            add(desk_name(d), -(d.serial as isize));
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
        if clients.is_empty() {
            let none = secondary(ns_string!("No client has access."), mtm);
            ui.clients.addArrangedSubview(&none);
        }
        for client in clients {
            let name = NSTextField::textFieldWithString(&NSString::from_str(&client.name), mtm);
            name.setTag(client.id as isize);
            name.setAccessibilityLabel(Some(ns_string!("Name of the client")));
            // SAFETY: as in `shows_popup`.
            unsafe {
                name.setTarget(Some(self));
                name.setAction(Some(sel!(renameClient:)));
            }
            let state = if client.connected {
                "● Connected"
            } else {
                "Not connected"
            };
            let end = match client.expires {
                Some(at) => format!("until {}", time_text(at)),
                None if client.life == Default::default() => "for this session".into(),
                None => "until revoked".into(),
            };
            let info = secondary(&NSString::from_str(&format!("{state}, {end}")), mtm);
            let text = column(&[&name, &info], 2.0, mtm);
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
            let line = row(
                &[&text, &self.shows_popup(client, desks), &control, &revoke],
                mtm,
            );
            // The name gets all free width.
            let horizontal = NSLayoutConstraintOrientation::Horizontal;
            text.setHuggingPriority_forOrientation(1.0, horizontal);
            ui.clients.addArrangedSubview(&line);
            for (view, parent) in [(&line as &NSView, &ui.clients as &NSView), (&name, &text)] {
                view.widthAnchor()
                    .constraintEqualToAnchor(&parent.widthAnchor())
                    .setActive(true);
            }
        }
    }

    fn show_desks(&self, desks: &[Desk], clients: &[Client]) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let mtm = self.mtm();
        for view in ui.desks.arrangedSubviews() {
            view.removeFromSuperview();
        }
        if desks.is_empty() {
            let none = secondary(ns_string!("No virtual display."), mtm);
            ui.desks.addArrangedSubview(&none);
        }
        for desk in desks {
            let popup = |label: &NSString, action: Sel| {
                let popup = NSPopUpButton::new(mtm);
                popup.setTag(desk.serial as isize);
                popup.setToolTip(Some(label));
                popup.setAccessibilityLabel(Some(label));
                // SAFETY: `Delegate` implements the action, and lives until exit.
                unsafe {
                    popup.setTarget(Some(self));
                    popup.setAction(Some(action));
                }
                popup
            };
            let name = NSTextField::labelWithString(&NSString::from_str(&desk_name(desk)), mtm);
            let side = popup(ns_string!("Position"), sel!(sideDesk:));
            for name in SIDES {
                side.addItemWithTitle(&NSString::from_str(name));
            }
            side.selectItemAtIndex(desk.side as isize);
            let follows = popup(ns_string!("Size"), sel!(followDesk:));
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
            let remove = self.button(ns_string!("Remove"), sel!(removeDesk:));
            remove.setTag(desk.serial as isize);
            let line = row(&[&name, &side, &follows, &remove], mtm);
            // The name gets all free width.
            let horizontal = NSLayoutConstraintOrientation::Horizontal;
            name.setContentHuggingPriority_forOrientation(1.0, horizontal);
            ui.desks.addArrangedSubview(&line);
            line.widthAnchor()
                .constraintEqualToAnchor(&ui.desks.widthAnchor())
                .setActive(true);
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
            match field {
                Field::Text(field) => field.setStringValue(&NSString::from_str(&value)),
                Field::Check(button) => button.setState(if value == "off" {
                    NSControlStateValueOff
                } else {
                    NSControlStateValueOn
                }),
            }
        }
        self.show_server(false);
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
        let ui = self.ivars().ui.get().expect("the button is in the window");
        ui.window.makeFirstResponder(None);
        let mut changes = Values::new();
        for (i, (key, field)) in KEYS.iter().zip(&ui.fields).enumerate() {
            if i == SERVER && !self.ivars().server_shown.get() {
                continue;
            }
            let (value, default) = match field {
                Field::Text(field) => (field.stringValue().to_string(), ""),
                Field::Check(b) if b.state() == NSControlStateValueOn => ("on".into(), "on"),
                Field::Check(_) => ("off".into(), "on"),
            };
            if let Err(e) = config::check(key.name, &value) {
                ui.invalid.setStringValue(&NSString::from_str(&e));
                return self.refresh();
            }
            let old = self.value(key.name);
            if value != if old.is_empty() { default } else { &old } {
                changes.insert(key.name, value);
            }
        }
        ui.invalid.setStringValue(ns_string!(""));
        self.send(Request::Set(changes));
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
                "Select Save to start the tunnel.",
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
        let shown = link.is_some() && self.ivars().codes.borrow().is_some();
        ui.link.setStringValue(&NSString::from_str(match link {
            Some(_) if shown => "Each code works once, for 30 seconds at most.",
            Some(_) => "A copied link works once, for 10 minutes. Keep it secret.",
            None if no_server => {
                "Enter the URL of your expose-rs server in Settings, then select Save. \
                 The QR code comes here."
            }
            None => "No link. The tunnel is stopped.",
        }));
        let image = snapshot
            .code
            .as_deref()
            .filter(|_| shown)
            .and_then(qr_image);
        ui.qr.setAccessibilityLabel(Some(if image.is_some() {
            ns_string!("QR code with a one-time code")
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

    /// The text fields and check boxes, and the button that shows the server URL.
    fn form(&self) -> (Retained<NSGridView>, Vec<Field>, Retained<NSButton>) {
        let mtm = self.mtm();
        let show_server = self.button(ns_string!("Show"), sel!(toggleServer:));
        let form = NSGridView::gridViewWithNumberOfColumns_rows(2, 0, mtm);
        form.setRowAlignment(NSGridRowAlignment::FirstBaseline);
        form.setRowSpacing(10.0);
        let add = |name: &NSString, view: &NSView| {
            let label = NSTextField::labelWithString(name, mtm);
            form.addRowWithViews(&NSArray::from_slice(&[&*label as &NSView, view]));
        };
        let mut fields = Vec::new();
        let checks = row(&[], mtm);
        for (i, key) in KEYS.iter().enumerate() {
            let name = NSString::from_str(key.label);
            if key.kind == Kind::OnOff {
                // SAFETY: there is no target and no action.
                let button =
                    unsafe { NSButton::checkboxWithTitle_target_action(&name, None, None, mtm) };
                button.setState(NSControlStateValueOn);
                checks.addArrangedSubview(&button);
                fields.push(Field::Check(button));
                continue;
            }
            let field = NSTextField::new(mtm);
            field.setAccessibilityLabel(Some(&name));
            field.setPlaceholderString(Some(&NSString::from_str(key.default)));
            // Long text scrolls in one line.
            field.setLineBreakMode(NSLineBreakMode::ByClipping);
            field.cell().expect("text field").setScrollable(true);
            if i == SERVER {
                field.setPlaceholderString(Some(ns_string!("wss://host/token")));
            }
            if key.kind == Kind::Secret {
                let row = row(&[&field, &show_server], mtm);
                // The field fills the row, and its text does not change its width.
                let horizontal = NSLayoutConstraintOrientation::Horizontal;
                field.setContentHuggingPriority_forOrientation(1.0, horizontal);
                field.setContentCompressionResistancePriority_forOrientation(1.0, horizontal);
                set_min_width(&row, FIELD);
                add(&name, &row);
            } else {
                set_min_width(&field, FIELD);
                add(&name, &field);
            }
            fields.push(Field::Text(field));
        }
        add(ns_string!("Allow"), &checks);
        form.columnAtIndex(0)
            .setXPlacement(NSGridCellPlacement::Trailing);
        (form, fields, show_server)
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
        set_width(&symbol, 36.0);
        let status = NSTextField::labelWithString(ns_string!(""), mtm);
        status.setFont(Some(&NSFont::boldSystemFontOfSize(17.0)));
        let detail = wrapping(560.0, mtm);
        let header = row(&[&symbol, &column(&[&status, &detail], 2.0, mtm)], mtm);

        let qr = NSImageView::new(mtm);
        qr.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        set_width(&qr, QR);
        qr.heightAnchor()
            .constraintEqualToConstant(QR)
            .setActive(true);
        let link = wrapping(QR, mtm);
        link.setAlignment(NSTextAlignment::Center);
        // The size stays the same for each text.
        link.setMaximumNumberOfLines(3);
        set_width(&link, QR);
        link.heightAnchor()
            .constraintEqualToConstant(48.0)
            .setActive(true);
        let show = self.button(ns_string!("Show"), sel!(toggleLink:));
        let copy = self.button(ns_string!("Copy"), sel!(copyLink:));
        copy.setAccessibilityLabel(Some(ns_string!("Copy the link")));
        let check = |title: &NSString| {
            // SAFETY: `Delegate` implements the action, and lives until exit.
            unsafe {
                NSButton::checkboxWithTitle_target_action(
                    title,
                    Some(self),
                    Some(sel!(changeInvite:)),
                    mtm,
                )
            }
        };
        let invite_control = check(ns_string!("Can control"));
        let invite_multiple = check(ns_string!("Keep other viewers connected"));
        let invite_life = NSPopUpButton::new(mtm);
        for (_, title, _) in LIVES {
            invite_life.addItemWithTitle(&NSString::from_str(title));
        }
        // SAFETY: as above.
        unsafe {
            invite_life.setTarget(Some(self));
            invite_life.setAction(Some(sel!(changeInvite:)));
        }
        let rights = column(&[&invite_control, &invite_multiple, &invite_life], 6.0, mtm);
        let access = column(
            &[&qr, &link, &row(&[&show, &copy], mtm), &rights],
            12.0,
            mtm,
        );
        access.setAlignment(NSLayoutAttribute::CenterX);
        let access = card(&access, mtm);

        let (screen, screen_row) =
            self.permission_row("Screen Recording", sel!(openScreenSettings:));
        let (control, control_row) =
            self.permission_row("Accessibility", sel!(openControlSettings:));
        let permissions = column(&[&screen_row, &control_row], 12.0, mtm);

        let (form, fields, show_server) = self.form();
        let save = self.button(ns_string!("Save"), sel!(saveSettings:));
        save.setKeyEquivalent(ns_string!("\r"));
        let invalid = wrapping(FIELD, mtm);
        invalid.setTextColor(Some(&NSColor::systemRedColor()));
        let footer = row(&[&invalid], mtm);
        footer.addView_inGravity(&save, NSStackViewGravity::Trailing);
        let settings = column(&[&form, &footer], 16.0, mtm);

        let clients = column(&[], 10.0, mtm);
        let list = column(&[&header, &clients], 12.0, mtm);
        let clients_card = card(&list, mtm);

        let desks = column(&[], 10.0, mtm);
        let add = self.button(ns_string!("Add"), sel!(addDesk:));
        add.setAccessibilityLabel(Some(ns_string!("Add a virtual display")));
        let desk_list = column(&[&desks, &add], 12.0, mtm);
        let desks_card = card(&desk_list, mtm);

        let left = column(&[&title(ns_string!("New client")), &access], 8.0, mtm);
        let settings_card = card(&settings, mtm);
        let permissions_card = card(&permissions, mtm);
        let right = column(
            &[
                &title(ns_string!("Settings")),
                &settings_card,
                &title(ns_string!("Permissions")),
                &permissions_card,
            ],
            8.0,
            mtm,
        );
        right.setCustomSpacing_afterView(20.0, &settings_card);
        let columns = row(&[&left, &right], mtm);
        columns.setSpacing(20.0);
        columns.setAlignment(NSLayoutAttribute::Top);
        // The right column gets all free width.
        let horizontal = NSLayoutConstraintOrientation::Horizontal;
        left.setHuggingPriority_forOrientation(751.0, horizontal);
        right.setHuggingPriority_forOrientation(1.0, horizontal);
        // Without this, the settings card gets as high as the left column.
        let vertical = NSLayoutConstraintOrientation::Vertical;
        for view in [&*form as &NSView, &footer] {
            view.setContentHuggingPriority_forOrientation(999.0, vertical);
        }
        settings.setHuggingPriority_forOrientation(999.0, vertical);
        permissions.setHuggingPriority_forOrientation(999.0, vertical);
        right.setHuggingPriority_forOrientation(999.0, vertical);

        let content = column(
            &[
                &columns,
                &title(ns_string!("Clients")),
                &clients_card,
                &title(ns_string!("Virtual displays")),
                &desks_card,
            ],
            8.0,
            mtm,
        );
        content.setCustomSpacing_afterView(20.0, &columns);
        content.setCustomSpacing_afterView(20.0, &clients_card);
        content.setEdgeInsets(insets(20.0));
        for (view, column, inset) in [
            (&columns as &NSView, &content as &NSView, 40.0),
            (&clients_card, &content, 40.0),
            (&list, &clients_card, 0.0),
            (&header, &list, 32.0),
            (&clients, &list, 32.0),
            (&desks_card, &content, 40.0),
            (&desk_list, &desks_card, 0.0),
            (&desks, &desk_list, 32.0),
            (&access, &left, 0.0),
            (&settings_card, &right, 0.0),
            (&permissions_card, &right, 0.0),
            (&screen_row, &permissions, 32.0),
            (&control_row, &permissions, 32.0),
            (&form, &settings, 32.0),
            (&footer, &settings, 32.0),
        ] {
            view.widthAnchor()
                .constraintEqualToAnchor_constant(&column.widthAnchor(), -inset)
                .setActive(true);
        }

        // The window can have each size. The content fills its width, and scrolls if it is high.
        let size = content.fittingSize();
        let screen_height =
            NSScreen::mainScreen(mtm).map_or(800.0, |s| s.visibleFrame().size.height);
        let shown = NSSize::new(size.width, size.height.min(screen_height - 40.0));
        let scroll = NSScrollView::new(mtm);
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        scroll.setDocumentView(Some(&content));
        content.setTranslatesAutoresizingMaskIntoConstraints(false);
        let visible = scroll.contentView();
        for (edge, of) in [
            (content.leadingAnchor(), visible.leadingAnchor()),
            (content.trailingAnchor(), visible.trailingAnchor()),
        ] {
            edge.constraintEqualToAnchor(&of).setActive(true);
        }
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
        window.setTitle(ns_string!("expose-desk Settings"));
        window.setContentView(Some(&scroll));
        window.setContentSize(shown);
        window.setContentMinSize(NSSize::new(size.width, 300.0));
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
        action("Settings…", sel!(openWindow:));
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
            invite_control,
            invite_multiple,
            invite_life,
            clients,
            desks,
            fields,
            show_server,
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

/// A rounded area behind a group of views.
fn card(content: &NSStackView, mtm: MainThreadMarker) -> Retained<NSBox> {
    content.setEdgeInsets(insets(16.0));
    let card = NSBox::new(mtm);
    card.setBoxType(NSBoxType::Custom);
    card.setTitlePosition(NSTitlePosition::NoTitle);
    card.setCornerRadius(10.0);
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

fn insets(all: f64) -> NSEdgeInsets {
    NSEdgeInsets {
        top: all,
        left: all,
        bottom: all,
        right: all,
    }
}

fn set_width(view: &NSView, width: f64) {
    view.widthAnchor()
        .constraintEqualToConstant(width)
        .setActive(true);
}

fn set_min_width(view: &NSView, width: f64) {
    view.widthAnchor()
        .constraintGreaterThanOrEqualToConstant(width)
        .setActive(true);
}

fn secondary(text: &NSString, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(text, mtm);
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label
}

/// Secondary text in one or more lines.
fn wrapping(width: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label.setPreferredMaxLayoutWidth(width);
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
