//! The image of the Mac pointer. The privacy screen hides the pointer, also in the video, so the
//! viewer draws it.

use crate::{privacy::private_function, proto::HostMsg};
use objc2::{rc::Retained, AnyThread};
use objc2_app_kit::*;
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize};
use std::{
    ffi::{c_int, c_void},
    ptr::{null_mut, NonNull},
};

/// Pixels for each point.
const SCALE: f64 = 2.0;

type Seed = unsafe extern "C" fn() -> c_int;

pub(crate) struct Cursor {
    /// Returns a number that changes with the image.
    seed: Option<Seed>,
    last: Option<c_int>,
    sent: Option<HostMsg>,
}

impl Cursor {
    pub fn new() -> Cursor {
        let seed = private_function(
            c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight",
            c"SLSCurrentCursorSeed",
        );
        Cursor {
            // SAFETY: the type is that of the function.
            seed: seed.map(|f| unsafe { std::mem::transmute::<NonNull<c_void>, Seed>(f) }),
            last: None,
            sent: None,
        }
    }

    /// The image, if it changed.
    pub fn update(&mut self) -> Option<HostMsg> {
        // SAFETY: the function has no arguments.
        let seed = self.seed.map(|f| unsafe { f() });
        if seed.is_some() && seed == self.last {
            return None;
        }
        let message = image()?;
        self.last = seed;
        if self.sent.as_ref() == Some(&message) {
            return None;
        }
        self.sent = Some(message.clone());
        Some(message)
    }
}

#[allow(deprecated)] // ScreenCaptureKit, the replacement, does not show a hidden pointer
fn image() -> Option<HostMsg> {
    let cursor = NSCursor::currentSystemCursor()?;
    let (image, hot) = (cursor.image(), cursor.hotSpot());
    let size = image.size();
    let png = png(&image, size.width * SCALE, size.height * SCALE)?;
    Some(HostMsg::Cursor {
        w: size.width.round() as u16,
        h: size.height.round() as u16,
        x: hot.x.round() as u16,
        y: hot.y.round() as u16,
        png,
    })
}

/// Draws the image with this size in pixels.
pub fn png(image: &NSImage, width: f64, height: f64) -> Option<Vec<u8>> {
    // SAFETY: with null planes, the object owns its memory. The other values agree with each other.
    let bitmap: Retained<NSBitmapImageRep> = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), null_mut(), width as isize, height as isize, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0,
        )
    }?;
    // The current context belongs to this thread.
    NSGraphicsContext::setCurrentContext(Some(
        &*NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?,
    ));
    image.drawInRect(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(width, height),
    ));
    NSGraphicsContext::setCurrentContext(None);
    // SAFETY: an empty dictionary has no wrong types.
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    Some(png.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_the_image_one_time() {
        let mut cursor = Cursor::new();
        // A Mac without a display, for example for automatic builds, has no pointer.
        let Some(HostMsg::Cursor { w, h, x, y, png }) = cursor.update() else {
            return;
        };
        assert!(x <= w && y <= h && png.starts_with(b"\x89PNG"));
        println!("{w} x {h} at {x}, {y}: {} bytes", png.len());
    }
}
