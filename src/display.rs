//! Display list and virtual displays.

use crate::{access::Desk, monitor, privacy::private_function, proto::Display, windows};
use dispatch2::{run_on_main, DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
use objc2::{
    available, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, NSObject, Sel},
    sel,
};
use objc2_app_kit::NSScreen;
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize};
use objc2_core_graphics::*;
use objc2_foundation::{ns_string, NSArray, NSNumber, NSPoint, NSString};
use std::{
    ffi::{c_char, c_void, CStr},
    ptr::NonNull,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        Mutex, MutexGuard,
    },
    thread::sleep,
    time::Duration,
};

struct Virtual {
    id: u32,
    serial: u32,
    /// The display disappears when this is released.
    _display: Retained<AnyObject>,
    /// `None`: it goes when the session ends.
    desk: Option<Desk>,
}

// SAFETY: the object is only kept and released, and release is safe on any thread.
unsafe impl Send for Virtual {}

static VIRTUAL: Mutex<Vec<Virtual>> = Mutex::new(Vec::new());

fn virtuals() -> MutexGuard<'static, Vec<Virtual>> {
    VIRTUAL.lock().unwrap()
}

/// The displays that show their own content. A display that mirrors another one is not in the list.
pub(crate) fn active() -> Vec<u32> {
    let mut ids = [0; 32];
    let mut count = 0;
    // SAFETY: `ids` has the given size.
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    ids[..count as usize]
        .iter()
        .copied()
        .filter(|&id| CGDisplayMirrorsDisplay(id) == 0)
        .collect()
}

/// Also has the displays that mirror another one.
pub(crate) fn online() -> Vec<u32> {
    let mut ids = [0; 32];
    let mut count = 0;
    // SAFETY: `ids` has the given size.
    unsafe { CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    ids[..count as usize].to_vec()
}

pub fn list() -> Vec<Display> {
    let fit = FIT_ID.load(Relaxed);
    active()
        .into_iter()
        .filter_map(|id| {
            let (w, h) = pixel_size(id)?;
            let desk = virtuals()
                .iter()
                .find(|v| v.id == id)
                .and_then(|v| v.desk.as_ref().map(Desk::name));
            Some(Display {
                id,
                w,
                h,
                main: CGDisplayIsMain(id),
                is_virtual: id == fit || virtuals().iter().any(|v| v.id == id),
                fit: id == fit,
                // The name of the display that it replaces.
                name: desk.unwrap_or_else(|| {
                    name(if id == fit {
                        FIT_SOURCE.load(Relaxed)
                    } else {
                        id
                    })
                }),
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

/// True if the display can show HDR and macOS can capture it. Waits for the main thread.
pub(crate) fn is_hdr(id: u32) -> bool {
    available!(macos = 15.0)
        && run_on_main(|mtm| {
            NSScreen::screens(mtm).iter().any(|s| {
                is_screen(&s, id)
                    && s.maximumPotentialExtendedDynamicRangeColorComponentValue() > 1.0
            })
        })
}

fn is_screen(screen: &NSScreen, id: u32) -> bool {
    let number = screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"));
    number
        .and_then(|n| n.downcast::<NSNumber>().ok())
        .is_some_and(|n| n.as_u32() == id)
}

/// The part of the display without the menu bar and the Dock, in the coordinates of `bounds`.
/// `None` if AppKit does not have the size of `bounds` yet. Waits for the main thread.
pub(crate) fn window_area(id: u32, bounds: CGRect) -> Option<CGRect> {
    run_on_main(|mtm| {
        let screen = NSScreen::screens(mtm).iter().find(|s| is_screen(s, id))?;
        let (all, free) = (screen.frame(), screen.visibleFrame());
        // AppKit counts from the bottom.
        let x = bounds.origin.x + free.origin.x - all.origin.x;
        let top = all.origin.y + all.size.height - free.origin.y - free.size.height;
        let origin = CGPoint::new(x, bounds.origin.y + top);
        (all.size == bounds.size).then_some(CGRect::new(origin, free.size))
    })
}

/// True while "Fit screen" is on.
pub(crate) fn is_fitted() -> bool {
    FIT_ID.load(Relaxed) != 0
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
        max: (u32, u32),
        w: u16,
        h: u16,
        fps: u8,
        hidpi: bool,
    ) -> (Retained<NSObject>, Retained<NSObject>) {
        let (w, h) = (u32::from(w), u32::from(h));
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
            let _: () = msg_send![&descriptor, setMaxPixelsWide: max.0];
            let _: () = msg_send![&descriptor, setMaxPixelsHigh: max.1];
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

    fn create(&self, descriptor: &NSObject) -> Result<(Retained<AnyObject>, u32), String> {
        // SAFETY: as in `prepare`.
        unsafe {
            let display: Allocated<AnyObject> = msg_send![self.display, alloc];
            let display: Option<Retained<AnyObject>> =
                msg_send![display, initWithDescriptor: descriptor];
            let display = display.ok_or("macOS did not create the virtual display")?;
            let id: u32 = msg_send![&display, displayID];
            Ok((display, id))
        }
    }
}

fn apply(display: &AnyObject, settings: &NSObject) -> Result<(), String> {
    // SAFETY: `find` checked the method, and `display` is a CGVirtualDisplay.
    let applied: bool = unsafe { msg_send![display, applySettings: settings] };
    applied
        .then_some(())
        .ok_or("macOS did not accept the size of the virtual display".into())
}

/// Waits until `done`, at most `ms`.
fn wait(ms: u64, done: impl Fn() -> bool) -> bool {
    for _ in 0..ms / 20 {
        if done() {
            return true;
        }
        sleep(Duration::from_millis(20));
    }
    done()
}

/// Returns the display id. The display exists until `remove` or process exit.
/// `w` and `h` are points. With `hidpi`, the display has 2 x 2 pixels for each point.
/// Waits up to 1 s until macOS shows the display, so that `list` then contains it.
pub fn add_virtual(w: u16, h: u16, fps: u8, hidpi: bool) -> Result<u32, String> {
    let mut all = virtuals();
    // The displays that stay count from 1, so these count from 100.
    let serial = (100..)
        .find(|n| all.iter().all(|v| v.serial != *n))
        .unwrap_or(100);
    let id = create(&mut all, serial, (w, h, fps), hidpi)?;
    // `list` and `remove_virtual` must not wait for the loop below.
    drop(all);
    wait(1000, || CGDisplayIsActive(id));
    Ok(id)
}

fn create(
    all: &mut Vec<Virtual>,
    serial: u32,
    (w, h, fps): (u16, u16, u8),
    hidpi: bool,
) -> Result<u32, String> {
    let classes = Classes::find()?;
    // Large, so that `sync` can give it any size later.
    let max = (FIT_MAX_PIXELS, FIT_MAX_PIXELS);
    let (descriptor, settings) = classes.prepare(serial, max, w, h, fps, hidpi);
    let (display, id) = classes.create(&descriptor)?;
    apply(&display, &settings)?;
    all.push(Virtual {
        id,
        serial,
        _display: display,
        desk: None,
    });
    Ok(id)
}

pub fn remove_virtual(id: u32) {
    virtuals().retain(|v| v.id != id);
}

/// Moves virtual displays. macOS closes gaps and removes overlaps by itself.
pub fn arrange(list: &[(u32, i32, i32)]) -> Result<(), String> {
    // Not at the same time as `apply_fit`.
    let _fit = FIT.lock().unwrap();
    // SAFETY: `configure` gives a valid configuration.
    configure(|config| unsafe {
        for &(id, x, y) in list {
            if virtuals().iter().any(|v| v.id == id) {
                CGConfigureDisplayOrigin(config, id, x, y);
            }
        }
        CGError::Success
    })
}

/// The top left corner from that of the main display, and the size, in points.
pub fn bounds(id: u32) -> (f64, f64, f64, f64) {
    let CGRect { origin, size } = CGDisplayBounds(id);
    (origin.x, origin.y, size.width, size.height)
}

/// Moves a display other than the main one, as System Settings does. Returns where macOS put it.
pub fn place(id: u32, x: i32, y: i32) -> Result<(i32, i32), String> {
    if CGDisplayIsMain(id) || !active().contains(&id) {
        return Err("This display cannot move".into());
    }
    // Not at the same time as `apply_fit`.
    let _fit = FIT.lock().unwrap();
    // SAFETY: `configure` gives a valid configuration.
    configure(|config| unsafe { CGConfigureDisplayOrigin(config, id, x, y) })?;
    let origin = CGDisplayBounds(id).origin;
    Ok((origin.x as i32, origin.y as i32))
}

/// Makes the displays that stay as `desks` says. Returns the ones that macOS did not make.
/// `desks` is read after the call before this one ended.
pub fn sync(desks: impl Fn() -> Vec<Desk>) -> Vec<(u32, String)> {
    static SYNC: Mutex<()> = Mutex::new(());
    let _sync = SYNC.lock().unwrap();
    let desks = desks();
    virtuals().retain(|v| {
        v.desk
            .as_ref()
            .is_none_or(|old| desks.iter().any(|d| d.serial == old.serial))
    });
    let mut failed = Vec::new();
    for desk in desks {
        let mut all = virtuals();
        let old = all.iter_mut().find(|v| v.serial == desk.serial);
        let (id, moved) = match old {
            Some(v) => {
                let old = v.desk.replace(desk.clone());
                let shape = |d: &Desk| (d.w, d.h, d.hidpi);
                // A new display in its place would take the mode of the others away from this process.
                if old.as_ref().is_some_and(|d| shape(d) != shape(&desk)) {
                    if let Err(text) = resize(v, &desk) {
                        failed.push((desk.serial, text));
                        continue;
                    }
                }
                let moved = old.is_some_and(|d| (d.side, d.at) != (desk.side, desk.at));
                (v.id, moved)
            }
            None => match create(
                &mut all,
                desk.serial,
                (desk.w, desk.h, desk.fps),
                desk.hidpi,
            ) {
                Ok(id) => {
                    all.iter_mut()
                        .filter(|v| v.id == id)
                        .for_each(|v| v.desk = Some(desk.clone()));
                    (id, true)
                }
                Err(text) => {
                    failed.push((desk.serial, text));
                    continue;
                }
            },
        };
        drop(all);
        if moved {
            wait(1000, || CGDisplayIsActive(id));
            let main = CGDisplayBounds(CGMainDisplayID()).size;
            let (x, y) = desk.at.unwrap_or(match desk.side {
                1 => (-i32::from(desk.w), 0),
                2 => (0, -i32::from(desk.h)),
                3 => (0, main.height as i32),
                _ => (main.width as i32, 0),
            });
            if let Err(text) = arrange(&[(id, x, y)]) {
                eprintln!("The display {} did not move: {text}", desk.serial);
            }
        }
    }
    failed
}

/// Gives an existing display a new size.
fn resize(v: &Virtual, desk: &Desk) -> Result<(), String> {
    let max = (FIT_MAX_PIXELS, FIT_MAX_PIXELS);
    let (_, settings) =
        Classes::find()?.prepare(desk.serial, max, desk.w, desk.h, desk.fps, desk.hidpi);
    apply(&v._display, &settings)
}

/// The display id of the display that stays with this serial number.
pub fn desk_id(serial: u32) -> Option<u32> {
    let all = virtuals();
    all.iter()
        .find(|v| v.desk.is_some() && v.serial == serial)
        .map(|v| v.id)
}

/// The serial number, if the display is one that stays.
pub fn desk_of(id: u32) -> Option<u32> {
    let all = virtuals();
    all.iter()
        .find(|v| v.desk.is_some() && v.id == id)
        .map(|v| v.serial)
}

// ── Fit the viewer's screen ──────────────────────────────────────────────────

/// Not used by `add_virtual`, which counts from 1.
const FIT_SERIAL: u32 = 1000;
const FIT_MAX_PIXELS: u32 = 8192;

/// The size in points and the frame rate.
type FitSize = (u16, u16, u8);
/// The display to fit, and if all other displays must show the same.
type FitTarget = (u32, bool);

struct Fit {
    display: Retained<AnyObject>,
    id: u32,
    size: FitSize,
    /// All displays mirror it, not only one.
    all: bool,
    /// The displays that mirror it, so that it shows their windows, with the mode of each before that.
    /// Mirroring can change the mode. The first one gives the name and the position.
    sources: Vec<(u32, Option<CFRetained<CGDisplayMode>>)>,
    /// All displays and their positions before that.
    positions: Vec<(u32, i32, i32)>,
    /// The sources that `update_dark` turned off.
    off: Vec<u32>,
}

// SAFETY: as for `Virtual`. `FIT` permits only one thread at a time.
unsafe impl Send for Fit {}

static FIT: Mutex<Option<Fit>> = Mutex::new(None);
/// 0 if there is none. `list` must not wait for `FIT`.
static FIT_ID: AtomicU32 = AtomicU32::new(0);
static FIT_SOURCE: AtomicU32 = AtomicU32::new(0);
static FIT_WANTED: Mutex<Option<(FitTarget, FitSize)>> = Mutex::new(None);

/// Counts the calls of `want_fit`.
static FIT_CALLS: AtomicU32 = AtomicU32::new(0);

/// Removes the virtual displays that do not stay and restores the windows after `delay`, if nobody calls `want_fit` before that. Does not wait.
pub fn release(delay: Duration) {
    let calls = FIT_CALLS.load(Relaxed);
    // Not a tokio task, because the runtime can be stopping.
    std::thread::spawn(move || {
        sleep(delay);
        if FIT_CALLS.load(Relaxed) == calls {
            want_fit(None);
            let _ = apply_fit();
            virtuals().retain(|v| v.desk.is_some());
            windows::want_fill(false);
            windows::restore();
        }
    });
}

/// Sets what the next `apply_fit` does: the target and the size. Fast.
pub fn want_fit(wanted: Option<(FitTarget, FitSize)>) {
    FIT_CALLS.fetch_add(1, Relaxed);
    *FIT_WANTED.lock().unwrap() = wanted.map(|(target, (w, h, fps))| {
        let limit = |v: u16| v.clamp(320, 4096) & !1;
        (target, (limit(w), limit(h), fps))
    });
}

/// Makes, resizes or removes the display. Can take some seconds. It always uses the newest
/// `want_fit`, so calls from different threads give the same result in any order.
pub fn apply_fit() -> Result<(), String> {
    let mut fit = FIT.lock().unwrap();
    let wanted = *FIT_WANTED.lock().unwrap();
    let result = match wanted {
        Some((target, size)) => fit_to(&mut fit, target, size),
        None => Ok(()),
    };
    if wanted.is_none() || result.is_err() {
        restore(&mut fit);
    }
    update_dark(&mut fit);
    result
}

fn fit_to(fit: &mut Option<Fit>, (source, all): FitTarget, size: FitSize) -> Result<(), String> {
    // The old sources are not in this list, because they are mirrors now.
    let displays = active();
    let moves = |f: &Fit| all != f.all || source != f.id && displays.contains(&source);
    if fit.as_ref().is_some_and(moves) {
        restore(fit);
    }
    if fit.as_ref().is_some_and(|f| f.size == size) {
        return Ok(());
    }
    let (w, h, fps) = size;
    let classes = Classes::find()?;
    let max = (FIT_MAX_PIXELS, FIT_MAX_PIXELS);
    let (descriptor, settings) = classes.prepare(FIT_SERIAL, max, w, h, fps, true);
    if fit.is_none() {
        let displays = active();
        let source = if displays.contains(&source) {
            source
        } else {
            CGMainDisplayID()
        };
        let mut sources = vec![source];
        if all {
            sources.extend(displays.iter().filter(|&&id| id != source));
        }
        let sources = sources.into_iter();
        let sources = sources
            .map(|id| (id, CGDisplayCopyDisplayMode(id)))
            .collect();
        let positions = displays.into_iter().map(|id| {
            let NSPoint { x, y } = CGDisplayBounds(id).origin;
            (id, x as i32, y as i32)
        });
        let positions = positions.collect();
        let (display, id) = classes.create(&descriptor)?;
        *fit = Some(Fit {
            display,
            id,
            size: (0, 0, 0),
            all,
            sources,
            positions,
            off: Vec::new(),
        });
    }
    let fit = fit.as_mut().unwrap();
    apply(&fit.display, &settings)?;
    if !wait(3000, || pixel_size(fit.id) == Some((w * 2, h * 2))) {
        return Err("macOS did not show the display for this screen size".into());
    }
    // Before the mirroring, so that `list` always has one of the two.
    FIT_SOURCE.store(fit.sources[0].0, Relaxed);
    FIT_ID.store(fit.id, Relaxed);
    mirror(fit)?;
    fit.size = size;
    Ok(())
}

/// Puts the fitted display in the place of its first source. Displays that are not a source keep their content.
fn mirror(fit: &Fit) -> Result<(), String> {
    // SAFETY: `configure` gives a valid configuration.
    configure(|config| unsafe {
        for &(id, _) in &fit.sources {
            if !CGDisplayIsOnline(id) {
                continue;
            }
            let result = CGConfigureDisplayMirrorOfDisplay(config, id, fit.id);
            if result != CGError::Success {
                return result;
            }
        }
        if fit.all {
            CGConfigureDisplayOrigin(config, fit.id, 0, 0);
        } else if let Some(&(_, x, y)) = fit.positions.iter().find(|p| p.0 == fit.sources[0].0) {
            CGConfigureDisplayOrigin(config, fit.id, x, y);
        }
        CGError::Success
    })
}

/// Removes the display, and puts the others back as they were.
fn restore(fit: &mut Option<Fit>) {
    let Some(mut fit) = fit.take() else { return };
    FIT_ID.store(0, Relaxed);
    turn_on(&mut fit);
    let Fit {
        display,
        id,
        sources,
        positions,
        off,
        ..
    } = fit;
    // An error is not a problem here, because the check below finds it.
    // SAFETY: `configure` gives a valid configuration.
    let _ = configure(|config| unsafe {
        for (source, mode) in &sources {
            CGConfigureDisplayMirrorOfDisplay(config, *source, 0);
            CGConfigureDisplayWithDisplayMode(config, *source, mode.as_deref(), None);
        }
        CGError::Success
    });
    drop(display);
    // While it is there, its place is not free.
    wait(1000, || !CGDisplayIsOnline(id));
    // SAFETY: as above.
    let _ = configure(|config| unsafe {
        for &(id, x, y) in &positions {
            // A display that is not connected now must not stop the restore.
            CGConfigureDisplayOrigin(config, id, x, y);
        }
        CGError::Success
    });
    let is_back = |&(id, x, y): &(u32, i32, i32)| {
        let at = CGDisplayBounds(id).origin;
        !CGDisplayIsOnline(id)
            || CGDisplayMirrorsDisplay(id) == 0 && (at.x as i32, at.y as i32) == (x, y)
    };
    if !wait(2000, || positions.iter().all(is_back)) || !off.is_empty() {
        // Uses the arrangement that macOS saved.
        CGRestorePermanentDisplayConfiguration();
    }
}

/// macOS puts the displays back when this process ends.
fn configure(change: impl FnOnce(CGDisplayConfigRef) -> CGError) -> Result<(), String> {
    let mut config = std::ptr::null_mut();
    // SAFETY: `config` is valid from a successful begin until complete or cancel.
    let result = unsafe {
        if CGBeginDisplayConfiguration(&mut config) != CGError::Success {
            return Err("macOS did not permit a change of the displays".into());
        }
        match change(config) {
            CGError::Success => {
                CGCompleteDisplayConfiguration(config, CGConfigureOption::ForAppOnly)
            }
            error => {
                CGCancelDisplayConfiguration(config);
                error
            }
        }
    };
    (result == CGError::Success)
        .then_some(())
        .ok_or("macOS could not change the displays".into())
}

// ── Turn an external display off ───────────────────────────────────────────────

static DARK: AtomicBool = AtomicBool::new(false);

/// The monitors that `apply_dark` put in standby.
static STANDBY: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Sets what the next `apply_dark` does. Fast.
pub fn want_dark(dark: bool) {
    DARK.store(dark, Relaxed);
}

/// Turns the external displays off while the privacy screen is dark. Can take some seconds.
/// It always uses the newest `want_dark`.
pub fn apply_dark() {
    let mut standby = STANDBY.lock().unwrap();
    if DARK.load(Relaxed) {
        for id in online() {
            if !CGDisplayIsBuiltin(id) && !standby.contains(&id) && monitor::standby(id) {
                standby.push(id);
            }
        }
    } else {
        // A monitor that does not answer stays in the list, so that the next call tries again.
        standby.retain(|&id| !monitor::wake(id));
    }
    // `update_dark` locks it again.
    drop(standby);
    update_dark(&mut FIT.lock().unwrap());
}

/// For a monitor that has no standby command. With "Fit screen", a source only copies the fitted
/// display, so it can be disabled. Without it, macOS would move its windows.
fn update_dark(fit: &mut Option<Fit>) {
    let Some(fit) = fit else { return };
    if DARK.load(Relaxed) {
        for &(id, _) in &fit.sources {
            let made = virtuals().iter().any(|v| v.id == id);
            let standby = STANDBY.lock().unwrap().contains(&id);
            let on = CGDisplayIsOnline(id) && !CGDisplayIsBuiltin(id);
            if on && !made && !standby && enable(id, false).is_ok() {
                fit.off.push(id);
            }
        }
    } else if turn_on(fit) {
        let _ = mirror(fit);
    }
}

/// True if a source was off and is on now. One that stays off stays in the list.
fn turn_on(fit: &mut Fit) -> bool {
    let before = fit.off.len();
    fit.off.retain(|&id| {
        let failed = enable(id, true).is_err();
        if !failed {
            wait(5000, || CGDisplayIsOnline(id));
        }
        failed
    });
    fit.off.len() < before
}

type Enable = unsafe extern "C" fn(CGDisplayConfigRef, u32, bool) -> CGError;

fn enable_function() -> Option<Enable> {
    let f = private_function(
        c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight",
        c"SLSConfigureDisplayEnabled",
    )?;
    // SAFETY: the type is that of the function.
    Some(unsafe { std::mem::transmute::<NonNull<c_void>, Enable>(f) })
}

/// A display that is not enabled gets no signal, so it goes to standby.
fn enable(id: u32, on: bool) -> Result<(), String> {
    let f = enable_function().ok_or("This macOS version cannot turn displays off")?;
    // SAFETY: `configure` gives a valid configuration.
    configure(|config| unsafe { f(config, id, on) })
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
        let (descriptor, settings) =
            Classes::find()
                .unwrap()
                .prepare(1, (3024, 1964), 1512, 982, 120, true);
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

    /// Finds the function, but does not call it.
    #[test]
    fn this_macos_can_turn_displays_off() {
        assert!(enable_function().is_some());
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

    /// This changes the screens of the user for some seconds. Run it only when that is acceptable.
    #[test]
    #[ignore = "changes the display arrangement"]
    fn fits_one_display_and_restores() {
        let start = list();
        let main = CGMainDisplayID();
        let other = add_virtual(1280, 800, 60, true).unwrap();
        let before = list();
        let sizes = || {
            let mut all: Vec<_> = list().iter().map(|d| (d.w, d.h, d.fit)).collect();
            all.sort();
            all
        };
        let with_fit = |source, fitted| {
            let mut all: Vec<_> = before.iter().filter(|d| d.id != source).collect::<Vec<_>>();
            all.sort_by_key(|d| (d.w, d.h));
            let mut all: Vec<_> = all.iter().map(|d| (d.w, d.h, false)).collect();
            all.push(fitted);
            all.sort();
            all
        };
        let mut results = Vec::new();
        for (source, w, h) in [(main, 640, 1248), (main, 1248, 640), (other, 640, 1248)] {
            want_fit(Some(((source, false), (w, h, 60))));
            let result = apply_fit().map(|()| sizes());
            results.push((result, Ok(with_fit(source, (w * 2, h * 2, true)))));
        }
        want_fit(Some(((main, true), (640, 1248, 60))));
        let result = apply_fit().map(|()| sizes());
        results.push((result, Ok(vec![(1280, 2496, true)])));
        want_fit(None);
        apply_fit().unwrap();
        wait(3000, || list() == before);
        let after = list();
        remove_virtual(other);
        wait(3000, || list() == start);
        for (result, expected) in results {
            assert_eq!(result, expected);
        }
        assert_eq!(after, before);
        assert_eq!(list(), start);
    }
}
