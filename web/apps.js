// The windows of the Mac, one icon for each. They are in the bar, in place of the buttons.

export const DOUBLE_TAP = 250; // ms
const LONG_PRESS = 450;
const SLOP = 8; // pixels

export class Apps {
  #strip;
  #on;
  #list = [];
  #icons = new Map(); // app: { name, url }
  #last = new Map(); // app: its window that was active last
  #tap = 0; // the timer of a tap that can become a double tap
  #press = 0; // the timer of a long press
  #held = false; // this press opened the menu, so its click does nothing

  /**
   * `on.activate(window)`: the user selected an icon. `on.double()`: a double tap.
   * `on.menu(window, button)`: a long press or a right click.
   * `on.apps(list)`: the apps of the windows, `{ name, url }`, the active one first.
   */
  constructor(strip, on) {
    this.#strip = strip;
    this.#on = on;
    strip.addEventListener('mousedown', (e) => e.preventDefault()); // the keys continue to go to the Mac
    strip.addEventListener('click', (e) => this.#click(e));
    let start;
    strip.addEventListener('pointerdown', (e) => {
      start = e;
      this.#held = false;
      clearTimeout(this.#press);
      if (!e.button) this.#press = setTimeout(() => this.#menu(e), LONG_PRESS);
    });
    strip.addEventListener('pointermove', (e) => {
      if (this.#press && Math.hypot(e.clientX - start.clientX, e.clientY - start.clientY) > SLOP) this.#endPress();
    });
    for (const type of ['pointerup', 'pointercancel', 'pointerleave']) strip.addEventListener(type, () => this.#endPress());
    strip.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      if (!this.#held) this.#menu(e); // Android also sends this event for a long press
    });
  }

  icon({ app, name, png }) {
    this.#icons.set(app, { name, url: URL.createObjectURL(new Blob([png], { type: 'image/png' })) });
  }

  set(list) {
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
    const front = list.find((w) => w.front);
    if (front) this.#last.set(front.app, front.id);
    const active = front?.app;
    const ids = new Set([active, ...list.map((w) => w.app)]);
    this.#on.apps([...ids].map((id) => this.#icons.get(id)).filter(Boolean));
  }

  /** Activates the next app of the list, and after the last one the first. */
  next() {
    const list = this.#list;
    const apps = [...new Set(list.map((w) => w.app))];
    const active = list.find((w) => w.front)?.app;
    const app = apps[(apps.indexOf(active) + 1) % apps.length];
    if (app === active) return;
    const next = list.find((w) => w.id === this.#last.get(app)) ?? list.find((w) => w.app === app);
    // The Mac answers late, and the user can tap again before that.
    for (const w of list) w.front = w === next;
    this.#on.activate(next.id);
  }

  reset() {
    this.#last.clear();
    for (const { url } of this.#icons.values()) URL.revokeObjectURL(url);
    this.#icons.clear();
    clearTimeout(this.#tap);
    this.#tap = 0;
    this.set([]);
  }

  #endPress() {
    clearTimeout(this.#press);
    this.#press = 0;
  }

  #window(button) {
    return this.#list[[...this.#strip.children].indexOf(button)]?.id;
  }

  #menu({ target }) {
    this.#endPress();
    const button = target.closest('button');
    const id = this.#window(button);
    if (id === undefined) return;
    this.#held = true;
    this.#on.menu(id, button);
  }

  #click(e) {
    if (this.#held) return;
    if (this.#tap) {
      clearTimeout(this.#tap);
      this.#tap = 0;
      return this.#on.double();
    }
    const id = this.#window(e.target.closest('button'));
    this.#tap = setTimeout(() => {
      this.#tap = 0;
      if (id !== undefined) this.#on.activate(id);
    }, DOUBLE_TAP);
  }

  #button({ app }) {
    const button = document.createElement('button');
    const image = document.createElement('img');
    button.type = 'button';
    image.src = this.#icons.get(app)?.url ?? 'icon.png';
    image.alt = '';
    image.draggable = false;
    button.append(image);
    return button;
  }
}
