// Session messages. Must agree with spec/protocol.md and src/proto.rs.

export const MAX_CLIPBOARD = 512 << 10;
export const MAX_FILE_CHUNK = 64 << 10;

const utf8 = new TextEncoder();
const text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

const SPEC = {
  StreamRequest: [0x10, 'display u32 max_w u16 max_h u16 fps u8 codecs u8 max_kbps u32 audio bool'],
  FrameAck: [0x11, 'frame u32 decode_queue u8'],
  KeyframeRequest: [0x12, ''],
  Extra: [0x13, 'stream u8 message bytes'],
  PointerMove: [0x20, 'x u16 y u16'],
  PointerButton: [0x21, 'button u8 down bool clicks u8 x u16 y u16'],
  Scroll: [0x22, 'dx i16 dy i16 phase u8'],
  Key: [0x23, 'keycode u16 down bool'],
  Text: [0x24, 'text text'],
  ReleaseAll: [0x25, ''],
  Pen: [0x26, 'pressure u16 tilt_x i16 tilt_y i16'],
  Pinch: [0x27, 'amount i16 phase u8'],
  Clipboard: [0x30, 'text text'],
  FileBegin: [0x40, 'id u32 size u64 name text'],
  FileChunk: [0x41, 'id u32 data bytes'],
  FileEnd: [0x42, 'id u32'],
  FileCancel: [0x43, 'id u32'],
  FileAck: [0x44, 'id u32 received u64'],
  FileRequest: [0x46, ''],
  VirtualDisplayAdd: [0x50, 'w u16 h u16 fps u8 hidpi bool keep bool'],
  VirtualDisplayRemove: [0x51, 'display u32'],
  FitDisplay: [0x52, 'display u32 w u16 h u16 fps u8 all bool'],
  SetPrivacy: [0x53, 'on bool'],
  WatchWindows: [0x54, 'mode u8'],
  ActivateWindow: [0x55, 'window u32'],
  AddCode: [0x56, 'text text'],
  FillWindows: [0x57, 'on bool'],
  ShowApps: [0x59, ''],
  PlaceWindow: [0x5a, 'window u32 display u32 half u8'],
  EndWindow: [0x5b, 'window u32 end u8'],
  ArrangeDisplays: [0x58, 'list bytes'],
  SetControl: [0x65, 'on bool'],
  ScreenSize: [0x66, 'w u16 h u16 fps u8'],
  Ping: [0x60, 'value big'],
  Pong: [0x61, 'value big'],
  RtcOffer: [0x62, 'stun short sdp text'],
  Direct: [0x63, ''],
  Displays: [0x80, 'list displays'],
  VideoConfig: [0x81, 'codec u8 display u32 w u16 h u16 fps u8 description bytes'],
  VideoFrame: [0x82, 'frame u32 time u64 key bool data bytes'],
  AudioConfig: [0x83, 'codec u8 rate u32 channels u8 description bytes'],
  AudioFrame: [0x84, 'time u64 data bytes'],
  Privacy: [0x85, 'on bool'],
  Access: [0x86, 'flags u8 secret text'],
  Windows: [0x87, 'list windows'],
  AppIcon: [0x88, 'app u32 name short png bytes'],
  ActiveDisplay: [0x89, 'display u32'],
  Cursor: [0x8a, 'w u16 h u16 x u16 y u16 png bytes'],
  ExtraVideo: [0x8b, 'stream u8 message bytes'],
  RtcAnswer: [0x8c, 'sdp text'],
  Stats: [0x8d, 'kbps u32 max_kbps u32 min_rtt_us u32 in_flight u32 skipped u16 mac short viewer short'],
  Notice: [0x8f, 'code u8 text text'],
};

const byType = new Map();
for (const [name, [type, fields]] of Object.entries(SPEC)) {
  const list = (fields.match(/\S+ \S+/g) ?? []).map((f) => f.split(' '));
  SPEC[name] = { type, list };
  byType.set(type, { name, list });
}

const SIZE = { u8: 1, bool: 1, u16: 2, i16: 2, u32: 4, u64: 8, big: 8 };

export function encode(name, values = {}) {
  const { type, list } = SPEC[name];
  let size = 1;
  const parts = list.map(([field, kind]) => {
    let v = values[field];
    if (kind === 'text' || kind === 'short') v = utf8.encode(v);
    if (kind === 'short') v = Uint8Array.of(v.length, ...v);
    size += SIZE[kind] ?? v.length;
    return [kind, v];
  });
  const out = new Uint8Array(size);
  const view = new DataView(out.buffer);
  out[0] = type;
  let at = 1;
  for (const [kind, v] of parts) {
    if (kind === 'u8' || kind === 'bool') view.setUint8(at, v);
    else if (kind === 'u16') view.setUint16(at, v);
    else if (kind === 'i16') view.setInt16(at, v);
    else if (kind === 'u32') view.setUint32(at, v);
    else if (kind === 'u64' || kind === 'big') view.setBigUint64(at, BigInt(v));
    else out.set(v, at);
    at += SIZE[kind] ?? v.length;
  }
  return out;
}

/** Returns null for an unknown type. Throws if the body is not valid. */
export function decode(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let at = 1;
  const read = {
    u8: () => view.getUint8(at++),
    bool: () => view.getUint8(at++) !== 0,
    u16: () => view.getUint16((at += 2) - 2),
    i16: () => view.getInt16((at += 2) - 2),
    u32: () => view.getUint32((at += 4) - 4),
    big: () => view.getBigUint64((at += 8) - 8),
    u64: () => Number(read.big()),
    bytes: (n = bytes.length - at) => {
      if (at + n > bytes.length) throw new RangeError('short message');
      return bytes.subarray(at, (at += n));
    },
    text: (n) => text.decode(read.bytes(n)),
    short: () => read.text(read.u8()),
    windows: () =>
      Array.from({ length: read.u8() }, () => ({ id: read.u32(), app: read.u32(), front: read.bool(), title: read.short() })),
    displays: () =>
      Array.from({ length: read.u8() }, () => {
        const d = { id: read.u32(), w: read.u16(), h: read.u16() };
        const flags = read.u8();
        return { ...d, main: !!(flags & 1), virtual: !!(flags & 2), fit: !!(flags & 4), name: read.short() };
      }),
  };
  const known = byType.get(view.getUint8(0));
  if (!known) return null;
  const msg = { type: known.name };
  for (const [field, kind] of known.list) msg[field] = read[kind]();
  if (at !== bytes.length) throw new RangeError('long message');
  return msg;
}
