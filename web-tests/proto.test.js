import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { decode, encode } from '../web/proto.js';

const bytes = (...b) => Uint8Array.from(b);

test('same vectors as src/proto.rs', () => {
  assert.deepEqual(
    encode('PointerButton', { button: 2, down: true, clicks: 2, x: 0x0102, y: 0xffff }),
    bytes(0x21, 2, 1, 2, 1, 2, 0xff, 0xff),
  );
  assert.deepEqual(decode(bytes(0x80, 1, 0, 0, 0, 1, 0x07, 0x80, 0x04, 0x38, 7, 1, 65)), {
    type: 'Displays',
    list: [{ id: 1, w: 1920, h: 1080, main: true, virtual: true, fit: true, name: 'A' }],
  });
  assert.deepEqual(decode(bytes(0x85, 1)), { type: 'Privacy', on: true });
  assert.deepEqual(decode(bytes(0x86, 3, 0x61, 0x62)), { type: 'Access', flags: 3, secret: 'ab' });
  assert.deepEqual(decode(bytes(0x87, 1, 0, 0, 0, 1, 0, 0, 0, 2, 1, 1, 65)), {
    type: 'Windows',
    list: [{ id: 1, app: 2, front: true, title: 'A' }],
  });
  assert.deepEqual(decode(bytes(0x88, 0, 0, 0, 2, 1, 65, 7, 8)), { type: 'AppIcon', app: 2, name: 'A', png: bytes(7, 8) });
  assert.deepEqual(decode(bytes(0x89, 0, 0, 0, 3)), { type: 'ActiveDisplay', display: 3 });
  assert.deepEqual(decode(bytes(0x8a, 0, 32, 0, 33, 0, 4, 0, 5, 7)), { type: 'Cursor', w: 32, h: 33, x: 4, y: 5, png: bytes(7) });
  assert.deepEqual([...encode('Extra', { stream: 2, message: encode('KeyframeRequest') })], [0x13, 2, 0x12]);
  assert.deepEqual(decode(bytes(0x8b, 2, 0x81, 1)), { type: 'ExtraVideo', stream: 2, message: bytes(0x81, 1) });
  assert.deepEqual([...encode('ArrangeDisplays', { list: bytes(1, 2) })], [0x58, 1, 2]);
  assert.deepEqual([...encode('WatchWindows', { mode: 2 })], [0x54, 2]);
  assert.deepEqual([...encode('SetPrivacy', { on: true })], [0x53, 1]);
  assert.deepEqual([...encode('ShowApps')], [0x59]);
  assert.deepEqual([...encode('PlaceWindow', { window: 9, display: 3, half: 4 })], [0x5a, 0, 0, 0, 9, 0, 0, 0, 3, 4]);
  assert.deepEqual([...encode('EndWindow', { window: 9, end: 3 })], [0x5b, 0, 0, 0, 9, 3]);
  assert.deepEqual(decode(bytes(0x8d, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 5, 1, 0x61, 2, 0x62, 0x63)), {
    type: 'Stats', kbps: 1, max_kbps: 2, min_rtt_us: 3, in_flight: 4, skipped: 5, mac: 'a', viewer: 'bc',
  });
  assert.deepEqual([...encode('RtcOffer', { stun: 'a:1', sdp: 'v=0' })], [0x62, 3, 0x61, 0x3a, 0x31, 0x76, 0x3d, 0x30]);
  assert.equal(decode(bytes(0x7f, 1, 2)), null);
  const shortName = [0x80, 1, 0, 0, 0, 1, 7, 8, 4, 3, 3, 9, 65];
  for (const bad of [[], [0x20, 0], [0x12, 0], [0x24, 0xff], [0x80, 1, 0], [0x82, 0], shortName]) {
    assert.throws(() => decode(bytes(...bad)));
  }
});

test('byte layout of other messages', () => {
  const request = { display: 1, max_w: 2, max_h: 3, fps: 60, codecs: 3, max_kbps: 20000, audio: true };
  assert.deepEqual(encode('StreamRequest', request), bytes(0x10, 0, 0, 0, 1, 0, 2, 0, 3, 60, 3, 0, 0, 0x4e, 0x20, 1));
  assert.deepEqual(encode('Scroll', { dx: -1, dy: 2, phase: 3 }), bytes(0x22, 0xff, 0xff, 0, 2, 3));
  assert.deepEqual(encode('Pinch', { amount: -2, phase: 2 }), bytes(0x27, 0xff, 0xfe, 2));
  assert.deepEqual(encode('ReleaseAll'), bytes(0x25));
  assert.deepEqual(encode('Pen', { pressure: 0x8000, tilt_x: -1, tilt_y: 2 }), bytes(0x26, 0x80, 0, 0xff, 0xff, 0, 2));
  assert.deepEqual(encode('FileAck', { id: 1, received: 2 ** 32 }), bytes(0x44, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0));
  assert.deepEqual(decode(bytes(0x82, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 9, 1, 5, 6)), {
    type: 'VideoFrame', frame: 7, time: 9, key: true, data: bytes(5, 6),
  });
});

test('messages for both directions, with full u64 Ping', () => {
  for (const [type, values] of [
    ['Clipboard', { text: '\ufeffhé' }],
    ['FileBegin', { id: 1, size: 2, name: 'a.txt' }],
    ['FileChunk', { id: 1, data: bytes(1, 2, 3) }],
    ['FileAck', { id: 1, received: 9 }],
    ['Ping', { value: 0xffffffffffffffffn }],
  ]) assert.deepEqual(decode(encode(type, values)), { type, ...values });
});

test('message types agree with the spec', () => {
  const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');
  const list = (text, pattern, name, type) => [...text.matchAll(pattern)].map((m) => m[name] + ' ' + m[type]).sort();
  const inSpec = list(read('../spec/protocol.md'), /\| `0x(..)` \| (\w+) \|/g, 2, 1).map((s) => s.toLowerCase());
  const inCode = list(read('../web/proto.js'), /(\w+): \[0x(..),/g, 1, 2).map((s) => s.toLowerCase());
  assert.ok(inSpec.length > 20);
  assert.deepEqual(inCode, inSpec);
});
