// Reads QR codes with the camera. The reader is Rust, from qr/, as WebAssembly.

const SIZE = 640; // pixels of each side of the picture that it reads
const PAUSE = 100; // ms between pictures

/** Returns a function that reads the text from an RGBA picture, or '' without a QR code. */
export async function reader(module) {
  let qr = null;
  return async (rgba, width) => {
    qr ??= (await WebAssembly.instantiate(module)).exports;
    try {
      const at = qr.buffer(rgba.length);
      new Uint8Array(qr.memory.buffer, at, rgba.length).set(rgba);
      const length = qr.read_qr(width);
      return new TextDecoder().decode(new Uint8Array(qr.memory.buffer, at, length));
    } catch {
      qr = null; // a picture that it cannot process must not stop the next one
      return '';
    }
  };
}

export class Scanner {
  #video;
  #scan = null; // changes at each start and stop

  constructor(video) {
    this.#video = video;
  }

  get on() {
    return !!this.#scan;
  }

  /** Calls `onText` for each QR code until `stop`. Throws if there is no camera or no permission. */
  async start(onText) {
    const scan = (this.#scan = {});
    const stopped = () => this.#scan !== scan;
    try {
      const [stream, module] = await Promise.all([
        navigator.mediaDevices.getUserMedia({ video: { facingMode: 'environment', width: { ideal: 1280 } } }).then((s) => {
          scan.stream = s;
          if (stopped()) close(s);
          return s;
        }),
        WebAssembly.compileStreaming(fetch('qr.wasm')),
      ]);
      if (stopped()) return;
      const video = this.#video;
      video.srcObject = stream;
      await video.play();
      const read = await reader(module);
      const canvas = new OffscreenCanvas(SIZE, SIZE);
      const ctx = canvas.getContext('2d', { willReadFrequently: true });
      while (!stopped()) {
        const { videoWidth: w, videoHeight: h } = video;
        const side = Math.min(w, h); // the square that the page shows
        ctx.drawImage(video, (w - side) / 2, (h - side) / 2, side, side, 0, 0, SIZE, SIZE);
        const text = await read(ctx.getImageData(0, 0, SIZE, SIZE).data, SIZE);
        if (text && !stopped()) onText(text);
        await new Promise((done) => setTimeout(done, PAUSE));
      }
    } catch (e) {
      if (stopped()) return;
      this.stop();
      throw e;
    }
  }

  stop() {
    if (this.#scan?.stream) close(this.#scan.stream);
    this.#scan = null;
    this.#video.srcObject = null;
  }
}

const close = (stream) => stream.getTracks().forEach((t) => t.stop());

/** The part of a scanned link after '#', or '' if the link is not for this page. */
export function secretIn(text, origin) {
  return URL.canParse(text) && new URL(text).origin === origin ? new URL(text).hash : '';
}
