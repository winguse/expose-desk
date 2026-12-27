// Touch gestures: tap = click, long press or two-finger tap = right click, long press and move = drag,
// one finger = move the pointer, two fingers = scroll (x or y) or pinch zoom.

const SLOP = 8; // pixels before a touch becomes a movement
const PINCH = 24;
const LONG_PRESS = 450;
const DOUBLE_TAP = 350;
const MAX_SPEED = 3; // trackpad: slow movements are exact, fast ones go further
const FRAME = 16;

const distance = (a, b) => Math.hypot(a.x - b.x, a.y - b.y);
const measure = ([a, b]) => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2, d: distance(a, b) });

export class Touch {
  trackpad = false; // false: the pointer goes to the finger
  cursor = [0.5, 0.5];
  #view;
  #input;
  #redraw;
  #state = 'idle'; // press, armed, move, drag, two, scroll, pinch, done
  #start;
  #last;
  #timer;
  #axis;
  #speed; // of the scroll, pixels for each ms
  #time;
  #tap = { time: -DOUBLE_TAP, x: 0, y: 0, clicks: 0 };

  constructor(view, input, redraw) {
    this.#view = view;
    this.#input = input;
    this.#redraw = redraw;
  }

  attach(stage) {
    const listen = (type, run) =>
      stage.addEventListener(
        type,
        (e) => {
          e.preventDefault();
          const r = stage.getBoundingClientRect();
          run([...e.touches].map((t) => ({ x: t.clientX - r.left, y: t.clientY - r.top })));
        },
        { passive: false },
      );
    listen('touchstart', (points) => this.start(points));
    listen('touchmove', (points) => this.move(points));
    listen('touchend', (points) => this.end(points));
    listen('touchcancel', () => this.cancel());
  }

  start(points) {
    clearTimeout(this.#timer);
    if (this.#state === 'drag') return;
    if (points.length === 1) {
      this.#state = 'press';
      this.#start = this.#last = points[0];
      this.#timer = setTimeout(() => {
        this.#state = 'armed';
        globalThis.navigator?.vibrate?.(10);
      }, LONG_PRESS);
    } else if (points.length === 2 && this.#state !== 'done') {
      this.#state = 'two';
      this.#start = this.#last = measure(points);
    } else this.#state = 'done';
  }

  move(points) {
    const p = points[0];
    if (this.#state === 'press' || this.#state === 'armed') {
      if (distance(p, this.#start) < SLOP) return;
      clearTimeout(this.#timer);
      const drag = this.#state === 'armed';
      this.#state = drag ? 'drag' : 'move';
      if (drag) this.#input.button(0, true, 1, this.#target(this.#start));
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
      this.#input.move(this.#target(p));
      return;
    }
    if (points.length < 2) return;
    const m = measure(points);
    if (this.#state === 'two') {
      if (Math.abs(m.d - this.#start.d) > PINCH) this.#state = 'pinch';
      else if (distance(m, this.#start) > SLOP) {
        this.#state = 'scroll';
        this.#axis = Math.abs(m.x - this.#start.x) > Math.abs(m.y - this.#start.y) ? 'x' : 'y';
        this.#speed = 0;
        this.#time = performance.now();
      }
      else return;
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
    clearTimeout(this.#timer);
    if (this.#state === 'press') this.#click(0);
    else if (this.#state === 'armed') this.#click(2);
    else if (this.#state === 'two') this.#click(2);
    else if (this.#state === 'drag') this.#input.button(0, false, 1, this.#target(this.#last));
    else if (this.#state === 'scroll' && performance.now() - this.#time < 50) this.#glide();
    this.#state = points.length ? 'done' : 'idle';
  }

  cancel() {
    clearTimeout(this.#timer);
    if (this.#state === 'drag') this.#input.button(0, false, 1, this.#target(this.#last));
    this.#state = 'idle';
  }

  #scroll(d) {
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
    const again = button === 0 && time - this.#tap.time < DOUBLE_TAP && distance(this.#start, this.#tap) < 30;
    const clicks = again ? this.#tap.clicks + 1 : 1;
    this.#tap = { time: button === 0 ? time : -DOUBLE_TAP, x, y, clicks };
    const target = this.#target(this.#start);
    this.#input.button(button, true, clicks, target);
    this.#input.button(button, false, clicks, target);
  }
}
