//! Reads a QR code from a camera picture. `web/scan.js` calls these functions.

use rqrr::PreparedImage;
use std::cell::RefCell;

thread_local! {
    /// The picture, and after `read_qr` the text.
    static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Gives the page a place for `len` bytes. It is valid until the next call.
#[no_mangle]
pub extern "C" fn buffer(len: usize) -> *mut u8 {
    BUFFER.with_borrow_mut(|b| {
        b.resize(len, 0);
        b.as_mut_ptr()
    })
}

/// Reads the RGBA picture in the buffer. Puts the text at the start of the buffer and returns its
/// length, or 0 if there is no QR code. A QR code has at most 7089 characters, so the text always
/// fits in the place of a picture with 100 x 100 pixels or more.
#[no_mangle]
pub extern "C" fn read_qr(width: usize) -> usize {
    BUFFER.with_borrow_mut(|b| {
        let height = b.len() / 4 / width;
        let mut picture = PreparedImage::prepare_from_greyscale(width, height, |x, y| {
            let p = &b[(y * width + x) * 4..][..3];
            ((u32::from(p[0]) * 77 + u32::from(p[1]) * 150 + u32::from(p[2]) * 29) >> 8) as u8
        });
        let text = picture
            .detect_grids()
            .iter()
            .find_map(|grid| grid.decode().ok());
        let text = text.map_or(String::new(), |(_, text)| text);
        b[..text.len()].copy_from_slice(text.as_bytes());
        text.len()
    })
}
