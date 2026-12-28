// The windows of the Mac, one icon for each. They are in the bar, in place of the buttons.

export const DOUBLE_TAP = 250; // ms

export class Apps {
  #strip;
  #on;
  #list = [];
  #icons = new Map(); // app: { name, url }
  #tap = 0; // the timer of a tap that can become a double tap

  /**
   * `on.activate(window)`: the user selected an icon. `on.double()`: a double tap.
   * `on.apps(list)`: the apps of the windows, `{ name, url }`, the active one first.
   */
  constructor(strip, on) {
    this.#strip = strip;
    this.#on = on;
    strip.addEventListener('mousedown', (e) => e.preventDefault()); // the keys continue to go to the Mac
    strip.addEventListener('click', (e) => this.#click(e));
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
    const active = list.find((w) => w.front)?.app;
    const ids = new Set([active, ...list.map((w) => w.app)]);
    this.#on.apps([...ids].map((id) => this.#icons.get(id)).filter(Boolean));
  }

  reset() {
    for (const { url } of this.#icons.values()) URL.revokeObjectURL(url);
    this.#icons.clear();
    clearTimeout(this.#tap);
    this.#tap = 0;
    this.set([]);
  }

  #click(e) {
    if (this.#tap) {
      clearTimeout(this.#tap);
      this.#tap = 0;
      return this.#on.double();
    }
    const id = this.#list[[...this.#strip.children].indexOf(e.target.closest('button'))]?.id;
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
