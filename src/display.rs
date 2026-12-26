//! Display list and virtual displays.

use crate::proto::Display;
use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
use objc2::{
    msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, NSObject, Sel},
    sel,
};
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType, CGSize};
use objc2_core_graphics::*;
use objc2_foundation::{NSArray, NSString};
use std::{
    ffi::{c_char, c_void, CStr},
    ptr::NonNull,
    sync::{Mutex, MutexGuard},
    thread::sleep,
    time::Duration,
};

struct Virtual {
    id: u32,
    serial: u32,
    /// The display disappears when this is released.
    _display: Retained<AnyObject>,
}

// SAFETY: the object is only kept and released, and release is safe on any thread.
unsafe impl Send for Virtual {}

static VIRTUAL: Mutex<Vec<Virtual>> = Mutex::new(Vec::new());

fn virtuals() -> MutexGuard<'static, Vec<Virtual>> {
    VIRTUAL.lock().unwrap()
}

pub fn list() -> Vec<Display> {
    let mut ids = [0; 32];
    let mut count = 0;
    // SAFETY: `ids` has the given size.
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    ids[..count as usize]
        .iter()
        .filter_map(|&id| {
            let (w, h) = pixel_size(id)?;
            Some(Display {
                id,
                w,
                h,
                main: CGDisplayIsMain(id),
                is_virtual: virtuals().iter().any(|v| v.id == id),
                name: name(id),
            })
        })
        .collect()
}

/// The size in pixels, after rotation. `None` if the display is not available.
pub(crate) fn pixel_size(id: u32) -> Option<(u16, u16)> {
    let mode = CGDisplayCopyDisplayMode(id)?;
    let scale = CGDisplayMode::pixel_width(Some(&mode)) as f64
        / CGDisplayMode::width(Some(&mode)).max(1) as f64;
    let size = CGDisplayBounds(id).size;
    let pixels = |v: f64| (v * scale).round() as u16;
    (size.width > 0.0).then(|| (pixels(size.width), pixels(size.height)))
}

/// `NSScreen` has better names, but it needs the main thread.
fn name(id: u32) -> String {
    if CGDisplayIsBuiltin(id) {
        return "Built-in Display".into();
    }
    product_name(id).unwrap_or_else(|| format!("Display {id}"))
}

/// Reads the name through a private CoreDisplay function, if this macOS has it.
fn product_name(id: u32) -> Option<String> {
    type Info = unsafe extern "C" fn(u32) -> Option<NonNull<CFDictionary<CFString, CFType>>>;
    extern "C" {
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    // SAFETY: CoreGraphics loads CoreDisplay. The function takes a display id and returns an owned dictionary.
    let info = unsafe {
        let f = dlsym(
            RTLD_DEFAULT,
            c"CoreDisplay_DisplayCreateInfoDictionary".as_ptr(),
        );
        let f = std::mem::transmute::<NonNull<c_void>, Info>(NonNull::new(f)?);
        CFRetained::from_raw(f(id)?)
    };
    let names = info
        .get(&CFString::from_static_str("DisplayProductName"))?
        .downcast::<CFDictionary>()
        .ok()?;
    // SAFETY: this dictionary goes from language to name.
    let names = unsafe { names.cast_unchecked::<CFString, CFString>() };
    names
        .get(&CFString::from_static_str("en_US"))
        .or_else(|| names.to_vecs().1.into_iter().next())
        .map(|n| n.to_string())
}

/// The private classes, if each one exists and has the methods that we call.
struct Classes {
    descriptor: &'static AnyClass,
    mode: &'static AnyClass,
    settings: &'static AnyClass,
    display: &'static AnyClass,
}

impl Classes {
    fn find() -> Result<Classes, String> {
        let class = |name: &CStr, methods: &[Sel]| {
            AnyClass::get(name)
                .filter(|c| methods.iter().all(|m| c.instance_method(*m).is_some()))
                .ok_or("This macOS version does not support virtual displays")
        };
        Ok(Classes {
            descriptor: class(
                c"CGVirtualDisplayDescriptor",
                &[
                    sel!(setName:),
                    sel!(setVendorID:),
                    sel!(setProductID:),
                    sel!(setSerialNum:),
                    sel!(setMaxPixelsWide:),
                    sel!(setMaxPixelsHigh:),
                    sel!(setSizeInMillimeters:),
                    sel!(setDispatchQueue:),
                ],
            )?,
            mode: class(
                c"CGVirtualDisplayMode",
                &[sel!(initWithWidth:height:refreshRate:)],
            )?,
            settings: class(
                c"CGVirtualDisplaySettings",
                &[sel!(setHiDPI:), sel!(setModes:)],
            )?,
            display: class(
                c"CGVirtualDisplay",
                &[
                    sel!(initWithDescriptor:),
                    sel!(applySettings:),
                    sel!(displayID),
                ],
            )?,
        })
    }

    /// Makes the descriptor and the settings. This does not create a display.
    fn prepare(
        &self,
        serial: u32,
        w: u16,
        h: u16,
        fps: u8,
        hidpi: bool,
    ) -> (Retained<NSObject>, Retained<NSObject>) {
        let (w, h) = (u32::from(w), u32::from(h));
        let scale = 1 + u32::from(hidpi);
        // About 110 points for each inch, as on a normal Mac display.
        let mm = |points: u32| f64::from(points) * 25.4 / 110.0;
        // SAFETY: `find` checked the methods, and the argument types are those of the methods.
        unsafe {
            let descriptor: Retained<NSObject> = msg_send![self.descriptor, new];
            let name = NSString::from_str(&format!("expose-desk {serial}"));
            let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
                DispatchQoS::Utility,
            ));
            let _: () = msg_send![&descriptor, setName: &*name];
            let _: () = msg_send![&descriptor, setVendorID: 0x4544u32];
            let _: () = msg_send![&descriptor, setProductID: 1u32];
            let _: () = msg_send![&descriptor, setSerialNum: serial];
            let _: () = msg_send![&descriptor, setMaxPixelsWide: w * scale];
            let _: () = msg_send![&descriptor, setMaxPixelsHigh: h * scale];
            let _: () = msg_send![&descriptor, setSizeInMillimeters: CGSize::new(mm(w), mm(h))];
            let _: () = msg_send![&descriptor, setDispatchQueue: &*queue];

            let mode: Allocated<NSObject> = msg_send![self.mode, alloc];
            let mode: Retained<NSObject> = msg_send![
                mode, initWithWidth: w, height: h, refreshRate: f64::from(fps.clamp(1, 120))
            ];
            let settings: Retained<NSObject> = msg_send![self.settings, new];
            let _: () = msg_send![&settings, setHiDPI: u32::from(hidpi)];
            let _: () = msg_send![&settings, setModes: &*NSArray::from_retained_slice(&[mode])];
            (descriptor, settings)
        }
    }
}

/// Returns the display id. The display exists until `remove` or process exit.
/// `w` and `h` are points. With `hidpi`, the display has 2 x 2 pixels for each point.
/// Waits up to 1 s until macOS shows the display, so that `list` then contains it.
pub fn add_virtual(w: u16, h: u16, fps: u8, hidpi: bool) -> Result<u32, String> {
    let classes = Classes::find()?;
    let mut all = virtuals();
    // macOS remembers the arrangement of each serial number, so use the lowest free one.
    let serial = (1..)
        .find(|n| all.iter().all(|v| v.serial != *n))
        .unwrap_or(1);
    let (descriptor, settings) = classes.prepare(serial, w, h, fps, hidpi);
    // SAFETY: as in `prepare`.
    let (display, id) = unsafe {
        let display: Allocated<AnyObject> = msg_send![classes.display, alloc];
        let display: Option<Retained<AnyObject>> =
            msg_send![display, initWithDescriptor: &*descriptor];
        let display = display.ok_or("macOS did not create the virtual display")?;
        let applied: bool = msg_send![&display, applySettings: &*settings];
        if !applied {
            return Err("macOS did not accept the size of the virtual display".into());
        }
        let id: u32 = msg_send![&display, displayID];
        (display, id)
    };
    all.push(Virtual {
        id,
        serial,
        _display: display,
    });
    // `list` and `remove_virtual` must not wait for the loop below.
    drop(all);
    for _ in 0..50 {
        if CGDisplayIsActive(id) {
            break;
        }
        sleep(Duration::from_millis(20));
    }
    Ok(id)
}

pub fn remove_virtual(id: u32) {
    virtuals().retain(|v| v.id != id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_displays() {
        let list = list();
        println!("{list:?}");
        // A Mac without a screen has no displays.
        if !list.is_empty() {
            assert_eq!(list.iter().filter(|d| d.main).count(), 1);
            assert!(list
                .iter()
                .all(|d| d.w > 0 && d.h > 0 && !d.name.is_empty()));
        }
    }

    /// Finds the classes and makes the settings, but does not create a display.
    #[test]
    fn virtual_display_classes_work() {
        let (descriptor, settings) = Classes::find().unwrap().prepare(1, 1512, 982, 120, true);
        unsafe {
            let wide: u32 = msg_send![&descriptor, maxPixelsWide];
            let hidpi: u32 = msg_send![&settings, hiDPI];
            let modes: Retained<NSArray<NSObject>> = msg_send![&settings, modes];
            let mode = modes.objectAtIndex(0);
            let width: u32 = msg_send![&mode, width];
            let rate: f64 = msg_send![&mode, refreshRate];
            assert_eq!((wide, hidpi, width, rate), (3024, 1, 1512, 120.0));
        }
    }

    /// This can move the windows of the user. Run it only on a test Mac.
    #[test]
    #[ignore = "adds a display to the desktop"]
    fn adds_and_removes_a_virtual_display() {
        let id = add_virtual(1280, 800, 60, true).unwrap();
        let shown = list().into_iter().find(|d| d.id == id);
        remove_virtual(id);
        let shown = shown.expect("in the list");
        assert!(shown.is_virtual);
        assert_eq!((shown.w, shown.h), (2560, 1600));
    }
}
