//! A key that works in all apps: it disconnects all viewers and stops the tunnel.
//! Carbon needs no permission for it.

use crate::config::{self, HOTKEY_MODIFIERS};
use crate::control::{Call, Request};
use objc2_app_kit::NSEventModifierFlags;
use std::{cell::Cell, ffi::c_void, ptr::null_mut};
use tokio::sync::mpsc::UnboundedSender;

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

#[repr(C)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: usize,
        types: *const EventType,
        data: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: HotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(key: *mut c_void) -> i32;
}

extern "C" fn pressed(_: *mut c_void, _: *mut c_void, calls: *mut c_void) -> i32 {
    // SAFETY: `new` gives this pointer, and it is never freed.
    let calls = unsafe { &*calls.cast::<UnboundedSender<Call>>() };
    // Fails only when the engine stopped.
    let _ = calls.send((Request::Pause, None));
    0
}

/// As macOS shows it, such as `⌃⌥⌘X`. `None` without a hot key.
pub(super) fn symbols(text: &str) -> Option<String> {
    let (modifiers, code) = config::parse_hotkey(text)?;
    let held = HOTKEY_MODIFIERS.iter().zip(['⌃', '⌥', '⇧', '⌘']);
    let held = held.filter(|(m, _)| modifiers & m.1 != 0).map(|(_, s)| s);
    let name = config::key_name(code)?.to_uppercase();
    Some(held.collect::<String>() + &name)
}

/// The key equivalent of a menu item for the hot key.
pub(super) fn menu_key(text: &str) -> Option<(String, NSEventModifierFlags)> {
    let (modifiers, code) = config::parse_hotkey(text)?;
    let flags = [
        NSEventModifierFlags::Control,
        NSEventModifierFlags::Option,
        NSEventModifierFlags::Shift,
        NSEventModifierFlags::Command,
    ];
    let held = HOTKEY_MODIFIERS.iter().zip(flags);
    let held = held
        .filter(|(m, _)| modifiers & m.1 != 0)
        .fold(NSEventModifierFlags::empty(), |all, (_, f)| all | f);
    let name = config::key_name(code)?;
    // AppKit has its own characters for the function keys, from F1 on.
    let key = match name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        Some(n) => char::from_u32(0xF703 + n)?.to_string(),
        None => name,
    };
    Some((key, held))
}

/// Use it only on the main thread.
pub(super) struct HotKey(Cell<*mut c_void>);

impl HotKey {
    pub(super) fn new(calls: UnboundedSender<Call>) -> HotKey {
        // 'keyb', kEventHotKeyPressed.
        let types = EventType {
            class: u32::from_be_bytes(*b"keyb"),
            kind: 5,
        };
        let calls = Box::into_raw(Box::new(calls));
        // SAFETY: the types live during the call, and `calls` lives until exit.
        unsafe {
            InstallEventHandler(
                GetApplicationEventTarget(),
                pressed,
                1,
                &types,
                calls.cast(),
                null_mut(),
            )
        };
        HotKey(Cell::new(null_mut()))
    }

    /// Replaces the key. `None` removes it.
    pub(super) fn set(&self, key: Option<(u32, u32)>) -> Result<(), String> {
        let old = self.0.replace(null_mut());
        if !old.is_null() {
            // SAFETY: `old` is from `RegisterEventHotKey`, and is used once.
            unsafe { UnregisterEventHotKey(old) };
        }
        let Some((modifiers, code)) = key else {
            return Ok(());
        };
        let id = HotKeyId {
            signature: u32::from_be_bytes(*b"exds"),
            id: 1,
        };
        let mut new = null_mut();
        // SAFETY: `new` gets the reference.
        let status = unsafe {
            RegisterEventHotKey(
                code,
                modifiers,
                id,
                GetApplicationEventTarget(),
                0,
                &mut new,
            )
        };
        if status != 0 || new.is_null() {
            return Err("macOS did not accept the hot key. A different app can have it.".into());
        }
        self.0.set(new);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_hot_key_as_macos_does() {
        assert_eq!(symbols("cmd+option+ctrl+x").as_deref(), Some("⌃⌥⌘X"));
        assert_eq!(symbols("f8").as_deref(), Some("F8"));
        assert_eq!(symbols("none"), None);
        let (key, held) = menu_key("shift+cmd+f1").unwrap();
        assert_eq!(key, "\u{f704}");
        assert_eq!(
            held,
            NSEventModifierFlags::Shift | NSEventModifierFlags::Command
        );
    }
}
