// Video decode with WebCodecs. Draws only the newest frame.

const H264 = 1;
const HEVC = 2;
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

/** `codecs` bits that this browser can decode. HDR is not used yet. */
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
  return (await test(H264, 'avc1.640033')) | (await test(HEVC, 'hvc1.1.6.L153.B0'));
}

export class Video {
  #canvas;
  #ctx;
  #send;
  #on;
  #decoder;
  #config;
  #frame;
  #errors = 0;
  #asked = 0;

  /** `on.size(w, h)` after a size change. `on.fallback()` if HEVC does not work. */
  constructor(canvas, send, on) {
    this.#canvas = canvas;
    this.#ctx = canvas.getContext('2d', { alpha: false });
    this.#send = send;
    this.#on = on;
  }

  configure(msg) {
    this.reset();
    this.#config = msg;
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
        if (this.#frame) this.#frame.close();
        else requestAnimationFrame(() => this.#draw());
        this.#frame = f;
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
    this.#ctx.drawImage(f, 0, 0, w, h);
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
