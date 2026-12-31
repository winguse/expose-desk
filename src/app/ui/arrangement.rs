//! The displays of the Mac as System Settings shows them. A display moves when the user drags it.

use crate::control::{Call, Request};
use crate::display;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};
use std::cell::RefCell;
use tokio::sync::mpsc::UnboundedSender;

/// Space around the displays.
const PAD: f64 = 12.0;

struct Tile {
    id: u32,
    /// In the view.
    at: NSRect,
    name: String,
    main: bool,
    is_virtual: bool,
}

struct Drag {
    tiles: Vec<Tile>,
    /// Index in `tiles`.
    moved: usize,
    /// Points of the Mac for one point of the view.
    scale: f64,
    start: NSPoint,
    by: NSPoint,
}

pub(super) struct Ivars {
    calls: UnboundedSender<Call>,
    drag: RefCell<Option<Drag>>,
}

define_class!(
    // SAFETY: the overrides have the documented signatures, and there is no `Drop`.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(super) struct Arrangement;

    impl Arrangement {
        /// As for the displays, `y` goes down.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            let drag = self.ivars().drag.borrow();
            match &*drag {
                Some(drag) => {
                    for (i, tile) in drag.tiles.iter().enumerate() {
                        let by = if i == drag.moved { drag.by } else { NSPoint::ZERO };
                        draw_tile(tile, by);
                    }
                }
                None => {
                    for tile in &self.tiles().0 {
                        draw_tile(tile, NSPoint::ZERO);
                    }
                }
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let start = self.convertPoint_fromView(event.locationInWindow(), None);
            let (tiles, scale) = self.tiles();
            let hit = |t: &Tile| {
                let inside = |p: f64, from: f64, size: f64| p >= from && p < from + size;
                !t.main
                    && inside(start.x, t.at.origin.x, t.at.size.width)
                    && inside(start.y, t.at.origin.y, t.at.size.height)
            };
            if let Some(moved) = tiles.iter().position(hit) {
                self.ivars().drag.replace(Some(Drag {
                    tiles,
                    moved,
                    scale,
                    start,
                    by: NSPoint::ZERO,
                }));
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let now = self.convertPoint_fromView(event.locationInWindow(), None);
            if let Some(drag) = self.ivars().drag.borrow_mut().as_mut() {
                drag.by = NSPoint::new(now.x - drag.start.x, now.y - drag.start.y);
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _: &NSEvent) {
            let Some(drag) = self.ivars().drag.take() else {
                return;
            };
            if drag.by != NSPoint::ZERO {
                let id = drag.tiles[drag.moved].id;
                let (x, y, ..) = display::bounds(id);
                let to = |from: f64, by: f64| (from + by * drag.scale).round() as i32;
                let request = Request::Move(id, to(x, drag.by.x), to(y, drag.by.y));
                // Fails only when the engine stopped.
                let _ = self.ivars().calls.send((request, None));
            }
            self.setNeedsDisplay(true);
        }
    }
);

impl Arrangement {
    pub(super) fn new(mtm: MainThreadMarker, calls: UnboundedSender<Call>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            calls,
            drag: RefCell::new(None),
        });
        // SAFETY: this is the correct signature of `init`.
        unsafe { msg_send![super(this), init] }
    }

    /// The displays in the middle of the view, and the scale.
    fn tiles(&self) -> (Vec<Tile>, f64) {
        let displays: Vec<_> = display::list()
            .into_iter()
            .map(|d| (display::bounds(d.id), d))
            .collect();
        let low = |v: fn(&(f64, f64, f64, f64)) -> f64| {
            displays.iter().map(|d| v(&d.0)).fold(0.0, f64::min)
        };
        let high = |v: fn(&(f64, f64, f64, f64)) -> f64| {
            displays.iter().map(|d| v(&d.0)).fold(1.0, f64::max)
        };
        let (left, top) = (low(|b| b.0), low(|b| b.1));
        let (w, h) = (high(|b| b.0 + b.2) - left, high(|b| b.1 + b.3) - top);
        let size = self.bounds().size;
        // Not larger than this, so that there is space to drag.
        let zoom = ((size.width - 2.0 * PAD) / w)
            .min((size.height - 2.0 * PAD) / h)
            .min(0.1);
        let (x0, y0) = (
            (size.width - w * zoom) / 2.0,
            (size.height - h * zoom) / 2.0,
        );
        let tile = |((x, y, w, h), d): ((f64, f64, f64, f64), crate::proto::Display)| Tile {
            id: d.id,
            at: NSRect::new(
                NSPoint::new(x0 + (x - left) * zoom, y0 + (y - top) * zoom),
                NSSize::new(w * zoom, h * zoom),
            ),
            name: d.name,
            main: d.main,
            is_virtual: d.is_virtual,
        };
        (displays.into_iter().map(tile).collect(), 1.0 / zoom)
    }
}

fn draw_tile(tile: &Tile, by: NSPoint) {
    let mut at = tile.at;
    at.origin = NSPoint::new(at.origin.x + by.x + 1.0, at.origin.y + by.y + 1.0);
    at.size = NSSize::new(at.size.width - 2.0, at.size.height - 2.0);
    let color = if tile.is_virtual {
        NSColor::systemBlueColor()
    } else {
        NSColor::systemGrayColor()
    };
    color.setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(at, 4.0, 4.0).fill();
    let white = NSColor::whiteColor();
    white.setFill();
    // The main display has the menu bar.
    if tile.main {
        let bar = NSSize::new(at.size.width - 8.0, 4.0);
        NSBezierPath::fillRect(NSRect::new(
            NSPoint::new(at.origin.x + 4.0, at.origin.y + 3.0),
            bar,
        ));
    }
    // SAFETY: this is an AppKit constant, and the value is a color.
    let attributes = unsafe {
        NSDictionary::from_slices(&[NSForegroundColorAttributeName], &[&*white as &AnyObject])
    };
    let text = NSPoint::new(at.origin.x + 6.0, at.origin.y + at.size.height / 2.0 - 8.0);
    // SAFETY: the attributes have the documented types.
    unsafe { NSString::from_str(&tile.name).drawAtPoint_withAttributes(text, Some(&attributes)) };
}
