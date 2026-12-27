//! Mutes the Mac while the viewer plays its sound. The capture gets the sound before the mute.

use objc2_core_audio::*;
use std::{
    ffi::c_void,
    ptr::{null, NonNull},
};

/// The sound comes back on drop.
#[derive(Default)]
pub struct Mute {
    device: u32,
    /// This muted the device. If it was mute already, it stays mute.
    changed: bool,
}

impl Mute {
    /// Call regularly, because the user can connect headphones, or the volume keys can end the mute.
    /// Returns false one time for each output that cannot be mute.
    pub fn refresh(&mut self) -> bool {
        let device = output();
        let new = device != self.device;
        if new {
            self.restore();
            self.device = device;
        }
        match is_mute(device) {
            Some(true) => true,
            Some(false) if set_mute(device, true) => {
                self.changed = true;
                true
            }
            _ => !new,
        }
    }

    fn restore(&mut self) {
        if std::mem::take(&mut self.changed) {
            set_mute(self.device, false);
        }
    }
}

impl Drop for Mute {
    fn drop(&mut self) {
        self.restore();
    }
}

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

const MUTE: (u32, u32) = (kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput);

/// For a property with 4 bytes.
fn get(object: u32, (selector, scope): (u32, u32)) -> Option<u32> {
    let mut address = address(selector, scope);
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the pointers are valid during the call, and `size` is the size of `value`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    (status == 0).then_some(value)
}

/// The output that macOS uses now, or 0.
fn output() -> u32 {
    let property = (
        kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal,
    );
    get(kAudioObjectSystemObject as u32, property).unwrap_or(0)
}

/// `None` if the output has no mute, for example most monitors.
fn is_mute(device: u32) -> Option<bool> {
    get(device, MUTE).map(|v| v != 0)
}

fn set_mute(device: u32, on: bool) -> bool {
    let mut address = address(MUTE.0, MUTE.1);
    let mut value = u32::from(on);
    // SAFETY: the pointers are valid during the call, and the size is that of `value`.
    let status = unsafe {
        AudioObjectSetPropertyData(
            device,
            NonNull::from(&mut address),
            0,
            null(),
            size_of::<u32>() as u32,
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    status == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "mutes the real output for a moment"]
    fn mutes_and_restores() {
        let device = output();
        let before = is_mute(device).expect("an output with mute");
        let mut mute = Mute::default();
        assert!(mute.refresh());
        assert_eq!(is_mute(device), Some(true));
        // As a volume key does.
        set_mute(device, false);
        assert!(mute.refresh());
        assert_eq!(is_mute(device), Some(true));
        drop(mute);
        assert_eq!(is_mute(device), Some(before));
    }
}
