// Touch gestures: tap = click, long press or two-finger tap = right click, one finger = drag,
// long press and move = drag, tap then touch and move = drag, two fingers = scroll (x or y) or pinch zoom,
// three fingers = tap or swipe, app.js selects the action. index.html has the list for the user.
// As a trackpad, one finger moves the pointer without the button.
// As a touch screen, one finger moves the content of the Mac, which stays below it, and a flick lets it glide.
// The scroll has phases, so macOS handles it as a gesture. A tap before a movement changes nothing.
// Direct: the mouse button is down while one finger touches, so a finger or a stylus can draw.
// An Apple Pencil also sends its pressure and tilt, and the hand on the screen does nothing.

const SLOP = 8; // pixels before a touch becomes a movement
const PINCH = 24;
const SWIPE = 40;
const LANDING = 150; // ms for three fingers to arrive, also if the first ones move already
const LONG_PRESS = 450;
const DOUBLE_TAP = 350;
const CONTACT = 80; // direct: ms for a second finger to arrive before the button goes down
const MAX_SPEED = 3; // trackpad: slow movements are exact, fast ones go further
const FRAME = 16;
const GLIDE = 0.95; // speed that stays after each frame
const SCREEN_GLIDE = 0.968; // touch screen: as on iOS

const distance = (a, b) => Math.hypot(a.x - b.x, a.y - b.y);
const measure = ([a, b]) => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2, d: distance(a, b) });
const middle = ([a, b, c]) => ({ x: (a.x + b.x + c.x) / 3, y: (a.y + b.y + c.y) / 3 });

/** Pressure and tilt of an Apple Pencil for the Pen message. Only Safari has these values. */
export function penOf({ force, altitudeAngle, azimuthAngle }) {
  const tilt = (side) => Math.round((Math.atan(side / Math.tan(altitudeAngle)) / (Math.PI / 2)) * 32767);
  return {
    pressure: Math.round(Math.min(1, force) * 65535),
    tilt_x: tilt(Math.cos(azimuthAngle)),
    tilt_y: tilt(Math.sin(azimuthAngle)),
  };
}

const STEP = 36; // pixels for one arrow key
const REPEAT_AFTER = 400; // ms, then as a key that stays down
const REPEAT = 200;

/**
 * One button for the four arrow keys. Each step of a drag is one key, also after a change of the direction. If the
 * finger stops, the last key repeats. `key(code)`: press it. `done()`: the drag ended.
 */
export function dragArrows(button, key, done) {
  let from = null; // where the next step starts
  let timer = 0;
  const repeat = (code) => {
    key(code);
    timer = setTimeout(repeat, REPEAT, code);
  };
  button.addEventListener('pointerdown', (e) => {
    if (e.button || from) return;
    button.setPointerCapture(e.pointerId);
    from = [e.clientX, e.clientY];
  });
  button.addEventListener('pointermove', (e) => {
    if (!from) return;
    const [dx, dy] = [e.clientX - from[0], e.clientY - from[1]];
    const across = Math.abs(dx) > Math.abs(dy);
    const way = across ? dx : dy;
    const steps = Math.trunc(Math.abs(way) / STEP);
    if (!steps) return;
    const code = across ? (way > 0 ? 'ArrowRight' : 'ArrowLeft') : way > 0 ? 'ArrowDown' : 'ArrowUp';
    for (let i = 0; i < steps; i++) key(code);
    const used = Math.sign(way) * steps * STEP;
    from = across ? [from[0] + used, e.clientY] : [e.clientX, from[1] + used]; // a drag is never exactly straight
    clearTimeout(timer);
    timer = setTimeout(repeat, REPEAT_AFTER, code);
  });
  button.addEventListener('lostpointercapture', () => {
    clearTimeout(timer);
    from = null;
    done();
  });
}

export class Touch {
  trackpad = false; // false: the pointer goes to the finger
  touchscreen = false; // one finger scrolls, and the content stays below it
  direct = false; // one finger is the mouse button
  width = 0; // of the display, in Mac points
  scrollSpeed = 1;
  cursor = [0.5, 0.5];
  #view;
  #input;
  #redraw;
  #three;
  #state = 'idle'; // press, armed, move, drag, two, scroll, pinch, three, done
  #began; // time of the first finger
  #clicks; // of the drag
  #again; // this touch comes directly after a tap at the same place
  #start;
  #last;
  #timer;
  #lock; // the axis that does not scroll, or null
  #speed; // of the scroll, pixels for each ms
  #factor; // of the scroll, from the finger to the Mac
  #phase = 0; // of the scroll as a touch screen, for the Scroll message
  #caught; // this touch stopped a glide
  #time;
  #tap = { time: -DOUBLE_TAP, x: 0, y: 0, clicks: 0 };

  /** `three` gets 'tap', 'up', 'down', 'left' or 'right' for three fingers. */
  constructor(view, input, redraw, three) {
    this.#view = view;
    this.#input = input;
    this.#redraw = redraw;
    this.#three = three;
  }

  attach(stage) {
    const listen = (type, run) =>
      stage.addEventListener(
        type,
        (e) => {
          e.preventDefault();
          const r = stage.getBoundingClientRect();
          const at = (t) => ({ x: t.clientX - r.left, y: t.clientY - r.top });
          const pens = this.direct ? [...e.touches].filter((t) => t.touchType === 'stylus') : [];
          run(pens.length ? pens.map((t) => ({ ...at(t), pen: penOf(t) })) : [...e.touches].map(at));
        },
        { passive: false },
      );
    listen('touchstart', (points) => this.start(points));
    listen('touchmove', (points) => this.move(points));
    listen('touchend', (points) => this.end(points));
    listen('touchcancel', () => this.cancel());
  }

  start(points) {
    if (this.#state === 'drag') {
      if (!points[0].pen || this.#start.pen) return;
      this.#release(); // the hand came before the pen
    }
    clearTimeout(this.#timer);
    const now = performance.now();
    if (this.#state === 'idle') {
      this.#began = now;
      this.#caught = this.#phase === 5;
    }
    this.#stopScroll();
    if (points.length === 1) {
      this.#state = 'press';
      this.#start = this.#last = points[0];
      this.#again = now - this.#tap.time < DOUBLE_TAP && distance(this.#start, this.#tap) < 30;
      if (points[0].pen) this.#press();
      else if (this.direct) this.#timer = setTimeout(() => this.#press(), CONTACT);
      else
        this.#timer = setTimeout(() => {
          this.#state = 'armed';
          globalThis.navigator?.vibrate?.(10);
        }, LONG_PRESS);
    } else if (points.length === 2 && this.#state !== 'done') {
      this.#state = 'two';
      this.#start = this.#last = measure(points);
    } else if (
      points.length === 3 &&
      (['idle', 'press', 'two'].includes(this.#state) || (this.#state !== 'done' && now - this.#began < LANDING))
    ) {
      this.#state = 'three';
      this.#start = middle(points);
    } else this.#state = 'done';
  }

  move(points) {
    const p = points[0];
    if (this.#state === 'press' || this.#state === 'armed') {
      if (distance(p, this.#start) < SLOP) return;
      clearTimeout(this.#timer);
      const drag = this.#state === 'armed' || (this.trackpad ? this.#again : !this.touchscreen);
      this.#state = 'move';
      if (drag) this.#press();
      else if (this.touchscreen) this.#startScroll(p, this.width / this.#view.rect.w);
    }
    if (this.#state === 'move' || this.#state === 'drag') {
      if (this.trackpad) {
        const { w, h } = this.#view.rect;
        const speed = Math.min(MAX_SPEED, 1 + distance(p, this.#last) / 12);
        const add = (v, d) => Math.min(1, Math.max(0, v + d * speed));
        this.cursor = [
          add(this.cursor[0], (p.x - this.#last.x) / w),
          add(this.cursor[1], (p.y - this.#last.y) / h),
        ];
        this.#view.reveal(this.cursor);
        this.#redraw();
      }
      this.#last = p;
      this.#input.pen = p.pen;
      this.#input.move(this.#target(p));
      return;
    }
    if (this.#state === 'three') {
      const m = middle(points);
      const [dx, dy] = [m.x - this.#start.x, m.y - this.#start.y];
      if (Math.hypot(dx, dy) < SWIPE) return;
      this.#state = 'done';
      this.#three(Math.abs(dx) > Math.abs(dy) ? (dx < 0 ? 'left' : 'right') : dy < 0 ? 'up' : 'down');
      return;
    }
    if (points.length < 2 && this.#state !== 'scroll') return;
    const m = points.length < 2 ? p : measure(points);
    if (this.#state === 'two') {
      if (Math.abs(m.d - this.#start.d) > PINCH) this.#state = 'pinch';
      else if (distance(m, this.#start) > SLOP) this.#startScroll(m, this.scrollSpeed);
      else return;
    }
    if (this.#state === 'pinch') {
      this.#view.zoomAt(this.#last.x, this.#last.y, m.d / this.#last.d);
      this.#view.pan(m.x - this.#last.x, m.y - this.#last.y);
      this.#redraw();
    } else if (this.#state === 'scroll') {
      const d = { x: this.#last.x - m.x, y: this.#last.y - m.y };
      if (this.#lock) d[this.#lock] = 0;
      const now = performance.now();
      const ms = Math.max(4, now - this.#time);
      this.#speed = { x: (this.#speed.x + d.x / ms) / 2, y: (this.#speed.y + d.y / ms) / 2 };
      this.#time = now;
      this.#scroll(d);
    }
    this.#last = m;
  }

  end(points) {
    if (this.#state === 'drag' && this.#start.pen && points[0]?.pen) return; // the hand went up, not the pen
    clearTimeout(this.#timer);
    if (this.#state === 'press') {
      if (!this.#caught) this.#click(0);
    }
    else if (this.#state === 'armed') this.#click(2);
    else if (this.#state === 'two') this.#click(2);
    else if (this.#state === 'three') this.#three('tap');
    else if (this.#state === 'drag') this.#release();
    else if (this.#state === 'scroll') {
      this.#stopScroll();
      if (performance.now() - this.#time < 50) this.#glide(this.touchscreen ? 4 : 0);
    }
    this.#state = points.length ? 'done' : 'idle';
  }

  cancel() {
    clearTimeout(this.#timer);
    if (this.#state === 'drag') this.#release();
    this.#stopScroll();
    this.#state = 'idle';
  }

  #press() {
    this.#state = 'drag';
    this.#clicks = this.direct && this.#again ? this.#tap.clicks + 1 : 1;
    this.#input.pen = this.#start.pen;
    this.#input.button(0, true, this.#clicks, this.#target(this.#start));
  }

  #release() {
    this.#input.button(0, false, this.#clicks, this.#target(this.#last));
    this.#input.pen = null;
    // A slow tap can be the first half of a double click.
    if (this.direct && distance(this.#last, this.#start) < SLOP) {
      this.#tap = { time: performance.now(), x: this.#start.x, y: this.#start.y, clicks: this.#clicks };
    }
  }

  #startScroll(p, factor) {
    this.#state = 'scroll';
    this.#factor = factor;
    if (this.touchscreen) {
      this.#input.move(this.#target(this.#start)); // the Mac scrolls what is below the pointer
      this.#lock = null;
      this.#phase = 1;
    } else this.#lock = Math.abs(p.x - this.#start.x) > Math.abs(p.y - this.#start.y) ? 'y' : 'x';
    this.#speed = { x: 0, y: 0 };
    this.#time = performance.now();
  }

  #scroll({ x, y }) {
    this.#input.scroll(x * this.#factor, y * this.#factor, this.#phase);
    if (this.#phase % 3 === 1) this.#phase++; // began, now it continues
  }

  /** Ends the phase of a scroll or of its glide. */
  #stopScroll() {
    if (this.#phase) this.#input.scroll(0, 0, this.#phase + 1);
    this.#phase = 0;
  }

  /** Continues the scroll after the fingers go up. The next touch stops it. */
  #glide(phase = this.#phase) {
    const { x, y } = this.#speed;
    if (Math.hypot(x, y) < 0.05) return this.#stopScroll();
    this.#phase = phase;
    this.#scroll({ x: x * FRAME, y: y * FRAME });
    const slower = phase ? SCREEN_GLIDE : GLIDE;
    this.#speed = { x: x * slower, y: y * slower };
    this.#timer = setTimeout(() => this.#glide(), FRAME);
  }

  #target(p) {
    if (!this.trackpad) this.cursor = this.#view.fraction(p.x, p.y);
    return this.cursor;
  }

  #click(button) {
    const time = performance.now();
    const { x, y } = this.#start;
    const clicks = button === 0 && this.#again ? this.#tap.clicks + 1 : 1;
    this.#tap = { time: button === 0 ? time : -DOUBLE_TAP, x, y, clicks };
    const target = this.#target(this.#start);
    this.#input.button(button, true, clicks, target);
    this.#input.button(button, false, clicks, target);
  }
}
