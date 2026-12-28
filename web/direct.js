// Direct connection to the Mac: WebRTC data channels over UDP. See "Direct connection" in spec/protocol.md.

const CHUNK = 16 << 10;
const GATHER_TIME = 2000; // for the public address
const OPEN_TIME = 20000;

export const directSupported = () => typeof RTCPeerConnection !== 'undefined';

/** `host:port` from the text of the user. */
export function stunServer(text) {
  const server = text.trim().replace(/^stun:/i, '');
  return /:\d+$/.test(server) ? server : server + ':3478';
}

/** Puts the chunks of one channel together. */
export function joiner(onMessage) {
  let parts = [];
  return (chunk) => {
    parts.push(chunk.subarray(1));
    if (chunk[0] !== 1) return;
    let message = parts[0];
    if (parts.length > 1) {
      message = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
      let at = 0;
      for (const p of parts) {
        message.set(p, at);
        at += p.length;
      }
    }
    parts = [];
    onMessage(message);
  };
}

export function split(message) {
  const chunks = [];
  for (let at = 0; at < message.length; at += CHUNK) {
    const data = message.subarray(at, at + CHUNK);
    const chunk = new Uint8Array(data.length + 1);
    chunk[0] = at + CHUNK >= message.length ? 1 : 0;
    chunk.set(data, 1);
    chunks.push(chunk);
  }
  return chunks;
}

export class Direct {
  #pc;
  #main;
  #on;
  #timer;
  #early = []; // messages before the last one of the tunnel
  #macOn = false;
  on = false; // this side sends here

  /** `stun`: `host:port`, or empty for only LAN and VPN. `on.offer(sdp)`, `on.open()`, `on.message(bytes)`, and `on.end()` one time if it fails. */
  constructor(stun, on) {
    this.#on = on;
    this.#pc = new RTCPeerConnection({ iceServers: stun ? [{ urls: 'stun:' + stun }] : [] });
    const channels = ['main', 'video'].map((label) => this.#pc.createDataChannel(label));
    this.#main = channels[0];
    for (const channel of channels) {
      channel.binaryType = 'arraybuffer';
      const join = joiner((message) => (this.#macOn ? this.#on.message(message) : this.#early.push(message)));
      channel.onmessage = (e) => this.#pc && join(new Uint8Array(e.data));
      channel.onclose = () => this.#end();
      channel.onopen = () => {
        if (this.on || channels.some((c) => c.readyState !== 'open')) return;
        clearTimeout(this.#timer);
        this.on = true;
        this.#on.open();
      };
    }
    this.#pc.onconnectionstatechange = () => {
      const state = this.#pc?.connectionState;
      if (state === 'failed' || (state === 'disconnected' && this.on)) this.#end();
    };
    this.#timer = setTimeout(() => this.#end(), OPEN_TIME);
    this.#offer().catch((e) => this.#failed(e));
  }

  async #offer() {
    const pc = this.#pc;
    await pc.setLocalDescription();
    await new Promise((resolve) => {
      setTimeout(resolve, GATHER_TIME);
      pc.onicegatheringstatechange = () => pc.iceGatheringState === 'complete' && resolve();
      pc.onicegatheringstatechange();
    });
    if (this.#pc) this.#on.offer(pc.localDescription.sdp);
  }

  answer(sdp) {
    this.#pc?.setRemoteDescription({ type: 'answer', sdp }).catch((e) => this.#failed(e));
  }

  /** The tunnel is empty: the Mac sends only here now. */
  macSwitched() {
    this.#macOn = true;
    for (const message of this.#early.splice(0)) this.#on.message(message);
  }

  send(message) {
    try {
      for (const chunk of split(message)) this.#main.send(chunk);
    } catch (e) {
      this.#failed(e);
    }
  }

  report() {
    return this.#pc?.getStats();
  }

  get buffered() {
    return this.#main.bufferedAmount;
  }

  #failed(error) {
    console.warn('Direct connection:', error.message);
    this.#end();
  }

  #end() {
    if (!this.#pc) return;
    this.close();
    this.#on.end();
  }

  close() {
    clearTimeout(this.#timer);
    const pc = this.#pc;
    this.#pc = null;
    pc?.close();
  }
}
