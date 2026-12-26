// File transfer in both directions.

import { MAX_FILE_CHUNK } from './proto.js';

const WINDOW = 1 << 20; // bytes that can be without FileAck
const FAILED = 'Failed: the Mac did not save this file';
const MAX_BUFFERED = 128 << 10; // keeps input fast during an upload

export class Files {
  #send;
  #buffered;
  #ui;
  #nextId = 1; // the ids of the Mac start at 0x80000000
  #uploads = new Map();
  #downloads = new Map();
  #sent = new Map(); // rows of complete uploads: the Mac can still fail to save them
  #queue = Promise.resolve();

  /** `ui.add(name, size, cancel)` returns `{ progress(bytes), done(text) }`. `ui.save(blob, name)` saves a download. */
  constructor(send, buffered, ui) {
    this.#send = send;
    this.#buffered = buffered;
    this.#ui = ui;
  }

  upload(list) {
    for (const file of list) {
      const id = this.#nextId++;
      const t = { file, acked: 0, wake: () => {} };
      t.row = this.#ui.add(file.name, file.size, () => this.#stop(this.#uploads, id, 'Canceled', true));
      this.#uploads.set(id, t);
      this.#queue = this.#queue.then(() => this.#run(id, t));
    }
  }

  async #run(id, t) {
    const active = () => this.#uploads.has(id);
    const { file, row } = t;
    if (!active()) return;
    t.begun = true;
    this.#send('FileBegin', { id, size: file.size, name: file.name });
    try {
      for (let sent = 0; sent < file.size; ) {
        const data = new Uint8Array(await file.slice(sent, sent + MAX_FILE_CHUNK).arrayBuffer());
        while (active() && sent + data.length - t.acked > WINDOW) await new Promise((r) => (t.wake = r));
        while (active() && this.#buffered() > MAX_BUFFERED) await new Promise((r) => setTimeout(r, 20));
        if (!active()) return;
        this.#send('FileChunk', { id, data });
        sent += data.length;
      }
    } catch {
      return this.#stop(this.#uploads, id, 'Cannot read this file', true);
    }
    while (active() && t.acked < file.size) await new Promise((r) => (t.wake = r));
    if (!active()) return;
    this.#send('FileEnd', { id });
    this.#uploads.delete(id);
    this.#sent.set(id, row);
    row.done('Sent');
  }

  /** Handles the File* messages. */
  handle(msg) {
    const { id } = msg;
    const up = this.#uploads.get(id);
    const down = this.#downloads.get(id);
    if (msg.type === 'FileAck' && up) {
      up.acked = msg.received;
      up.row.progress(msg.received);
      up.wake();
    } else if (msg.type === 'FileCancel') {
      if (down) this.#stop(this.#downloads, id, 'Canceled by the Mac');
      this.#stop(this.#uploads, id, FAILED);
      this.#sent.get(id)?.done(FAILED);
    } else if (msg.type === 'FileBegin') {
      const name = msg.name.split(/[\\/]/).pop() || 'file';
      const row = this.#ui.add(name, msg.size, () => this.#stop(this.#downloads, id, 'Canceled', true));
      this.#downloads.set(id, { name, row, size: msg.size, received: 0, blob: new Blob(), parts: [] });
    } else if (msg.type === 'FileChunk' && down) {
      down.parts.push(msg.data);
      down.received += msg.data.length;
      if (down.received > down.size) return this.#stop(this.#downloads, id, 'Failed: too much data', true);
      // The browser can move a Blob out of memory.
      if (down.parts.length >= 128) this.#pack(down);
      down.row.progress(down.received);
      this.#send('FileAck', { id, received: down.received });
    } else if (msg.type === 'FileEnd' && down) {
      if (down.received !== down.size) return this.#stop(this.#downloads, id, 'Failed: not complete');
      this.#downloads.delete(id);
      this.#pack(down);
      this.#ui.save(down.blob, down.name);
      down.row.done('Received');
    }
  }

  #pack(t) {
    t.blob = new Blob([t.blob, ...t.parts]);
    t.parts = [];
  }

  #stop(map, id, text, tell) {
    const t = map.get(id);
    if (!t) return;
    map.delete(id);
    if (tell && (t.begun || map === this.#downloads)) this.#send('FileCancel', { id });
    t.wake?.();
    t.row.done(text);
  }

  /** The connection is closed. */
  reset() {
    this.#sent.clear();
    for (const map of [this.#uploads, this.#downloads]) {
      for (const id of [...map.keys()]) this.#stop(map, id, 'Connection lost');
    }
  }
}
