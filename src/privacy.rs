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
use objc2_foundation::{NSPoint, NSRect, NSString};
use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::{c_char, c_int, c_void, CStr},
    ptr::{null_mut, NonNull},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// `input` puts this in its events, so that they are not blocked.
pub const MARK: i64 = 0x6578_706f_7365;
const ESCAPE: i64 = 53;
const HOLD: Duration = Duration::from_secs(3);
/// Seconds between looks at the Esc key, the displays and the lock state.
const POLL: f64 = 0.25;
/// How long the text stays after a person touches the Mac, and how long it stays in one place.
const SHOW: Duration = Duration::from_secs(10);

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
    /// The last event from a person at the Mac.
    touched: Cell<Instant>,
}

/// Runs until `ON` is false or the Mac is locked.
fn run(lock: LockFunction, started: mpsc::Sender<Result<(), String>>) {
    let tap = Tap {
        port: OnceCell::new(),
        escape_since: Cell::new(None),
        touched: Cell::new(Instant::now()),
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
    let mut pointer = Pointer::new();
    let mut backlight = Backlight::new();
    let mut screens = screens();
    cover(screens.clone());
    ON.store(true, Relaxed);
    let _ = started.send(Ok(()));
    let mut shown = None;
    while is_on() {
        CFRunLoop::run_in_mode(mode, POLL, false);
        pointer.hide();
        let left = tap.escape_since.get().map(|t| seconds_left(t.elapsed()));
        let text = (tap.touched.get().elapsed() < SHOW).then(|| (message(left), place()));
        if text.is_some() {
            backlight.restore();
        }
        if shown.as_ref() != Some(&text) {
            let dark = text.is_none();
            if dark {
                backlight.off();
            }
            // Not on this thread, because the events of the viewer must not wait for it.
            display::want_dark(dark);
            thread::spawn(display::apply_dark);
            show(text.clone());
            shown = Some(text);
        }
        if left == Some(0) {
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
            shown = None;
        }
    }
    port.invalidate();
    drop(pointer);
    display::want_dark(false);
    display::apply_dark();
    backlight.restore();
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
        tap.touched.set(Instant::now());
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

/// Rounds up, so that 0 means that the hold is complete.
fn seconds_left(held: Duration) -> u64 {
    HOLD.saturating_sub(held).as_millis().div_ceil(1000) as u64
}

type LockFunction = unsafe extern "C" fn() -> c_int;

/// A function of a private framework, if this macOS has it.
pub(crate) fn private_function(library: &CStr, name: &CStr) -> Option<NonNull<c_void>> {
    extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const RTLD_LAZY: c_int = 1;
    // SAFETY: the strings end with a zero, and `dlsym` gets a valid library.
    unsafe {
        let library = NonNull::new(dlopen(library.as_ptr(), RTLD_LAZY))?;
        NonNull::new(dlsym(library.as_ptr(), name.as_ptr()))
    }
}

/// Locks the Mac immediately.
fn lock_function() -> Option<LockFunction> {
    let f = private_function(
        c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login",
        c"SACLockScreenImmediate",
    )?;
    // SAFETY: the function has no arguments and returns an int.
    Some(unsafe { std::mem::transmute::<NonNull<c_void>, LockFunction>(f) })
}

/// Hides the pointer, which is above all windows, also above the cover. macOS then does not capture
/// it, so the viewer draws its own.
struct Pointer {
    hidden: u32,
}

impl Pointer {
    fn new() -> Pointer {
        // Without this property, only the active app can hide the pointer.
        let library = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
        let connection = private_function(library, c"SLSMainConnectionID");
        let set = private_function(library, c"SLSSetConnectionProperty");
        if let Some((connection, set)) = connection.zip(set) {
            // SAFETY: the types are those of the functions, and the objects live during the call.
            unsafe {
                let connection = std::mem::transmute::<
                    NonNull<c_void>,
                    unsafe extern "C" fn() -> c_int,
                >(connection)();
                std::mem::transmute::<
                    NonNull<c_void>,
                    unsafe extern "C" fn(c_int, c_int, &CFString, &CFBoolean) -> c_int,
                >(set)(
                    connection,
                    connection,
                    &CFString::from_static_str("SetsCursorInBackground"),
                    CFBoolean::new(true),
                );
            }
        }
        let mut pointer = Pointer { hidden: 0 };
        pointer.hide();
        pointer
    }

    /// Does it again if macOS shows the pointer, for example after a change of the displays.
    #[allow(deprecated)] // there is no other function to know it
    fn hide(&mut self) {
        if CGCursorIsVisible() && CGDisplayHideCursor(CGMainDisplayID()) == CGError::Success {
            self.hidden += 1;
        }
    }
}

impl Drop for Pointer {
    /// macOS counts the calls.
    fn drop(&mut self) {
        for _ in 0..self.hidden {
            CGDisplayShowCursor(CGMainDisplayID());
        }
    }
}

type GetBrightness = unsafe extern "C" fn(u32, *mut f32) -> c_int;
type SetBrightness = unsafe extern "C" fn(u32, f32) -> c_int;

/// The brightness of the built-in display and of Apple displays. macOS cannot control the others.
struct Backlight {
    functions: Option<(GetBrightness, SetBrightness)>,
    /// The displays that are off, and their brightness before that.
    dark: Vec<(u32, f32)>,
}

impl Backlight {
    fn new() -> Backlight {
        let library =
            c"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices";
        let get = private_function(library, c"DisplayServicesGetBrightness");
        let set = private_function(library, c"DisplayServicesSetBrightness");
        // SAFETY: the types are those of the functions.
        let functions = get.zip(set).map(|(get, set)| unsafe {
            (
                std::mem::transmute::<NonNull<c_void>, GetBrightness>(get),
                std::mem::transmute::<NonNull<c_void>, SetBrightness>(set),
            )
        });
        Backlight {
            functions,
            dark: Vec::new(),
        }
    }

    fn off(&mut self) {
        let Some((_, set)) = self.functions else {
            return;
        };
        for (id, brightness) in self.read() {
            // A display that is dark already keeps its first saved value.
            // SAFETY: the function accepts each id.
            if brightness > 0.0 && unsafe { set(id, 0.0) } == 0 {
                self.dark.retain(|d| d.0 != id);
                self.dark.push((id, brightness));
            }
        }
    }

    fn restore(&mut self) {
        let Some((_, set)) = self.functions else {
            return;
        };
        self.dark.retain(|&(id, brightness)| {
            let online = CGDisplayIsOnline(id);
            if online {
                // SAFETY: the function accepts each id.
                unsafe { set(id, brightness) };
            }
            // `display` can still be turning it on.
            !online
        });
    }

    /// Also reads displays that mirror another one.
    fn read(&self) -> Vec<(u32, f32)> {
        let Some((get, _)) = self.functions else {
            return Vec::new();
        };
        let brightness = |id| {
            let mut value = 0.0;
            // SAFETY: `value` is valid during the call.
            (unsafe { get(id, &mut value) } == 0).then_some((id, value))
        };
        display::online()
            .into_iter()
            .filter_map(brightness)
            .collect()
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

thread_local! {
    /// The windows of the cover, with their text. Only the main thread uses them.
    static COVER: RefCell<Vec<(Retained<NSWindow>, Retained<NSTextField>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Shows the text at a place, or hides it.
fn show(text: Option<(String, (f64, f64))>) {
    DispatchQueue::main().exec_async(move || {
        COVER.with_borrow(|cover| {
            for (window, label) in cover {
                label.setHidden(text.is_none());
                let Some((text, (x, y))) = &text else {
                    continue;
                };
                label.setStringValue(&NSString::from_str(text));
                label.sizeToFit();
                let (all, own) = (window.frame().size, label.frame().size);
                label.setFrameOrigin(NSPoint::new(
                    (all.width - own.width) * x,
                    (all.height - own.height) * y,
                ));
            }
        });
    });
}

/// Where the text is now, from 0 to 1 on each axis. It changes, because a text that is always in
/// one place can damage a screen.
fn place() -> (f64, f64) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let step = (now.unwrap_or_default().as_secs() / SHOW.as_secs()) as f64;
    // These factors give steps that cover the full screen.
    ((step * 0.7549).fract(), (step * 0.5698).fract())
}

/// `left`: seconds that a person must still hold Esc. `None`: Esc is not down.
fn message(left: Option<u64>) -> String {
    let line = match left {
        None => format!("Hold Esc for {} seconds to lock it.", HOLD.as_secs()),
        Some(0) => "Locking…".into(),
        Some(n) => format!("Keep holding Esc: {n}"),
    };
    format!("This Mac is in remote use.\n{line}")
}

/// Puts a black window on each screen, and removes the old ones. `media` does not capture them.
fn cover(screens: Vec<NSRect>) {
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
        for (old, _) in COVER.replace(new) {
            old.orderOut(None);
        }
    });
}

fn black_window(
    frame: NSRect,
    mtm: MainThreadMarker,
) -> (Retained<NSWindow>, Retained<NSTextField>) {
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
    let label = NSTextField::labelWithString(&NSString::new(), mtm);
    label.setTextColor(Some(&NSColor::grayColor()));
    label.setFont(Some(&NSFont::systemFontOfSize(20.0)));
    label.setAlignment(NSTextAlignment::Center);
    if let Some(content) = window.contentView() {
        content.addSubview(&label);
    }
    window.orderFrontRegardless();
    (window, label)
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

    #[test]
    fn counts_down() {
        let at = |ms| seconds_left(Duration::from_millis(ms));
        assert_eq!(
            [at(0), at(1), at(2000), at(2999), at(3000), at(9000)],
            [3, 3, 1, 1, 0, 0]
        );
    }

    #[test]
    fn text_place_is_on_the_screen() {
        let (x, y) = place();
        assert!((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y));
    }

    /// Sets the brightness that the displays have already.
    #[test]
    fn restores_the_brightness() {
        let mut backlight = Backlight::new();
        assert!(backlight.functions.is_some());
        let before = backlight.read();
        backlight.dark = before.clone();
        backlight.restore();
        assert!(backlight.dark.is_empty());
        for ((_, new), (_, old)) in backlight.read().iter().zip(&before) {
            assert!((new - old).abs() < 0.02, "{new} {old}");
        }
    }

    /// Hides the real pointer for a moment, and moves it by one point.
    #[test]
    #[ignore = "changes the real pointer"]
    #[allow(deprecated)]
    fn hides_the_pointer_while_it_moves() {
        let sleep = || thread::sleep(Duration::from_millis(200));
        assert!(CGCursorIsVisible());
        let mut pointer = Pointer::new();
        let at = CGEvent::location(CGEvent::new(None).as_deref());
        for x in [at.x + 1.0, at.x] {
            sleep();
            let to = CGPoint { x, y: at.y };
            let (kind, button) = (CGEventType::MouseMoved, CGMouseButton::Left);
            let event = CGEvent::new_mouse_event(None, kind, to, button);
            CGEvent::post(CGEventTapLocation::HIDEventTap, event.as_deref());
            sleep();
            assert!(!CGCursorIsVisible());
            pointer.hide();
        }
        println!("calls: {}", pointer.hidden);
        drop(pointer);
        sleep();
        assert!(CGCursorIsVisible());
    }

    /// Finds the function, but does not call it.
    #[test]
    fn this_macos_can_lock() {
        assert!(lock_function().is_some());
        println!("locked now: {}", is_locked());
    }
}
