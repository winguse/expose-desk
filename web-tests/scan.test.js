import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { reader, secretIn } from '../web/scan.js';

const LINK = 'https://mac.example.com/#AbCdEfGhIjKlMnOpQrStUv';
// LINK as a QR code, made with the same library as in the app
const CODE = `
#######..#.....##.######..#######
#.....#.....#..#..#.###...#.....#
#.###.#.###...###..#.#....#.###.#
#.###.#.#..##..#..#..##...#.###.#
#.###.#.#..#..####..#.##..#.###.#
#.....#.#.....#..#.#.#....#.....#
#######.#.#.#.#.#.#.#.#.#.#######
........#...#.#.#..###.##........
#.#####..#..###..#.#..#.#.#####..
###.#..#...#.#..######.#..##.##..
..#.#.#####..#####...##.###.#.##.
#..##..##.##.#...#######..#.###..
####.##..#....###..##.##.#.###..#
######.#.##.#..#.##..##........##
#..##.###.#######...##..###..###.
.##....#.##.#..#.....######.###..
##..#.##..##...#.##...#.##.##...#
.#..#..#.###.####.##.#.##.##.##.#
.##.#.###..##..#..#.#.#..####.##.
#.####.....####.....##.##########
.##.#.#...#..#.#..#..#...#.#.#.#.
###.##.#...##..###..#..#.##.....#
#...###.#.#.###..#.#.##..###...#.
#.###..#.#####..#..####.##..#####
#....##.#........###..#.#####.###
........###.#.#.#####.#.#...#.#..
#######...###..###....###.#.#.##.
#.....#.##.#..##.##.#..##...###.#
#.###.#.#..#...##..####.######.#.
#.###.#.#...####..#..#.###..#...#
#.###.#.#.####.####.##..#.##.#...
#.....#..#.#..##.....#.##...###..
#######.########......###..#...#.
`.trim().split('\n');

const SIZE = 640;

/** A camera picture of the QR code: turned, seen from the side, soft, with noise and uneven light. */
function picture({ angle = 0, side = 400, tilt = 0, noise = 0, dark = 0 } = {}) {
  const n = CODE.length;
  const [sin, cos] = [Math.sin(angle), Math.cos(angle)];
  const at = (x, y) => {
    const depth = 1 + (tilt * x) / SIZE;
    const u = Math.floor((((x * cos + y * sin) * depth) / side + 0.5) * n);
    const v = Math.floor((((y * cos - x * sin) * depth) / side + 0.5) * n);
    return CODE[v]?.[u] === '#' ? 30 : 225;
  };
  let seed = 1;
  const random = () => (seed = (seed * 16807) % 2147483647) / 2147483647 - 0.5;
  const rgba = new Uint8ClampedArray(SIZE * SIZE * 4);
  for (let i = 0; i < SIZE * SIZE; i++) {
    const [x, y] = [(i % SIZE) - SIZE / 2, Math.floor(i / SIZE) - SIZE / 2];
    let sum = 0;
    for (const dx of [-1, 0, 1]) for (const dy of [-1, 0, 1]) sum += at(x + dx, y + dy);
    const light = 1 - dark * (i % SIZE) / SIZE;
    rgba.fill((sum / 9) * light + noise * random(), i * 4, i * 4 + 3);
    rgba[i * 4 + 3] = 255;
  }
  return rgba;
}

test('reads QR codes from camera pictures', async () => {
  const read = await reader(await WebAssembly.compile(readFileSync(new URL('../web/qr.wasm', import.meta.url))));
  for (const options of [{}, { angle: 0.4 }, { angle: 3 }, { side: 200 }, { tilt: 0.3 }, { angle: -0.3, side: 300, tilt: 0.2, noise: 50, dark: 0.6 }]) {
    assert.equal(await read(picture(options), SIZE), LINK, JSON.stringify(options));
  }
  assert.equal(await read(new Uint8ClampedArray(SIZE * SIZE * 4), SIZE), '');
  assert.equal(await read(picture({ noise: 1000 }), SIZE), '');
  // An error in the reader does not stop the next picture.
  assert.equal(await read(new Uint8ClampedArray(4), 0), '');
  assert.equal(await read(picture(), SIZE), LINK);
});

test('accepts only a link to this page', () => {
  assert.equal(secretIn(LINK, 'https://mac.example.com'), '#AbCdEfGhIjKlMnOpQrStUv');
  for (const other of ['https://evil.example.com/#a', 'http://mac.example.com/#a', 'https://mac.example.com/', 'javascript:alert(1)', 'hello']) {
    assert.equal(secretIn(other, 'https://mac.example.com'), '');
  }
});
