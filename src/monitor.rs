//! Standby of external monitors over DDC/CI, the control channel in the video cable.
//! macOS does not notice it, so the windows and the picture for the viewer stay.

use crate::privacy::private_function;
use objc2_core_foundation::{CFAllocator, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_graphics::*;
use objc2_io_kit::*;
use std::{
    ffi::{c_int, c_void, CStr},
    mem::transmute,
    ptr::NonNull,
    thread::sleep,
    time::Duration,
};

const IOKIT: &CStr = c"/System/Library/Frameworks/IOKit.framework/IOKit";
/// Bus addresses.
const EDID: u32 = 0x50;
const DDC: u32 = 0x37;
const HOST: u32 = 0x51;
/// The setting for the power, and its values.
const POWER: u8 = 0xD6;
const ON: u8 = 1;
const STANDBY: u8 = 4;
/// A monitor needs this time after each message.
const PAUSE: Duration = Duration::from_millis(50);

type Create = unsafe extern "C" fn(Option<&CFAllocator>, io_service_t) -> Option<NonNull<CFType>>;
type Transfer = unsafe extern "C" fn(&CFType, u32, u32, *mut c_void, u32) -> c_int;

struct Monitor {
    service: CFRetained<CFType>,
    read: Transfer,
    write: Transfer,
}

impl Monitor {
    /// The external monitor for a display id.
    fn find(id: u32) -> Option<Monitor> {
        // SAFETY: these are the types of the private functions.
        let (create, read, write) = unsafe {
            let f = |name| private_function(IOKIT, name);
            (
                transmute::<NonNull<c_void>, Create>(f(c"IOAVServiceCreateWithService")?),
                transmute::<NonNull<c_void>, Transfer>(f(c"IOAVServiceReadI2C")?),
                transmute::<NonNull<c_void>, Transfer>(f(c"IOAVServiceWriteI2C")?),
            )
        };
        find_service(|service| {
            // SAFETY: the service is valid, and the caller owns the result.
            let monitor = unsafe {
                Monitor {
                    service: CFRetained::from_raw(create(None, service)?),
                    read,
                    write,
                }
            };
            (monitor.identity()? == identity(id)).then_some(monitor)
        })
    }

    fn receive<const N: usize>(&self, chip: u32, offset: u32) -> Option<[u8; N]> {
        let mut data = [0; N];
        let to = data.as_mut_ptr().cast();
        // SAFETY: `data` has the given size.
        let result = unsafe { (self.read)(&self.service, chip, offset, to, N as u32) };
        (result == 0).then_some(data)
    }

    fn send(&self, message: &[u8]) {
        let mut data = packet(message);
        let from = data.as_mut_ptr().cast();
        // A lost message is not a problem, because the callers read the state or send again.
        // SAFETY: `data` has the given size.
        unsafe { (self.write)(&self.service, DDC, HOST, from, data.len() as u32) };
        sleep(PAUSE);
    }

    /// Vendor, model and serial number, as macOS shows them.
    fn identity(&self) -> Option<[u32; 3]> {
        let e = self.receive::<128>(EDID, 0)?;
        Some([
            u16::from_be_bytes([e[8], e[9]]).into(),
            u16::from_le_bytes([e[10], e[11]]).into(),
            u32::from_le_bytes([e[12], e[13], e[14], e[15]]),
        ])
    }

    /// `None` if the monitor has no such setting.
    fn power(&self) -> Option<u8> {
        for _ in 0..3 {
            self.send(&[0x01, POWER]);
            let answer = self.receive::<11>(DDC, HOST);
            sleep(PAUSE);
            // Reply code, result and setting, then the maximum and the current value.
            if let Some([_, _, 0x02, result, POWER, _, _, _, _, now, _]) = answer {
                return (result == 0).then_some(now);
            }
        }
        None
    }

    fn set_power(&self, value: u8) {
        self.send(&[0x03, POWER, 0, value]);
    }
}

/// True if the monitor goes to standby. Takes some tenths of a second.
pub fn standby(id: u32) -> bool {
    let Some(monitor) = Monitor::find(id) else {
        return false;
    };
    let on = monitor.power() == Some(ON);
    if on {
        monitor.set_power(STANDBY);
    }
    on
}

/// True if the monitor is on or is not connected now. Can take some seconds.
pub fn wake(id: u32) -> bool {
    if !CGDisplayIsOnline(id) {
        return true;
    }
    (0..10).any(|_| {
        let Some(monitor) = Monitor::find(id) else {
            sleep(PAUSE);
            return false;
        };
        monitor.set_power(ON);
        monitor.power() == Some(ON)
    })
}

fn identity(id: u32) -> [u32; 3] {
    [
        CGDisplayVendorNumber(id),
        CGDisplayModelNumber(id),
        CGDisplaySerialNumber(id),
    ]
}

/// The length and a checksum around a message.
fn packet(message: &[u8]) -> Vec<u8> {
    let mut data = vec![0x80 | message.len() as u8];
    data.extend(message);
    // The checksum includes the addresses of the monitor and the host.
    let start = ((DDC as u8) << 1) ^ HOST as u8;
    data.push(data.iter().fold(start, |sum, b| sum ^ b));
    data
}

/// Calls `f` for the connection of each external display, until it returns a value.
fn find_service<T>(f: impl Fn(io_service_t) -> Option<T>) -> Option<T> {
    let mut services = 0;
    // SAFETY: the name ends with a zero, and `services` is valid during the call.
    unsafe {
        let matching = IOServiceMatching(c"DCPAVServiceProxy".as_ptr())?;
        let matching = CFRetained::<CFDictionary>::from(&**matching);
        IOServiceGetMatchingServices(kIOMainPortDefault, Some(matching), &mut services);
    }
    let mut found = None;
    while found.is_none() {
        let service = IOIteratorNext(services);
        if service == 0 {
            break;
        }
        let key = CFString::from_static_str("Location");
        // SAFETY: the service is valid until its release.
        let place = unsafe { IORegistryEntryCreateCFProperty(service, Some(&key), None, 0) };
        let place = place.and_then(|p| p.downcast::<CFString>().ok());
        if place.is_some_and(|p| p.to_string() == "External") {
            found = f(service);
        }
        IOObjectRelease(service);
    }
    IOObjectRelease(services);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_have_the_correct_checksum() {
        // These bytes put a Dell S2722QC in standby.
        assert_eq!(
            packet(&[0x03, POWER, 0, STANDBY]),
            [0x84, 0x03, 0xD6, 0x00, 0x04, 0x6A]
        );
    }

    /// Reads the state of the connected monitors, but does not change it.
    #[test]
    fn reads_the_monitors() {
        for id in crate::display::active() {
            let monitor = Monitor::find(id);
            assert!(monitor.is_none() || !CGDisplayIsBuiltin(id));
            println!("{id}: power {:?}", monitor.map(|m| m.power()));
        }
    }
}
