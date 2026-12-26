import test from 'node:test';
import assert from 'node:assert/strict';
import * as nc from 'node:crypto';
import { Session } from '../web/crypto.js';

const pause = (ms) => new Promise((r) => setTimeout(r, ms));

/** Host side, made only with node:crypto and spec/protocol.md. */
class Host {
  readyState = 1;
  bufferedAmount = 0;
  rx = 0;
  tx = 0;
  got = [];
  constructor(password, options = {}) {
    Object.assign(this, { password }, options);
    this.closed = new Promise((r) => (this.onclosed = r));
  }
  send(data) {
    const msg = Buffer.from(data);
    if (!this.keys) {
      assert.equal(msg.length, 66);
      assert.equal(msg[0], 1);
      const ecdh = nc.createECDH('prime256v1');
      const salt = nc.randomBytes(16);
      const reply = Buffer.concat([Buffer.from([1]), ecdh.generateKeys(), salt]);
      const th = nc.createHash('sha256').update(msg).update(reply).digest();
      const okm = Buffer.from(nc.hkdfSync('sha256', ecdh.computeSecret(msg.subarray(1)), th, 'expose-desk v1', 64));
      this.keys = { v2h: okm.subarray(0, 32), h2v: okm.subarray(32) };
      const pw = nc.pbkdf2Sync(this.password, salt, 600000, 32, 'sha256');
      this.proof = (who) => nc.createHmac('sha256', pw).update(who).update(th).digest();
      return this.deliver(reply);
    }
    const d = nc.createDecipheriv('aes-256-gcm', this.keys.v2h, this.nonce(this.rx++));
    d.setAuthTag(msg.subarray(-16));
    const plain = Buffer.concat([d.update(msg.subarray(0, -16)), d.final()]);
    if (this.rx > 1) return this.got.push(plain);
    if (!plain.equals(this.proof('viewer'))) return this.onclose({ code: 4001 });
    this.record(this.badProof ? this.proof('viewer') : this.proof('host'));
    this.afterLogin?.(this);
  }
  nonce(n) {
    const iv = Buffer.alloc(12);
    iv.writeBigUInt64BE(BigInt(n), 4);
    return iv;
  }
  record(plain, tamper) {
    const c = nc.createCipheriv('aes-256-gcm', this.keys.h2v, this.nonce(this.tx++));
    const out = Buffer.concat([c.update(plain), c.final(), c.getAuthTag()]);
    if (tamper) out[0] ^= 1;
    this.deliver(out);
  }
  deliver(b) {
    setTimeout(() => this.onmessage({ data: new Uint8Array(b).buffer }));
  }
  close(code) {
    this.readyState = 3;
    this.onclosed(code);
  }
}

function open(host, password) {
  const got = [];
  let session;
  const result = new Promise((resolve) => {
    session = new Session(host, password, {
      onReady: () => { got.push('ready'); resolve({}); },
      onMessage: (m) => got.push(Buffer.from(m)),
      onEnd: (code, error) => { got.push('end'); resolve({ code, error }); },
    });
  });
  return { got, result, session };
}

test('login, then messages keep their order in both directions', async () => {
  const big = Buffer.alloc(1 << 20, 7);
  const messages = Array.from({ length: 60 }, (_, i) => (i % 5 ? Buffer.from([i]) : big));
  // The host sends data directly after its proof.
  const host = new Host('pä ss', { afterLogin: (h) => messages.forEach((m) => h.record(m)) });
  const v = open(host, 'pä ss');
  assert.deepEqual(await v.result, {});
  messages.forEach((m) => v.session.send(m));
  for (let i = 0; i < 400 && (v.got.length < 61 || host.got.length < 60); i++) await pause(5);
  assert.equal(v.got[0], 'ready');
  messages.forEach((m, i) => assert.ok(m.equals(v.got[i + 1]) && m.equals(host.got[i])));
});

test('wrong password gives 4001 and no data', async () => {
  const v = open(new Host('right'), 'wrong');
  assert.equal((await v.result).code, 4001);
  assert.deepEqual(v.got, ['end']);
});

test('a host without the correct proof is refused, and its data is not shown', async () => {
  const host = new Host('pw', { badProof: true, afterLogin: (h) => h.record(Buffer.from('data')) });
  const v = open(host, 'pw');
  assert.ok((await v.result).error.login);
  await pause(30);
  assert.deepEqual(v.got, ['end']);
});

for (const kind of ['changed', 'replayed']) {
  test(`a ${kind} record ends the session, and later records are not shown`, async () => {
    const host = new Host('pw');
    const v = open(host, 'pw');
    await v.result;
    host.record(Buffer.from('a'));
    if (kind === 'replayed') host.tx--;
    host.record(Buffer.from('a'), kind === 'changed');
    host.record(Buffer.from('c'));
    assert.equal(await host.closed, 4000);
    await pause(30);
    assert.deepEqual(v.got.map(String), ['ready', 'a', 'end']);
  });
}
