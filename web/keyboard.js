// The height above the soft keyboard of an iPhone, for a home screen app.
//
// After a rotation, iOS often reports only the bar above the keyboard (about 68 pixels), and not the keyboard, until
// the user starts the app again. So this remembers the height of the keyboard for each orientation.

// The usual part of the screen that the keyboard and its bar cover. From an iPhone 15 Pro.
const UPRIGHT = 0.465;
const SIDEWAYS = 0.715;
const RANGE = 0.13; // other sizes are not a keyboard
const STABLE = 700; // ms. During a movement, the values are between the old and the new ones.

export class Keyboard {
  page = 0; // height without the keyboard
  covered = 0; // height of the keyboard
  #saved; // width of the page: { page, covered }
  #pages = {}; // width of the page: height without the keyboard, in this session
  #last = {};
  #rotated = false;

  /** `saved`: from an earlier session. */
  constructor(saved = {}) {
    this.#saved = saved;
  }

  /**
   * The visible height. `height`: what iOS reports. `typing`: a text field has the focus.
   * `screen`: the short and the long side. `save(saved)`: there is a new correct height.
   */
  visible({ width, height, typing, screen: [short, long], now }, save) {
    const last = this.#last;
    if (last.width && last.width !== width) this.#rotated = true;
    if (last.width !== width || last.height !== height || last.typing !== typing) this.#last = { width, height, typing, since: now };
    const stable = now - this.#last.since >= STABLE;
    const sideways = width > short;
    const most = sideways ? short : long;
    const saved = this.#saved[width];
    if (!typing) {
      // The first value is better than none, if the keyboard opens immediately.
      if ((stable || !this.#pages[width]) && height > most * 0.8 && height <= most) this.#pages[width] = height;
      this.page = this.#pages[width] ?? height;
      this.covered = 0;
      return height;
    }
    this.page = this.#pages[width] ?? saved?.page ?? most;
    const usual = sideways ? SIDEWAYS : UPRIGHT;
    const reported = this.page - height;
    const possible = Math.abs(reported / most - usual) < RANGE;
    if (this.#pages[width] && possible && stable && (!this.#rotated || !saved) && (saved?.covered !== reported || saved.page !== this.page)) {
      this.#saved[width] = { page: this.page, covered: reported };
      save(this.#saved);
    }
    // After a rotation, a possible value can still be too small by the bar.
    this.covered =
      possible && !this.#rotated ? reported : Math.max(possible ? reported : 0, saved?.covered ?? Math.round(most * usual));
    return this.page - this.covered;
  }
}
