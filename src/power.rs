//! Keeps the Mac and its display awake.

use objc2_core_foundation::CFString;
use objc2_io_kit::{
    kIOPMAssertionLevelOn, IOPMAssertionCreateWithName, IOPMAssertionDeclareUserActivity,
    IOPMAssertionID, IOPMAssertionRelease, IOPMUserActiveType,
};

const REASON: &str = "expose-desk viewer connected";

/// Active until dropped.
pub struct Awake(IOPMAssertionID);

impl Awake {
    pub fn start() -> Awake {
        // This wakes a display that sleeps. The assertion ends by itself.
        // SAFETY: the id pointer is valid during the call.
        unsafe {
            IOPMAssertionDeclareUserActivity(
                Some(&CFString::from_static_str(REASON)),
                IOPMUserActiveType::Local,
                &mut 0,
            )
        };
        Awake::hold()
    }

    /// The system also stays awake while its display must.
    fn hold() -> Awake {
        let mut id = 0;
        // SAFETY: the id pointer is valid during the call. On failure the id stays 0,
        // and the release of 0 does nothing.
        unsafe {
            IOPMAssertionCreateWithName(
                Some(&CFString::from_static_str("PreventUserIdleDisplaySleep")),
                kIOPMAssertionLevelOn,
                Some(&CFString::from_static_str(REASON)),
                &mut id,
            )
        };
        Awake(id)
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        IOPMAssertionRelease(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_io_kit::IOPMAssertionCopyProperties;

    /// Does not call `start`, because that wakes the display.
    #[test]
    fn holds_the_assertion_until_dropped() {
        let awake = Awake::hold();
        let id = awake.0;
        assert_ne!(id, 0);
        assert!(IOPMAssertionCopyProperties(id).is_some());
        drop(awake);
        assert!(IOPMAssertionCopyProperties(id).is_none());
    }
}
