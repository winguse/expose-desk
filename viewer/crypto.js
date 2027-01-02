// Handshake and records. See spec/protocol.md.

const VERSION = 2;
const MAX_RECORD = 8 << 20;
const { subtle } = globalThis.crypto;
const utf8 = new TextEncoder();

function concat(...parts) {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

function aes(counter) {
  const iv = new Uint8Array(12);
  new DataView(iv.buffer).setBigUint64(4, BigInt(counter));
  return { name: 'AES-GCM', iv };
}

async function derive(pair, hello, reply, secret) {
  if (reply.length !== 66 || reply[0] !== VERSION) throw new Error('The Mac uses a different protocol version.');
  const hostKey = await subtle.importKey('raw', reply.subarray(1, 66), { name: 'ECDH', namedCurve: 'P-256' }, false, []);
  const shared = await subtle.deriveBits({ name: 'ECDH', public: hostKey }, pair.privateKey, 256);
  const th = new Uint8Array(await subtle.digest('SHA-256', concat(hello, reply)));
  const ikm = await subtle.importKey('raw', shared, 'HKDF', false, ['deriveBits']);
  const info = utf8.encode('expose-desk v1');
  const okm = await subtle.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt: th, info }, ikm, 512);
  // The secret has 128 random bits, so a slow key derivation is not necessary.
  // WebCrypto rejects zero-length HMAC keys; use "mtls" when authenticating by client cert only.
  const keyBytes = secret ? utf8.encode(secret) : utf8.encode('mtls');
  const key = await subtle.importKey('raw', keyBytes, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
  return {
    v2h: await subtle.importKey('raw', okm.slice(0, 32), 'AES-GCM', false, ['encrypt']),
    h2v: await subtle.importKey('raw', okm.slice(32), 'AES-GCM', false, ['decrypt']),
    proof: new Uint8Array(await subtle.sign('HMAC', key, concat(utf8.encode('viewer'), th))),
    verify: (proof) => subtle.verify('HMAC', key, proof, concat(utf8.encode('host'), th)),
  };
}

/** One encrypted session on an open WebSocket.
 *  `onReady` runs after the host proof is correct, then `onMessage(bytes)` in order.
 *  `onEnd(code, error)` runs once. */
export class Session {
  #ws;
  #on;
  #keys;
  #rx = 0;
  #tx = 0;
  #in = Promise.resolve();
  #out = Promise.resolve();
  #ended = false;
  ready = false;

  constructor(ws, secret, handlers) {
    this.#ws = ws;
    this.#on = handlers;
    ws.binaryType = 'arraybuffer';
    ws.onclose = (e) => this.#in.then(() => this.#end(e.code));
    ws.onmessage = (e) => this.#receive(e.data);
    this.#start(secret).catch((e) => this.fail(e));
  }

  async #start(secret) {
    const pair = await subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, false, ['deriveBits']);
    const hello = concat([VERSION], new Uint8Array(await subtle.exportKey('raw', pair.publicKey)));
    const reply = new Promise((resolve) => (this.reply = resolve));
    this.#keys = reply.then((r) => derive(pair, hello, r, secret));
    this.#keys.catch(() => {});
    this.#ws.send(hello);
    this.send((await this.#keys).proof);
  }

  #receive(data) {
    if (this.#ended) return;
    if (!(data instanceof ArrayBuffer) || data.byteLength > MAX_RECORD || !this.#keys) {
      return this.fail(new Error('Invalid message from the Mac.'));
    }
    if (this.reply) {
      this.reply(new Uint8Array(data));
      this.reply = null;
      return;
    }
    // Decrypt at the same time, but deliver in order.
    const counter = this.#rx++;
    const plain = this.#keys.then((k) => subtle.decrypt(aes(counter), k.h2v, data));
    plain.catch(() => {});
    this.#in = this.#in
      .then(async () => {
        const bytes = new Uint8Array(await plain);
        if (this.#ended) return;
        if (this.ready) return this.#on.onMessage(bytes);
        if (!(await (await this.#keys).verify(bytes))) {
          throw Object.assign(new Error('The Mac did not prove that it knows the secret.'), { login: true });
        }
        if (this.#ended) return;
        this.ready = true;
        this.#on.onReady();
      })
      .catch((e) => this.fail(e.name === 'OperationError' ? new Error('A message was changed or damaged.') : e));
  }

  send(bytes) {
    const counter = this.#tx++;
    const sealed = this.#keys.then((k) => subtle.encrypt(aes(counter), k.v2h, bytes));
    sealed.catch(() => {});
    this.#out = this.#out
      .then(() => sealed)
      .then((record) => this.#ws.readyState === 1 && this.#ws.send(record))
      .catch((e) => this.fail(e));
  }

  get buffered() {
    return this.#ws.bufferedAmount;
  }

  fail(error) {
    this.close(4000, error);
  }

  /** Ends now. Does not wait for the network. */
  close(code = 1000, error) {
    if (this.#ended) return;
    this.#ws.close(code);
    this.#end(code, error);
  }

  #end(code, error) {
    if (this.#ended) return;
    this.#ended = true;
    this.ready = false;
    this.#on.onEnd(code, error);
  }
}
