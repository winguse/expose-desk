//! The windows on one display, for the app strip of the viewer.

use crate::{
    cursor::{self, Cursor},
    display,
    privacy::{self, private_function},
    proto::{End, Half, HostMsg, Window},
};
use objc2::rc::autoreleasepool;
use objc2_app_kit::*;
use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::*;
use objc2_core_graphics::*;
use objc2_foundation::{NSString, NSURL};
use std::{
    collections::HashSet,
    ffi::c_void,
    path::Path,
    ptr::{null, NonNull},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
use tokio::sync::mpsc;

const POLL: Duration = Duration::from_millis(50);
/// The windows, in polls. The pointer changes more often.
const WINDOWS: usize = 10;
/// Pixels of each side of an icon.
const ICON: f64 = 96.0;
/// Smaller ones are helpers of an app.
const MIN_SIZE: f64 = 50.0;
const KEY_W: u16 = 0x0D;

type Info = CFDictionary<CFString, CFType>;

/// What the viewer wants. The session changes it while the watcher runs.
#[derive(Default)]
pub struct Wanted {
    /// The display of the stream.
    pub display: AtomicU32,
    /// As in WatchWindows.
    pub mode: AtomicU8,
}

/// Until it is dropped: sends the list after each change, tells the viewer if a window on a
/// different display becomes active, and sends the pointer while the privacy screen hides it.
pub struct Watcher(Arc<AtomicBool>);

impl Watcher {
    pub fn start(wanted: Arc<Wanted>, out: mpsc::Sender<HostMsg>) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || {
            let mut state = State::default();
            let mut cursor = Cursor::new();
            let mut bounds = CGRect::ZERO;
            for poll in 0.. {
                if stopped.load(Relaxed) {
                    return;
                }
                let shown = wanted.display.load(Relaxed);
                let mode = wanted.mode.load(Relaxed);
                let messages = autoreleasepool(|_| {
                    let mut messages = Vec::new();
                    if poll % WINDOWS == 0 {
                        let windows = all();
                        // Not while macOS changes the display.
                        let before = std::mem::replace(&mut bounds, CGDisplayBounds(shown));
                        if let Some((display, active)) = windows.first() {
                            if FILL.load(Relaxed) && *display == shown && before == bounds {
                                fill(active, shown, bounds);
                            }
                        }
                        messages = state.update(windows, shown, mode);
                    }
                    if privacy::is_on() {
                        messages.extend(cursor.update());
                    }
                    messages
                });
                for message in messages {
                    if out.blocking_send(message).is_err() {
                        return;
                    }
                }
                thread::sleep(POLL);
            }
        });
        Watcher(stop)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// What the viewer knows.
#[derive(Default)]
struct State {
    active: Option<u32>,
    list: Option<Vec<Window>>,
    /// The apps whose icon was sent.
    icons: HashSet<i32>,
}

impl State {
    /// `windows`: from front to back, each with its display.
    fn update(&mut self, windows: Vec<(u32, Window)>, shown: u32, mode: u8) -> Vec<HostMsg> {
        let mut messages = Vec::new();
        if let Some((display, window)) = windows.first() {
            let before = self.active.replace(window.id);
            // Not at the start, and not if only the viewer changed the display.
            if before.is_some_and(|id| id != window.id) && *display != shown {
                messages.push(HostMsg::ActiveDisplay { display: *display });
            }
        }
        if mode == 0 {
            // The viewer clears its list, so send all again.
            self.list = None;
            self.icons.clear();
            return messages;
        }
        let list = windows
            .into_iter()
            .filter(|(d, _)| mode == 2 || *d == shown);
        let mut list: Vec<_> = list.map(|(_, window)| window).take(255).collect();
        if let Some(first) = list.first_mut() {
            first.front = true;
        }
        // An order that does not change with the focus.
        list.sort_by_key(|w| (w.app, w.id));
        if self.list.as_ref() != Some(&list) {
            let new = list.iter().filter(|w| self.icons.insert(w.app));
            messages.extend(new.filter_map(|w| icon(w.app)));
            messages.push(HostMsg::Windows(list.clone()));
            self.list = Some(list);
        }
        messages
    }
}

fn info(option: CGWindowListOption, id: u32) -> Vec<CFRetained<Info>> {
    let Some(list) = CGWindowListCopyWindowInfo(option, id) else {
        return Vec::new();
    };
    // SAFETY: the function returns an array of dictionaries with string keys.
    let list = unsafe { list.cast_unchecked::<Info>() };
    list.iter().collect()
}

fn number(info: &Info, key: &CFString) -> Option<f64> {
    info.get(key)?.downcast_ref::<CFNumber>()?.as_f64()
}

/// The windows of all displays, from front to back. A window belongs to the display with its middle.
fn all() -> Vec<(u32, Window)> {
    let displays: Vec<_> = display::active()
        .into_iter()
        .map(|id| (id, CGDisplayBounds(id)))
        .collect();
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    info(options, 0)
        .iter()
        .filter_map(|w| window(w, &displays))
        .filter(|(_, w)| {
            NSRunningApplication::runningApplicationWithProcessIdentifier(w.app)
                .is_some_and(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        })
        .collect()
}

fn frame(info: &Info) -> Option<CGRect> {
    let mut rect = CGRect::ZERO;
    // SAFETY: this is a CoreGraphics constant, and `rect` is valid during the call.
    unsafe {
        let bounds = info.get(kCGWindowBounds)?;
        CGRectMakeWithDictionaryRepresentation(bounds.downcast_ref(), &mut rect).then_some(rect)
    }
}

/// True if the middle of `window` is in `area`.
fn has_middle(area: &CGRect, window: &CGRect) -> bool {
    let (x, y) = (
        window.origin.x + window.size.width / 2.0,
        window.origin.y + window.size.height / 2.0,
    );
    (area.origin.x..area.origin.x + area.size.width).contains(&x)
        && (area.origin.y..area.origin.y + area.size.height).contains(&y)
}

fn window(info: &Info, displays: &[(u32, CGRect)]) -> Option<(u32, Window)> {
    // SAFETY: these are CoreGraphics constants.
    let (id, pid, layer, alpha, name) = unsafe {
        (
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowLayer,
            kCGWindowAlpha,
            kCGWindowName,
        )
    };
    let rect = frame(info)?;
    let CGSize { width, height } = rect.size;
    if number(info, layer)? != 0.0
        || number(info, alpha)? == 0.0
        || width < MIN_SIZE
        || height < MIN_SIZE
    {
        return None;
    }
    let &(display, _) = displays.iter().find(|(_, r)| has_middle(r, &rect))?;
    let title = info.get(name);
    let title = title.and_then(|t| t.downcast_ref::<CFString>().map(|t| t.to_string()));
    let window = Window {
        id: number(info, id)? as u32,
        app: number(info, pid)? as i32,
        front: false,
        title: title.unwrap_or_default(),
    };
    Some((display, window))
}

fn icon(pid: i32) -> Option<HostMsg> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    Some(HostMsg::AppIcon {
        app: pid,
        name: app.localizedName()?.to_string(),
        png: cursor::png(&*app.icon()?, ICON, ICON)?,
    })
}

/// Opens the list of all apps: Apps since macOS 26, Launchpad before.
pub fn show_apps() {
    autoreleasepool(|_| {
        let paths = ["Apps", "Launchpad"].map(|app| format!("/System/Applications/{app}.app"));
        if let Some(path) = paths.iter().find(|path| Path::new(path).exists()) {
            let url = NSURL::fileURLWithPath(&NSString::from_str(path));
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    });
}

/// Brings one window to the front, and returns its display. Can wait for the app.
pub fn activate(id: u32) -> Result<Option<u32>, String> {
    raise(id).ok_or("This window cannot come to the front")?;
    Ok(all().iter().find(|(_, w)| w.id == id).map(|(d, _)| *d))
}

fn raise(id: u32) -> Option<()> {
    let (app, window) = element(id)?;
    let yes = CFBoolean::new(true);
    // SAFETY: the values have the types of the attributes.
    unsafe {
        window.set_attribute_value(&text("AXMain"), yes);
        window.perform_action(&text("AXRaise"));
        // macOS lets a background app do this only through Accessibility.
        (app.set_attribute_value(&text("AXFrontmost"), yes) == AXError::Success).then_some(())
    }
}

fn text(name: &'static str) -> CFRetained<CFString> {
    CFString::from_static_str(name)
}

fn attribute(element: &AXUIElement, name: &'static str) -> Option<CFRetained<CFType>> {
    let mut value: *const CFType = null();
    // SAFETY: `value` is valid during the call, and this function owns the result.
    unsafe {
        let result = element.copy_attribute_value(&text(name), NonNull::from(&mut value));
        if result != AXError::Success {
            return None;
        }
        Some(CFRetained::from_raw(NonNull::new(value.cast_mut())?))
    }
}

/// The Accessibility elements of the app and of the window.
fn element(id: u32) -> Option<(CFRetained<AXUIElement>, CFRetained<AXUIElement>)> {
    type GetWindow = unsafe extern "C" fn(&AXUIElement, *mut u32) -> AXError;
    let get = private_function(
        c"/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices",
        c"_AXUIElementGetWindow",
    )?;
    // SAFETY: the type is that of the function.
    let get = unsafe { std::mem::transmute::<NonNull<c_void>, GetWindow>(get) };

    let found = info(CGWindowListOption::OptionIncludingWindow, id);
    // SAFETY: this is a CoreGraphics constant.
    let pid = number(found.first()?, unsafe { kCGWindowOwnerPID })? as i32;
    // SAFETY: all objects live during the calls, and `AXWindows` is an array of elements.
    unsafe {
        let app = AXUIElement::new_application(pid);
        app.set_messaging_timeout(1.0);
        let windows = attribute(&app, "AXWindows")?;
        let windows = windows
            .downcast_ref::<CFArray>()?
            .cast_unchecked::<AXUIElement>();
        let window = windows.iter().find(|w| {
            let mut own = 0;
            get(w, &mut own) == AXError::Success && own == id
        })?;
        Some((app, window))
    }
}

// ── Fill the display with the active window ──────────────────────────────────

/// A window that was made as large as its display.
struct Filled {
    id: u32,
    app: i32,
    /// The display at that time. After a change of it, the window must fill it again.
    bounds: CGRect,
    /// The part of the display for windows.
    area: CGRect,
    /// The frame before that. `None` if the window cannot fill the display.
    old: Option<CGRect>,
}

static FILL: AtomicBool = AtomicBool::new(false);
static FILLED: Mutex<Vec<Filled>> = Mutex::new(Vec::new());
/// The time that macOS needs to move the windows after a change of the displays.
const SETTLE: Duration = Duration::from_millis(500);
/// Terminals use full lines only, so they can be smaller than the display.
const NEAR: f64 = 40.0;

/// Sets if the active window fills the shown display. Fast. After `false`, call `restore`.
pub fn want_fill(on: bool) {
    FILL.store(on, Relaxed);
}

/// Can wait for the app and for the main thread.
fn fill(active: &Window, display: u32, bounds: CGRect) {
    let done = |f: &Filled| f.id == active.id && f.bounds == bounds;
    // The Accessibility functions run in this thread for the own process, but AppKit cannot.
    if active.app == std::process::id() as i32 || FILLED.lock().unwrap().iter().any(done) {
        return;
    }
    // Before the lock, because the main thread also uses it.
    let Some(area) = display::window_area(display, bounds) else {
        return;
    };
    let mut filled = FILLED.lock().unwrap();
    if !FILL.load(Relaxed) {
        return;
    }
    let Some(now) = info(CGWindowListOption::OptionIncludingWindow, active.id)
        .first()
        .and_then(|w| frame(w))
    else {
        return;
    };
    // `place` can move it while this function waits for the lock.
    if !has_middle(&bounds, &now) {
        return;
    }
    let Some((app, window)) = element(active.id) else {
        return; // An app that starts does not answer immediately.
    };
    let position = filled.iter().position(|f| f.id == active.id);
    let before = position.and_then(|i| filled[i].old);
    // Each tab of a window is a window, and a new tab is already large.
    let tab = |f: &&Filled| f.app == active.app && f.old.is_some() && near(&f.area, &now);
    let old = before
        .or_else(|| filled.iter().find(tab)?.old)
        .unwrap_or(now);
    let can = can_fill(&window);
    if can {
        set_frame(&app, &window, area);
    }
    let new = Filled {
        id: active.id,
        app: active.app,
        bounds,
        area,
        old: (can || before.is_some()).then_some(old),
    };
    match position {
        Some(i) => filled[i] = new,
        None => filled.push(new),
    }
}

fn near(a: &CGRect, b: &CGRect) -> bool {
    [
        a.origin.x - b.origin.x,
        a.origin.y - b.origin.y,
        a.size.width - b.size.width,
        a.size.height - b.size.height,
    ]
    .iter()
    .all(|d| d.abs() < NEAR)
}

fn is_true(element: &AXUIElement, name: &'static str) -> bool {
    let value = attribute(element, name);
    value.is_some_and(|v| v.downcast_ref::<CFBoolean>().is_some_and(|v| v.as_bool()))
}

/// True in macOS full screen.
fn is_full(window: &AXUIElement) -> bool {
    is_true(window, "AXFullScreen")
}

/// Not for dialogs, windows with a fixed size and windows in macOS full screen.
fn can_fill(window: &AXUIElement) -> bool {
    let kind = attribute(window, "AXSubrole");
    let kind = kind.and_then(|k| k.downcast_ref::<CFString>().map(|k| k.to_string()));
    let mut settable = 0;
    // SAFETY: `settable` is valid during the call.
    unsafe { window.is_attribute_settable(&text("AXSize"), NonNull::from(&mut settable)) };
    kind.as_deref() == Some("AXStandardWindow") && !is_full(window) && settable != 0
}

fn size(window: &AXUIElement) -> Option<CGSize> {
    let value = attribute(window, "AXSize")?;
    let mut size = CGSize::ZERO;
    // SAFETY: `size` is valid during the call and has the given type.
    let done = unsafe {
        let to = NonNull::from(&mut size).cast();
        value
            .downcast_ref::<AXValue>()?
            .value(AXValueType::CGSize, to)
    };
    done.then_some(size)
}

fn set_frame(app: &AXUIElement, window: &AXUIElement, rect: CGRect) {
    // With this, for example in Chrome, macOS animates each change, and the next change stops it.
    const ANIMATES: &str = "AXEnhancedUserInterface";
    let animates = is_true(app, ANIMATES);
    let (mut origin, mut size) = (rect.origin, rect.size);
    // SAFETY: the pointers are valid during the calls and have the given types.
    unsafe {
        let origin = AXValue::new(AXValueType::CGPoint, NonNull::from(&mut origin).cast());
        let size = AXValue::new(AXValueType::CGSize, NonNull::from(&mut size).cast());
        let (Some(origin), Some(size)) = (origin, size) else {
            return;
        };
        if animates {
            app.set_attribute_value(&text(ANIMATES), CFBoolean::new(false));
        }
        // macOS limits the size by the position, and the position by the size.
        window.set_attribute_value(&text("AXSize"), &size);
        window.set_attribute_value(&text("AXPosition"), &origin);
        window.set_attribute_value(&text("AXSize"), &size);
        if animates {
            app.set_attribute_value(&text(ANIMATES), CFBoolean::new(true));
        }
    }
}

/// Moves a window to `display` (0 = keep its display), or to one half of it, and brings it to the
/// front. Returns the display. Can wait for the app and for the main thread.
pub fn place(id: u32, display: u32, half: Option<Half>) -> Result<Option<u32>, String> {
    let (from, _) = find(id)?;
    let to = if display == 0 { from } else { display };
    let area = |id| {
        display::window_area(id, CGDisplayBounds(id)).ok_or("This display is not available now")
    };
    // Before the lock, as in `fill`.
    let (source, target) = (area(from)?, area(to)?);
    {
        let mut filled = FILLED.lock().unwrap();
        let (app, window) = element(id).ok_or("The app of this window does not answer")?;
        if is_full(&window) {
            return Err("This window is in full screen on the Mac".into());
        }
        // `restore` must not move it back.
        let position = filled.iter().position(|f| f.id == id);
        let old = position.and_then(|i| filled.remove(i).old);
        let rect = match half {
            Some(half) => half_of(target, half),
            None => {
                let now = info(CGWindowListOption::OptionIncludingWindow, id);
                let now = now.first().and_then(|w| frame(w));
                let mut rect = old.or(now).ok_or("This window is not visible now")?;
                rect.origin.x += target.origin.x - source.origin.x;
                rect.origin.y += target.origin.y - source.origin.y;
                inside(rect, target)
            }
        };
        set_frame(&app, &window, rect);
        // Some windows have a fixed or a minimum size. They must stay on the display.
        if let Some(size) = size(&window).filter(|size| *size != rect.size) {
            set_frame(
                &app,
                &window,
                inside(CGRect::new(rect.origin, size), target),
            );
        }
    }
    raise(id).ok_or("This window cannot come to the front")?;
    Ok(Some(to))
}

/// The display and the app of a visible window. Not for the own windows, as in `fill`.
fn find(id: u32) -> Result<(u32, i32), String> {
    let all = all();
    let found = all.iter().find(|(_, w)| w.id == id);
    let (display, window) = found.ok_or("This window is not visible now")?;
    if window.app == std::process::id() as i32 {
        return Err("This is not possible for the window of expose-desk".into());
    }
    Ok((*display, window.app))
}

/// Closes a window, or hides or quits its app. Returns the display if the app can show a question
/// there. Can wait for the app.
pub fn end(id: u32, end: End) -> Result<Option<u32>, String> {
    let (display, pid) = find(id)?;
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .ok_or("The app is not open now")?;
    if end == End::Hide {
        app.hide();
        return Ok(None);
    }
    raise(id).ok_or("This window cannot come to the front")?;
    if end == End::Quit {
        app.terminate();
        return Ok(Some(display));
    }
    // The key closes the window that is in front.
    let in_front = || all().first().is_some_and(|(_, w)| w.id == id);
    if !(0..20).any(|_| {
        in_front() || {
            thread::sleep(POLL);
            false
        }
    }) {
        return Err("This window cannot come to the front".into());
    }
    for down in [true, false] {
        let event = CGEvent::new_keyboard_event(None, KEY_W, down);
        CGEvent::set_flags(event.as_deref(), CGEventFlags::MaskCommand);
        // Only to this app, so that it can never close a window of a different one.
        CGEvent::post_to_pid(pid, event.as_deref());
    }
    Ok(Some(display))
}

fn half_of(area: CGRect, half: Half) -> CGRect {
    let CGRect {
        mut origin,
        mut size,
    } = area;
    match half {
        Half::Left | Half::Right => size.width /= 2.0,
        Half::Top | Half::Bottom => size.height /= 2.0,
    }
    match half {
        Half::Right => origin.x += size.width,
        Half::Bottom => origin.y += size.height,
        Half::Left | Half::Top => {}
    }
    CGRect::new(origin, size)
}

/// Gives the windows their old frames after `want_fill(false)`. Can take some seconds.
pub fn restore() {
    // The old frames are for the displays without "Fit screen", so its change must be complete.
    let _ = display::apply_fit();
    thread::sleep(SETTLE);
    if !FILL.load(Relaxed) {
        put_back(display::is_fitted());
    }
}

/// `limit`: the display is smaller than before, so the windows must stay in it.
pub fn put_back(limit: bool) {
    let mut filled = FILLED.lock().unwrap();
    // The first tab has the correct frame, so it is the last one here.
    for f in filled.drain(..).rev() {
        let (Some(old), Some((app, window))) = (f.old, element(f.id)) else {
            continue;
        };
        set_frame(&app, &window, if limit { inside(old, f.area) } else { old });
    }
}

/// Moves `rect` into `area`, and makes it smaller if necessary.
fn inside(rect: CGRect, area: CGRect) -> CGRect {
    let fit = |at: f64, len: f64, start: f64, space: f64| {
        let len = len.min(space);
        (at.clamp(start, start + space - len), len)
    };
    let (x, w) = fit(
        rect.origin.x,
        rect.size.width,
        area.origin.x,
        area.size.width,
    );
    let (y, h) = fit(
        rect.origin.y,
        rect.size.height,
        area.origin.y,
        area.size.height,
    );
    CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_windows_and_icons() {
        // A Mac without windows, for example for automatic builds, has nothing to check.
        let windows = all();
        let Some((_, first)) = windows.first() else {
            return;
        };
        let Some(HostMsg::AppIcon { name, png, .. }) = icon(first.app) else {
            panic!("no icon");
        };
        assert!(!name.is_empty());
        assert!(png.starts_with(b"\x89PNG") && png.len() < 64 << 10);
        println!("{} windows, icon {} bytes", windows.len(), png.len());
    }

    #[test]
    fn follows_the_active_window_and_lists_by_mode() {
        // Process numbers that do not exist, so there are no icons.
        let window = |display, id| {
            let title = String::new();
            let (app, front) = (-(id as i32), false);
            (
                display,
                Window {
                    id,
                    app,
                    front,
                    title,
                },
            )
        };
        let (a, b, c) = (window(1, 30), window(2, 20), window(1, 10));
        let follow = |display| vec![HostMsg::ActiveDisplay { display }];
        let ids = |messages: Vec<HostMsg>| match messages.as_slice() {
            [HostMsg::Windows(list)] => list.iter().map(|w| (w.id, w.front)).collect(),
            other => panic!("{other:?}"),
        };
        let mut state = State::default();
        // The start does not change the display, and the viewer can look at a different one.
        assert_eq!(state.update(vec![b.clone(), a.clone()], 1, 0), []);
        assert_eq!(state.update(vec![b.clone(), a.clone()], 1, 0), []);
        assert_eq!(state.update(vec![a.clone(), b.clone()], 1, 0), []);
        assert_eq!(state.update(vec![b.clone(), a.clone()], 1, 0), follow(2));
        assert_eq!(state.update(vec![b.clone(), a.clone()], 2, 0), []);
        assert_eq!(state.update(vec![], 2, 0), []);

        let windows = || vec![b.clone(), a.clone(), c.clone()];
        let list: Vec<(u32, bool)> = ids(state.update(windows(), 1, 1));
        assert_eq!(list, [(30, true), (10, false)]);
        assert_eq!(state.update(windows(), 1, 1), []);
        let list: Vec<(u32, bool)> = ids(state.update(windows(), 1, 2));
        assert_eq!(list, [(30, false), (20, true), (10, false)]);
    }

    #[test]
    fn keeps_a_window_inside_a_smaller_display() {
        let rect = |x, y, w, h| CGRect::new(CGPoint::new(x, y), CGSize::new(w, h));
        let area = rect(100.0, 30.0, 640.0, 1200.0);
        let old = rect(900.0, 200.0, 1400.0, 800.0);
        assert_eq!(inside(old, area), rect(100.0, 200.0, 640.0, 800.0));
        assert!(near(&rect(100.0, 30.0, 633.0, 1190.0), &area) && !near(&old, &area));
    }

    #[test]
    fn halves_of_a_display() {
        let rect = |x, y, w, h| CGRect::new(CGPoint::new(x, y), CGSize::new(w, h));
        let area = rect(100.0, 30.0, 640.0, 1200.0);
        assert_eq!(half_of(area, Half::Left), rect(100.0, 30.0, 320.0, 1200.0));
        assert_eq!(half_of(area, Half::Right), rect(420.0, 30.0, 320.0, 1200.0));
        assert_eq!(half_of(area, Half::Top), rect(100.0, 30.0, 640.0, 600.0));
        assert_eq!(
            half_of(area, Half::Bottom),
            rect(100.0, 630.0, 640.0, 600.0)
        );
    }

    /// Brings a window to the front, on a different display if there is one, then the first again.
    #[test]
    #[ignore = "changes the real windows"]
    fn activates_a_window() {
        let windows = all();
        let first = &windows[0];
        let other = windows.iter().find(|w| w.0 != first.0);
        let other = other.unwrap_or(&windows[1]);
        for (display, window) in [other, first] {
            assert_eq!(activate(window.id), Ok(Some(*display)));
            thread::sleep(Duration::from_millis(500));
            let now = all();
            assert_eq!((now[0].0, now[0].1.id), (*display, window.id));
        }
        println!("displays {} and {}", other.0, first.0);
    }
}
