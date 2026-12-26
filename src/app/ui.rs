//! Menu bar item and window. See "Window" in `spec/app.md`.

use super::engine::Snapshot;
use crate::config::{self, Kind, Values, KEYS};
use crate::control::{Call, Request};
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
    NSURL,
};
use qrcodegen::{QrCode, QrCodeEcc};
use std::cell::{Cell, OnceCell, RefCell};
use std::thread::JoinHandle;
use tokio::sync::mpsc::UnboundedSender;

const WIDTH: f64 = 320.0;

struct Ui {
    window: Retained<NSWindow>,
    content: Retained<NSStackView>,
    status: Retained<NSTextField>,
    disconnect: Retained<NSButton>,
    error: Retained<NSTextField>,
    qr: Retained<NSImageView>,
    link: Retained<NSTextField>,
    show: Retained<NSButton>,
    copy: Retained<NSButton>,
    /// Same order as `KEYS`. On/off settings are check boxes.
    fields: Vec<Field>,
    screen: Retained<NSTextField>,
    control: Retained<NSTextField>,
    item: Retained<NSStatusItem>,
    menu_status: Retained<NSMenuItem>,
    menu_disconnect: Retained<NSMenuItem>,
}

enum Field {
    Text(Retained<NSTextField>),
    Check(Retained<NSButton>),
}

struct Ivars {
    calls: UnboundedSender<Call>,
    network: RefCell<Option<JoinHandle<()>>>,
    ui: OnceCell<Ui>,
    snapshot: RefCell<Snapshot>,
    link_shown: Cell<bool>,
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
    let ivars = Ivars {
        calls,
        network: RefCell::new(Some(network)),
        ui: OnceCell::new(),
        snapshot: RefCell::default(),
        link_shown: Cell::new(false),
        background,
    };
    let this = Delegate::alloc(mtm).set_ivars(ivars);
    // SAFETY: this is the correct signature of `init`.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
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
            self.ivars().ui.set(ui).ok();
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
        }
    }

    // SAFETY: the method signature is correct.
    unsafe impl NSWindowDelegate for Delegate {
        /// The user can change the permissions while another app is active.
        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            self.refresh();
        }
    }

    // SAFETY: all actions have the signature of an AppKit action.
    impl Delegate {
        #[unsafe(method(openWindow:))]
        fn open_action(&self, _: Option<&AnyObject>) {
            self.open_window();
        }

        #[unsafe(method(disconnectViewer:))]
        fn disconnect_action(&self, _: Option<&AnyObject>) {
            self.send(Request::Disconnect);
        }

        #[unsafe(method(toggleLink:))]
        fn toggle_link_action(&self, _: Option<&AnyObject>) {
            let shown = &self.ivars().link_shown;
            shown.set(!shown.get());
            self.refresh();
        }

        #[unsafe(method(copyLink:))]
        fn copy_link_action(&self, _: Option<&AnyObject>) {
            if let Some(link) = &self.ivars().snapshot.borrow().link {
                let board = NSPasteboard::generalPasteboard();
                board.clearContents();
                // SAFETY: this is an AppKit constant.
                board.setString_forType(&NSString::from_str(link), unsafe {
                    NSPasteboardTypeString
                });
                // Clipboard managers and our own clipboard sync must not store the secret.
                board.setString_forType(
                    ns_string!(""),
                    ns_string!("org.nspasteboard.ConcealedType"),
                );
            }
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

impl Delegate {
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
        if old.saved != self.ivars().snapshot.borrow().saved {
            self.fill_fields();
        }
        self.refresh();
    }

    fn fill_fields(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let saved = &self.ivars().snapshot.borrow().saved;
        for (key, field) in KEYS.iter().zip(&ui.fields) {
            let value = saved.get(key.name).map_or("", String::as_str);
            match field {
                Field::Text(field) => field.setStringValue(&NSString::from_str(value)),
                Field::Check(button) => button.setState(if value == "off" {
                    NSControlStateValueOff
                } else {
                    NSControlStateValueOn
                }),
            }
        }
    }

    fn save(&self) {
        let ui = self.ivars().ui.get().expect("the button is in the window");
        let mut changes = Values::new();
        for (key, field) in KEYS.iter().zip(&ui.fields) {
            let (value, default) = match field {
                Field::Text(field) => (field.stringValue().to_string(), ""),
                Field::Check(b) if b.state() == NSControlStateValueOn => ("on".into(), "on"),
                Field::Check(_) => ("off".into(), "on"),
            };
            if let Err(e) = config::check(key.name, &value) {
                self.ivars().snapshot.borrow_mut().error = Some(e);
                return self.refresh();
            }
            let snapshot = self.ivars().snapshot.borrow();
            if value != snapshot.saved.get(key.name).map_or(default, |v| v) {
                changes.insert(key.name, value);
            }
        }
        self.send(Request::Set(changes));
    }

    /// Shows the snapshot and the permissions.
    fn refresh(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let snapshot = self.ivars().snapshot.borrow();
        let viewer = snapshot.viewer();
        let status = format!(
            "Tunnel: {}, {}",
            snapshot.tunnel(),
            if viewer {
                "viewer connected"
            } else {
                "no viewer"
            }
        );
        let status = NSString::from_str(&status);
        ui.status.setStringValue(&status);
        ui.disconnect.setEnabled(viewer);
        ui.menu_status.setTitle(&status);
        ui.menu_disconnect.setEnabled(viewer);
        if let Some(button) = ui.item.button(self.mtm()) {
            let symbol = if viewer {
                ns_string!("eye.fill")
            } else {
                ns_string!("display")
            };
            button.setImage(
                NSImage::imageWithSystemSymbolName_accessibilityDescription(symbol, Some(&status))
                    .as_deref(),
            );
        }

        let error = snapshot.error.as_deref();
        ui.error
            .setStringValue(&NSString::from_str(error.unwrap_or("")));
        ui.error.setHidden(error.is_none());

        let link = snapshot.link.as_deref();
        let shown = link.filter(|_| self.ivars().link_shown.get());
        ui.link.setStringValue(&NSString::from_str(match link {
            Some(_) => shown.unwrap_or("The link and QR code are hidden. They give full control."),
            None => "No link. The tunnel is stopped.",
        }));
        let image = shown.and_then(qr_image);
        ui.qr.setHidden(image.is_none());
        ui.qr.setImage(image.as_deref());
        ui.show.setTitle(if shown.is_some() {
            ns_string!("Hide")
        } else {
            ns_string!("Show")
        });
        ui.show.setEnabled(link.is_some());
        ui.copy.setEnabled(link.is_some());

        let permission = |label: &NSTextField, name: &str, allowed: bool| {
            let state = if allowed { "allowed" } else { "not allowed" };
            label.setStringValue(&NSString::from_str(&format!("{name}: {state}")));
        };
        permission(&ui.screen, "Screen Recording", super::can_record_screen());
        permission(&ui.control, "Accessibility", super::can_control());
        ui.window.setContentSize(ui.content.fittingSize());
    }

    fn button(&self, title: &NSString, action: Sel) -> Retained<NSButton> {
        // SAFETY: `Delegate` implements all actions that this file uses, and lives until exit.
        unsafe {
            NSButton::buttonWithTitle_target_action(title, Some(self), Some(action), self.mtm())
        }
    }

    fn build(&self) -> Ui {
        let mtm = self.mtm();
        let label = |text: &NSString| NSTextField::labelWithString(text, mtm);
        let title = |text: &NSString| {
            let title = label(text);
            title.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
            title
        };
        let wrapping = || {
            let text = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
            text.setPreferredMaxLayoutWidth(WIDTH + 100.0);
            text
        };
        let row =
            |views: &[&NSView]| NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm);

        let status = label(ns_string!(""));
        let disconnect = self.button(ns_string!("Disconnect"), sel!(disconnectViewer:));
        let error = wrapping();
        error.setTextColor(Some(&NSColor::systemRedColor()));
        let qr = NSImageView::new(mtm);
        let link = wrapping();
        let show = self.button(ns_string!("Show"), sel!(toggleLink:));
        let copy = self.button(ns_string!("Copy"), sel!(copyLink:));

        let form = NSGridView::gridViewWithNumberOfColumns_rows(2, 0, mtm);
        form.setRowAlignment(NSGridRowAlignment::FirstBaseline);
        let mut fields = Vec::new();
        for key in &KEYS {
            let name = NSString::from_str(key.label);
            if key.kind == Kind::OnOff {
                // SAFETY: there is no target and no action.
                let button =
                    unsafe { NSButton::checkboxWithTitle_target_action(&name, None, None, mtm) };
                button.setState(NSControlStateValueOn);
                form.addRowWithViews(&NSArray::from_slice(&[
                    &*label(ns_string!("")) as &NSView,
                    &button,
                ]));
                fields.push(Field::Check(button));
                continue;
            }
            let field = if key.kind == Kind::Secret {
                Retained::into_super(NSSecureTextField::new(mtm))
            } else {
                NSTextField::new(mtm)
            };
            field.setPlaceholderString(Some(&NSString::from_str(key.default)));
            field
                .widthAnchor()
                .constraintEqualToConstant(WIDTH)
                .setActive(true);
            form.addRowWithViews(&NSArray::from_slice(&[&*label(&name) as &NSView, &field]));
            fields.push(Field::Text(field));
        }
        let save = self.button(ns_string!("Save"), sel!(saveSettings:));

        let settings = ns_string!("Open System Settings");
        let screen = label(ns_string!(""));
        let control = label(ns_string!(""));
        let content = NSStackView::stackViewWithViews(
            &NSArray::from_slice(&[
                &*row(&[&status, &disconnect]) as &NSView,
                &error,
                &title(ns_string!("Link")),
                &qr,
                &link,
                &row(&[&show, &copy]),
                &title(ns_string!("Settings")),
                &form,
                &save,
                &title(ns_string!("Permissions")),
                &row(&[&screen, &self.button(settings, sel!(openScreenSettings:))]),
                &row(&[&control, &self.button(settings, sel!(openControlSettings:))]),
            ]),
            mtm,
        );
        content.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        content.setAlignment(NSLayoutAttribute::Leading);
        content.setSpacing(10.0);
        content.setEdgeInsets(NSEdgeInsets {
            top: 20.0,
            left: 20.0,
            bottom: 20.0,
            right: 20.0,
        });

        // SAFETY: the window is not released when it closes, see below.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, content.fittingSize()),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        // SAFETY: `Retained` owns the window.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("expose-desk"));
        window.setContentView(Some(&content));
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        window.center();

        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let menu_status = add_item(&menu, "", None, "", None);
        menu_status.setEnabled(false);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add_item(&menu, "Open", Some(sel!(openWindow:)), "", Some(self));
        let action = Some(sel!(disconnectViewer:));
        let menu_disconnect = add_item(&menu, "Disconnect", action, "", Some(self));
        add_item(&menu, "Quit", Some(sel!(terminate:)), "", None);
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setMenu(Some(&menu));
        NSApplication::sharedApplication(mtm).setMainMenu(Some(&main_menu(mtm)));

        Ui {
            window,
            content,
            status,
            disconnect,
            error,
            qr,
            link,
            show,
            copy,
            fields,
            screen,
            control,
            item,
            menu_status,
            menu_disconnect,
        }
    }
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
    const SCALE: f64 = 4.0;
    let qr = QrCode::encode_text(link, QrCodeEcc::Medium).ok()?;
    let modules = qr.size() + 2 * BORDER;
    let size = f64::from(modules) * SCALE;
    let draw = RcBlock::new(move |all: NSRect| {
        NSColor::whiteColor().setFill();
        NSBezierPath::fillRect(all);
        NSColor::blackColor().setFill();
        for y in 0..modules {
            for x in 0..modules {
                if qr.get_module(x - BORDER, y - BORDER) {
                    let origin = NSPoint::new(f64::from(x) * SCALE, f64::from(y) * SCALE);
                    NSBezierPath::fillRect(NSRect::new(origin, NSSize::new(SCALE, SCALE)));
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
