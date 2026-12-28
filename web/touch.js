// Touch gestures: tap = click, long press or two-finger tap = right click, one finger = drag,
// long press and move = drag, tap then touch and move = drag, two fingers = scroll (x or y) or pinch zoom,
// three fingers = tap or swipe, app.js selects the action. index.html has the list for the user.
// As a trackpad, one finger moves the pointer without the button.
// As a touch screen, one finger pans a picture that is larger than the stage. If all of it is visible, the pointer
// goes to the finger without the button. A drag near an edge pans too. A tap before a movement changes nothing.
// Direct: the mouse button is down while one finger touches, so a finger or a stylus can draw.
// An Apple Pencil also sends its pressure and tilt, and the hand on the screen does nothing.

const SLOP = 8; // pixels before a touch becomes a movement
const PINCH = 24;
const SWIPE = 40;
const LANDING = 150; // ms for three fingers to arrive, also if the first ones move already
const LONG_PRESS = 450;
const SCREEN_PRESS = 650; // touch screen: longer, because a finger can rest before it pans
const EDGE = 44; // touch screen: pixels from an edge where a drag pans
const EDGE_SPEED = 14; // pixels for each frame, at the edge
const DOUBLE_TAP = 350;
const CONTACT = 80; // direct: ms for a second finger to arrive before the button goes down
const MAX_SPEED = 3; // trackpad: slow movements are exact, fast ones go further
const FRAME = 16;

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

const STEP = 18; // pixels for one arrow key
const REPEAT_AFTER = 400; // ms, then as a key that stays down
const REPEAT = 70;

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
  touchscreen = false; // one finger moves the picture or the pointer
  direct = false; // one finger is the mouse button
  scrollSpeed = 1;
  cursor = [0.5, 0.5];
  #view;
  #input;
  #redraw;
  #three;
  #state = 'idle'; // press, armed, move, pan, drag, two, scroll, pinch, three, done
  #began; // time of the first finger
  #clicks; // of the drag
  #again; // this touch comes directly after a tap at the same place
  #start;
  #last;
  #timer;
  #axis;
  #speed; // of the scroll, pixels for each ms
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
    if (this.#state === 'idle') this.#began = now;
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
        }, this.touchscreen ? SCREEN_PRESS : LONG_PRESS);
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
      else if (this.touchscreen && this.#view.part()) this.#state = 'pan';
    }
    if (this.#state === 'pan') {
      this.#view.pan(p.x - this.#last.x, p.y - this.#last.y);
      this.#last = p;
      this.#redraw();
      return;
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
    if (points.length < 2) return;
    const m = measure(points);
    if (this.#state === 'two') {
      if (Math.abs(m.d - this.#start.d) > PINCH) this.#state = 'pinch';
      else if (distance(m, this.#start) > SLOP) {
        if (this.touchscreen) this.#input.move(this.#target(this.#start)); // scroll what is below the fingers
        this.#startScroll(m);
      } else return;
    }
    if (this.#state === 'pinch') {
      this.#view.zoomAt(this.#last.x, this.#last.y, m.d / this.#last.d);
      this.#view.pan(m.x - this.#last.x, m.y - this.#last.y);
      this.#redraw();
    } else if (this.#state === 'scroll') {
      const d = this.#last[this.#axis] - m[this.#axis];
      const now = performance.now();
      this.#speed = (this.#speed + d / Math.max(4, now - this.#time)) / 2;
      this.#time = now;
      this.#scroll(d);
    }
    this.#last = m;
  }

  end(points) {
    if (this.#state === 'drag' && this.#start.pen && points[0]?.pen) return; // the hand went up, not the pen
    clearTimeout(this.#timer);
    if (this.#state === 'press') this.#click(0);
    else if (this.#state === 'armed') this.#click(2);
    else if (this.#state === 'two') this.#click(2);
    else if (this.#state === 'three') this.#three('tap');
    else if (this.#state === 'drag') this.#release();
    else if (this.#state === 'scroll' && performance.now() - this.#time < 50) this.#glide();
    this.#state = points.length ? 'done' : 'idle';
  }

  cancel() {
    clearTimeout(this.#timer);
    if (this.#state === 'drag') this.#release();
    this.#state = 'idle';
  }

  #press() {
    this.#state = 'drag';
    this.#clicks = this.direct && this.#again ? this.#tap.clicks + 1 : 1;
    this.#input.pen = this.#start.pen;
    this.#input.button(0, true, this.#clicks, this.#target(this.#start));
    if (this.touchscreen) this.#timer = setTimeout(() => this.#edgePan(), FRAME);
  }

  /** Pans while a drag is near an edge, also if the finger does not move. */
  #edgePan() {
    this.#timer = setTimeout(() => this.#edgePan(), FRAME);
    const near = (space) => Math.min(1, Math.max(0, 1 - space / EDGE));
    const { x, y } = this.#last;
    const [w, h] = this.#view.stage;
    const before = this.#view.rect;
    this.#view.pan((near(x) - near(w - x)) * EDGE_SPEED, (near(y) - near(h - y)) * EDGE_SPEED);
    const { rect } = this.#view;
    if (rect.x === before.x && rect.y === before.y) return;
    this.#input.move(this.#target(this.#last));
    this.#redraw();
  }

  #release() {
    this.#input.button(0, false, this.#clicks, this.#target(this.#last));
    this.#input.pen = null;
    // A slow tap can be the first half of a double click.
    if (this.direct && distance(this.#last, this.#start) < SLOP) {
      this.#tap = { time: performance.now(), x: this.#start.x, y: this.#start.y, clicks: this.#clicks };
    }
  }

  #startScroll(p) {
    this.#state = 'scroll';
    this.#axis = Math.abs(p.x - this.#start.x) > Math.abs(p.y - this.#start.y) ? 'x' : 'y';
    this.#speed = 0;
    this.#time = performance.now();
  }

  #scroll(d) {
    d *= this.scrollSpeed;
    if (this.#axis === 'x') this.#input.scroll(d, 0);
    else this.#input.scroll(0, d);
  }

  /** Continues the scroll after the fingers go up. The next touch stops it. */
  #glide() {
    if (Math.abs(this.#speed) < 0.05) return;
    this.#scroll(this.#speed * FRAME);
    this.#speed *= 0.95;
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
