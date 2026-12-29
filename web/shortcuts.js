// The list of shortcuts. The user can change it, and this device remembers it.

import { KEYS } from './input.js';

const SAVED = 'expose-desk shortcuts';
const SYMBOLS = { ControlLeft: '⌃', AltLeft: '⌥', ShiftLeft: '⇧', MetaLeft: '⌘' };
const NAMES = {
  Enter: 'Return', Escape: 'Esc', Backspace: 'Delete', Delete: 'Fn Delete', PageUp: 'Page Up', PageDown: 'Page Down',
  ArrowLeft: '←', ArrowRight: '→', ArrowUp: '↑', ArrowDown: '↓', Minus: '-', Equal: '=', BracketLeft: '[', BracketRight: ']',
  Backslash: '\\', Semicolon: ';', Quote: "'", Comma: ',', Period: '.', Slash: '/', Backquote: '`',
};

/** The keys that a shortcut can have, letters first. */
export const CHOICES = [
  ...Object.keys(KEYS).filter((c) => /^Key/.test(c)).sort(),
  ...Object.keys(KEYS).filter((c) => /^Digit/.test(c)).sort(),
  'Space', 'Tab', 'Home', 'End', ...Object.keys(NAMES),
  ...Array.from({ length: 12 }, (_, i) => `F${i + 1}`),
];

/** `[name, codes]`. The codes are modifiers, then one key. */
export const DEFAULTS = [
  ['Undo', 'MetaLeft KeyZ'],
  ['Redo', 'ShiftLeft MetaLeft KeyZ'],
  ['Cut', 'MetaLeft KeyX'],
  ['Copy', 'MetaLeft KeyC'],
  ['Paste', 'MetaLeft KeyV'],
  ['Find', 'MetaLeft KeyF'],
  ['Save', 'MetaLeft KeyS'],
  ['Select all', 'MetaLeft KeyA'],
  ['Back', 'MetaLeft BracketLeft'],
  ['Forward', 'MetaLeft BracketRight'],
  ['Zoom in', 'MetaLeft Equal'],
  ['Zoom out', 'MetaLeft Minus'],
  ['Settings', 'MetaLeft Comma'],
  ['Close', 'MetaLeft KeyW'],
  ['Hide', 'MetaLeft KeyH'],
  ['Quit', 'MetaLeft KeyQ'],
  ['', 'Home'],
  ['', 'End'],
  ['', 'PageUp'],
  ['', 'PageDown'],
  ['', 'Delete'],
];
export const keyName = (code) => NAMES[code] ?? code.replace(/^(Key|Digit)/, '');
export const symbols = (combo) => combo.split(' ').map((code) => SYMBOLS[code] ?? keyName(code)).join('');

/** `run(combo)`: the user selected a shortcut. */
export function showShortcuts({ list, edit, form, key, name, reset }, run) {
  let shortcuts = JSON.parse(localStorage.getItem(SAVED)) ?? DEFAULTS;
  const show = () => {
    const editing = !form.hidden;
    list.replaceChildren(
      ...shortcuts.map((shortcut) => {
        const [title, combo] = shortcut;
        const button = document.createElement('button');
        const hint = document.createElement('small');
        button.type = 'button';
        hint.textContent = editing ? '✕' : title && symbols(combo);
        button.append(title || symbols(combo), ' ', hint);
        if (editing) button.ariaLabel = `Remove ${title || symbols(combo)}`;
        button.addEventListener('click', () => (editing ? save(shortcuts.filter((s) => s !== shortcut)) : run(combo)));
        return button;
      }),
    );
  };
  const save = (next) => {
    shortcuts = next;
    localStorage.setItem(SAVED, JSON.stringify(shortcuts));
    show();
  };
  key.append(...CHOICES.map((code) => new Option(keyName(code), code)));
  edit.addEventListener('click', () => {
    form.hidden = !form.hidden;
    edit.textContent = form.hidden ? 'Edit' : 'Done';
    show();
  });
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const modifiers = [...form.querySelectorAll('input:checked')].map((box) => box.value);
    save([[name.value.trim(), [...modifiers, key.value].join(' ')], ...shortcuts]);
    name.value = '';
  });
  reset.addEventListener('click', () => {
    localStorage.removeItem(SAVED);
    shortcuts = DEFAULTS;
    show();
  });
  show();
}
