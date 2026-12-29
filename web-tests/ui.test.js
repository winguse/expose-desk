import test, { mock } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { Input, KEYS, View, codeForChar, fitSize, toRemote, wheelPixels } from '../web/input.js';
import { Touch, dragArrows, penOf } from '../web/touch.js';
import { Apps } from '../web/apps.js';
import { Files } from '../web/files.js';
import { iceServers, joiner, split, STUN } from '../web/direct.js';
import { CHOICES, DEFAULTS, symbols } from '../web/shortcuts.js';
import { Details, lines, pairOf } from '../web/stats.js';
import { Keyboard } from '../web/keyboard.js';
import { codecString } from '../web/video.js';

const read = (name) => readFileSync(new URL('../web/' + name, import.meta.url), 'utf8');

test('key codes are the macOS virtual key codes', () => {
  // From HIToolbox/Events.h
  const expected = {
    KeyA: 0x00, KeyV: 0x09, KeyB: 0x0b, KeyR: 0x0f, Digit6: 0x16, Digit5: 0x17, Digit0: 0x1d, KeyO: 0x1f, KeyP: 0x23, Enter: 0x24,
    Backslash: 0x2a, Period: 0x2f, Tab: 0x30, Space: 0x31, Backquote: 0x32, Backspace: 0x33, Escape: 0x35, MetaRight: 0x36,
    MetaLeft: 0x37, ShiftLeft: 0x38, CapsLock: 0x39, AltLeft: 0x3a, ControlLeft: 0x3b, ShiftRight: 0x3c, AltRight: 0x3d,
    ControlRight: 0x3e, F17: 0x40, NumpadDecimal: 0x41, NumpadMultiply: 0x43, NumpadAdd: 0x45, NumLock: 0x47, NumpadDivide: 0x4b,
    NumpadEnter: 0x4c, NumpadSubtract: 0x4e, F18: 0x4f, F19: 0x50, NumpadEqual: 0x51, Numpad0: 0x52, Numpad7: 0x59, F20: 0x5a,
    Numpad8: 0x5b, IntlYen: 0x5d, NumpadComma: 0x5f, F5: 0x60, F3: 0x63, F9: 0x65, Lang2: 0x66, F11: 0x67, Lang1: 0x68, F13: 0x69,
    F16: 0x6a, F14: 0x6b, F10: 0x6d, F12: 0x6f, F15: 0x71, Insert: 0x72, Home: 0x73, PageUp: 0x74, Delete: 0x75, F4: 0x76, End: 0x77,
    F2: 0x78, PageDown: 0x79, F1: 0x7a, ArrowLeft: 0x7b, ArrowRight: 0x7c, ArrowDown: 0x7d, ArrowUp: 0x7e,
  };
  for (const [code, value] of Object.entries(expected)) assert.equal(KEYS[code], value, code);
  assert.equal(codeForChar('c'), 'KeyC');
  assert.equal(codeForChar('7'), 'Digit7');
  assert.equal(codeForChar('é'), undefined);
});

test('letterbox mapping, zoom and pan', () => {
  const v = new View();
  v.stage = [1000, 1000];
  v.video = [2000, 1000];
  v.layout();
  assert.deepEqual(v.rect, { x: 0, y: 250, w: 1000, h: 500 });
  assert.deepEqual(toRemote(v.fraction(500, 500)), { x: 32768, y: 32768 });
  assert.deepEqual(toRemote(v.fraction(-5, 100)), { x: 0, y: 0 });
  assert.deepEqual(toRemote(v.fraction(1000, 750)), { x: 65535, y: 65535 });
  // At zoom 4 the video is 4000 x 2000, so it fills the stage and the point stays.
  const before = v.fraction(300, 500);
  v.zoomAt(300, 500, 4);
  v.fraction(300, 500).forEach((f, i) => assert.ok(Math.abs(f - before[i]) < 1e-9));
  v.pan(1e6, -1e6);
  assert.deepEqual(v.rect, { x: 0, y: -1000, w: 4000, h: 2000 });
  v.reveal([1, 1]);
  assert.equal(v.rect.x, -3000);
  v.zoomAt(0, 0, 0.01);
  assert.equal(v.zoom, 1);
  assert.equal(v.rect.y, 250);
  assert.deepEqual(wheelPixels({ deltaMode: 1, deltaX: 0, deltaY: -3 }, 500), [0, -48]);
});

test('the visible part, for the map', () => {
  const v = new View();
  v.stage = [400, 400];
  v.video = [800, 400];
  v.layout();
  assert.equal(v.part(), null);
  v.zoomAt(0, 0, 4); // 1600 x 800
  v.layout(-600, -200);
  assert.deepEqual(v.part(), { x: 0.375, y: 0.25, w: 0.25, h: 0.5 });
  v.pan(-1e6, 1e6); // not outside of the picture
  assert.deepEqual(v.part(), { x: 0.75, y: 0, w: 0.25, h: 0.5 });
});

test('messages in chunks for the direct connection', () => {
  const got = [];
  const join = joiner((m) => got.push(m));
  const messages = [1, 16384, 16385, 100000].map((n) => Uint8Array.from({ length: n }, (_, i) => i % 251));
  for (const m of messages) split(m).forEach(join);
  assert.deepEqual(got, messages);
  assert.deepEqual(split(messages[2]).map((c) => [c[0], c.length]), [[0, 16385], [1, 2]]);
});

test('graph lines have a gap where there are no samples', () => {
  const samples = [0, 1000, 30000, 31000].map((time) => ({ time, fps: 30, delay: time ? 5 : null }));
  assert.deepEqual(lines(samples, 'fps', 60000, 60).map((l) => l.map(([x]) => Math.round(x * 60))), [[0, 1], [30, 31]]);
  assert.equal(lines(samples, 'fps', 60000, 60)[0][0][1], 0.5);
  assert.equal(lines(samples, 'delay', 60000, 60)[0].length, 1);
  const history = Object.assign(Object.create(Details.prototype), { samples: [] });
  for (let time = 0; time <= 90000; time += 1000) history.add({ time });
  assert.equal(history.samples[0].time, 30000);
});

test('addresses of the direct connection', () => {
  const report = new Map(
    [
      { id: 'T', type: 'transport', selectedCandidatePairId: 'P' },
      { id: 'P', type: 'candidate-pair', localCandidateId: 'L', remoteCandidateId: 'R' },
      { id: 'L', type: 'local-candidate', candidateType: 'srflx', networkType: 'wifi' },
      { id: 'R', type: 'remote-candidate', candidateType: 'host', address: 'fd00::1', port: 5 },
    ].map((s) => [s.id, s]),
  );
  assert.deepEqual(pairOf(report), { here: 'public', mac: 'local', macAddress: '[fd00::1]:5', network: 'wifi' });
  assert.equal(pairOf(new Map()), null);
});

test('STUN and TURN servers from the text of the user', () => {
  assert.deepEqual(iceServers(''), { ice: [], mac: '', turn: false });
  assert.deepEqual(iceServers('turns:T.example:443?transport=tcp me Pass:1\n\n stun:a.example \nb.example:19302'), {
    ice: [
      { urls: 'turns:t.example:443?transport=tcp', username: 'me', credential: 'Pass:1' },
      { urls: 'stun:a.example' },
      { urls: 'stun:b.example:19302' },
    ],
    mac: 'a.example:3478 b.example:19302 T.example:443',
    turn: true,
  });
  assert.equal(iceServers(STUN).mac, 'stun.cloudflare.com:3478 stun.l.google.com:19302');
  assert.throws(() => iceServers('turn:a.example only-user'));
});

test('fit size and soft keyboard', () => {
  assert.deepEqual(fitSize([390, 760]), [640, 1248]);
  assert.deepEqual(fitSize([760, 390]), [1248, 640]);
  assert.deepEqual(fitSize([1440, 900]), [1440, 900]);
  // A larger zoom gives fewer points, thus larger text. The shape stays the same at the limits.
  assert.deepEqual(fitSize([390, 760], 2), [320, 624]);
  assert.deepEqual(fitSize([390, 760], 0.5), [1280, 2494]);
  assert.deepEqual(fitSize([2560, 1440], 0.5), [4096, 2304]);
  assert.deepEqual(fitSize([800, 500], 2), [512, 320]);
  const v = new View();
  v.full = [400, 800];
  v.stage = [400, 400]; // the keyboard covers the lower half
  v.video = [640, 1280];
  v.layout();
  assert.deepEqual(v.rect, { x: 0, y: 0, w: 400, h: 800 });
  v.reveal([0.5, 1]);
  assert.equal(v.rect.y, -400);
});

test('touch gestures', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  const calls = [];
  const view = new View();
  view.stage = [1000, 1000];
  view.video = [100, 100];
  view.layout();
  const input = {
    button: (b, down, clicks, [x, y]) => calls.push([down ? 'down' : 'up', b, clicks, x, y]),
    move: ([x, y]) => calls.push(['move', x, y]),
    scroll: (x, y, phase) => calls.push(['scroll', x, y, ...(phase ? [phase] : [])]),
  };
  const touch = new Touch(view, input, () => {}, (gesture) => calls.push([gesture]));
  const take = () => calls.splice(0);
  const p = (x, y) => ({ x, y });

  touch.start([p(100, 200)]);
  touch.end([]);
  touch.start([p(101, 200)]);
  touch.end([]);
  assert.deepEqual(take().map((c) => c.slice(0, 3)), [['down', 0, 1], ['up', 0, 1], ['down', 0, 2], ['up', 0, 2]]);

  touch.start([p(500, 500)]);
  mock.timers.tick(500);
  touch.end([]);
  assert.deepEqual(take(), [['down', 2, 1, 0.5, 0.5], ['up', 2, 1, 0.5, 0.5]]);

  touch.start([p(500, 500)]);
  mock.timers.tick(500);
  touch.move([p(600, 500)]);
  touch.end([]);
  assert.deepEqual(take(), [['down', 0, 1, 0.5, 0.5], ['move', 0.6, 0.5], ['up', 0, 1, 0.6, 0.5]]);

  touch.start([p(100, 100), p(200, 100)]);
  touch.move([p(104, 80), p(204, 80)]); // mostly vertical, so x is not used
  touch.end([p(100, 80)]);
  touch.move([p(300, 80)]);
  touch.end([]);
  const scrolls = take();
  assert.deepEqual(scrolls[0], ['scroll', 0, 20]);
  assert.ok(scrolls.length > 1 && scrolls.every(([type, dx, dy]) => type === 'scroll' && dx === 0 && dy > 0), 'glides');
  touch.start([p(1, 1)]); // stops the glide
  mock.timers.tick(100);
  assert.deepEqual(take(), []);
  touch.cancel();

  touch.start([p(400, 500), p(600, 500)]);
  touch.end([p(400, 500)]);
  touch.end([]);
  assert.deepEqual(take().map((c) => c.slice(0, 2)), [['down', 2], ['up', 2]]);

  touch.start([p(400, 500), p(600, 500)]);
  touch.move([p(300, 500), p(700, 500)]);
  touch.end([]);
  assert.equal(view.zoom, 2);
  assert.deepEqual(take(), []);
  view.zoomAt(0, 0, 0.1);

  // One finger that moves: drag from the place where it landed.
  touch.start([p(600, 600)]);
  touch.move([p(700, 600)]);
  touch.end([]);
  assert.deepEqual(take(), [['down', 0, 1, 0.6, 0.6], ['move', 0.7, 0.6], ['up', 0, 1, 0.7, 0.6]]);

  // Tap, then touch and move: drag. The first tap is a normal click.
  touch.start([p(300, 300)]);
  touch.end([]);
  touch.start([p(300, 300)]);
  touch.move([p(400, 300)]);
  touch.end([]);
  assert.deepEqual(take(), [
    ['down', 0, 1, 0.3, 0.3], ['up', 0, 1, 0.3, 0.3],
    ['down', 0, 1, 0.3, 0.3], ['move', 0.4, 0.3], ['up', 0, 1, 0.4, 0.3],
  ]);

  // The fingers arrive and leave one after the other.
  const three = (dx, dy, early = 0) => {
    const at = (x, y) => [p(300 + x, 500 + y), p(400 + x, 500 + y), p(500 + x, 500 + y)];
    touch.start(at(0, 0).slice(0, 1));
    touch.start(at(0, 0).slice(0, 2));
    if (early) touch.move(at(0, early).slice(0, 2));
    touch.start(at(0, early));
    for (const part of [0.5, 1, 2]) touch.move(at(dx * part, early + dy * part));
    touch.end(at(dx, dy).slice(0, 2));
    touch.end(at(dx, dy).slice(0, 1));
    touch.end([]);
    return take();
  };
  assert.deepEqual(three(0, 0), [['tap']]);
  assert.deepEqual(three(5, -60), [['up']]);
  assert.deepEqual(three(5, 60), [['down']]);
  assert.deepEqual(three(-60, 5), [['left']]);
  assert.deepEqual(three(60, 5), [['right']]);
  assert.deepEqual(three(0, -60, -10), [['scroll', 0, 10], ['up']]); // two fingers moved before the third came

  touch.scrollSpeed = 6;
  touch.start([p(100, 100), p(200, 100)]);
  touch.move([p(100, 80), p(200, 80)]);
  touch.cancel();
  assert.deepEqual(take(), [['scroll', 0, 120]]);

  // Touch screen: one finger moves the content below it in all directions. The next touch stops the glide, and is not
  // a click.
  touch.touchscreen = true;
  touch.width = 2000; // 2 points for each pixel
  touch.start([p(500, 500)]);
  touch.move([p(490, 480)]);
  touch.move([p(490, 470)]);
  touch.end([]);
  mock.timers.tick(16);
  const flick = take();
  assert.deepEqual(flick.slice(0, 4), [['move', 0.5, 0.5], ['scroll', 20, 40, 1], ['scroll', 0, 20, 2], ['scroll', 0, 0, 3]]);
  assert.deepEqual(flick.slice(4).map((c) => c[3]), [4, 5]);
  touch.start([p(500, 500)]);
  touch.end([]);
  assert.deepEqual(take(), [['scroll', 0, 0, 6]]);
  // The glide ends without a touch too.
  touch.start([p(500, 500)]);
  touch.move([p(500, 480)]);
  touch.end([]);
  for (let i = 0; i < 300; i++) mock.timers.tick(16);
  assert.deepEqual(take().at(-1), ['scroll', 0, 0, 6]);
  // A second finger ends the scroll.
  touch.start([p(500, 500)]);
  touch.move([p(500, 480)]);
  touch.start([p(500, 480), p(600, 480)]);
  touch.cancel();
  assert.deepEqual(take(), [['move', 0.5, 0.5], ['scroll', 0, 40, 1], ['scroll', 0, 0, 3]]);
  // Tap, then touch and move: a click and a scroll.
  touch.start([p(500, 500)]);
  touch.end([]);
  touch.start([p(500, 500)]);
  touch.move([p(500, 480)]);
  touch.cancel();
  assert.deepEqual(take().map((c) => c[0]), ['down', 'up', 'move', 'scroll', 'scroll']);
  touch.start([p(700, 500)]);
  mock.timers.tick(500);
  touch.move([p(800, 500)]);
  touch.end([]);
  assert.deepEqual(take(), [['down', 0, 1, 0.7, 0.5], ['move', 0.8, 0.5], ['up', 0, 1, 0.8, 0.5]]);
  touch.touchscreen = false;

  // Direct: the button is down while the finger touches, also if the finger does not move.
  touch.direct = true;
  touch.start([p(100, 500)]);
  touch.move([p(120, 500)]);
  touch.move([p(121, 500)]);
  touch.end([]);
  assert.deepEqual(take(), [['down', 0, 1, 0.1, 0.5], ['move', 0.12, 0.5], ['move', 0.121, 0.5], ['up', 0, 1, 0.121, 0.5]]);
  touch.start([p(600, 700)]);
  mock.timers.tick(100);
  assert.deepEqual(take(), [['down', 0, 1, 0.6, 0.7]]);
  touch.end([]);
  touch.start([p(600, 700)]);
  mock.timers.tick(100);
  touch.end([]);
  assert.deepEqual(take(), [['up', 0, 1, 0.6, 0.7], ['down', 0, 2, 0.6, 0.7], ['up', 0, 2, 0.6, 0.7]]);
  // Two fingers that arrive one after the other do not draw.
  touch.start([p(100, 100)]);
  mock.timers.tick(40);
  touch.start([p(100, 100), p(200, 100)]);
  touch.move([p(100, 80), p(200, 80)]);
  touch.cancel();
  assert.deepEqual(take(), [['scroll', 0, 120]]);
  // A pen draws at once. The hand can come before it, and can come and go while it draws.
  const pen = (x, y, pressure) => ({ x, y, pen: { pressure } });
  touch.start([p(800, 800)]);
  mock.timers.tick(100);
  touch.start([pen(200, 300, 1)]);
  assert.equal(input.pen.pressure, 1);
  touch.start([pen(200, 300, 1)]);
  touch.end([pen(200, 300, 1)]);
  touch.move([pen(210, 300, 2)]);
  assert.equal(input.pen.pressure, 2);
  touch.end([p(800, 800)]);
  touch.move([p(700, 800)]);
  touch.end([]);
  assert.equal(input.pen, null);
  assert.deepEqual(take(), [
    ['down', 0, 1, 0.8, 0.8], ['up', 0, 1, 0.8, 0.8],
    ['down', 0, 1, 0.2, 0.3], ['move', 0.21, 0.3], ['up', 0, 1, 0.21, 0.3],
  ]);
  touch.direct = false;

  touch.trackpad = true;
  touch.cursor = [0.5, 0.5];
  touch.start([p(10, 10)]);
  touch.move([p(110, 10)]);
  touch.end([]);
  const [[, x, y]] = take();
  assert.ok(Math.abs(x - 0.8) < 1e-9 && y === 0.5); // fast: 3 times the 100 pixels
  // Tap, right click and drag happen at the pointer, not at the finger.
  touch.start([p(900, 900)]);
  touch.end([]);
  touch.start([p(900, 900)]);
  mock.timers.tick(500);
  touch.end([]);
  touch.start([p(900, 900)]);
  mock.timers.tick(500);
  touch.move([p(888, 900)]);
  touch.end([]);
  const at = take().map(([type, a, b, c]) => (type === 'move' ? [type, a.toFixed(3)] : [type, a, c.toFixed(3)]));
  assert.deepEqual(at, [
    ['down', 0, '0.800'], ['up', 0, '0.800'], ['down', 2, '0.800'], ['up', 2, '0.800'],
    ['down', 0, '0.800'], ['move', '0.776'], ['up', 0, '0.776'],
  ]);
  mock.timers.reset();
});

test('one button for the arrow keys', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  const button = Object.assign(new EventTarget(), { setPointerCapture() {} });
  const keys = [];
  dragArrows(button, (code) => keys.push(code.slice(5)), () => keys.push('done'));
  const fire = (type, clientX, clientY) => button.dispatchEvent(Object.assign(new Event(type), { button: 0, clientX, clientY }));
  const take = () => keys.splice(0).join(' ');
  fire('pointermove', 90, 0); // not pressed
  fire('pointerdown', 100, 100);
  fire('pointermove', 135, 100);
  assert.equal(take(), '');
  fire('pointermove', 180, 105);
  assert.equal(take(), 'Right Right');
  fire('pointermove', 136, 105); // back: relative to the last step
  assert.equal(take(), 'Left');
  fire('pointermove', 136, 65);
  assert.equal(take(), 'Up');
  mock.timers.tick(399);
  assert.equal(take(), '');
  for (const ms of [1, 200, 200]) mock.timers.tick(ms);
  assert.equal(take(), 'Up Up Up');
  fire('lostpointercapture');
  mock.timers.tick(1000);
  assert.equal(take(), 'done');
  mock.timers.reset();
});

test('pen', () => {
  const up = penOf({ force: 0.5, altitudeAngle: Math.PI / 2, azimuthAngle: 1 });
  assert.deepEqual(up, { pressure: 32768, tilt_x: 0, tilt_y: 0 });
  const right = penOf({ force: 2, altitudeAngle: Math.PI / 4, azimuthAngle: 0 });
  assert.deepEqual(right, { pressure: 65535, tilt_x: 16384, tilt_y: 0 });
  assert.equal(penOf({ force: 0, altitudeAngle: Math.PI / 4, azimuthAngle: Math.PI / 2 }).tilt_y, 16384); // to the user

  const { input, take } = inputSetup();
  input.pen = right;
  input.button(0, true, 1, [0, 0]);
  input.move([1, 1]);
  input.scroll(0, 1);
  input.button(0, false, 1, [1, 1]);
  assert.deepEqual(take().map((m) => m[0]), ['Pen', 'PointerButton', 'Scroll', 'PointerButton']);
  input.move([0, 0]);
  input.tap('KeyA'); // sends the movement
  assert.deepEqual(take().slice(0, 2).map((m) => m[0]), ['Pen', 'PointerMove']);
});

/** An Input that records its messages. */
function inputSetup() {
  globalThis.requestAnimationFrame = () => 1;
  globalThis.document ??= { body: {} };
  const sent = [];
  const pasted = [];
  const input = new Input((type, v) => sent.push([type, v]), {
    busy: () => false,
    paste: (text) => pasted.push(text) > 0,
    sticky() {},
  });
  input.on = true;
  const event = (code) => ({ code, key: code, target: document.body, preventDefault() {} });
  return {
    input,
    pasted,
    down: (code) => input.keydown(event(code)),
    up: (code) => input.keyup(event(code)),
    take: () => sent.splice(0).map(([type, v]) => (type === 'Key' ? [v.keycode, v.down] : [type, ...Object.values(v ?? {})])),
  };
}

test('Option+Tab switches apps as Cmd+Tab', () => {
  const { down, up, take } = inputSetup();
  down('AltLeft');
  down('Tab');
  up('Tab');
  down('Tab');
  up('Tab');
  up('AltLeft');
  const tab = [[0x30, true], [0x30, false]];
  assert.deepEqual(take(), [[0x3a, true], [0x3a, false], [0x37, true], ...tab, ...tab, [0x37, false]]);
});

test('height above the iPhone keyboard, also after a rotation', () => {
  let saved;
  let now = 0;
  let k = new Keyboard();
  const once = (width, height, typing) =>
    k.visible({ width, height, typing, screen: [393, 852], now: (now += 250) }, (s) => (saved = structuredClone(s)));
  const see = (...values) => [1, 2, 3, 4, 5].map(() => once(...values)).at(-1);
  const portrait = { page: 793, covered: 396 };
  assert.equal(see(393, 397, true), 397); // before the height of the page is known
  assert.equal(saved, undefined);
  assert.equal(see(393, 793, false), 793);
  assert.equal(see(393, 397, true), 397);
  assert.deepEqual(saved, { 393: portrait });
  assert.equal(see(393, 360, true), 360); // a larger keyboard
  assert.equal(see(393, 397, true), 397);
  once(393, 520, true); // the keyboard moves during the rotation
  once(393, 650, true);
  once(852, 852, false); // half turned
  assert.deepEqual(saved, { 393: portrait });
  assert.equal(see(852, 393, false), 393);
  assert.equal(see(852, 325, true), 112); // only the bar: an estimate
  assert.equal(see(852, 130, true), 130); // the other side is correct
  assert.deepEqual(saved, { 393: portrait, 852: { page: 393, covered: 263 } });
  assert.equal(see(852, 325, true), 130);
  assert.equal(see(393, 793, false), 793);
  assert.equal(see(393, 725, true), 397); // back in portrait, only the bar
  assert.equal(see(393, 423, true), 397); // too small by the bar
  assert.equal(see(393, 530, true), 397); // the keyboard of the landscape
  see(393, 852, false); // the page now starts at the top of the screen
  assert.equal(see(393, 784, true), 456);
  // Starts in landscape. The keyboard opens immediately after the turn.
  k = new Keyboard();
  see(852, 393, false);
  once(393, 793, false);
  assert.equal(see(393, 725, true), 397);
  // The next session starts in portrait, and turns with the keyboard open.
  k = new Keyboard(saved);
  see(393, 793, false);
  see(393, 397, true);
  assert.equal(see(852, 325, true), 130);
  assert.equal(k.page, 393);
});

test('shortcuts', () => {
  const { input, take } = inputSetup();
  input.shortcut('ShiftLeft', 'MetaLeft', 'KeyZ');
  assert.deepEqual(take(), [[0x38, true], [0x37, true], [6, true], [6, false], [0x37, false], [0x38, false]]);
  input.shortcut('Home');
  assert.deepEqual(take(), [[0x73, true], [0x73, false]]);
  assert.equal(symbols('ShiftLeft MetaLeft KeyZ'), '⇧⌘Z');
  for (const code of [...CHOICES, ...DEFAULTS.flatMap(([, combo]) => combo.split(' '))]) assert.ok(code in KEYS, code);
  assert.equal(new Set(CHOICES).size, CHOICES.length);
});

test('sticky modifier, text and large text', () => {
  const { input, pasted, take } = inputSetup();
  input.toggleSticky('MetaLeft');
  input.text('c');
  assert.deepEqual(take(), [[0x37, true], [8, true], [8, false], [0x37, false]]);
  input.toggleSticky('Fn');
  input.tap('Backspace'); // forward delete
  assert.deepEqual(take(), [[0x3f, true], [0x75, true], [0x75, false], [0x3f, false]]);
  input.toggleSticky('ShiftLeft');
  input.tapHeld('ArrowLeft');
  input.tapHeld('ArrowLeft');
  input.releaseSticky();
  assert.deepEqual(take(), [[0x38, true], [0x7b, true], [0x7b, false], [0x7b, true], [0x7b, false], [0x38, false]]);
  input.text('hi\n');
  assert.deepEqual(take(), [['Text', 'hi'], [0x24, true], [0x24, false]]);
  input.text('x'.repeat(501));
  assert.equal(pasted[0].length, 501);
  assert.deepEqual(take(), [[0x37, true], [9, true], [9, false], [0x37, false]]);
});

test('buttons', () => {
  const { input, take } = inputSetup();
  input.move([0, 0]);
  input.scroll(0, 1.5);
  input.button(0, true, 1, [1, 1]); // has the position, so the move is not necessary
  input.button(0, false, 0, [1, 1]);
  input.button(0, false, 1, [1, 1]);
  assert.deepEqual(take().map((m) => m[0]), ['Scroll', 'PointerButton', 'PointerButton']);
});

test('pinch on a trackpad', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  const { input, take } = inputSetup();
  input.move([0, 0]);
  input.pinch(Math.log(1.1));
  input.pinch(Math.log(1.1));
  assert.deepEqual(take(), [['PointerMove', 0, 0], ['Pinch', 0, 1]]);
  mock.timers.tick(200);
  assert.deepEqual(take(), [['Pinch', 2100, 2], ['Pinch', 0, 3]]);
  input.pinch(-0.1);
  input.release(); // ReleaseAll ends it on the Mac
  take();
  mock.timers.tick(200);
  assert.deepEqual(take(), []);

  // From the browser: as a wheel event with Ctrl
  const zooms = [];
  const target = () => Object.assign(new EventTarget(), { value: '', setSelectionRange() {}, getBoundingClientRect: () => ({ left: 10, top: 0 }) });
  const [stage, sink, win] = [target(), target(), Object.assign(target(), { document: target() })];
  const other = new Input((...m) => zooms.push(m[0]), { zoom: (...z) => zooms.push(z), busy: () => false, sticky() {} });
  other.attach(stage, sink, new View(), win);
  const wheel = (more) => stage.dispatchEvent(Object.assign(new Event('wheel'), { deltaMode: 0, deltaX: 0, deltaY: 0, clientX: 30, clientY: 5, ...more }));
  wheel({ ctrlKey: true, altKey: true });
  wheel({ ctrlKey: true });
  assert.deepEqual(zooms.splice(0), [[20, 5, 1], 'Pinch']);
  // Without Option in the wheel event
  const key = (type, altKey) => win.dispatchEvent(Object.assign(new Event(type), { altKey, code: 'AltLeft', key: 'Alt', getModifierState: () => false }));
  key('keydown', true);
  wheel({ ctrlKey: true });
  key('keyup', false);
  other.pinch(0);
  wheel({ ctrlKey: true });
  assert.deepEqual(zooms, [[20, 5, 1]]); // the pinch from before continues on the Mac
  mock.timers.reset();
});

test('scroll phases', () => {
  const { input, take } = inputSetup();
  input.move([0, 0]);
  input.scroll(0, 1.5, 1); // at once, after the pointer
  input.scroll(0, 2, 2); // with the next frame
  input.scroll(0, 2.5, 2);
  assert.deepEqual(take(), [['PointerMove', 0, 0], ['Scroll', 0, 1, 1]]);
  input.scroll(0, 0, 3);
  input.button(0, true, 1, [0, 0]); // does not repeat the end
  assert.deepEqual(take(), [['Scroll', 0, 5, 2], ['Scroll', 0, 0, 3], ['PointerButton', 0, true, 1, 0, 0]]);
});

test('Command up releases the keys that have no keyup', () => {
  const { down, up, take } = inputSetup();
  ['ShiftLeft', 'MetaLeft', 'KeyC', 'KeyX'].forEach(down);
  take();
  up('MetaLeft');
  assert.deepEqual(take(), [[8, false], [7, false], [0x37, false]]); // Shift stays down
  up('KeyC');
  assert.deepEqual(take(), []);
  up('ShiftLeft');
  assert.deepEqual(take(), [[0x38, false]]);
});

test('Ctrl can act as Cmd', () => {
  const { input, down, up, take } = inputSetup();
  input.swap = true;
  ['ControlLeft', 'KeyC'].forEach(down);
  ['KeyC', 'ControlLeft'].forEach(up);
  assert.deepEqual(take(), [[0x37, true], [8, true], [8, false], [0x37, false]]);
});

test('Caps Lock state after login, after a change and after ReleaseAll', () => {
  const { input, down, up, take } = inputSetup();
  input.stop();
  take();
  input.capsLock(true); // on the login page
  assert.deepEqual(take(), []);
  input.start();
  assert.deepEqual(take(), [[0x39, true]]);
  input.capsLock(true);
  down('CapsLock'); // the key itself sends nothing
  up('CapsLock');
  assert.deepEqual(take(), []);
  input.capsLock(false);
  assert.deepEqual(take(), [[0x39, false]]);
  input.capsLock(true);
  take();
  input.release();
  assert.deepEqual(take(), [['ReleaseAll'], [0x39, true]]);
});

function filesSetup() {
  const sent = [];
  const rows = [];
  const saved = [];
  const files = new Files((type, v) => sent.push({ type, ...v }), () => 0, {
    add: (name, size, cancel) => {
      const row = { name, cancel, progress() {}, done: (t) => (row.text = t) };
      rows.push(row);
      return row;
    },
    save: (blob, name) => saved.push({ blob, name }),
  });
  const settle = () => new Promise((r) => setTimeout(r, 30));
  const bytes = () => sent.reduce((n, m) => n + (m.data?.length ?? 0), 0);
  return { sent, rows, saved, files, settle, bytes };
}

test('upload: ids, 1 MiB window, last FileAck before the next file, late failure', async () => {
  const { sent, rows, files, settle, bytes } = filesSetup();
  const size = 1536 << 10;
  files.upload([new File([new Uint8Array(size)], 'big'), new File([], 'empty')]);
  await settle();
  assert.equal(bytes(), 1 << 20);
  const { id } = sent[0];
  assert.ok(id < 0x80000000);
  files.handle({ type: 'FileAck', id, received: 512 << 10 });
  await settle();
  assert.equal(bytes(), size);
  assert.equal(sent.at(-1).type, 'FileChunk'); // waits
  files.handle({ type: 'FileAck', id, received: size });
  await settle();
  assert.deepEqual(sent.slice(-3).map((m) => m.type), ['FileEnd', 'FileBegin', 'FileEnd']);
  assert.deepEqual(rows.map((r) => r.text), ['Sent', 'Sent']);
  files.handle({ type: 'FileCancel', id });
  assert.match(rows[0].text, /Failed/);
  assert.equal(rows[1].text, 'Sent');
});

test('upload: cancel by the user, by the Mac, and a lost connection', async () => {
  const { sent, rows, files, settle } = filesSetup();
  files.upload(['a', 'b', 'c'].map((n) => new File([new Uint8Array(3 << 20)], n)));
  await settle();
  rows[0].cancel();
  await settle();
  assert.deepEqual(sent.filter((m) => m.type !== 'FileChunk').map((m) => m.type), ['FileBegin', 'FileCancel', 'FileBegin']);
  files.handle({ type: 'FileCancel', id: sent.at(-1).id });
  await settle();
  files.reset();
  assert.equal(rows[0].text, 'Canceled');
  assert.match(rows[1].text, /Failed/);
  assert.equal(rows[2].text, 'Connection lost');
});

test('download', async () => {
  const { sent, rows, saved, files } = filesSetup();
  const id = 0x80000000;
  files.handle({ type: 'FileBegin', id, size: 3, name: '../../x/a.txt' });
  files.handle({ type: 'FileChunk', id, data: Uint8Array.of(97, 98) });
  files.handle({ type: 'FileChunk', id, data: Uint8Array.of(99) });
  files.handle({ type: 'FileEnd', id });
  assert.equal(saved[0].name, 'a.txt');
  assert.equal(await saved[0].blob.text(), 'abc');
  assert.deepEqual(sent, [{ type: 'FileAck', id, received: 2 }, { type: 'FileAck', id, received: 3 }]);
  files.handle({ type: 'FileBegin', id: id + 1, size: 3, name: 'b' });
  files.handle({ type: 'FileEnd', id: id + 1 });
  assert.equal(saved.length, 1);
  assert.match(rows[1].text, /not complete/);
});

test('codec strings', () => {
  assert.equal(codecString(1, Uint8Array.of(1, 0x64, 0, 0x28, 0xff)), 'avc1.640028');
  const hvcc = Uint8Array.of(1, 0x01, 0x60, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 153, 0xf0);
  assert.equal(codecString(2, hvcc), 'hvc1.1.6.L153.B0');
  const main10 = Uint8Array.of(1, 0x02, 0x20, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 153, 0xf0);
  assert.equal(codecString(4, main10), 'hvc1.2.4.L153.B0');
});

test('files, element ids and CSP rules', () => {
  const expected = 'app.js apps.js audio.js crypto.js direct.js files.js hdr.js icon.png index.html input.js keyboard.js manifest.json proto.js qr.wasm scan.js screens.js shortcuts.js stats.js style.css touch.js video.js';
  assert.equal(readdirSync(new URL('../web/', import.meta.url)).sort().join(' '), expected);
  const html = read('index.html');
  for (const [, id] of read('app.js').matchAll(/\$\('([\w-]+)'\)/g)) assert.ok(html.includes(`id="${id}"`), id);
  assert.doesNotMatch(html, / style=| on\w+=|<style|<script(?! type="module" src)|https?:/);
  for (const [, code] of html.matchAll(/data-(?:key|mod)="(\w+)"/g)) assert.ok(code in KEYS, code);
});

test('the button for the next app goes through all apps', () => {
  const element = () => ({ setAttribute() {}, append() {} });
  globalThis.document = { createElement: element };
  const strip = { children: [], addEventListener() {}, replaceChildren(...all) { this.children = all; } };
  const activated = [];
  const apps = new Apps(strip, { activate: (id) => activated.push(id), apps() {} });
  const list = (front) => [[1, 10], [1, 11], [2, 20], [3, 30]].map(([app, id]) => ({ app, id, title: '', front: id === front }));
  apps.next(); // no windows
  apps.set(list(11));
  for (let i = 0; i < 4; i++) apps.next(); // also before the Mac answers
  assert.deepEqual(activated, [20, 30, 11, 20]);
  apps.set(list(30));
  apps.next();
  assert.equal(activated.at(-1), 11);
  apps.set([{ app: 1, id: 10, title: '', front: true }]);
  apps.next(); // only one app
  assert.equal(activated.length, 5);
  delete globalThis.document;
});
