// The strip of windows below the menu: three icons wide, and it turns without an end.

const SLOT = 48; // pixels for one icon, as in style.css
const SLOP = 6; // pixels before a touch becomes a swipe
const NOTCH = 100; // pixels of the mouse wheel for one icon

/** Distance of an icon from the middle, in icons. With 3 or fewer icons, the strip does not turn. */
export function offset(i, pos, n) {
  const d = i - pos;
  return n > 3 ? d - n * Math.round(d / n) : d;
}

export class Apps {
  #box;
  #strip;
  #title;
  #activate;
  #list = [];
  #next = null; // a list that came during a swipe
  #icons = new Map(); // app: { name, url }
  #pos = 0; // the icon in the middle. It can be between two icons, and outside of 0 to n.
  #target = 0;
  #raf = 0;
  #drag = null;
  #swiped = false;
  #wheel = 0;

  /** `activate(window)` runs when the user selects an icon. */
  constructor(box, strip, title, activate) {
    this.#box = box;
    this.#strip = strip;
    this.#title = title;
    this.#activate = activate;
    box.addEventListener('mousedown', (e) => e.preventDefault()); // the keys continue to go to the Mac
    strip.addEventListener('pointerdown', (e) => this.#start(e));
    strip.addEventListener('pointermove', (e) => this.#move(e));
    for (const type of ['pointerup', 'pointercancel']) addEventListener(type, () => this.#end());
    strip.addEventListener(
      'wheel',
      (e) => {
        e.preventDefault();
        const d = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
        this.#jump(this.#pos + (e.deltaMode ? Math.sign(d) : d / NOTCH));
        clearTimeout(this.#wheel);
        this.#wheel = setTimeout(() => this.#go(Math.round(this.#pos)), 120);
      },
      { passive: false },
    );
  }

  icon({ app, name, png }) {
    this.#icons.set(app, { name, url: URL.createObjectURL(new Blob([png], { type: 'image/png' })) });
  }

  set(list) {
    if (this.#drag) return void (this.#next = list);
    const front = (l) => l.find((w) => w.front)?.id;
    const wanted = front(list) === front(this.#list) ? this.#middle?.id : front(list);
    const same = list.length === this.#list.length && list.every((w, i) => w.id === this.#list[i].id);
    this.#list = list;
    if (!same) this.#strip.replaceChildren(...list.map((w) => this.#button(w)));
    list.forEach((w, i) => {
      const button = this.#strip.children[i];
      const { name } = this.#icons.get(w.app) ?? {};
      button.title = w.title || name || '';
      button.setAttribute('aria-label', [name, w.title].filter(Boolean).join(': '));
      button.setAttribute('aria-current', w.front);
    });
    this.#box.hidden = !list.length;
    const i = Math.max(0, list.findIndex((w) => w.id === wanted));
    if (same) this.#go(this.#pos + offset(i, this.#pos, list.length));
    else this.#jump(i);
  }

  reset() {
    for (const { url } of this.#icons.values()) URL.revokeObjectURL(url);
    this.#icons.clear();
    this.#drag = this.#next = null;
    this.set([]);
  }

  get #middle() {
    const n = this.#list.length;
    return this.#list[((Math.round(this.#pos) % n) + n) % n];
  }

  #button({ id, app }) {
    const button = document.createElement('button');
    const image = document.createElement('img');
    button.type = 'button';
    image.src = this.#icons.get(app)?.url ?? 'icon.png';
    image.alt = '';
    image.draggable = false;
    button.append(image);
    button.addEventListener('click', () => {
      if (this.#swiped) return;
      const n = this.#list.length;
      this.#go(this.#pos + offset(this.#list.findIndex((w) => w.id === id), this.#pos, n));
      this.#activate(id);
    });
    return button;
  }

  #limit(pos) {
    const n = this.#list.length;
    return n > 3 ? pos : Math.min(Math.max(0, n - 1), Math.max(0, pos));
  }

  #jump(pos) {
    this.#pos = this.#target = this.#limit(pos);
    this.#draw();
  }

  /** Turns to an icon. */
  #go(pos) {
    this.#target = this.#limit(Math.round(pos));
    this.#raf ||= requestAnimationFrame(() => this.#step());
  }

  #step() {
    this.#raf = 0;
    const d = this.#target - this.#pos;
    if (Math.abs(d) < 0.01) return this.#jump(this.#target);
    this.#pos += d * 0.25;
    this.#draw();
    this.#raf = requestAnimationFrame(() => this.#step());
  }

  #draw() {
    const n = this.#list.length;
    [...this.#strip.children].forEach((button, i) => {
      const d = offset(i, this.#pos, n);
      button.hidden = Math.abs(d) >= 2;
      button.className = Math.abs(d) <= 0.5 ? 'middle' : '';
      button.style.transform = `translateX(${(d + 1) * SLOT}px)`;
    });
    const w = this.#middle;
    this.#title.textContent = w ? w.title || this.#icons.get(w.app)?.name || '' : '';
  }

  #start(e) {
    this.#swiped = false;
    this.#drag = { x: e.clientX, pos: this.#pos, last: e.clientX, time: e.timeStamp, speed: 0 };
  }

  #move(e) {
    const drag = this.#drag;
    if (!drag) return;
    if (!this.#swiped) {
      if (Math.abs(e.clientX - drag.x) < SLOP) return;
      this.#swiped = true;
      this.#strip.setPointerCapture(e.pointerId);
    }
    drag.speed = (e.clientX - drag.last) / Math.max(4, e.timeStamp - drag.time); // pixels for each ms
    drag.last = e.clientX;
    drag.time = e.timeStamp;
    this.#jump(drag.pos - (e.clientX - drag.x) / SLOT);
  }

  #end() {
    if (!this.#drag) return;
    const { speed } = this.#drag;
    this.#drag = null;
    if (this.#swiped) this.#go(this.#pos - (speed * 200) / SLOT);
    if (this.#next) this.set(this.#next);
    this.#next = null;
  }
}
