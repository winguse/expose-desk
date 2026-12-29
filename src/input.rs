//! Mouse, scroll, keyboard and text through CGEvent.

use crate::{privacy, proto::ViewerMsg};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventMouseSubtype, CGEventSource,
    CGEventSourceStateID, CGEventType, CGMouseButton, CGScrollEventUnit,
};

/// macOS drops the rest of a longer string in one keyboard event.
const MAX_EVENT_UTF16: usize = 20;
const KEY_RETURN: u16 = 0x24;
const KEY_TAB: u16 = 0x30;
/// Any number that is not 0, the same in all events of the pen.
const PEN_ID: i64 = 1;
/// Qt apps read the kind of pen from the number that Wacom uses.
const WACOM_STYLUS: i64 = 0x0802;
/// `NX_TABLET_CAPABILITY_*`: device id, tilt x, tilt y and pressure.
const PEN_CAPABILITIES: i64 = 0x0001 | 0x0080 | 0x0100 | 0x0400;

const GESTURE: CGEventType = CGEventType(29); // NSEventTypeGesture
const GESTURE_KIND: CGEventField = CGEventField(110);
const GESTURE_ZOOM: i64 = 8; // kIOHIDEventTypeZoom
const GESTURE_AMOUNT: CGEventField = CGEventField(113);
const GESTURE_PHASE: CGEventField = CGEventField(132);

/// Releases all pressed keys and buttons on drop.
pub struct Input {
    display: u32,
    /// Held keys, oldest first. Caps Lock is "held" while it is on.
    keys: Vec<u16>,
    /// Held mouse buttons, oldest first.
    buttons: Vec<u8>,
    clicks: u8,
    pos: CGPoint,
    /// Pressure 0 to 1, then tilt -1 to 1 to the right and to the top. Only while a pen draws.
    pen: Option<[f64; 3]>,
    /// Of the last scroll.
    scroll_phase: u8,
    pinching: bool,
}

impl Input {
    /// `display` is the real display id, never 0.
    pub fn new(display: u32) -> Input {
        Input {
            display,
            keys: Vec::new(),
            buttons: Vec::new(),
            clicks: 1,
            pos: CGPoint::ZERO,
            pen: None,
            scroll_phase: 0,
            pinching: false,
        }
    }

    /// Returns the old one.
    pub fn set_display(&mut self, display: u32) -> u32 {
        std::mem::replace(&mut self.display, display)
    }

    /// Handles the `0x20` to `0x27` messages. Ignores others.
    pub fn handle(&mut self, msg: &ViewerMsg) {
        match *msg {
            ViewerMsg::PointerMove { x, y } => self.pointer_move(x, y),
            ViewerMsg::PointerButton {
                button,
                down,
                clicks,
                x,
                y,
            } => self.pointer_button(button, down, clicks, x, y),
            ViewerMsg::Scroll { dx, dy, phase } => self.scroll(dx, dy, phase),
            ViewerMsg::Pinch { amount, phase } => self.pinch(f64::from(amount) / 10000.0, phase),
            ViewerMsg::Key { keycode, down } => self.key(keycode, down),
            ViewerMsg::Text(ref text) => type_text(text),
            ViewerMsg::ReleaseAll => self.release_all(),
            ViewerMsg::Pen {
                pressure,
                tilt_x,
                tilt_y,
            } => {
                let tilt = |v: i16| f64::from(v) / 32767.0;
                self.pen = Some([f64::from(pressure) / 65535.0, tilt(tilt_x), -tilt(tilt_y)]);
            }
            _ => {}
        }
    }

    /// Reads the bounds each time, because the user can move displays. `None` if the display is gone.
    fn point(&self, x: u16, y: u16) -> Option<CGPoint> {
        map(CGDisplayBounds(self.display), x, y)
    }

    fn pointer_move(&mut self, x: u16, y: u16) {
        let Some(to) = self.point(x, y) else { return };
        let from = std::mem::replace(&mut self.pos, to);
        let (kind, button) = match self.buttons.first() {
            Some(0) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
            Some(1) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
            Some(_) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
            None => (CGEventType::MouseMoved, CGMouseButton::Left),
        };
        let Some(event) = CGEvent::new_mouse_event(None, kind, to, button) else {
            return;
        };
        let set = |field, value| CGEvent::set_integer_value_field(Some(&event), field, value);
        set(CGEventField::MouseEventDeltaX, (to.x - from.x) as i64);
        set(CGEventField::MouseEventDeltaY, (to.y - from.y) as i64);
        if !self.buttons.is_empty() {
            set(CGEventField::MouseEventClickState, self.clicks.into());
        }
        if let Some(pen) = self.pen {
            set_pen(&event, pen);
        }
        self.post(event);
    }

    fn pointer_button(&mut self, button: u8, down: bool, clicks: u8, x: u16, y: u16) {
        let held = self.buttons.contains(&button);
        if button > 2 || (!down && !held) {
            return;
        }
        match self.point(x, y) {
            Some(p) => self.pos = p,
            None if down => return,
            None => {}
        }
        self.clicks = clicks.max(1);
        if !down {
            self.buttons.retain(|&b| b != button);
        } else if !held {
            self.buttons.push(button);
        }
        self.post_button(button, down);
    }

    fn post_button(&mut self, button: u8, down: bool) {
        let pen = self.pen.filter(|_| button == 0);
        if pen.is_some() && down {
            self.pen_near(true);
        }
        let (kind, button) = match (button, down) {
            (0, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
            (0, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
            (1, true) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
            (1, false) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
            (_, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
            (_, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
        };
        if let Some(event) = CGEvent::new_mouse_event(None, kind, self.pos, button) {
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::MouseEventClickState,
                self.clicks.into(),
            );
            if let Some([pressure, x, y]) = pen {
                set_pen(&event, [if down { pressure } else { 0.0 }, x, y]);
            }
            self.post(event);
        }
        if pen.is_some() && !down {
            self.pen_near(false);
            self.pen = None;
        }
    }

    /// Drawing apps use the pressure only from a pen that came near before.
    fn pen_near(&self, near: bool) {
        let Some(event) = CGEvent::new(None) else {
            return;
        };
        CGEvent::set_type(Some(&event), CGEventType::TabletProximity);
        CGEvent::set_location(Some(&event), self.pos);
        for (field, value) in [
            (CGEventField::TabletProximityEventVendorID, PEN_ID),
            (CGEventField::TabletProximityEventTabletID, PEN_ID),
            (CGEventField::TabletProximityEventPointerID, PEN_ID),
            (CGEventField::TabletProximityEventDeviceID, PEN_ID),
            (CGEventField::TabletProximityEventSystemTabletID, PEN_ID),
            (
                CGEventField::TabletProximityEventVendorPointerType,
                WACOM_STYLUS,
            ),
            (CGEventField::TabletProximityEventVendorUniqueID, PEN_ID),
            (
                CGEventField::TabletProximityEventCapabilityMask,
                PEN_CAPABILITIES,
            ),
            (CGEventField::TabletProximityEventPointerType, 1), // NX_TABLET_POINTER_PEN
            (
                CGEventField::TabletProximityEventEnterProximity,
                near.into(),
            ),
        ] {
            CGEvent::set_integer_value_field(Some(&event), field, value);
        }
        self.post(event);
    }

    /// CGEvent uses the opposite sign to the DOM.
    fn scroll(&mut self, dx: i16, dy: i16, phase: u8) {
        self.scroll_phase = phase;
        let (up, left) = (-i32::from(dy), -i32::from(dx));
        if let Some(event) =
            CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 2, up, left, 0)
        {
            let set = |field, value| CGEvent::set_integer_value_field(Some(&event), field, value);
            // `CGScrollPhase` and `CGMomentumScrollPhase`
            let (finger, glide) = match phase {
                1 | 2 => (phase.into(), 0),
                3 => (4, 0),
                4..=6 => (0, i64::from(phase) - 3),
                _ => (0, 0),
            };
            set(CGEventField::ScrollWheelEventScrollPhase, finger);
            set(CGEventField::ScrollWheelEventMomentumPhase, glide);
            self.post(event);
        }
    }

    /// macOS has no public way to make this event. These are the numbers that its own trackpad events have.
    fn pinch(&mut self, amount: f64, phase: u8) {
        self.pinching = phase != 3;
        let Some(event) = CGEvent::new(None) else {
            return;
        };
        CGEvent::set_type(Some(&event), GESTURE);
        CGEvent::set_integer_value_field(Some(&event), GESTURE_KIND, GESTURE_ZOOM);
        let phase = if phase == 3 { 4 } else { phase.into() }; // `CGGesturePhase`
        CGEvent::set_integer_value_field(Some(&event), GESTURE_PHASE, phase);
        CGEvent::set_double_value_field(Some(&event), GESTURE_AMOUNT, amount);
        self.post(event);
    }

    fn key(&mut self, key: u16, down: bool) {
        let held = self.keys.contains(&key);
        if held == down && (!down || modifier(key).is_some()) {
            return;
        }
        if !down {
            self.keys.retain(|&k| k != key);
        } else if !held {
            self.keys.push(key);
        }
        let Some(event) = CGEvent::new_keyboard_event(None, key, down) else {
            return;
        };
        if modifier(key).is_some() {
            CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
        }
        if held && down {
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::KeyboardEventAutorepeat,
                1,
            );
        }
        CGEvent::set_flags(Some(&event), self.flags() | key_class(key));
        post(event);
    }

    fn release_all(&mut self) {
        while let Some(button) = self.buttons.pop() {
            self.post_button(button, false);
        }
        self.pen = None;
        match self.scroll_phase {
            1 | 2 => self.scroll(0, 0, 3),
            4 | 5 => self.scroll(0, 0, 6),
            _ => {}
        }
        if self.pinching {
            self.pinch(0.0, 3);
        }
        while let Some(&key) = self.keys.last() {
            self.key(key, false);
        }
    }

    fn flags(&self) -> CGEventFlags {
        self.keys
            .iter()
            .filter_map(|&k| modifier(k))
            .fold(CGEventFlags(0), |all, f| all | f)
    }

    /// Posts with the held modifiers, for example for Command-click.
    fn post(&self, event: CFRetained<CGEvent>) {
        CGEvent::set_flags(Some(&event), self.flags());
        post(event);
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// Makes a mouse event an event of the pen.
fn set_pen(event: &CGEvent, [pressure, x, y]: [f64; 3]) {
    let subtype = CGEventMouseSubtype::TabletPoint.0.into();
    CGEvent::set_integer_value_field(Some(event), CGEventField::MouseEventSubtype, subtype);
    CGEvent::set_integer_value_field(Some(event), CGEventField::TabletEventDeviceID, PEN_ID);
    for (field, value) in [
        (CGEventField::MouseEventPressure, pressure),
        (CGEventField::TabletEventPointPressure, pressure),
        (CGEventField::TabletEventTiltX, x),
        (CGEventField::TabletEventTiltY, y),
    ] {
        CGEvent::set_double_value_field(Some(event), field, value);
    }
}

fn map(bounds: CGRect, x: u16, y: u16) -> Option<CGPoint> {
    let (w, h) = (bounds.size.width, bounds.size.height);
    // The far edge belongs to the next display.
    let at = |v: u16, len: f64| f64::from(v) / 65535.0 * (len - 1.0);
    (w >= 1.0 && h >= 1.0).then(|| CGPoint {
        x: bounds.origin.x + at(x, w),
        y: bounds.origin.y + at(y, h),
    })
}

/// General flag plus the left or right device bit (`NX_DEVICE*KEYMASK` in IOKit).
fn modifier(key: u16) -> Option<CGEventFlags> {
    let (flag, side) = match key {
        0x38 => (CGEventFlags::MaskShift, 0x02),
        0x3C => (CGEventFlags::MaskShift, 0x04),
        0x3B => (CGEventFlags::MaskControl, 0x01),
        0x3E => (CGEventFlags::MaskControl, 0x2000),
        0x3A => (CGEventFlags::MaskAlternate, 0x20),
        0x3D => (CGEventFlags::MaskAlternate, 0x40),
        0x37 => (CGEventFlags::MaskCommand, 0x08),
        0x36 => (CGEventFlags::MaskCommand, 0x10),
        0x39 => (CGEventFlags::MaskAlphaShift, 0),
        0x3F => (CGEventFlags::MaskSecondaryFn, 0),
        _ => return None,
    };
    Some(CGEventFlags(flag.0 | side))
}

/// The flags that macOS adds for arrow, function and keypad keys. A private source does not
/// include the keys that the local user holds.
fn key_class(key: u16) -> CGEventFlags {
    if modifier(key).is_some() {
        return CGEventFlags(0);
    }
    let source = CGEventSource::new(CGEventSourceStateID::Private);
    let event = CGEvent::new_keyboard_event(source.as_deref(), key, true);
    CGEvent::flags(event.as_deref())
        & (CGEventFlags::MaskNumericPad | CGEventFlags::MaskHelp | CGEventFlags::MaskSecondaryFn)
}

/// Types without modifiers, so that a held key does not change text into a shortcut.
fn type_text(text: &str) {
    let mut units: Vec<u16> = Vec::with_capacity(MAX_EVENT_UTF16);
    for c in text.replace("\r\n", "\n").chars() {
        let key = match c {
            '\n' | '\r' => Some(KEY_RETURN),
            '\t' => Some(KEY_TAB),
            _ => None,
        };
        let full = units.len() + c.len_utf16() > MAX_EVENT_UTF16;
        if !units.is_empty() && (full || key.is_some()) {
            press(0, &units);
            units.clear();
        }
        match key {
            Some(key) => press(key, &[]),
            None => units.extend_from_slice(c.encode_utf16(&mut [0; 2])),
        }
    }
    if !units.is_empty() {
        press(0, &units);
    }
}

/// Presses a key. `units` replaces its text if not empty.
fn press(key: u16, units: &[u16]) {
    for down in [true, false] {
        let Some(event) = CGEvent::new_keyboard_event(None, key, down) else {
            return;
        };
        CGEvent::set_flags(Some(&event), CGEventFlags(0));
        if !units.is_empty() {
            // SAFETY: the pointer and length come from one slice. The call copies it.
            unsafe {
                CGEvent::keyboard_set_unicode_string(Some(&event), units.len() as _, units.as_ptr())
            };
        }
        post(event);
    }
}

/// All events of the viewer go through here, so that the privacy screen lets them pass.
fn post(event: CFRetained<CGEvent>) {
    let field = CGEventField::EventSourceUserData;
    CGEvent::set_integer_value_field(Some(&event), field, privacy::MARK);
    send(event);
}

#[cfg(not(test))]
fn send(event: CFRetained<CGEvent>) {
    CGEvent::post(
        objc2_core_graphics::CGEventTapLocation::HIDEventTap,
        Some(&event),
    );
}

/// Unit tests must never control the real desktop.
#[cfg(test)]
fn send(event: CFRetained<CGEvent>) {
    tests::POSTED.with_borrow_mut(|p| p.push(event));
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_app_kit::{NSEvent, NSEventPhase, NSEventType};
    use objc2_core_foundation::CGSize;
    use objc2_core_graphics::CGMainDisplayID;
    use std::cell::RefCell;

    thread_local! {
        pub static POSTED: RefCell<Vec<CFRetained<CGEvent>>> = const { RefCell::new(Vec::new()) };
    }

    fn posted() -> Vec<CFRetained<CGEvent>> {
        POSTED.take()
    }
    fn kind(e: &CGEvent) -> CGEventType {
        CGEvent::r#type(Some(e))
    }
    fn flags(e: &CGEvent) -> u64 {
        CGEvent::flags(Some(e)).0
    }
    fn field(e: &CGEvent, f: CGEventField) -> i64 {
        CGEvent::integer_value_field(Some(e), f)
    }
    fn keycode(e: &CGEvent) -> i64 {
        field(e, CGEventField::KeyboardEventKeycode)
    }
    fn text(e: &CGEvent) -> String {
        let (mut buf, mut len) = ([0u16; 64], 0);
        // SAFETY: the buffer has room for 64 units.
        unsafe { CGEvent::keyboard_get_unicode_string(Some(e), 64, &mut len, buf.as_mut_ptr()) };
        String::from_utf16(&buf[..len as usize]).unwrap()
    }
    fn input() -> Input {
        Input::new(CGMainDisplayID())
    }
    fn press_key(i: &mut Input, keycode: u16, down: bool) {
        i.handle(&ViewerMsg::Key { keycode, down });
    }
    fn click(i: &mut Input, button: u8, down: bool, clicks: u8) {
        i.handle(&ViewerMsg::PointerButton {
            button,
            down,
            clicks,
            x: 30000,
            y: 30000,
        });
    }

    #[test]
    fn maps_to_global_bounds_and_stays_inside() {
        let bounds = CGRect {
            origin: CGPoint {
                x: -1920.0,
                y: 100.0,
            },
            size: CGSize {
                width: 1920.0,
                height: 1080.0,
            },
        };
        let at = |x, y| map(bounds, x, y).map(|p| (p.x, p.y));
        assert_eq!(at(0, 0), Some((-1920.0, 100.0)));
        assert_eq!(at(65535, 65535), Some((-1.0, 1179.0)));
        let (x, y) = at(32768, 32768).unwrap();
        assert!((x + 960.5).abs() < 0.1 && (y - 639.5).abs() < 0.1);
        assert!(map(CGRect::ZERO, 1, 1).is_none());
    }

    #[test]
    fn tracks_left_and_right_modifiers() {
        let mut i = input();
        press_key(&mut i, 0x38, true);
        press_key(&mut i, 0x3C, true);
        press_key(&mut i, 0x38, false);
        press_key(&mut i, 0x00, true);
        press_key(&mut i, 0x3C, false);
        press_key(&mut i, 0x01, true);
        let e = posted();
        assert_eq!(
            e.iter().map(|e| flags(e)).collect::<Vec<_>>(),
            [0x20002, 0x20006, 0x20004, 0x20004, 0, 0]
        );
        assert_eq!(kind(&e[2]), CGEventType::FlagsChanged);
        assert_eq!(kind(&e[3]), CGEventType::KeyDown);
    }

    #[test]
    fn caps_lock_is_a_state() {
        let mut i = input();
        press_key(&mut i, 0x39, true);
        press_key(&mut i, 0x00, true);
        press_key(&mut i, 0x00, false);
        press_key(&mut i, 0x39, false);
        assert_eq!(
            posted().iter().map(|e| flags(e)).collect::<Vec<_>>(),
            [0x10000, 0x10000, 0x10000, 0]
        );
    }

    #[test]
    fn arrow_and_keypad_keys_have_their_class_flags() {
        let mut i = input();
        press_key(&mut i, 0x7B, true);
        press_key(&mut i, 0x52, true);
        let e = posted();
        let pad = CGEventFlags::MaskNumericPad.0;
        assert_eq!(flags(&e[0]), pad | CGEventFlags::MaskSecondaryFn.0);
        assert_eq!(flags(&e[1]), pad);
    }

    #[test]
    fn repeats_are_marked_and_unknown_releases_are_ignored() {
        let mut i = input();
        press_key(&mut i, 0x00, false);
        press_key(&mut i, 0x00, true);
        press_key(&mut i, 0x00, true);
        let repeat = |e: &CGEvent| field(e, CGEventField::KeyboardEventAutorepeat);
        assert_eq!(
            posted().iter().map(|e| repeat(e)).collect::<Vec<_>>(),
            [0, 1]
        );
    }

    #[test]
    fn drags_and_double_clicks() {
        let mut i = input();
        i.handle(&ViewerMsg::PointerMove { x: 0, y: 0 });
        press_key(&mut i, 0x37, true);
        click(&mut i, 0, true, 2);
        i.handle(&ViewerMsg::PointerMove { x: 65535, y: 65535 });
        click(&mut i, 0, false, 2);
        click(&mut i, 1, true, 0);
        click(&mut i, 7, true, 1);
        let e = posted();
        let kinds: Vec<_> = e.iter().map(|e| kind(e)).collect();
        assert_eq!(
            kinds,
            [
                CGEventType::MouseMoved,
                CGEventType::FlagsChanged,
                CGEventType::LeftMouseDown,
                CGEventType::LeftMouseDragged,
                CGEventType::LeftMouseUp,
                CGEventType::OtherMouseDown,
            ]
        );
        let clicks = |e: &CGEvent| field(e, CGEventField::MouseEventClickState);
        assert_eq!([clicks(&e[2]), clicks(&e[3]), clicks(&e[4])], [2, 2, 2]);
        assert_eq!(clicks(&e[5]), 1);
        assert_eq!(field(&e[5], CGEventField::MouseEventButtonNumber), 2);
        assert_eq!(flags(&e[2]), 0x100008);
        assert!(field(&e[3], CGEventField::MouseEventDeltaX) > 0);
        let b = CGDisplayBounds(CGMainDisplayID());
        let p = CGEvent::location(Some(&e[3]));
        assert_eq!(p.x, b.origin.x + b.size.width - 1.0);
    }

    #[test]
    fn a_pen_has_pressure_and_tilt_until_it_goes_up() {
        let mut i = input();
        let pen = |i: &mut Input, pressure| {
            i.handle(&ViewerMsg::Pen {
                pressure,
                tilt_x: 32767,
                tilt_y: 32767,
            })
        };
        pen(&mut i, 0);
        click(&mut i, 0, true, 1);
        pen(&mut i, 65535);
        i.handle(&ViewerMsg::PointerMove { x: 1, y: 1 });
        click(&mut i, 0, false, 1);
        i.handle(&ViewerMsg::PointerMove { x: 2, y: 2 });
        let e = posted();
        let kinds: Vec<_> = e.iter().map(|e| kind(e)).collect();
        assert_eq!(
            kinds,
            [
                CGEventType::TabletProximity,
                CGEventType::LeftMouseDown,
                CGEventType::LeftMouseDragged,
                CGEventType::LeftMouseUp,
                CGEventType::TabletProximity,
                CGEventType::MouseMoved,
            ]
        );
        let near = |e| field(e, CGEventField::TabletProximityEventEnterProximity);
        assert_eq!([near(&e[0]), near(&e[4])], [1, 0]);
        let value = |e: &CGEvent, f| CGEvent::double_value_field(Some(e), f);
        // AppKit reads this field, not TabletEventPointPressure.
        let pressure = |e| value(e, CGEventField::MouseEventPressure);
        assert_eq!([1, 2, 3].map(|n| pressure(&e[n])), [0.0, 1.0, 0.0]);
        assert_eq!(value(&e[2], CGEventField::TabletEventTiltX), 1.0);
        assert_eq!(value(&e[2], CGEventField::TabletEventTiltY), -1.0); // to the user
        let subtype = |e| field(e, CGEventField::MouseEventSubtype);
        assert_eq!([1, 2, 3, 5].map(|n| subtype(&e[n])), [1, 1, 1, 0]);
    }

    #[test]
    fn missing_display_blocks_presses_but_not_releases() {
        let mut i = input();
        click(&mut i, 0, true, 1);
        i.set_display(u32::MAX);
        i.handle(&ViewerMsg::PointerMove { x: 1, y: 1 });
        click(&mut i, 2, true, 1);
        click(&mut i, 0, false, 1);
        let kinds: Vec<_> = posted().iter().map(|e| kind(e)).collect();
        assert_eq!(
            kinds,
            [CGEventType::LeftMouseDown, CGEventType::LeftMouseUp]
        );
    }

    #[test]
    fn privacy_screen_lets_all_input_pass() {
        let mut i = input();
        press_key(&mut i, 0x37, true);
        press_key(&mut i, 0x08, true);
        i.handle(&ViewerMsg::Text("a\n".into()));
        i.handle(&ViewerMsg::PointerMove { x: 1, y: 1 });
        i.handle(&ViewerMsg::Scroll {
            dx: 0,
            dy: 1,
            phase: 0,
        });
        i.handle(&ViewerMsg::ReleaseAll);
        let e = posted();
        assert_eq!(e.len(), 10);
        let mark = CGEventField::EventSourceUserData;
        assert!(e.iter().all(|e| field(e, mark) == privacy::MARK));
    }

    #[test]
    fn scroll_uses_dom_sign() {
        input().handle(&ViewerMsg::Scroll {
            dx: 7,
            dy: i16::MIN,
            phase: 0,
        });
        let e = posted();
        let y = field(&e[0], CGEventField::ScrollWheelEventPointDeltaAxis1);
        let x = field(&e[0], CGEventField::ScrollWheelEventPointDeltaAxis2);
        assert_eq!((x, y), (-7, 32768));
    }

    #[test]
    fn scroll_has_phases_and_ends_on_release() {
        let mut i = input();
        for phase in 0..=6 {
            i.handle(&ViewerMsg::Scroll {
                dx: 0,
                dy: 1,
                phase,
            });
        }
        i.handle(&ViewerMsg::Scroll {
            dx: 0,
            dy: 1,
            phase: 2,
        });
        i.handle(&ViewerMsg::ReleaseAll);
        i.handle(&ViewerMsg::ReleaseAll);
        let phases: Vec<_> = posted()
            .iter()
            .map(|e| {
                (
                    field(e, CGEventField::ScrollWheelEventScrollPhase),
                    field(e, CGEventField::ScrollWheelEventMomentumPhase),
                )
            })
            .collect();
        let gesture = [(0, 0), (1, 0), (2, 0), (4, 0), (0, 1), (0, 2), (0, 3)];
        assert_eq!(phases, [&gesture[..], &[(2, 0), (4, 0)]].concat());
    }

    /// AppKit must read the events as a real pinch.
    #[test]
    fn pinch_is_a_magnify_event_and_ends_on_release() {
        let mut i = input();
        for (amount, phase) in [(0, 1), (-2500, 2)] {
            i.handle(&ViewerMsg::Pinch { amount, phase });
        }
        i.handle(&ViewerMsg::ReleaseAll);
        i.handle(&ViewerMsg::ReleaseAll);
        let seen: Vec<_> = posted()
            .iter()
            .map(|e| {
                let e = NSEvent::eventWithCGEvent(e).unwrap();
                assert_eq!(e.r#type(), NSEventType::Magnify);
                (e.magnification(), e.phase())
            })
            .collect();
        let want = [
            (0.0, NSEventPhase::Began),
            (-0.25, NSEventPhase::Changed),
            (0.0, NSEventPhase::Ended),
        ];
        assert_eq!(seen, want);
    }

    #[test]
    fn types_long_unicode_text_in_parts() {
        let line = "aé漢😀".repeat(50);
        input().handle(&ViewerMsg::Text(format!("{line}\r\n\tend")));
        let e = posted();
        let downs: Vec<_> = e
            .iter()
            .filter(|e| kind(e) == CGEventType::KeyDown)
            .collect();
        assert_eq!(e.len(), downs.len() * 2);
        assert!(e.iter().all(|e| flags(e) == 0));
        let n = downs.len();
        let typed: String = downs[..n - 3].iter().map(|e| text(e)).collect();
        assert_eq!(typed, line);
        assert_eq!(keycode(downs[n - 3]), 0x24);
        assert_eq!(keycode(downs[n - 2]), 0x30);
        assert_eq!(text(downs[n - 1]), "end");
    }

    #[test]
    fn releases_everything_on_release_all_and_drop() {
        for by_drop in [false, true] {
            let mut i = input();
            press_key(&mut i, 0x37, true);
            press_key(&mut i, 0x08, true);
            click(&mut i, 2, true, 1);
            posted();
            if by_drop {
                drop(i);
            } else {
                i.handle(&ViewerMsg::ReleaseAll);
                assert!(i.keys.is_empty() && i.buttons.is_empty());
            }
            let e = posted();
            let kinds: Vec<_> = e.iter().map(|e| kind(e)).collect();
            assert_eq!(
                kinds,
                [
                    CGEventType::RightMouseUp,
                    CGEventType::KeyUp,
                    CGEventType::FlagsChanged
                ]
            );
            assert_eq!(flags(&e[2]), 0);
        }
    }
}
