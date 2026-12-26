// Audio decode with WebCodecs, played through Web Audio with a small jitter buffer.

const DELAY = 0.06; // seconds of audio to hold after a gap
const MAX_DELAY = 0.25; // above this, drop audio to catch up

export const audioSupported = () => typeof AudioDecoder !== 'undefined' && typeof AudioContext !== 'undefined';

export class Audio {
  #ctx;
  #decoder;
  #next = 0;
  #onError;

  constructor(onError) {
    this.#onError = onError;
  }

  /** Call from a user action, or the browser blocks the sound. */
  start() {
    this.#ctx ??= new AudioContext({ latencyHint: 'interactive' });
    this.#ctx.resume();
  }

  configure({ codec, rate, channels, description }) {
    this.#close();
    if (!this.#ctx) return;
    const config = { codec: codec === 1 ? 'opus' : 'mp4a.40.2', sampleRate: rate, numberOfChannels: channels };
    // Opus without a description means plain Opus packets.
    if (codec !== 1) config.description = description;
    try {
      const decoder = new AudioDecoder({
        output: (d) => this.#play(d),
        error: (e) => decoder === this.#decoder && this.#fail(e),
      });
      this.#decoder = decoder;
      decoder.configure(config);
    } catch (e) {
      this.#fail(e);
    }
  }

  receive({ time, data }) {
    if (!this.#decoder) return;
    try {
      this.#decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: time, data }));
    } catch (e) {
      this.#fail(e);
    }
  }

  #play(data) {
    const ctx = this.#ctx;
    const now = ctx?.currentTime;
    if (ctx?.state === 'running' && this.#next < now + MAX_DELAY) {
      if (this.#next < now) this.#next = now + DELAY;
      const buffer = ctx.createBuffer(data.numberOfChannels, data.numberOfFrames, data.sampleRate);
      for (let i = 0; i < data.numberOfChannels; i++) {
        data.copyTo(buffer.getChannelData(i), { planeIndex: i, format: 'f32-planar' });
      }
      const source = ctx.createBufferSource();
      source.buffer = buffer;
      source.connect(ctx.destination);
      source.start(this.#next);
      this.#next += buffer.duration;
    }
    data.close();
  }

  #fail(error) {
    console.warn('Audio decoder:', error.message);
    this.#close();
    this.#onError();
  }

  #close() {
    if (this.#decoder && this.#decoder.state !== 'closed') this.#decoder.close();
    this.#decoder = null;
  }

  stop() {
    this.#close();
    this.#ctx?.close();
    this.#ctx = null;
    this.#next = 0;
  }
}
