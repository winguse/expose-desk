//! The windows on one display, for the app strip of the viewer.

use crate::{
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
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        Arc, Mutex,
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

/// Sends the list after each change, until it is dropped.
pub struct Watcher(Arc<AtomicBool>);

impl Watcher {
    /// `sent`: the apps whose icon the viewer has.
    pub fn start(
        display: Arc<AtomicU32>,
        sent: Arc<Mutex<HashSet<i32>>>,
        out: mpsc::Sender<HostMsg>,
    ) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || {
            let mut last = None;
            while !stopped.load(Relaxed) {
                let messages = autoreleasepool(|_| {
                    let windows = list(display.load(Relaxed));
                    if last.as_ref() == Some(&windows) {
                        return Vec::new();
                    }
                    let mut sent = sent.lock().unwrap();
                    let new = windows.iter().filter(|w| sent.insert(w.app));
                    let mut messages: Vec<_> = new.filter_map(|w| icon(w.app)).collect();
                    messages.push(HostMsg::Windows(windows.clone()));
                    last = Some(windows);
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

/// The windows with their middle on the display, in an order that does not change with the focus.
fn list(display: u32) -> Vec<Window> {
    let area = CGDisplayBounds(display);
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    // From front to back.
    let mut windows: Vec<_> = info(options, 0)
        .iter()
        .filter_map(|w| window(w, area))
        .filter(|w| {
            NSRunningApplication::runningApplicationWithProcessIdentifier(w.app)
                .is_some_and(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        })
        .take(255)
        .collect();
    if let Some(first) = windows.first_mut() {
        first.front = true;
    }
    windows.sort_by_key(|w| (w.app, w.id));
    windows
}

fn window(info: &Info, area: CGRect) -> Option<Window> {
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
    let inside = |start: f64, len: f64, middle: f64| (start..start + len).contains(&middle);
    let shown = number(info, layer)? == 0.0
        && number(info, alpha)? > 0.0
        && rect.size.width >= MIN_SIZE
        && rect.size.height >= MIN_SIZE
        && inside(
            area.origin.x,
            area.size.width,
            rect.origin.x + rect.size.width / 2.0,
        )
        && inside(
            area.origin.y,
            area.size.height,
            rect.origin.y + rect.size.height / 2.0,
        );
    let title = info.get(name);
    let title = title.and_then(|t| t.downcast_ref::<CFString>().map(|t| t.to_string()));
    shown.then_some(Window {
        id: number(info, id)? as u32,
        app: number(info, pid)? as i32,
        front: false,
        title: title.unwrap_or_default(),
    })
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

/// Brings one window to the front. Can wait for the app.
pub fn activate(id: u32) -> Result<(), String> {
    raise(id).ok_or("This window cannot come to the front".into())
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
        let display = CGMainDisplayID();
        let windows = list(display);
        // A Mac without windows, for example for automatic builds, has nothing to check.
        let Some(first) = windows.first() else { return };
        assert_eq!(windows.iter().filter(|w| w.front).count(), 1);
        let Some(HostMsg::AppIcon { name, png, .. }) = icon(first.app) else {
            panic!("no icon");
        };
        assert!(!name.is_empty());
        assert!(png.starts_with(b"\x89PNG") && png.len() < 64 << 10);
        println!("{} windows, icon {} bytes", windows.len(), png.len());
    }

    /// Brings the second window of the main display to the front, then the first one again.
    #[test]
    #[ignore = "changes the real windows"]
    fn activates_a_window() {
        let front = || {
            let windows = list(CGMainDisplayID());
            windows.iter().find(|w| w.front).unwrap().id
        };
        let first = front();
        let windows = list(CGMainDisplayID());
        let second = windows.iter().find(|w| !w.front).unwrap().id;
        for id in [second, first] {
            activate(id).unwrap();
            thread::sleep(Duration::from_millis(500));
            assert_eq!(front(), id);
        }
    }
}
