// Video decode with WebCodecs. Draws only the newest frame.

import { hdrPainter, hdrSupported } from './hdr.js';

const H264 = 1;
const HEVC = 2;
export const HDR = 4;
const hex = (n) => n.toString(16).toUpperCase();

/** Makes the WebCodecs codec string from avcC or hvcC data. */
export function codecString(codec, d) {
  if (codec === H264) return 'avc1.' + [...d.subarray(1, 4)].map((b) => hex(b).padStart(2, '0')).join('');
  let compat = 0;
  for (let i = 0; i < 32; i++) if (d[2 + (i >> 3)] & (0x80 >> (i & 7))) compat += 2 ** i;
  const constraints = [...d.subarray(6, 12)];
  while (constraints.at(-1) === 0) constraints.pop();
  return [
    'hvc1',
    ['', 'A', 'B', 'C'][d[1] >> 6] + (d[1] & 31),
    hex(compat),
    (d[1] & 32 ? 'H' : 'L') + d[12],
    ...constraints.map(hex),
  ].join('.');
}

/** `codecs` bits that this browser can decode. */
export async function supportedCodecs() {
  if (typeof VideoDecoder === 'undefined') return 0;
  const test = async (bit, codec) => {
    try {
      const config = { codec, codedWidth: 1920, codedHeight: 1080, optimizeForLatency: true };
      return (await VideoDecoder.isConfigSupported(config)).supported ? bit : 0;
    } catch {
      return 0;
    }
  };
  const sdr = (await test(H264, 'avc1.640033')) | (await test(HEVC, 'hvc1.1.6.L153.B0'));
  return sdr & HEVC && (await test(HDR, 'hvc1.2.4.L153.B0')) && (await hdrSupported()) ? sdr | HDR : sdr;
}

export class Video {
  #canvas;
  #paint;
  #hdr;
  #send;
  #on;
  #decoder;
  #config;
  #frame;
  #errors = 0;
  #asked = 0;

  /** `on.size(w, h)` after a size change. `on.canvas()` after a new canvas. `on.drawn()` after each picture. `on.fallback()` if HDR or HEVC does not work. */
  constructor(canvas, send, on) {
    this.#canvas = canvas;
    this.#send = send;
    this.#on = on;
  }

  /** For the statistics. */
  get info() {
    const c = this.#config;
    return c && { codec: codecString(c.codec, c.description), hdr: c.codec === HDR, w: c.w, h: c.h, queue: this.#decoder?.decodeQueueSize ?? 0 };
  }

  configure(msg) {
    this.reset();
    this.#config = msg;
    this.#prepare(msg.codec === HDR);
  }

  /** A canvas cannot change its kind of context, so a change to or from HDR needs a new canvas. */
  #prepare(hdr) {
    if (hdr === this.#hdr) return;
    const change = this.#hdr !== undefined;
    if (change) {
      this.#frame?.close(); // it has the old colours
      this.#frame = null;
      const canvas = this.#canvas.cloneNode();
      this.#canvas.replaceWith(canvas);
      this.#canvas = canvas;
    }
    this.#hdr = hdr;
    if (hdr) {
      this.#paint = hdrPainter(this.#canvas, () => this.#config?.codec === HDR && this.#on.fallback());
    } else {
      const context = this.#canvas.getContext('2d', { alpha: false });
      this.#paint = (f) => context.drawImage(f, 0, 0, f.displayWidth, f.displayHeight);
    }
    if (change) this.#on.canvas();
  }

  receive({ frame, time, key, data }) {
    if (this.#config) {
      try {
        if (!this.#decoder && key) this.#open();
        if (this.#decoder) {
          this.#decoder.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: time, data }));
        } else if (performance.now() - this.#asked > 1000) this.#askKeyframe();
      } catch (e) {
        this.#failed(e);
      }
    }
    this.#send('FrameAck', { frame, decode_queue: Math.min(255, this.#decoder?.decodeQueueSize ?? 0) });
  }

  #open() {
    const { codec, w, h, description } = this.#config;
    const decoder = new VideoDecoder({
      output: (f) => {
        if (decoder !== this.#decoder) return f.close();
        this.#errors = 0;
        const waiting = this.#frame;
        waiting?.close();
        this.#frame = f;
        // A hidden page has no animation frames, but its small window continues.
        if (document.hidden && document.pictureInPictureElement) this.#draw();
        else if (!waiting) requestAnimationFrame(() => this.#draw());
      },
      error: (e) => decoder === this.#decoder && this.#failed(e),
    });
    this.#decoder = decoder;
    decoder.configure({
      codec: codecString(codec, description),
      description,
      codedWidth: w,
      codedHeight: h,
      optimizeForLatency: true,
    });
  }

  #failed(error) {
    console.warn('Video decoder:', error.message);
    this.#close();
    if (++this.#errors >= 3 && this.#config.codec !== H264) {
      this.#errors = 0;
      this.#on.fallback();
    } else this.#askKeyframe();
  }

  #askKeyframe() {
    this.#asked = performance.now();
    this.#send('KeyframeRequest');
  }

  #draw() {
    const f = this.#frame;
    this.#frame = null;
    if (!f) return;
    const { displayWidth: w, displayHeight: h } = f;
    if (this.#canvas.width !== w || this.#canvas.height !== h) {
      this.#canvas.width = w;
      this.#canvas.height = h;
      this.#on.size(w, h);
    }
    this.#paint(f);
    this.#on.drawn?.();
    f.close();
  }

  #close() {
    if (this.#decoder && this.#decoder.state !== 'closed') this.#decoder.close();
    this.#decoder = null;
  }

  reset() {
    this.#close();
    this.#config = null;
    this.#errors = 0;
    this.#asked = 0;
  }
}
