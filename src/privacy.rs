//! Privacy screen: covers the screens of the Mac and blocks its keyboard and mouse. The viewer can
//! still see and control the Mac. See "Privacy screen" in `spec/security.md`.
//!
//! It belongs to the process and not to a session, so it stays on after the viewer disconnects.

use crate::{display, power::Awake};
use dispatch2::DispatchQueue;
use objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::*;
use objc2_core_foundation::*;
use objc2_core_graphics::*;
use objc2_foundation::{ns_string, NSPoint, NSRect, NSSize};
use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::{c_char, c_int, c_void},
    ptr::{null_mut, NonNull},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

/// `input` puts this in its events, so that they are not blocked.
pub const MARK: i64 = 0x6578_706f_7365;
const ESCAPE: i64 = 53;
const HOLD: Duration = Duration::from_secs(5);
/// Seconds between looks at the Esc key, the displays and the lock state.
const POLL: f64 = 0.25;

static ON: AtomicBool = AtomicBool::new(false);
static EXITS: AtomicU32 = AtomicU32::new(0);

pub fn is_on() -> bool {
    ON.load(Relaxed)
}

/// Changes when a person at the Mac ends the privacy screen with Esc. Then the session must end.
pub fn exits() -> u32 {
    EXITS.load(Relaxed)
}

/// Can take a moment. The app must run its main loop.
pub fn set(on: bool) -> Result<(), String> {
    static CHANGE: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);
    let mut running = CHANGE.lock().unwrap();
    if on == is_on() {
        return Ok(());
    }
    ON.store(false, Relaxed);
    if let Some(old) = running.take() {
        let _ = old.join();
    }
    if !on {
        return Ok(());
    }
    // Without this, a person at the Mac could not get it back.
    let lock = lock_function().ok_or("This macOS version does not support the privacy screen")?;
    if is_locked() {
        return Err("The Mac is locked, so the privacy screen is not necessary".into());
    }
    let (started, result) = mpsc::channel();
    *running = Some(thread::spawn(move || run(lock, started)));
    result
        .recv()
        .unwrap_or(Err("The privacy screen did not start".into()))
}

struct Tap {
    port: OnceCell<CFRetained<CFMachPort>>,
    escape_since: Cell<Option<Instant>>,
}

/// Runs until `ON` is false or the Mac is locked.
fn run(lock: LockFunction, started: mpsc::Sender<Result<(), String>>) {
    let tap = Tap {
        port: OnceCell::new(),
        escape_since: Cell::new(None),
    };
    // SAFETY: `tap` lives longer than the port, and the callback runs only in the run loop of this
    // thread. The callback has the correct type.
    let port = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::HIDEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            CGEventMask::MAX,
            Some(on_event),
            (&raw const tap).cast_mut().cast(),
        )
    };
    let source = port
        .as_ref()
        .and_then(|p| CFMachPort::new_run_loop_source(None, Some(p), 0));
    let (Some(port), Some(source), Some(run_loop)) = (port, source, CFRunLoop::current()) else {
        let text = "macOS did not permit the privacy screen. Allow Accessibility for expose-desk";
        let _ = started.send(Err(text.into()));
        return;
    };
    let port = tap.port.get_or_init(|| port);
    // SAFETY: this is a CoreFoundation constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&source), mode);

    // The Mac must not lock itself, or the viewer could not use it again.
    let _awake = Awake::start();
    let mut screens = screens();
    cover(screens.clone());
    ON.store(true, Relaxed);
    let _ = started.send(Ok(()));
    while is_on() {
        CFRunLoop::run_in_mode(mode, POLL, false);
        let held = tap.escape_since.get().is_some_and(|t| t.elapsed() >= HOLD);
        if held {
            tap.escape_since.set(None);
            EXITS.fetch_add(1, Relaxed);
            // SAFETY: the function has no arguments. The cover stays until the Mac is locked.
            unsafe { lock() };
        }
        if is_locked() {
            break;
        }
        let now = self::screens();
        if now != screens {
            screens = now;
            cover(screens.clone());
        }
    }
    port.invalidate();
    cover(Vec::new());
    ON.store(false, Relaxed);
}

unsafe extern "C-unwind" fn on_event(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    tap: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `run` gives a pointer to its `Tap`, which is valid while the port is valid.
    let tap = unsafe { &*tap.cast::<Tap>() };
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        if let Some(port) = tap.port.get() {
            CGEvent::tap_enable(port, true);
        }
        return event.as_ptr();
    }
    // SAFETY: the event is valid during the callback.
    if is_blocked(kind, unsafe { event.as_ref() }, &tap.escape_since) {
        null_mut()
    } else {
        event.as_ptr()
    }
}

fn is_blocked(kind: CGEventType, event: &CGEvent, escape_since: &Cell<Option<Instant>>) -> bool {
    let field = |f| CGEvent::integer_value_field(Some(event), f);
    if field(CGEventField::EventSourceUserData) == MARK {
        return false;
    }
    let key = matches!(kind, CGEventType::KeyDown | CGEventType::KeyUp);
    if key && field(CGEventField::KeyboardEventKeycode) == ESCAPE {
        escape_since.set(if kind == CGEventType::KeyDown {
            // Key repeat sends more of these.
            escape_since.get().or_else(|| Some(Instant::now()))
        } else {
            None
        });
    }
    true
}

type LockFunction = unsafe extern "C" fn() -> c_int;

/// A private function that locks the Mac immediately.
fn lock_function() -> Option<LockFunction> {
    extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const RTLD_LAZY: c_int = 1;
    let path = c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
    // SAFETY: the function has no arguments and returns an int.
    unsafe {
        let library = NonNull::new(dlopen(path.as_ptr(), RTLD_LAZY))?;
        let f = dlsym(library.as_ptr(), c"SACLockScreenImmediate".as_ptr());
        Some(std::mem::transmute::<NonNull<c_void>, LockFunction>(
            NonNull::new(f)?,
        ))
    }
}

/// True also if a different user uses the Mac now.
fn is_locked() -> bool {
    let Some(session) = CGSessionCopyCurrentDictionary() else {
        return true;
    };
    // SAFETY: the keys are strings, and `downcast_ref` checks the values.
    let session = unsafe { session.cast_unchecked::<CFString, CFType>() };
    // Any value that is not "false" is true. If the lock were missed, the block of the mouse would
    // continue on the lock screen.
    let flag = |name| {
        let value = session.get(&CFString::from_static_str(name))?;
        Some(
            value
                .downcast_ref::<CFBoolean>()
                .is_none_or(|b| b.as_bool()),
        )
    };
    flag("CGSSessionScreenIsLocked") == Some(true) || flag("kCGSSessionOnConsoleKey") == Some(false)
}

/// Positions of the displays, for Cocoa: y goes up from the bottom of the main display.
fn screens() -> Vec<NSRect> {
    let height = CGDisplayBounds(CGMainDisplayID()).size.height;
    let to_cocoa = |r: CGRect| {
        let y = height - r.origin.y - r.size.height;
        NSRect::new(NSPoint::new(r.origin.x, y), r.size)
    };
    let ids = display::active().into_iter();
    ids.map(|id| to_cocoa(CGDisplayBounds(id))).collect()
}

/// Puts a black window on each screen, and removes the old ones. `media` does not capture them.
fn cover(screens: Vec<NSRect>) {
    thread_local! {
        static WINDOWS: RefCell<Vec<Retained<NSWindow>>> = const { RefCell::new(Vec::new()) };
    }
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("main queue");
        if !screens.is_empty() {
            // The viewer does not see the windows of this app now, so they must not get its clicks.
            for window in NSApplication::sharedApplication(mtm).windows() {
                if window.level() == NSNormalWindowLevel {
                    window.orderOut(None);
                }
            }
        }
        let new = screens.iter().map(|&r| black_window(r, mtm)).collect();
        for old in WINDOWS.replace(new) {
            old.orderOut(None);
        }
    });
}

fn black_window(frame: NSRect, mtm: MainThreadMarker) -> Retained<NSWindow> {
    // SAFETY: `setReleasedWhenClosed(false)` gives the ownership to `Retained`.
    let window = unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window
    };
    window.setLevel(CGShieldingWindowLevel() as isize);
    window.setBackgroundColor(Some(&NSColor::blackColor()));
    // The clicks of the viewer go to the windows below.
    window.setIgnoresMouseEvents(true);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    let text = ns_string!("This Mac is in remote use.\nHold Esc for 5 seconds to lock it.");
    let label = NSTextField::labelWithString(text, mtm);
    label.setTextColor(Some(&NSColor::grayColor()));
    label.setFont(Some(&NSFont::systemFontOfSize(20.0)));
    label.setAlignment(NSTextAlignment::Center);
    label.sizeToFit();
    let NSSize { width, height } = label.frame().size;
    label.setFrameOrigin(NSPoint::new(
        (frame.size.width - width) / 2.0,
        (frame.size.height - height) / 2.0,
    ));
    if let Some(content) = window.contentView() {
        content.addSubview(&label);
    }
    window.orderFrontRegardless();
    window
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Makes events, but does not post them.
    #[test]
    fn blocks_all_but_the_viewer_and_times_escape() {
        let escape = Cell::new(None);
        let key = |code, down| CGEvent::new_keyboard_event(None, code, down).unwrap();
        let blocked = |e: &CGEvent| is_blocked(CGEvent::r#type(Some(e)), e, &escape);

        assert!(blocked(&key(0, true)));
        assert_eq!(escape.get(), None);
        assert!(blocked(&key(53, true)));
        let since = escape.get();
        assert!(since.is_some());
        assert!(blocked(&key(53, true)), "key repeat");
        assert_eq!(escape.get(), since);
        assert!(blocked(&key(53, false)));
        assert_eq!(escape.get(), None);

        let from_viewer = key(53, true);
        CGEvent::set_integer_value_field(
            Some(&from_viewer),
            CGEventField::EventSourceUserData,
            MARK,
        );
        assert!(!blocked(&from_viewer));
        assert_eq!(
            escape.get(),
            None,
            "the viewer cannot lock the Mac with Esc"
        );
    }

    /// Finds the function, but does not call it.
    #[test]
    fn this_macos_can_lock() {
        assert!(lock_function().is_some());
        println!("locked now: {}", is_locked());
    }
}
