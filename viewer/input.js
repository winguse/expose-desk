// Mouse, scroll, keyboard and text. Also the position of the video on the page.

// KeyboardEvent.code for each macOS virtual key code, from 0x00. "-" is not used.
const CODES = `
KeyA KeyS KeyD KeyF KeyH KeyG KeyZ KeyX KeyC KeyV IntlBackslash KeyB KeyQ KeyW KeyE KeyR
KeyY KeyT Digit1 Digit2 Digit3 Digit4 Digit6 Digit5 Equal Digit9 Digit7 Minus Digit8 Digit0 BracketRight KeyO
KeyU BracketLeft KeyI KeyP Enter KeyL KeyJ Quote KeyK Semicolon Backslash Comma Slash KeyN KeyM Period
Tab Space Backquote Backspace - Escape MetaRight MetaLeft ShiftLeft CapsLock AltLeft ControlLeft ShiftRight AltRight ControlRight Fn
F17 NumpadDecimal - NumpadMultiply - NumpadAdd - NumLock - - - NumpadDivide NumpadEnter - NumpadSubtract F18
F19 NumpadEqual Numpad0 Numpad1 Numpad2 Numpad3 Numpad4 Numpad5 Numpad6 Numpad7 F20 Numpad8 Numpad9 IntlYen IntlRo NumpadComma
F5 F6 F7 F3 F8 F9 Lang2 F11 Lang1 F13 F16 F14 - F10 ContextMenu F12
- F15 Insert Home PageUp Delete F4 End F2 PageDown F1 ArrowLeft ArrowRight ArrowDown ArrowUp`;

export const KEYS = Object.create(null);
CODES.trim().split(/\s+/).forEach((code, i) => code !== '-' && (KEYS[code] = i));

const SWAP = { ControlLeft: 'MetaLeft', ControlRight: 'MetaRight', MetaLeft: 'ControlLeft', MetaRight: 'ControlRight' };
// A real keyboard changes these keys itself while Fn is down.
const FN = { Backspace: 'Delete', ArrowLeft: 'Home', ArrowRight: 'End', ArrowUp: 'PageUp', ArrowDown: 'PageDown' };
const MODIFIER = /^(Meta|Control|Alt|Shift|Fn)/;
const PUNCTUATION = {
  ' ': 'Space', '-': 'Minus', '=': 'Equal', '[': 'BracketLeft', ']': 'BracketRight', '\\': 'Backslash',
  ';': 'Semicolon', "'": 'Quote', ',': 'Comma', '.': 'Period', '/': 'Slash', '`': 'Backquote',
};

/** Key for one character on a US keyboard, for shortcuts from the soft keyboard. */
export function codeForChar(c) {
  if (/^[a-z]$/i.test(c)) return 'Key' + c.toUpperCase();
  return /^\d$/.test(c) ? 'Digit' + c : PUNCTUATION[c];
}

/** Scroll distance in pixels. */
export function wheelPixels(e, pageHeight) {
  const unit = [1, 16, pageHeight][e.deltaMode];
  return [e.deltaX * unit, e.deltaY * unit];
}

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

/** Fits the video in the stage, with zoom and pan. Positions are in stage pixels. */
export class View {
  stage = [1, 1];
  full = null; // the stage without the soft keyboard. It sets the scale.
  video = [16, 9];
  zoom = 1;
  rect = { x: 0, y: 0, w: 1, h: 1 };

  layout(x = this.rect.x, y = this.rect.y) {
    const [sw, sh] = this.stage;
    const [vw, vh] = this.video;
    const [fw, fh] = this.full ?? this.stage;
    const scale = Math.min(fw / vw, fh / vh) * this.zoom;
    const w = vw * scale;
    const h = vh * scale;
    const place = (pos, size, space) => (size <= space ? (space - size) / 2 : clamp(pos, space - size, 0));
    this.rect = { x: place(x, w, sw), y: place(y, h, sh), w, h };
  }

  /** Changes the zoom and keeps the point below (x, y). */
  zoomAt(x, y, factor) {
    const { rect } = this;
    const zoom = clamp(this.zoom * factor, 1, 8);
    const f = zoom / this.zoom;
    this.zoom = zoom;
    this.layout(x - (x - rect.x) * f, y - (y - rect.y) * f);
  }

  pan(dx, dy) {
    this.layout(this.rect.x + dx, this.rect.y + dy);
  }

  /** Pans so that a point (0 to 1) of the video is visible. */
  reveal([fx, fy], margin = 40) {
    const { x, y, w, h } = this.rect;
    const [sw, sh] = this.stage;
    const px = x + fx * w;
    const py = y + fy * h;
    this.pan(clamp(px, margin, sw - margin) - px, clamp(py, margin, sh - margin) - py);
  }

  /** The visible part of the video, 0 to 1, or null if all of it is visible. */
  part() {
    const { x, y, w, h } = this.rect;
    const [sw, sh] = this.stage;
    if (w <= sw + 1 && h <= sh + 1) return null;
    return { x: Math.max(0, -x / w), y: Math.max(0, -y / h), w: Math.min(1, sw / w), h: Math.min(1, sh / h) };
  }

  /** Stage pixels to a point of the video, 0 to 1. */
  fraction(x, y) {
    const r = this.rect;
    return [clamp((x - r.x) / r.w, 0, 1), clamp((y - r.y) / r.h, 0, 1)];
  }
}

/** A point of the video (0 to 1) to protocol units. */
export const toRemote = ([x, y]) => ({ x: Math.round(x * 65535), y: Math.round(y * 65535) });

/**
 * Size in points for a Mac display with the shape of this screen.
 * Mac windows need some space, so the short side has at least 640 points at zoom 1.
 */
export function fitSize([w, h], zoom = 1) {
  const [short, long] = [Math.min(w, h), Math.max(w, h)];
  const scale = Math.min(4096 / long, Math.max(320 / short, Math.max(1, 640 / short) / zoom));
  return [w, h].map((v) => Math.round((v * scale) / 2) * 2);
}

const MAX_TYPED = 500; // longer text goes through the clipboard
const BLANK = '\u200b'; // makes Backspace visible to the input event

export class Input {
  on = false;
  swap = false; // Ctrl acts as Cmd
  soft = false; // the soft keyboard is open
  local = false; // the user types in the password field of the page, not on the Mac
  pen = null; // values of the Pen message while a stylus touches
  sticky = new Set(); // modifiers held by the key bar
  #send;
  #handlers;
  #pressed = new Map();
  #buttons = new Set();
  #move = null;
  #moveTo; // sends #move
  #scroll = [0, 0];
  #phase = 0; // of #scroll
  #pinch = 0; // ln of the scale that the Mac does not have yet
  #pinchTimer = 0; // not 0 during a pinch
  #alt = false; // Option is down. The event of a pinch does not always tell it.
  #raf = 0;
  #pasteTimer = 0;
  #caps; // undefined until the first event
  #sentCaps;
  #win = globalThis; // the window of the stage

  /**
   * `handlers`: `busy()`, `paste(text)` (false if it cannot send), `sync()`, `sticky()`,
   * `composing(text)` for the text that an input method did not complete yet, and `over(e, win)`: if a drag is
   * over a different window, the `[point, send]` of that window. `zoom(x, y, factor)`: zoom the video, if that is possible.
   */
  constructor(send, handlers) {
    this.#send = send;
    this.#handlers = handlers;
  }

  /** `win`: the window of `stage`. */
  attach(stage, sink, view, win = window) {
    const { document } = win;
    this.#win = win;
    this.sink = sink;
    const at = (e) => {
      const r = stage.getBoundingClientRect();
      return this.#handlers.over?.(e, win) ?? [view.fraction(e.clientX - r.left, e.clientY - r.top)];
    };
    /** With Option, it zooms the video. Without, it goes to the Mac. */
    const pinch = (e, amount) => {
      if (!(e.altKey || this.#alt) || !this.#handlers.zoom) return this.pinch(amount);
      const r = stage.getBoundingClientRect();
      this.#handlers.zoom(e.clientX - r.left, e.clientY - r.top, Math.exp(amount));
    };
    stage.addEventListener('pointerdown', (e) => e.pointerType !== 'touch' && stage.setPointerCapture(e.pointerId));
    stage.addEventListener('pointermove', (e) => e.pointerType !== 'touch' && this.move(...at(e)));
    stage.addEventListener('mousedown', (e) => {
      e.preventDefault();
      sink.focus({ preventScroll: true });
      this.button(e.button, true, e.detail, ...at(e));
    });
    stage.addEventListener('mouseup', (e) => this.button(e.button, false, e.detail, ...at(e)));
    stage.addEventListener('contextmenu', (e) => e.preventDefault());
    stage.addEventListener(
      'wheel',
      (e) => {
        e.preventDefault();
        const [dx, dy] = wheelPixels(e, stage.clientHeight);
        // Browsers send a pinch on a trackpad as a wheel event with Ctrl, also if the user does not press Ctrl.
        const ctrl = [...this.#pressed.keys()].some((id) => id.startsWith('Control'));
        if (e.ctrlKey && !ctrl) pinch(e, -dy / 100);
        else this.scroll(dx, dy);
      },
      { passive: false },
    );
    // Only Safari has these events. On a touch screen, touch.js handles the pinch.
    if (!navigator.maxTouchPoints) {
      let last = 1;
      for (const type of ['gesturestart', 'gesturechange', 'gestureend']) {
        stage.addEventListener(type, (e) => {
          e.preventDefault();
          if (type === 'gesturechange') pinch(e, Math.log(e.scale / last));
          last = type === 'gesturechange' ? e.scale : 1;
        });
      }
    }

    win.addEventListener('keydown', (e) => this.keydown(e));
    win.addEventListener('keyup', (e) => this.keyup(e));
    win.addEventListener('blur', () => this.release());
    document.addEventListener('visibilitychange', () => document.hidden && this.release());

    this.#clearSink();
    sink.addEventListener('input', (e) => e.isComposing || this.#readSink());
    sink.addEventListener('compositionstart', () => (this.composing = true));
    sink.addEventListener('compositionupdate', (e) => this.#handlers.composing(e.data));
    sink.addEventListener('compositionend', () => {
      this.composing = false;
      this.#handlers.composing('');
      setTimeout(() => this.composing || this.#readSink());
    });
    document.addEventListener('paste', (e) => {
      if (!this.#mine(e)) return;
      e.preventDefault();
      // Without clipboard sync, a paste uses the clipboard of the Mac.
      this.#pasteText(this.#handlers.sync() ? e.clipboardData.getData('text/plain') : '');
    });
    // The browser gives the state of Caps Lock and Option only in events. Autofill events do not have it.
    for (const type of ['keydown', 'keyup', 'pointermove', 'pointerdown']) {
      win.addEventListener(type, (e) => {
        if (!e.getModifierState) return;
        this.#alt = e.altKey;
        this.capsLock(e.getModifierState('CapsLock'));
      }, true);
    }
  }

  move(point, send = this.#send) {
    this.#move = toRemote(point);
    this.#moveTo = send;
    this.#schedule();
  }

  /** `phase` as in the Scroll message. A start or an end goes to the Mac at once, also without a distance. */
  scroll(dx, dy, phase = 0) {
    if (phase !== this.#phase) this.#flush();
    this.#phase = phase;
    this.#scroll[0] += dx;
    this.#scroll[1] += dy;
    if (phase % 3 === 2 || !phase) this.#schedule();
    else this.#flush(true);
  }

  /** A pinch on a trackpad. `amount`: ln of the scale. Not all browsers tell the end, so a pause ends it. */
  pinch(amount) {
    if (!this.#pinchTimer) {
      this.#flush();
      this.#send('Pinch', { amount: 0, phase: 1 });
    }
    clearTimeout(this.#pinchTimer);
    this.#pinchTimer = setTimeout(() => {
      this.#flush();
      this.#pinchTimer = 0;
      this.#send('Pinch', { amount: 0, phase: 3 });
    }, 200);
    this.#pinch += amount;
    this.#schedule();
  }

  button(button, down, clicks, point, send = this.#send) {
    if (button > 2 || this.#buttons.has(button) === down) return;
    if (down) this.#buttons.add(button);
    else this.#buttons.delete(button);
    this.#move = null; // the button message has the position
    this.#flush();
    if (down && this.pen) send('Pen', this.pen);
    send('PointerButton', { button, down, clicks: clamp(clicks, 1, 255), ...toRemote(point) });
  }

  #schedule() {
    this.#raf ||= requestAnimationFrame(() => {
      this.#raf = 0;
      // On a slow network, keep only the newest position.
      if (this.#handlers.busy()) this.#schedule();
      else this.#flush();
    });
  }

  #flush(always = false) {
    if (this.#move && this.pen) this.#moveTo('Pen', this.pen);
    if (this.#move) this.#moveTo('PointerMove', this.#move);
    this.#move = null;
    if (this.#pinch) {
      this.#send('Pinch', { amount: clamp(Math.round(Math.expm1(this.#pinch) * 10000), -32768, 32767), phase: 2 });
      this.#pinch = 0;
    }
    const [dx, dy] = this.#scroll.map((v) => clamp(Math.trunc(v), -32768, 32767));
    if (!dx && !dy && !always) return;
    this.#send('Scroll', { dx, dy, phase: this.#phase });
    this.#scroll[0] -= dx;
    this.#scroll[1] -= dy;
  }

  #key(id, keycode, down) {
    this.#flush();
    if (down) this.#pressed.set(id, keycode);
    else this.#pressed.delete(id);
    this.#send('Key', { keycode, down });
  }

  /** False for events of the toolbar and the login form. */
  #mine(e) {
    return this.on && !this.local && (e.target === this.#win.document.body || e.target === this.sink);
  }

  /** Sends the state if the Mac does not have it. */
  capsLock(on) {
    this.#caps = on;
    if (!this.on || this.#sentCaps === on) return;
    this.#sentCaps = on;
    this.#send('Key', { keycode: KEYS.CapsLock, down: on });
  }

  /** Call after login. */
  start() {
    this.on = true;
    this.#sentCaps = undefined;
    if (this.#caps !== undefined) this.capsLock(this.#caps);
  }

  stop() {
    this.release();
    this.on = false;
  }

  keydown(e) {
    if (!this.#mine(e)) return;
    if (e.isComposing || e.keyCode === 229) return;
    this.#paste();
    // Soft keyboards can leave `code` empty. Names such as Enter are the same in `key`.
    let code = e.code in KEYS ? e.code : e.key;
    if (!(code in KEYS)) return;
    if (this.soft && e.key.length === 1 && !e.metaKey && !e.ctrlKey && !e.altKey) return; // arrives as text
    if (code === 'CapsLock') return; // see capsLock()
    if (this.swap) code = SWAP[code] ?? code;
    if (this.sticky.has('Fn')) code = FN[code] ?? code;
    const held = [...this.#pressed.values()];
    if (code === 'KeyV' && (held.includes(KEYS.MetaLeft) || held.includes(KEYS.MetaRight))) {
      // Let the browser give its clipboard to the paste event, then send V.
      this.#pasteTimer = setTimeout(() => this.#paste(), 150);
      return;
    }
    e.preventDefault();
    if (code === 'Tab') this.#switchApps();
    if (e.repeat && MODIFIER.test(code)) return;
    this.#key(e.code || code, KEYS[code], true);
    if (!MODIFIER.test(code)) this.releaseSticky();
  }

  /** The browser cannot always get Cmd+Tab, so Option+Tab does the same: Cmd replaces the held Option. */
  #switchApps() {
    for (const [id, keycode] of [...this.#pressed]) {
      if (!id.startsWith('Alt') || keycode === KEYS.MetaLeft) continue;
      this.#key(id, keycode, false);
      this.#key(id, KEYS.MetaLeft, true);
    }
  }

  keyup(e) {
    this.#paste();
    const id = e.code || e.key;
    if (!this.#pressed.has(id)) return;
    e.preventDefault();
    // macOS browsers send no keyup for keys released while Cmd is down.
    if (id.startsWith('Meta')) {
      for (const [other, keycode] of this.#pressed) {
        if (!MODIFIER.test(other) && !other.startsWith('bar:')) this.#key(other, keycode, false);
      }
    }
    this.#key(id, this.#pressed.get(id), false);
  }

  /** Pastes on the Mac through its clipboard. */
  #pasteText(text) {
    if (this.#handlers.paste(text) === false) {
      clearTimeout(this.#pasteTimer);
      this.#pasteTimer = 0;
    } else if (!this.#paste()) this.shortcut('MetaLeft', 'KeyV');
  }

  /** Sends the V key that waits for the paste event. */
  #paste() {
    if (!this.#pasteTimer) return false;
    clearTimeout(this.#pasteTimer);
    this.#pasteTimer = 0;
    this.tap('KeyV');
    return true;
  }

  tap(code) {
    this.tapHeld(code);
    this.releaseSticky();
  }

  /** The modifiers of the key bar stay down. */
  tapHeld(code) {
    if (this.sticky.has('Fn')) code = FN[code] ?? code;
    this.#key('tap', KEYS[code], true);
    this.#key('tap', KEYS[code], false);
  }

  /** Modifiers, then one key. */
  shortcut(...codes) {
    const key = codes.pop();
    for (const code of codes) this.#key('shortcut ' + code, KEYS[code], true);
    this.tap(key);
    for (const code of codes.reverse()) this.#key('shortcut ' + code, KEYS[code], false);
  }

  /** Holds a modifier until the next key, or releases it. */
  toggleSticky(code) {
    const down = !this.sticky.has(code);
    if (down) this.sticky.add(code);
    else this.sticky.delete(code);
    this.#key('bar:' + code, KEYS[code], down);
    this.#handlers.sticky();
  }

  releaseSticky() {
    for (const code of [...this.sticky]) this.toggleSticky(code);
  }

  text(text) {
    this.#flush();
    const code = this.sticky.size && codeForChar(text);
    if (code) return this.tap(code);
    if (text.length > MAX_TYPED) return this.#pasteText(text);
    text.split('\n').forEach((line, i) => {
      if (i) this.tap('Enter');
      if (line) this.#send('Text', { text: line });
    });
  }

  #readSink() {
    const { value } = this.sink;
    this.#clearSink();
    if (!this.on || this.local) return;
    if (!value.startsWith(BLANK)) this.tap('Backspace');
    const text = value.replaceAll(BLANK, '');
    if (text) this.text(text);
  }

  #clearSink() {
    this.sink.value = BLANK;
    this.sink.setSelectionRange(1, 1);
  }

  release() {
    clearTimeout(this.#pasteTimer);
    this.#pasteTimer = 0;
    this.#pressed.clear();
    this.#buttons.clear();
    this.pen = null;
    this.#move = null;
    this.#scroll = [0, 0];
    clearTimeout(this.#pinchTimer);
    this.#pinchTimer = this.#pinch = 0;
    this.sticky.clear();
    this.#send('ReleaseAll');
    this.#handlers.sticky();
    if (this.on) this.start(); // sends the Caps Lock state again
  }
}
