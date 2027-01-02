// More Mac displays, each in a window on another screen of this device. Only for browsers with the Window Management API.

import { decode, encode } from './proto.js';
import { Input, View } from './input.js';
import { HDR, Video } from './video.js';

export const hasMoreScreens = () => !!screen.isExtended && 'getScreenDetails' in window;

const MAX = 5; // as in the host
const CLICK = 'Click here for full screen';

/** One window with its Mac display. */
class Extra {
  win = null;
  id = 0; // the Mac display, 0 = not there yet
  input = null;
  #send;
  #on;
  screen;
  stream; // the number in the protocol
  state = 'wait'; // then 'add' (the Mac makes the display), 'on'
  #asked = false; // the stream started in this connection
  #video;
  #label;
  #codecs = 0;

  /**
   * `on`: as for `Screens`. `on.closed(this)`: the user closed the window.
   */
  constructor(send, on, stream, screen) {
    this.#send = send;
    this.#on = on;
    this.stream = stream;
    this.screen = screen;
  }

  /** Call in a click in the window `opener`. Returns false if the browser blocks the window. */
  open(opener) {
    const { availLeft, availTop, availWidth, availHeight } = this.screen;
    const win = opener.open('', '', `popup,left=${availLeft},top=${availTop},width=${availWidth},height=${availHeight}`);
    if (!win) return false;
    this.win = win;
    this.#build(win);
    return true;
  }

  #build(win) {
    const { document: doc } = win;
    const add = (tag, style) => {
      const element = doc.createElement(tag);
      Object.assign(element.style, { position: 'absolute', left: 0, top: 0, ...style });
      doc.body.append(element);
      return element;
    };
    doc.title = 'expose-desk';
    Object.assign(doc.body.style, { margin: 0, background: '#000', overflow: 'hidden' });
    const stage = add('div', { width: '100vw', height: '100vh', overflow: 'hidden', userSelect: 'none' });
    const canvas = add('canvas', {});
    stage.append(canvas);
    const sink = add('textarea', { width: '1px', height: '1px', opacity: 0, pointerEvents: 'none', resize: 'none' });
    this.#label = add('button', {
      width: '100vw', height: '100vh', border: 0, color: '#fff', background: '#000a', font: '20px system-ui',
    });
    this.#label.textContent = CLICK;
    this.#label.addEventListener('click', async () => {
      // With `screen`, Chrome permits one more window after this.
      await doc.documentElement.requestFullscreen({ screen: this.screen }).catch(() => this.#showLabel(false));
      this.#on.clicked(win);
    });
    this.stage = stage;

    const view = (this.view = new View());
    const draw = () => {
      view.stage = [win.innerWidth || 1, win.innerHeight || 1];
      view.layout();
      const { x, y, w, h } = view.rect;
      Object.assign(canvas.style, { width: `${w}px`, height: `${h}px`, transform: `translate(${x}px, ${y}px)` });
    };
    win.addEventListener('resize', draw);
    doc.addEventListener('fullscreenchange', () => {
      this.#showLabel(!doc.fullscreenElement);
      if (doc.fullscreenElement) win.navigator.keyboard?.lock?.().catch(() => {});
    });
    win.addEventListener('pagehide', () => {
      if (this.win !== win) return;
      this.close();
      this.#on.closed(this);
    });

    this.#video = new Video(canvas, this.sendExtra, {
      size(w, h) {
        view.video = [w, h];
        draw();
      },
      canvas() {},
      fallback: () => {
        this.#codecs = 1;
        this.#request();
      },
    });
    this.input = new Input((type, values) => (type.startsWith('Pointer') ? this.sendExtra : this.#send)(type, values), {
      over: this.#on.over,
      busy: this.#on.busy,
      paste: this.#on.paste,
      sync: this.#on.sync,
      sticky() {},
      composing() {},
    });
    this.input.swap = this.#on.swap();
    this.input.attach(stage, sink, view, win);
    this.input.start();
  }

  /** For messages about this display. */
  sendExtra = (type, values) => this.#send('Extra', { stream: this.stream, message: encode(type, values) });

  #showLabel(on) {
    this.#label.hidden = !on;
    this.#label.style.display = on ? '' : 'none';
  }

  /** Asks the Mac for a display with the shape of the screen. */
  add() {
    this.state = 'add';
    const { width, height } = this.screen;
    const [w, h] = this.#on.size([width, height]);
    this.#send('VirtualDisplayAdd', { w, h, fps: this.#on.stream().fps, hidpi: true, keep: false });
  }

  /** Shows this Mac display. */
  show(id) {
    this.state = 'on';
    this.id = id;
    if (!this.#asked) this.#request();
  }

  #request() {
    this.#asked = true;
    const { width, height, devicePixelRatio } = this.screen;
    const values = this.#on.stream();
    const side = Math.min(65535, Math.round(Math.max(width, height) * devicePixelRatio));
    const max = Math.min(values.limit || side, side);
    const codecs = this.#codecs || values.codecs & ~HDR;
    this.sendExtra('StreamRequest', { ...values, display: this.id, max_w: max, max_h: max, codecs, audio: false });
  }

  /** The settings changed. */
  restart() {
    if (this.state === 'on') this.#request();
  }

  receive(bytes) {
    if (this.state !== 'on') return;
    const msg = decode(bytes);
    if (msg.type === 'VideoConfig') this.#video.configure(msg);
    else if (msg.type === 'VideoFrame') this.#video.receive(msg);
  }

  /** The connection ended. The window stays, and the stream continues after the next login. */
  pause() {
    this.#asked = false;
    this.#video?.reset();
  }

  close() {
    const { win, id } = this;
    if (!win) return;
    this.win = null;
    this.input.stop();
    this.#video.reset();
    if (id) {
      this.sendExtra('StreamRequest', { display: 0, max_w: 0, max_h: 0, fps: 1, codecs: 1, max_kbps: 0, audio: false });
      this.#send('VirtualDisplayRemove', { display: id });
    }
    win.close();
  }
}

export class Screens {
  /** The windows. One Mac display is made at a time, so that each window gets the display with its shape. */
  all = [];
  #send;
  #on;
  #list = []; // the displays of the Mac
  #wanted = []; // the screens that must have a window
  #current; // the screen of the page
  #main; // the page itself, as an `Extra`: { win, stage, view, sendExtra }
  #known = []; // the ids before the last VirtualDisplayAdd

  /**
   * `on.size([w, h])`: the size in points for a screen. `on.stream()`: the values for StreamRequest.
   * `on.closed()`: the user closed a window. `on.swap()`: Ctrl acts as Cmd. `busy`, `paste` and `sync`: as for `Input`.
   */
  constructor(send, main, on) {
    this.#send = send;
    this.#main = { ...main, win: window, sendExtra: send };
    this.#on = {
      ...on,
      over: this.over,
      clicked: (win) => {
        this.#openMissing(win);
        this.displays(this.#list);
      },
      closed: (extra) => {
        this.#wanted = this.#wanted.filter((s) => s !== extra.screen);
        this.all = this.all.filter((e) => e !== extra);
        this.displays(this.#list); // a different window can wait for this one
        on.closed();
      },
    };
    addEventListener('pagehide', () => this.close());
  }

  /** Call in a click. Opens a window on each other screen, as many as the browser permits. */
  open({ screens, currentScreen }) {
    const known = (s) => this.#wanted.find(({ left, top }) => left === s.left && top === s.top) ?? s;
    this.#current = currentScreen;
    this.#wanted = screens.filter((s) => s !== currentScreen).map(known).slice(0, MAX);
    this.#openMissing(window);
  }

  #openMissing(opener) {
    for (const screen of this.missing) {
      let stream = 1;
      while (this.all.some((e) => e.stream === stream)) stream++;
      const extra = new Extra(this.#send, this.#on, stream, screen);
      if (!extra.open(opener)) return;
      this.all.push(extra);
    }
  }

  /** The screens without a window. */
  get missing() {
    return this.#wanted.filter((s) => this.all.every((e) => e.screen !== s));
  }

  /** During a drag, the first window gets the events also when the pointer is over a different one. */
  over = (e, from) => {
    if (e.clientX >= 0 && e.clientY >= 0 && e.clientX < from.innerWidth && e.clientY < from.innerHeight) return;
    for (const { win, stage, view, sendExtra } of [this.#main, ...this.all]) {
      // The browser has a title only at the top.
      const x = e.screenX - win.screenX - (win.outerWidth - win.innerWidth) / 2;
      const y = e.screenY - win.screenY - (win.outerHeight - win.innerHeight);
      if (win === from || x < 0 || y < 0 || x >= win.innerWidth || y >= win.innerHeight) continue;
      const { left, top } = stage.getBoundingClientRect();
      return [view.fraction(x - left, y - top), sendExtra];
    }
  };

  /** Puts the displays of the Mac in the same places as the screens. */
  #arrange() {
    const shown = this.all.filter((e) => e.state === 'on');
    if (!shown.length) return;
    const { left, top, width, height } = this.#current;
    const scale = this.#on.size([width, height])[0] / width;
    const list = new DataView(new ArrayBuffer(12 * shown.length));
    shown.forEach(({ id, screen }, i) => {
      list.setUint32(12 * i, id);
      list.setInt32(12 * i + 4, Math.round((screen.left - left) * scale));
      list.setInt32(12 * i + 8, Math.round((screen.top - top) * scale));
    });
    this.#send('ArrangeDisplays', { list: new Uint8Array(list.buffer) });
  }

  has = (id) => this.all.some((e) => e.id === id);

  /** The Mac sent its displays, or a window opened or closed. */
  displays(list) {
    this.#list = list;
    for (const extra of this.all.filter((e) => e.state === 'on')) {
      if (list.some((d) => d.id === extra.id)) extra.show(extra.id);
      else {
        extra.close();
        this.all = this.all.filter((e) => e !== extra);
      }
    }
    const adding = this.all.find((e) => e.state === 'add');
    const made = adding && list.find((d) => d.virtual && !d.fit && !this.#known.includes(d.id));
    if (made) adding.show(made.id);
    this.#arrange();
    if (adding && !made) return;
    // First, all real displays must mirror the fitted one.
    if (!list.some((d) => d.fit) || !list.every((d) => d.virtual)) return;
    this.#known = list.map((d) => d.id);
    this.all.find((e) => e.state === 'wait')?.add();
  }

  receive({ stream, message }) {
    this.all.find((e) => e.stream === stream)?.receive(message);
  }

  /** The connection ended. */
  pause() {
    for (const e of this.all) e.pause();
  }

  /** The settings changed. */
  restart() {
    for (const e of this.all) e.restart();
  }

  close() {
    this.#wanted = [];
    for (const e of this.all.splice(0)) e.close();
  }
}
