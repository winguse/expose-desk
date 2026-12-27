//! The windows on one display, for the app strip of the viewer.

use crate::{
    display,
    privacy::private_function,
    proto::{HostMsg, Window},
};
use objc2::{rc::autoreleasepool, AnyThread};
use objc2_app_kit::*;
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::*;
use objc2_core_graphics::*;
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize};
use std::{
    collections::HashSet,
    ffi::c_void,
    ptr::{null, null_mut, NonNull},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed},
        Arc,
    },
    thread,
    time::Duration,
};
use tokio::sync::mpsc;

const POLL: Duration = Duration::from_millis(500);
/// Pixels of each side of an icon.
const ICON: isize = 96;
/// Smaller ones are helpers of an app.
const MIN_SIZE: f64 = 50.0;

type Info = CFDictionary<CFString, CFType>;

/// What the viewer wants. The session changes it while the watcher runs.
#[derive(Default)]
pub struct Wanted {
    /// The display of the stream.
    pub display: AtomicU32,
    /// As in WatchWindows.
    pub mode: AtomicU8,
}

/// Until it is dropped: sends the list after each change, and tells the viewer if a window on a
/// different display becomes active.
pub struct Watcher(Arc<AtomicBool>);

impl Watcher {
    pub fn start(wanted: Arc<Wanted>, out: mpsc::Sender<HostMsg>) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || {
            let mut state = State::default();
            while !stopped.load(Relaxed) {
                let shown = wanted.display.load(Relaxed);
                let mode = wanted.mode.load(Relaxed);
                let messages = autoreleasepool(|_| state.update(all(), shown, mode));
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

fn window(info: &Info, displays: &[(u32, CGRect)]) -> Option<(u32, Window)> {
    // SAFETY: these are CoreGraphics constants.
    let (id, pid, layer, alpha, bounds, name) = unsafe {
        (
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowLayer,
            kCGWindowAlpha,
            kCGWindowBounds,
            kCGWindowName,
        )
    };
    let mut rect = CGRect::ZERO;
    let bounds = info.get(bounds)?;
    // SAFETY: `rect` is valid during the call.
    if !unsafe { CGRectMakeWithDictionaryRepresentation(bounds.downcast_ref(), &mut rect) } {
        return None;
    }
    let CGSize { width, height } = rect.size;
    if number(info, layer)? != 0.0
        || number(info, alpha)? == 0.0
        || width < MIN_SIZE
        || height < MIN_SIZE
    {
        return None;
    }
    let (x, y) = (rect.origin.x + width / 2.0, rect.origin.y + height / 2.0);
    let on = |r: &CGRect| {
        (r.origin.x..r.origin.x + r.size.width).contains(&x)
            && (r.origin.y..r.origin.y + r.size.height).contains(&y)
    };
    let &(display, _) = displays.iter().find(|(_, r)| on(r))?;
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
    // SAFETY: with null planes, the object owns its memory. The other values agree with each other.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), null_mut(), ICON, ICON, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0,
        )
    }?;
    // The current context belongs to this thread.
    NSGraphicsContext::setCurrentContext(Some(
        &*NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?,
    ));
    let size = NSSize::new(ICON as f64, ICON as f64);
    app.icon()?
        .drawInRect(NSRect::new(NSPoint::new(0.0, 0.0), size));
    NSGraphicsContext::setCurrentContext(None);
    // SAFETY: an empty dictionary has no wrong types.
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    Some(HostMsg::AppIcon {
        app: pid,
        name: app.localizedName()?.to_string(),
        png: png.to_vec(),
    })
}

/// Brings one window to the front, and returns its display. Can wait for the app.
pub fn activate(id: u32) -> Result<Option<u32>, String> {
    raise(id).ok_or("This window cannot come to the front")?;
    Ok(all().iter().find(|(_, w)| w.id == id).map(|(d, _)| *d))
}

fn raise(id: u32) -> Option<()> {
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
    let text = CFString::from_static_str;
    let yes = CFBoolean::new(true);
    // SAFETY: all objects live during the calls, and `windows` gets an array of elements that this
    // function must release.
    unsafe {
        let app = AXUIElement::new_application(pid);
        app.set_messaging_timeout(1.0);
        let mut windows: *const CFType = null();
        if app.copy_attribute_value(&text("AXWindows"), NonNull::from(&mut windows))
            != AXError::Success
        {
            return None;
        }
        let windows = CFRetained::from_raw(NonNull::new(windows.cast_mut())?);
        let windows = windows
            .downcast_ref::<CFArray>()?
            .cast_unchecked::<AXUIElement>();
        let window = windows.iter().find(|w| {
            let mut own = 0;
            get(w, &mut own) == AXError::Success && own == id
        })?;
        window.set_attribute_value(&text("AXMain"), yes);
        window.perform_action(&text("AXRaise"));
        // macOS lets a background app do this only through Accessibility.
        (app.set_attribute_value(&text("AXFrontmost"), yes) == AXError::Success).then_some(())
    }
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
