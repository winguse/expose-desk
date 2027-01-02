// Login, connection, message dispatch and the toolbar.

import { MAX_CLIPBOARD, decode, encode } from './proto.js';
import { Session } from './crypto.js';
import { Direct, directSupported, iceServers, STUN } from './direct.js';
import { HDR, Video, supportedCodecs } from './video.js';
import { Audio, audioSupported } from './audio.js';
import { Input, View, fitSize } from './input.js';
import { Touch, dragArrows } from './touch.js';
import { Keyboard } from './keyboard.js';
import { Files } from './files.js';
import { Details, pairOf } from './stats.js';
import { Apps, DOUBLE_TAP } from './apps.js';
import { showShortcuts } from './shortcuts.js';
import { Screens, hasMoreScreens } from './screens.js';
import { Scanner, secretIn } from './scan.js';

const $ = (id) => document.getElementById(id);
const SECRET = 'expose-desk secret';
const WS_URL = 'expose-desk ws';
const SCAN_HINT = 'Scan the QR code on the Mac, or open a one-time link from it.';
const coarse = matchMedia('(pointer: coarse)').matches;
const hdrScreen = matchMedia('(dynamic-range: high)');

let secret = '';
let wsUrl = '';
// What the Mac permits. It sends it after each login and each change.
let mayControl = false;
let controls = false;
let viewOnly = false; // the user went to view mode, and stays there after a new connection
// The messages that the Mac accepts in view mode.
const IN_VIEW = new Set(['StreamRequest', 'FrameAck', 'KeyframeRequest', 'AddCode', 'SetControl', 'ScreenSize', 'Ping', 'Pong']);
let codecs = 0;
// The home screen app opened this page in Safari for picture in picture. The value is the display.
let popDisplay = new URLSearchParams(location.search).get('pip');
if (popDisplay !== null) history.replaceState(null, '', location.pathname + location.hash);
let current = null; // the connection: { ws, session, timer, unanswered, direct }
const DIRECT_RETRY = 60000; // ms
let directAfter = 0; // time of the next try after a direct connection failed
let retry = 0;
let retryTimer = 0;
let display = Number(popDisplay); // requested, 0 = main
let shown = 0; // streamed now
let displays = [];
const AUDIO = 'expose-desk audio';
let audioOn = audioSupported() && localStorage.getItem(AUDIO) !== 'false';
let fitted = false; // the user wants a Mac display with the shape of this screen
let fitSource = 0; // the display that it replaces
let fitAll = false; // it replaces all displays
let screenOff = false; // trackpad & keyboard only (no video stream)

const ready = () => !!current?.session?.ready;
const isDirect = () => !!current?.direct?.on;
const send = (type, values) => ready() && (controls || IN_VIEW.has(type)) && (isDirect() ? current.direct : current.session).send(encode(type, values));
const buffered = () => (isDirect() ? current.direct : current?.session)?.buffered ?? 0;

// ---- Login and connection ----

/** Accepts only wss:// or loopback ws:// endpoints from the link fragment. */
function validWsUrl(url) {
  if (!url) return false;
  try {
    const u = new URL(url);
    return u.protocol === 'wss:' || (u.protocol === 'ws:' && (u.hostname === 'localhost' || u.hostname === '127.0.0.1' || u.hostname === '[::1]'));
  } catch {
    return false;
  }
}

/** Reads the secret (and optional ws URL) from the link fragment and removes it from the address bar. */
function takeSecret() {
  const raw = location.hash.slice(1);
  if (!raw) return false;
  history.replaceState(null, '', location.pathname + location.search);
  let nextSecret = '';
  let nextWs = '';
  if (raw.includes('=') && (raw.startsWith('ws=') || raw.startsWith('code=') || raw.includes('&code=') || raw.includes('&ws='))) {
    const params = new URLSearchParams(raw);
    nextSecret = params.get('code') ?? '';
    const candidate = params.get('ws') ?? '';
    nextWs = validWsUrl(candidate) ? candidate : '';
  } else {
    try {
      nextSecret = decodeURIComponent(raw);
    } catch {
      nextSecret = raw;
    }
  }
  if (!nextSecret && !nextWs) return false;
  secret = nextSecret;
  wsUrl = nextWs;
  if (secret) sessionStorage.setItem(SECRET, secret);
  else sessionStorage.removeItem(SECRET);
  if (wsUrl) sessionStorage.setItem(WS_URL, wsUrl);
  else sessionStorage.removeItem(WS_URL);
  return true;
}

/** This tab always keeps the secret. The device keeps it only if the Mac permits that. */
function keepSecret(keep) {
  sessionStorage.setItem(SECRET, secret);
  if (wsUrl) sessionStorage.setItem(WS_URL, wsUrl);
  else sessionStorage.removeItem(WS_URL);
  if (keep) {
    localStorage.setItem(SECRET, secret);
    if (wsUrl) localStorage.setItem(WS_URL, wsUrl);
    else localStorage.removeItem(WS_URL);
  } else {
    localStorage.removeItem(SECRET);
    localStorage.removeItem(WS_URL);
  }
}

function isExternalWs(url) {
  if (!url) return false;
  try {
    return new URL(url).origin !== location.origin.replace(/^http/, 'ws');
  } catch {
    return true;
  }
}

function card(message, button) {
  showCamera(false);
  $('card').hidden = false;
  $('message').textContent = message;
  const canConnect = !!secret || !!wsUrl;
  $('scan').hidden = !button || canConnect || !navigator.mediaDevices;
  $('connect').hidden = !button || !canConnect;
  $('connect').textContent = button ?? '';
  $('cancel').hidden = !!button || !codecs;
  if (button && canConnect) $('connect').focus();
}

function connect() {
  clearTimeout(retryTimer);
  retryTimer = 0;
  card('Connecting…');
  const target = wsUrl || location.origin.replace(/^http/, 'ws') + '/ws';
  const c = { ws: new WebSocket(target), unanswered: 0 };
  current = c;
  c.timer = setTimeout(() => lost(c), 20000);
  c.ws.onclose = () => lost(c);
  c.ws.onopen = () => {
    if (current !== c) return;
    c.session = new Session(c.ws, secret, {
      onReady: () => opened(c),
      onMessage: (bytes) => incoming(c, bytes),
      onEnd: (code, error) => ended(c, code, error),
    });
  };
}

function incoming(c, bytes) {
  c.unanswered = 0;
  stats.bytes += bytes.length;
  const msg = decode(bytes);
  if (msg) receive(msg);
}

/** Tries to connect without the server, again and again. The tunnel continues until that works. */
function goDirect(c) {
  const mode = $('route').value;
  if (current !== c || mode === 'off' || !directSupported()) return;
  const wait = directAfter - performance.now();
  if (wait > 0) return setTimeout(goDirect, wait, c);
  let direct;
  let servers;
  const handlers = {
    offer: (sdp) => c.session.send(encode('RtcOffer', { stun: servers.mac, sdp })),
    open() {
      c.session.send(encode('Direct'));
      showStats();
    },
    message(bytes) {
      try {
        incoming(c, bytes);
      } catch (e) {
        c.session.fail(e);
      }
    },
    end() {
      if (direct.on) return directLost(c);
      c.direct = null;
      hintDirect(mode, servers.turn);
      setTimeout(goDirect, DIRECT_RETRY, c);
    },
  };
  try {
    servers = iceServers(mode === 'servers' ? $('servers').value : '');
    direct = c.direct = new Direct(servers.ice, handlers);
  } catch {
    toast('A STUN or TURN server in the settings is not valid.');
  }
}

let hinted = false; // one time, until the user changes the settings
function hintDirect(mode, turn) {
  if (hinted) return;
  hinted = true;
  toast(
    'No direct connection, so all data goes through the server. ' +
      (mode === 'default'
        ? 'You can select “Direct connection: Use STUN / TURN” in the settings.'
        : turn
          ? 'Check the TURN server in the settings.'
          : 'Your network possibly needs a TURN server. You can add one in the settings.'),
    12000,
  );
}

/** Messages are lost, so connect again through the tunnel. */
function directLost(c) {
  directAfter = performance.now() + DIRECT_RETRY;
  lost(c, 0);
}

function opened(c) {
  clearTimeout(c.timer);
  retry = 0;
  $('card').hidden = true;
  $('app').classList.add('live');
  input.start();
  if (!coarse) focusMac();
  const now = performance.now();
  Object.assign(stats, { bytes: 0, frames: 0, drawn: 0, total: 0, start: now, since: now, mac: null, pair: null });
  const ping = () => {
    if (c.unanswered++ >= 14) return lost(c);
    sampleStats();
    send('Ping', { value: Math.round(performance.now()) });
    showStats();
  };
  c.timer = setInterval(ping, 1000);
  ping();
  c.role = null; // the Mac sends Access next
  requestStream();
  goDirect(c);
  stayAwake();
}

/** The Mac tells what this viewer can do. */
function setRole(msg) {
  const first = current.role === null;
  const [may, now, keep] = [1, 2, 4].map((flag) => !!(msg.flags & flag));
  secret = msg.secret;
  keepSecret(keep);
  if (first) sendScreen(); // for a display that the Mac makes for this viewer
  mayControl = may;
  const old = current.role;
  current.role = controls = now;
  $('control').hidden = !may;
  $('control').setAttribute('aria-pressed', !now);
  setView(!now);
  if (first && now && viewOnly) return send('SetControl', { on: false });
  if (old === now) return;
  if (now) {
    input.release(); // sends the Caps Lock state, which the Mac did not accept before
    watchWindows();
    if (!first) requestStream(); // the Mac selected the display before
    sendFit(); // without `fitted`, this removes the display of a viewer before this one
    send('FillWindows', { on: fill }); // after FitDisplay, because the Mac restores the windows after the display
    // Not sent if it is off: curtain mode stays on until a viewer turns it off.
    if (wantPrivacy) send('SetPrivacy', { on: true });
    return;
  }
  if (!first) toast('View mode. A different viewer can control the Mac.');
  apps.reset();
  screens.close();
  toggleKeys(false);
  closePanels();
  refit(); // the picture has a new size
}

// In view mode, the page has one row of buttons at the top, and full screen hides it.
let immersed = false;
function setView(on) {
  $('app').classList.toggle('view', on);
  // The buttons that view mode has. They are the last ones of their row.
  $(on ? 'top' : 'actions').append($('pip'), $('fullscreen'), $('disconnect'));
  immersed &&= on;
  placeBars();
}

function sendScreen() {
  const [w, h] = macSize(view.full);
  send('ScreenSize', { w, h, fps: Number($('fps').value) });
}
$('control').addEventListener('click', () => {
  viewOnly = controls;
  send('SetControl', { on: !controls });
});

/** Stops everything that belongs to this connection. Returns false if it was already stopped. */
function stop(c, code) {
  if (!c || current !== c) return false;
  current = null;
  clearTimeout(c.timer);
  c.direct?.close();
  if (c.session) c.session.close(code);
  else c.ws.close();
  input.stop();
  video.reset();
  files.reset();
  apps.reset();
  if (retryTimer) screens.pause();
  else screens.close();
  toggleKeys(false);
  closePanels();
  $('app').classList.remove('live');
  screenOff = false;
  $('app').classList.remove('trackpad-only');
  $('screen-off').setAttribute('aria-pressed', 'false');
  showPrivacy(false); // the Mac sends the state again if it is on
  $('stats').hidden = $('pop').hidden = true;
  wakeLock?.release();
  wakeLock = null;
  if (document.fullscreenElement && !retryTimer) document.exitFullscreen();
  if (document.pictureInPictureElement && !retryTimer) document.exitPictureInPicture();
  return true;
}

function lost(c, delay = Math.min(30, 2 ** retry++)) {
  if (current !== c) return;
  retryTimer = setTimeout(connect, delay * 1000);
  stop(c, delay ? undefined : 4004); // the Mac keeps the displays if the viewer comes back at once
  card(`No connection to the Mac. Next try in ${delay} s.`);
}

function ended(c, code, error) {
  if (current !== c) return;
  const text = {
    4000: 'The connection was closed because of a protocol error.',
    4001: 'The link or QR code is old, or your access ended. Scan a new QR code on the Mac.',
    4002: 'Another viewer connected to this Mac.',
    4003: 'The user of the Mac disconnected you.',
    4005: 'Your access ended. Scan a new QR code on the Mac.',
  }[code];
  if (code === 4004) return directLost(c);
  if (!text) return lost(c);
  const mtlsProbe = code === 4001 && !secret;
  stop(c);
  if (code === 4001 || code === 4005 || error?.login) forget();
  card(mtlsProbe ? SCAN_HINT : (error?.message ?? text), 'Connect');
}

function forget() {
  secret = '';
  wsUrl = '';
  sessionStorage.removeItem(SECRET);
  sessionStorage.removeItem(WS_URL);
  localStorage.removeItem(SECRET);
  localStorage.removeItem(WS_URL);
}

$('card').addEventListener('submit', (e) => {
  e.preventDefault();
  if (!secret && !wsUrl) return;
  retry = 0;
  connect();
});

// ---- QR code ----

const scanner = new Scanner($('camera'));

function showCamera(on) {
  if (!on) scanner.stop();
  $('camera').hidden = !on;
  $('connect').hidden = on || !secret; // a small screen has no place for all
  $('scan').textContent = on ? 'Stop camera' : 'Scan QR code';
}

$('scan').addEventListener('click', async () => {
  if (scanner.on) return card(SCAN_HINT, 'Connect');
  $('message').textContent = 'Show the QR code on the Mac, and point the camera at it.';
  showCamera(true);
  try {
    await scanner.start((text) => {
      const hash = secretIn(text, location.origin);
      if (hash) location.replace(hash); // the same as a link: `hashchange` connects
      else $('message').textContent = 'This QR code is not for this Mac.';
    });
  } catch (e) {
    showCamera(false);
    $('message').textContent =
      e.name === 'NotAllowedError' ? 'The browser does not permit the camera. Allow it, or open a link from the Mac.' : `The camera does not work: ${e.message}`;
  }
});
document.addEventListener('visibilitychange', () => document.hidden && scanner.on && showCamera(false));

function quit() {
  clearTimeout(retryTimer);
  retryTimer = 0;
  stop(current);
  card('Disconnected.', 'Connect');
}
$('cancel').addEventListener('click', quit);
$('disconnect').addEventListener('click', quit);
addEventListener('online', () => retryTimer && connect());
document.addEventListener('visibilitychange', () => !document.hidden && retryTimer && connect());
addEventListener('hashchange', () => {
  if (!takeSecret() || !codecs) return;
  clearTimeout(retryTimer);
  stop(current);
  connect();
});

// ---- Messages ----

function receive(msg) {
  switch (msg.type) {
    case 'VideoFrame':
      stats.frames++;
      return video.receive(msg);
    case 'ExtraVideo':
      return screens.receive(msg);
    case 'AudioFrame':
      return audio.receive(msg);
    case 'VideoConfig':
      shown = msg.display;
      showDisplays();
      return video.configure(msg);
    case 'AudioConfig':
      return audio.configure(msg);
    case 'Displays': {
      const old = displays.find((d) => d.fit);
      displays = msg.list;
      const fit = displays.find((d) => d.fit);
      // After a rotation of the phone, stay on the display that the user looks at.
      if (fit && (fit.id !== old?.id || (fit.id === display && (fit.w !== old.w || fit.h !== old.h)))) {
        display = fit.id;
        view.zoom = 1;
        requestStream();
      }
      const has = (id) => displays.some((d) => d.id === id);
      if (display && !has(display)) {
        display = fit?.id ?? (has(fitSource) ? fitSource : 0);
        requestStream();
      }
      screens.displays(displays);
      return showDisplays();
    }
    case 'Access':
      return setRole(msg);
    case 'Privacy':
      if (msg.on === wantPrivacy && msg.on !== privacy && toldPrivacy !== msg.on) {
        toldPrivacy = msg.on;
        toast(
          msg.on
            ? 'Curtain mode on. It stays on after you disconnect. At the Mac, hold Esc for 3 seconds to lock it.'
            : 'Curtain mode off. People at the Mac can see and use it.',
          8000,
        );
      }
      return showPrivacy(msg.on);
    case 'Notice':
      return toast(msg.text, msg.code === 1 ? 5000 : 12000);
    case 'Cursor':
      if (cursor) URL.revokeObjectURL(cursor.url);
      cursor = { ...msg, url: URL.createObjectURL(new Blob([msg.png], { type: 'image/png' })) };
      return showCursor();
    case 'AppIcon':
      return apps.icon(msg);
    case 'Windows':
      return apps.set(msg.list);
    case 'ActiveDisplay':
      return controls && followTo(msg.display);
    case 'Clipboard':
      return fromMac(msg.text);
    case 'Pong':
      stats.delay = Math.round(performance.now()) - Number(msg.value);
      return showStats();
    case 'Ping':
      // 0 keeps the tunnel open, so the answer uses it too.
      return msg.value ? send('Pong', { value: msg.value }) : current.session.send(encode('Pong', { value: 0 }));
    case 'Stats':
      stats.mac = msg;
      return;
    case 'RtcAnswer':
      return current.direct?.answer(msg.sdp);
    case 'Direct':
      return current.direct?.macSwitched();
    default:
      if (msg.type.startsWith('File')) files.handle(msg);
  }
}

// `bytes`, `frames` and `drawn` are since the last sample. `mac` has the values from the Mac.
const stats = { bytes: 0, frames: 0, drawn: 0, total: 0, start: 0, since: 0, delay: null, text: '', detail: false, mac: null, rates: '', pair: null };
const details = new Details($('stats-detail'));

/** Each second. */
function sampleStats() {
  const now = performance.now();
  const seconds = (now - stats.since) / 1000;
  if (seconds < 0.5) return;
  const mbps = (stats.bytes * 8) / seconds / 1e6;
  const [fps, drawn] = [stats.frames, stats.drawn].map((n) => Math.round(n / seconds));
  stats.text = `${mbps.toFixed(1)} Mbps · ${fps} fps`;
  stats.rates = `${fps} received, ${drawn} drawn, ${stats.mac?.skipped ?? 0} skipped`;
  details.add({ time: now, fps, mbps, delay: stats.delay, target: stats.mac && stats.mac.kbps / 1000 });
  stats.total += stats.bytes;
  Object.assign(stats, { bytes: 0, frames: 0, drawn: 0, since: now });
  if (stats.detail && isDirect()) current.direct.report()?.then((report) => (stats.pair = pairOf(report)));
}

function showStats() {
  const { delay } = stats;
  $('stats').hidden = delay === null;
  $('stats').className = [delay > 250 ? 'bad' : delay > 100 && 'slow', isDirect() && 'direct', stats.detail && 'detail'].filter(Boolean).join(' ');
  $('stats-line').textContent = `${delay} ms` + (stats.detail || $('settings-panel').open ? ` · ${stats.text} · ${isDirect() ? 'direct' : 'server'}` : '');
  $('stats-detail').hidden = !stats.detail;
  if (stats.detail && delay !== null) details.show(statRows(), performance.now());
}

function statRows() {
  const { mac, pair } = stats;
  const info = video.info;
  const direct = isDirect();
  const seconds = Math.round((performance.now() - stats.start) / 1000);
  const time = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
  const source = displays.find((d) => d.id === shown);
  const kind = (text) => (text ? ` (${text})` : '');
  // Behind NAT, the browser sees a different address of the Mac than the Mac itself.
  const outside = pair?.macAddress && pair.macAddress !== mac?.mac ? `${pair.macAddress}${kind(pair.mac)}` : '';
  return [
    ['Connection', `${direct ? 'WebRTC, UDP' : 'WebSocket, through ' + location.host} · ${time}`],
    ['Mac', direct && mac?.mac && mac.mac + (outside ? `, seen as ${outside}` : kind(pair?.mac))],
    ['This device', direct && mac?.viewer && mac.viewer + kind([pair?.here, pair?.network].filter(Boolean).join(', '))],
    ['Round trip', mac && `${stats.delay} ms, video at least ${(mac.min_rtt_us / 1000).toFixed(1)} ms`],
    ['Video', info && `${info.w} × ${info.h}` + (source ? ` of ${source.w} × ${source.h}` : '')],
    ['Codec', info && info.codec + (info.hdr ? ', HDR' : '')],
    ['Bit rate', mac && `target ${(mac.kbps / 1000).toFixed(1)}, limit ${(mac.max_kbps / 1000).toFixed(1)} Mbps`],
    ['Frames/s', stats.rates],
    ['Waiting', mac && `${Math.round(mac.in_flight / 1024)} KB in network, ${info?.queue ?? 0} in decoder`],
    ['Received', `${((stats.total + stats.bytes) / 1e6).toFixed(1)} MB`],
  ];
}

let wakeLock = null;
/** Keeps the screen of this device on. The browser releases it when the page is hidden. */
async function stayAwake() {
  try {
    const lock = await navigator.wakeLock?.request('screen');
    if (!lock) return;
    if (!ready()) return lock.release();
    wakeLock = lock;
  } catch {
    // Not permitted, for example at low battery.
  }
}
document.addEventListener('visibilitychange', () => !document.hidden && ready() && stayAwake());

function streamValues() {
  const [max_kbps, limit] = $('quality').value.split(' ').map(Number);
  return { max_kbps, limit, fps: Number($('fps').value), codecs: hdrScreen.matches ? codecs : codecs & ~HDR };
}
function requestStream() {
  if (screenOff && controls) {
    send('StreamRequest', { display, max_w: 0, max_h: 0, fps: 0, codecs: 0, max_kbps: 0, audio: false });
    return;
  }
  const { limit, ...values } = streamValues();
  // The same limit for both sides, so a phone can rotate without a new stream.
  const side = limit || Math.min(65535, Math.round(Math.max(screen.width, screen.height) * devicePixelRatio));
  send('StreamRequest', { ...values, display, max_w: side, max_h: side, audio: audioOn });
}

function toast(text, ms = 5000) {
  $('toast').textContent = text;
  $('toast').hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => ($('toast').hidden = true), ms);
}

// ---- Media, input, files ----

const view = new View();
let covered = 0; // pixels of the page below the soft keyboard
const draw = () => {
  const { x, y, w, h } = view.rect;
  Object.assign($('screen').style, { width: `${w}px`, height: `${h}px`, transform: `translate(${x}px, ${y}px)` });
  const [px, py] = [x + touch.cursor[0] * w, y + touch.cursor[1] * h];
  $('pointer').style.transform = `translate(${px}px, ${py}px)`;
  showMap();
  // A mouse or a finger on the picture must be able to get to them, but this pointer cannot.
  if (touch.trackpad) {
    avoid($('stats'), px, py);
    if (!mapGrab) avoid($('map'), px, py);
  }
};
/** Moves the statistics or the map to the other side if the pointer comes near. */
function avoid(box, x, y) {
  const { offsetWidth: w, offsetHeight: h, offsetTop: top } = box;
  const near = y > top - 40 && y < top + h + 40 && (x < w + 40 || x > view.stage[0] - w - 40);
  if (near) box.toggleAttribute('data-left', x > view.stage[0] / 2);
}
/** For a tap on the statistics or the map: it moves to the next corner, clockwise. A double tap calls `double`. */
function cornerTap(box, double) {
  let timer = 0; // of a tap that can become a double tap
  return () => {
    const second = timer;
    clearTimeout(timer);
    timer = 0;
    if (second) return double();
    timer = setTimeout(() => {
      timer = 0;
      box.toggleAttribute('left' in box.dataset === 'bottom' in box.dataset ? 'data-bottom' : 'data-left');
    }, DOUBLE_TAP);
  };
}
const tapStats = cornerTap($('stats'), () => {
  stats.detail = !stats.detail;
  showStats();
});
$('stats').addEventListener('pointerup', (e) => e.button || tapStats());

// The map, if only a part of the picture is visible: a small button in the bar. It is larger while the user holds the
// button, or after a double tap until the next one. The user drags the button or the larger map to see a different part.
// A tap on the larger map moves it to the next corner, and a double tap changes its size.
const MAP = 220; // pixels of the long side
let mapPinned = false;
let mapSmall = false;
let mapTap = -DOUBLE_TAP; // time of the last tap on the button
let mapGrab = null; // the last position of the finger, while it holds the button or the map
let mapMoved = false;
function showMap() {
  const part = view.part();
  const large = part && (mapGrab || mapPinned);
  const appears = (part && $('map-button').hidden) || (large && $('map').hidden);
  $('map-button').hidden = !part;
  $('map').hidden = !large;
  if (!part) return;
  const [vw, vh] = view.video;
  const place = (map, scale) => {
    const { x, y, w, h } = part;
    const [mw, mh] = [vw * scale, vh * scale];
    Object.assign(map.style, { width: `${mw}px`, height: `${mh}px` });
    Object.assign(map.lastChild.style, { left: `${x * mw}px`, top: `${y * mh}px`, width: `${w * mw}px`, height: `${h * mh}px` });
  };
  place($('map-button').firstChild, Math.min(34 / vw, 28 / vh));
  // Less than half of the width, so that it can move away from the pointer.
  const scale = Math.min(MAP / Math.max(vw, vh), (view.stage[0] * 0.45) / vw, (view.stage[1] - 34) / vh);
  place($('map'), mapSmall ? scale * 0.6 : scale);
  if (!appears) return;
  drawMap();
  if (codecs & HDR) send('KeyframeRequest'); // an HDR canvas can be read only directly after it is drawn
}
function drawMap() {
  for (const map of document.querySelectorAll('#map-button:not([hidden]) .map, #map:not([hidden])')) {
    const canvas = map.firstChild;
    const [w, h] = [map.clientWidth, map.clientHeight].map((v) => Math.round(v * devicePixelRatio));
    if (canvas.width !== w || canvas.height !== h) Object.assign(canvas, { width: w, height: h });
    const context = canvas.getContext('2d');
    context.imageSmoothingQuality = 'high'; // the button is very small
    context.drawImage($('screen'), 0, 0, w, h);
  }
}
function grabMap(e) {
  if (e.button) return;
  mapGrab = [e.clientX, e.clientY];
  mapMoved = false;
  e.currentTarget.setPointerCapture(e.pointerId);
}
/** The frame moves as far as the finger, from any place. After the frame stops at an edge, the way back starts at once. */
function moveMap(e) {
  if (!mapGrab) return;
  const [dx, dy] = [e.clientX - mapGrab[0], e.clientY - mapGrab[1]];
  if (!mapMoved && Math.hypot(dx, dy) < 6) return; // a tap
  if (mapMoved) {
    const scale = view.rect.w / $('map').clientWidth;
    view.pan(-dx * scale, -dy * scale);
  }
  mapMoved = true;
  mapGrab = [e.clientX, e.clientY];
  draw();
}
$('map').addEventListener('pointerdown', grabMap);
$('map').addEventListener('pointermove', moveMap);
$('map').addEventListener('lostpointercapture', () => {
  if (!mapMoved) tapMap();
  dropMap();
});
const tapMap = cornerTap($('map'), () => {
  mapSmall = !mapSmall;
  $('map').hidden = true; // showMap then draws it again in the new size
  draw();
});
function dropMap() {
  mapGrab = null;
  const part = view.part();
  if (!touch.trackpad || !part) return;
  const [x, y] = [(touch.cursor[0] - part.x) / part.w, (touch.cursor[1] - part.y) / part.h];
  if (Math.min(x, y) >= 0 && Math.max(x, y) <= 1) return;
  // The pointer comes along. If not, its next movement would bring the old part back.
  touch.cursor = [part.x + part.w / 2, part.y + part.h / 2];
  input.move(touch.cursor);
  moved();
}
$('map-button').addEventListener('pointerdown', (e) => {
  if (e.button) return;
  closePanels();
  grabMap(e);
  if (!mapPinned) {
    const { left, top } = $('map-button').getBoundingClientRect(); // the map is beside it
    $('map').toggleAttribute('data-left', left < innerWidth / 2);
    $('map').toggleAttribute('data-bottom', top > innerHeight / 2);
  }
  draw();
});
$('map-button').addEventListener('pointermove', moveMap);
$('map-button').addEventListener('lostpointercapture', () => {
  const now = performance.now();
  const double = !mapMoved && now - mapTap < DOUBLE_TAP;
  mapTap = mapMoved || double ? -DOUBLE_TAP : now;
  if (double) pinMap();
  dropMap();
  draw();
});
$('map-button').addEventListener('click', (e) => e.detail || pinMap()); // from a keyboard
function pinMap() {
  mapPinned = !mapPinned;
  $('map-button').setAttribute('aria-pressed', mapPinned);
  draw();
}
// The map and the statistics are on the stage, but their events are not for the Mac. The soft keyboard stays open.
for (const type of ['pointerdown', 'pointermove', 'mousedown', 'mouseup', 'touchstart', 'touchmove', 'touchend', 'touchcancel', 'wheel']) {
  for (const id of ['map', 'stats']) {
    $(id).addEventListener(type, (e) => {
      e.stopPropagation();
      if (!type.startsWith('pointer')) e.preventDefault();
    }, { passive: false });
  }
}

/** Shows where the pointer goes, before the video shows it. */
function moved() {
  draw();
  $('pointer').classList.add('on');
  clearTimeout(moved.timer);
  moved.timer = setTimeout(() => $('pointer').classList.remove('on'), 400);
}
new ResizeObserver(() => {
  view.stage = [$('stage').clientWidth || 1, $('stage').clientHeight || 1];
  // The soft keyboard covers a part of the picture, but does not make it smaller.
  if (!input.soft) view.full = view.stage;
  else if (view.full?.[0] !== view.stage[0]) view.full = [view.stage[0], view.stage[1] + covered]; // after a rotation
  view.layout();
  if (input.soft) view.reveal(touch.cursor);
  $('app').style.setProperty('--space', `${view.stage[1] - 12}px`); // the height for a panel
  draw();
}).observe($('stage'));

const video = new Video($('screen'), send, {
  size(w, h) {
    view.video = [w, h];
    view.layout();
    draw();
    $('pop').hidden = popDisplay === null;
  },
  canvas: () => document.pictureInPictureElement && fillSmall(),
  drawn() {
    stats.drawn++;
    drawMap();
  },
  fallback() {
    codecs = codecs & HDR ? codecs & ~HDR : 1;
    requestStream();
  },
});

const audio = new Audio(() => {
  toast('This browser cannot play the audio.');
  setAudio(false);
});

const input = new Input(send, {
  over: (e, win) => screens.over(e, win),
  busy: () => buffered() > 64 << 10,
  paste: toMac,
  sync: () => sync,
  sticky: showSticky,
  composing: showComposing,
  zoom(x, y, factor) {
    view.zoomAt(x, y, factor);
    draw();
  },
});
input.attach($('stage'), $('sink'), view);
// The same directions as on a Mac trackpad: the picture moves with the fingers.
const SWIPES = {
  tap: () => toggleKeys(!input.soft),
  up: () => input.shortcut('ControlLeft', 'ArrowUp'),
  down: () => input.shortcut('ControlLeft', 'ArrowDown'),
  left: () => stepDisplay(1),
  right: () => stepDisplay(-1),
};
const touch = new Touch(
  view,
  input,
  () => (touch.trackpad ? moved() : draw()),
  (gesture) => SWIPES[gesture](),
);
touch.attach($('stage'));

const files = new Files(send, buffered, {
  add(name, size, cancel) {
    const item = document.createElement('li');
    const label = document.createElement('span');
    const bar = document.createElement('progress');
    const button = document.createElement('button');
    label.textContent = name;
    bar.max = size || 1;
    bar.value = 0;
    bar.setAttribute('aria-label', name);
    button.type = 'button';
    button.textContent = 'Cancel';
    button.addEventListener('click', cancel);
    item.append(label, bar, button);
    $('transfers').prepend(item);
    closePanels($('files-panel'));
    $('files-panel').open = true;
    showBars(true);
    return {
      progress: (bytes) => (bar.value = bytes),
      done(text) {
        label.textContent = `${name}: ${text}`;
        bar.remove();
        button.remove();
      },
    };
  },
  save(blob, name) {
    const link = document.createElement('a');
    link.href = URL.createObjectURL(blob);
    link.download = name;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 60000);
  },
});

const BROWSER = /Safari|Chrome|Chromium|Firefox|Edge|Brave|Opera|Vivaldi|^Arc$/; // the bar has buttons for these
let allWindows = false; // the strip shows all displays
const watchWindows = () => send('WatchWindows', { mode: allWindows ? 2 : 1 });
const apps = new Apps($('strip'), {
  activate(window) {
    send('ActivateWindow', { window });
    closePanels();
  },
  apps(list) {
    const icons = list.slice(0, 3).map(({ url }) => {
      const image = new Image();
      image.src = url;
      image.alt = '';
      return image;
    });
    $('stack').replaceChildren($('stack').firstElementChild, ...icons);
    $('for-browser').hidden = !BROWSER.test(list[0]?.name);
  },
  double: toggleAllWindows,
  menu: openWindowMenu,
});
function toggleAllWindows() {
  allWindows = !allWindows;
  toast(allWindows ? 'Windows of all displays' : 'Windows of this display', 2000);
  watchWindows();
}

// The menu of one window
const windowMenu = $('window-menu');
let menuWindow = 0;
let menuAt = null; // the place of the icon on the page
function openWindowMenu(window, button) {
  menuWindow = window;
  menuAt = button.getBoundingClientRect();
  $('move-list').replaceChildren(
    ...(displays.length < 2 ? [] : displays).map((d) => {
      const item = document.createElement('button');
      item.type = 'button';
      item.append($('next-display').firstElementChild.cloneNode(true), `Move to ${d.name || 'Display'}`);
      item.addEventListener('click', () => placeWindow(d.id, 0));
      return item;
    }),
  );
  $('toast').hidden = true; // it can be on the menu
  windowMenu.hidden = false;
  putMenu(windowMenu);
}
/** Beside the icon at `menuAt`, and inside of the page. */
function putMenu(windowMenu) {
  const page = $('app').getBoundingClientRect();
  const { offsetWidth: w, offsetHeight: h } = windowMenu;
  const side = getComputedStyle($('strip')).flexDirection === 'column';
  const x = side ? menuAt.left - w - 6 : menuAt.left;
  const y = side ? menuAt.top - page.top : menuAt.top > page.height / 2 ? menuAt.top - page.top - h - 6 : menuAt.bottom - page.top + 6;
  windowMenu.style.left = `${Math.max(6, Math.min(x, page.width - w - 6))}px`;
  windowMenu.style.top = `${Math.max(6, Math.min(y, page.height - h - 6))}px`;
}
function placeWindow(display, half) {
  if (half && fill) setFill(false); // it would make the window large again
  send('PlaceWindow', { window: menuWindow, display, half });
  closePanels();
}
for (const b of windowMenu.querySelectorAll('[data-half]')) {
  b.addEventListener('click', () => placeWindow(0, Number(b.dataset.half)));
}
for (const b of windowMenu.querySelectorAll('[data-end]')) {
  b.addEventListener('click', () => {
    send('EndWindow', { window: menuWindow, end: Number(b.dataset.end) });
    closePanels();
  });
}

// ---- Clipboard ----

let shared = null; // the last text that both sides had
let waiting = null; // text from the Mac that needs a user action to copy
// It is on by default. This device remembers the choice.
const SYNC = 'expose-desk clipboard sync';
let sync = localStorage.getItem(SYNC) !== 'false';
$('clipboard-sync').setAttribute('aria-pressed', sync);
$('clipboard-sync').addEventListener('click', () => {
  sync = !sync;
  localStorage.setItem(SYNC, sync);
  $('clipboard-sync').setAttribute('aria-pressed', sync);
  waiting = null;
  toast(sync ? 'Clipboard sync on' : 'Clipboard sync off', 2000);
});

async function fromMac(text) {
  // Forget the shared text: the Mac clipboard changed.
  if (!sync) return void (shared = null);
  shared = waiting = text;
  await copyWaiting();
  if (waiting === text) toast('The Mac copied text. Click or press a key to copy it here.');
}

async function copyWaiting() {
  const text = waiting;
  if (text === null) return;
  try {
    // Only the window with the focus can do it.
    const { clipboard } = (screens.all.find((e) => e.win.document.hasFocus())?.win ?? window).navigator;
    await clipboard.writeText(text);
    if (waiting === text) waiting = null;
  } catch {
    // Not permitted now. The next user action tries again.
  }
}
for (const type of ['keydown', 'pointerup']) addEventListener(type, copyWaiting, true);
addEventListener('blur', () => (waiting = null)); // the user can copy something newer in a different window

/** Returns false if the text is too large. Does not send text that the Mac already has: this keeps its rich clipboard. */
function toMac(text) {
  if (!text || text === shared) return true;
  if (new TextEncoder().encode(text).length > MAX_CLIPBOARD) {
    toast('The clipboard text is too large (maximum 512 KiB).', 12000);
    return false;
  }
  shared = text;
  send('Clipboard', { text });
  return true;
}

$('send-clipboard').addEventListener('click', async () => {
  try {
    if (toMac(await navigator.clipboard.readText())) toast('Clipboard text sent.');
  } catch {
    toast('The browser did not permit access to the clipboard.');
  }
});

// ---- Bars ----

const focusMac = () => input.sink.focus({ preventScroll: true });

// One open panel at a time. A tap beside it closes it.
function toggleStrip(open) {
  if (open === $('strip').classList.contains('open')) return;
  const from = $('stack').getBoundingClientRect();
  $('strip').classList.toggle('open', open);
  $('stack').setAttribute('aria-expanded', open);
  if (!open) return;
  $('strip').querySelector('[aria-current=true]')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  if (matchMedia('(prefers-reduced-motion: reduce)').matches) return;
  // The icons come out of the stack.
  for (const icon of $('strip').children) {
    const { left, top } = icon.getBoundingClientRect();
    icon.animate([{ transform: `translate(${from.left - left}px, ${from.top - top}px)`, opacity: 0 }, {}], {
      duration: 300,
      easing: 'cubic-bezier(.2, .9, .3, 1.1)',
    });
  }
}
function closePanels(except) {
  for (const panel of document.querySelectorAll('details[open]')) if (panel !== except) panel.open = false;
  windowMenu.hidden = true;
  // The click that ends a long press on the display button must not close its menu.
  if (except !== $('next-display') || !displayHeld) $('display-menu').hidden = true;
  if (except !== $('stack')) toggleStrip(false);
}
// The first tap on the stack opens the row there, so the second one of a double tap is on the row.
let stackTap = -DOUBLE_TAP;
$('bottom').addEventListener('click', (e) => {
  if (performance.now() - stackTap > DOUBLE_TAP) return;
  stackTap = -DOUBLE_TAP;
  e.stopImmediatePropagation();
  toggleAllWindows();
}, true);
$('stage').addEventListener('pointerdown', () => $('app').matches(coarse ? '.full.peek' : '.view.peek') && showBars(false));
for (const id of ['top', 'bottom']) {
  $(id).addEventListener('click', ({ target }) => {
    if (!target.closest('.panel, #strip')) closePanels(target.closest('details, button'));
  }, true);
}
$('shade').addEventListener('click', () => {
  closePanels();
  if (!coarse) focusMac();
});
// A touch that moves or is long gives no click. The Mac must not get this touch.
$('shade').addEventListener('touchend', (e) => {
  e.preventDefault();
  closePanels();
});
// The bars are above the shade.
document.addEventListener('pointerdown', ({ target }) => {
  if (target !== $('shade') && !windowMenu.contains(target)) windowMenu.hidden = true;
  if (target !== $('shade') && !$('display-menu').contains(target)) $('display-menu').hidden = true;
}, true);
$('stack').addEventListener('click', () => {
  stackTap = performance.now();
  toggleStrip(true);
});
$('stage').addEventListener('pointerdown', () => toggleStrip(false));
$('next-app').addEventListener('click', () => apps.next());
$('launcher').addEventListener('click', () => send('ShowApps')); // closePanels shows the buttons again
$('mode').addEventListener('click', () => {
  const select = $('touch-mode');
  select.selectedIndex = (select.selectedIndex + 1) % select.length;
  select.dispatchEvent(new Event('change'));
  toast($('mode').title, 2000);
});
$('settings-panel').addEventListener('toggle', () => stats.delay !== null && ready() && showStats());

// After a mouse click on a button, keys go to the Mac again. Keyboard users stay in the bar.
for (const id of ['top', 'bottom']) {
  $(id).addEventListener('click', (e) => e.detail && !coarse && ready() && e.target.closest('button') && focusMac());
}
$('mode').hidden = !navigator.maxTouchPoints;
for (const b of document.querySelectorAll('nav button:not([title]), #keys button:not([title])')) b.title = b.ariaLabel ?? '';

/** Makes the buttons of a row that scrolls a little larger, so that its end always cuts one: the user sees that there are more. */
function cutLast(row) {
  row.style.removeProperty('--item');
  const { flexDirection, paddingTop } = getComputedStyle(row);
  const side = flexDirection === 'column';
  const [size, all] = side ? [row.clientHeight - parseFloat(paddingTop), row.scrollHeight] : [row.clientWidth, row.scrollWidth];
  if (all <= (side ? row.clientHeight : size) + 1) return;
  const visible = 0.65; // of the last button
  const count = Math.floor(size / (side ? 44 : 48) - visible);
  if (count > 0) row.style.setProperty('--item', `${size / (count + visible)}px`);
}
/** Shows with a fade that a row has more buttons. */
function fade(row) {
  const side = getComputedStyle(row).flexDirection === 'column';
  const [at, size, all] = side ? [row.scrollTop, row.clientHeight, row.scrollHeight] : [row.scrollLeft, row.clientWidth, row.scrollWidth];
  row.classList.toggle('before', at > 1);
  row.classList.toggle('after', at + size < all - 1);
}
for (const id of ['top', 'bottom', 'actions', 'strip', 'keys']) {
  const row = $(id);
  const update = () => {
    if (id !== 'keys') cutLast(row);
    fade(row);
  };
  row.addEventListener('scroll', () => fade(row), { passive: true });
  new ResizeObserver(update).observe(row);
  new MutationObserver(update).observe(row, { childList: true, subtree: true, attributeFilter: ['hidden', 'open'] });
  // A mouse has only a vertical wheel.
  row.addEventListener('wheel', (e) => !e.deltaX && (row.scrollLeft += e.deltaY), { passive: true });
}

// With a mouse in full screen, the picture has all the space. The bar comes from the handle at the top.
const wholeScreen = matchMedia('(display-mode: fullscreen)');
const oneBar = matchMedia('(min-width: 900px) and (min-height: 501px)');
const mouse = matchMedia('(hover: hover) and (pointer: fine)').matches;
/** On a large screen, shows the windows beside the buttons if there is space for all of them. */
function unfold() {
  const buttons = [...$('bottom').querySelectorAll('#strip button, #launcher, #actions button, summary')];
  const count = buttons.filter((b) => !b.closest('[hidden]')).length;
  const on = oneBar.matches && count * 48 + 16 <= $('bottom').clientWidth; // 16: the padding
  if (on) toggleStrip(false);
  $('bottom').classList.toggle('unfolded', on);
}
new ResizeObserver(unfold).observe($('bottom'));
new MutationObserver(unfold).observe($('bottom'), { childList: true, subtree: true, attributeFilter: ['hidden'] });
oneBar.addEventListener('change', unfold);
let barTimer = 0;
function showBars(on) {
  clearTimeout(barTimer);
  barTimer = 0;
  $('app').classList.toggle('peek', on);
  if (!on) closePanels();
}
// The pin keeps the bar above the picture, as without full screen. This device remembers the choice.
const PIN = 'expose-desk pin';
let pinned = localStorage.getItem(PIN) === 'true';
$('pin').setAttribute('aria-pressed', pinned);
function placeBars() {
  showBars(false);
  const view = $('app').classList.contains('view');
  const full = view || coarse ? immersed : mouse && oneBar.matches && (wholeScreen.matches || !!document.fullscreenElement);
  $('pin').hidden = view || coarse || !full;
  $('app').classList.toggle('full', full && (view || coarse || !pinned));
  // With touch and in view mode, the button also hides the buttons, so it is there without the full screen of the browser.
  $('fullscreen').hidden = !view && !coarse && !document.fullscreenEnabled;
}
$('pin').addEventListener('click', () => {
  pinned = !pinned;
  localStorage.setItem(PIN, pinned);
  $('pin').setAttribute('aria-pressed', pinned);
  placeBars();
  refit(); // the picture has a new size
});
for (const query of [wholeScreen, oneBar]) query.addEventListener('change', placeBars);
document.addEventListener('fullscreenchange', () => {
  immersed &&= !!document.fullscreenElement; // Esc ends both
  placeBars();
});
placeBars();
$('handle').addEventListener('pointerenter', () => (barTimer = setTimeout(showBars, 150, true))); // not if the pointer only passes
$('handle').addEventListener('pointerleave', () => clearTimeout(barTimer));
$('handle').addEventListener('click', () => showBars(true));
$('stage').addEventListener('pointermove', () => {
  if ($('app').classList.contains('peek')) barTimer ||= setTimeout(showBars, 400, false);
});
for (const id of ['top', 'bottom']) {
  $(id).addEventListener('pointerenter', () => {
    clearTimeout(barTimer);
    barTimer = 0;
  });
}

function showDisplays() {
  $('display').replaceChildren(
    ...displays.map((d) => new Option(`${d.name || 'Display'} (${d.w} × ${d.h})${d.virtual ? ', virtual' : ''}`, d.id)),
  );
  $('display').value = shown;
  touch.width = displays.find((d) => d.id === shown)?.w ?? view.video[0];
  $('fit').setAttribute('aria-pressed', showsFit());
  $('next-display').hidden = displays.length < 2;
  $('virtual-remove').disabled = !displays.some((d) => d.id === shown && d.virtual);
}
function showDisplay(id) {
  display = id;
  view.zoom = 1;
  requestStream();
}
$('display').addEventListener('change', () => showDisplay(Number($('display').value)));
function goTo(next) {
  showDisplay(next.id);
  toast(next.name || 'Display', 2000);
}
function stepDisplay(step) {
  const n = displays.length;
  if (n > 1) goTo(displays[(displays.findIndex((d) => d.id === (display || shown)) + step + n) % n]);
}
// A click shows the next display. A long press or a right click shows all of them.
const displayMenu = $('display-menu');
let displayPress = 0; // the timer of a long press
let displayHeld = false; // the click after a long press must do nothing
function openDisplayMenu() {
  clearTimeout(displayPress);
  displayHeld = true;
  closePanels();
  menuAt = $('next-display').getBoundingClientRect();
  displayMenu.replaceChildren(
    ...displays.map((d) => {
      const item = document.createElement('button');
      item.type = 'button';
      item.setAttribute('aria-current', d.id === (display || shown));
      item.append($('next-display').firstElementChild.cloneNode(true), `${d.name || 'Display'} (${d.w} × ${d.h})`);
      item.addEventListener('click', () => {
        closePanels();
        goTo(d);
      });
      return item;
    }),
  );
  displayMenu.hidden = false;
  putMenu(displayMenu);
}
$('next-display').addEventListener('pointerdown', () => {
  displayHeld = false;
  displayPress = setTimeout(openDisplayMenu, 500);
});
for (const type of ['pointerup', 'pointerleave', 'pointercancel']) {
  $('next-display').addEventListener(type, () => clearTimeout(displayPress));
}
$('next-display').addEventListener('contextmenu', (e) => {
  e.preventDefault();
  openDisplayMenu();
});
$('next-display').addEventListener('click', () => (displayHeld ? (displayHeld = false) : stepDisplay(1)));
/** Shows the display with the active window. */
function followTo(id) {
  const next = displays.find((d) => d.id === id);
  if (next && id !== (display || shown) && !screens.has(id)) goTo(next);
}
for (const id of ['quality', 'fps']) {
  $(id).addEventListener('change', () => {
    requestStream();
    screens.restart();
  });
}
for (const id of ['route', 'servers']) {
  $(id).addEventListener('change', () => {
    hinted = false;
    directAfter = 0;
    if (ready()) lost(current, 0);
  });
}
// The user moved the page to a different screen.
hdrScreen.addEventListener('change', () => codecs & HDR && requestStream());

$('virtual-add').addEventListener('click', () => {
  const [w, h] = $('virtual-size').value ? $('virtual-size').value.split(' × ').map(Number) : [screen.width, screen.height];
  send('VirtualDisplayAdd', { w, h, fps: Number($('fps').value), hidpi: $('hidpi').checked, keep: true });
});
$('virtual-remove').addEventListener('click', () => send('VirtualDisplayRemove', { display: shown }));

let privacy = false;
function showPrivacy(on) {
  privacy = on;
  $('privacy').setAttribute('aria-pressed', on);
  showCursor();
}
let cursor = null; // the Mac pointer as an image: { w, h, x, y, url }
let touched = coarse; // the user moves the pointer with a finger, not with a mouse
/** The video has no pointer while curtain mode is on, so the page draws it. For a finger, only a trackpad needs it. */
function showCursor() {
  const image = privacy && cursor;
  const { classList, style } = $('pointer');
  classList.toggle('always', privacy && touched && touch.trackpad);
  classList.toggle('image', !!image);
  const { w, h, x, y, url } = image || {};
  Object.assign(
    style,
    image
      ? { width: `${w}px`, height: `${h}px`, left: `${-x}px`, top: `${-y}px`, backgroundImage: `url("${url}")` }
      : { width: '', height: '', left: '', top: '', backgroundImage: '' },
  );
  $('stage').style.cursor = image ? `image-set(url("${url}") 2x) ${x} ${y}, auto` : '';
  for (const e of screens.all) e.stage.style.cursor = $('stage').style.cursor;
}
for (const type of ['pointerdown', 'pointermove']) {
  $('stage').addEventListener(type, (e) => {
    if (touched === (e.pointerType === 'touch')) return;
    touched = !touched;
    showCursor();
  });
}
// It is on by default. This device remembers the choice.
const PRIVACY = 'expose-desk privacy';
let wantPrivacy = localStorage.getItem(PRIVACY) !== 'false';
let toldPrivacy = null; // the message is not necessary again after each login
$('privacy').addEventListener('click', () => {
  wantPrivacy = !privacy;
  localStorage.setItem(PRIVACY, wantPrivacy);
  send('SetPrivacy', { on: wantPrivacy });
});
$('screen-off').addEventListener('click', () => {
  if (!controls) return;
  screenOff = !screenOff;
  $('app').classList.toggle('trackpad-only', screenOff);
  $('screen-off').setAttribute('aria-pressed', screenOff);
  if (screenOff) video.reset();
  requestStream();
});

const showsFit = () => displays.some((d) => d.fit && d.id === shown);
const macSize = (size) => fitSize(size, Number($('fit-zoom').value) / 100);
function sendFit() {
  const [w, h] = fitted ? macSize(view.full) : [0, 0];
  send('FitDisplay', { display: fitSource, w, h, fps: Number($('fps').value), all: fitAll });
}
/** `all`: the Mac has only this one display. */
function toggleFit(all) {
  // A virtual display of the Mac takes the size of this screen itself, and the Mac keeps it.
  if (!all && displays.some((d) => d.id === shown && d.virtual && !d.fit)) {
    const [w, h] = macSize(view.full);
    toast('This display takes the size of your screen.');
    return send('FitDisplay', { display: shown, w, h, fps: Number($('fps').value), all });
  }
  const shows = showsFit();
  fitted = !shows || (all && !fitAll);
  fitAll = fitted && all;
  if (fitted && !shows) fitSource = shown;
  if (!fitted) screens.close();
  toggleKeys(false);
  toast(!fitted ? 'Restoring the display…' : all ? 'Fitting all displays to your screen…' : 'Fitting this display to your screen…');
  sendFit();
}
// The other screens of this device, each with its own Mac display.
const screens = new Screens(send, { stage: $('stage'), view }, {
  size: macSize,
  stream: streamValues,
  swap: () => input.swap,
  busy: () => buffered() > 64 << 10,
  paste: toMac,
  sync: () => sync,
  closed: () => toast('One display is closed'),
});
/** Full screen on all screens. The Mac gets one display for each. */
async function fitScreens() {
  let details;
  try {
    details = await getScreenDetails();
  } catch {
    toast('Without the permission for window management, only one screen is possible.', 8000);
    return toggleFit(true);
  }
  // The question for the permission can use up the click.
  if (!navigator.userActivation.isActive) return toast('Double-click “Fit screen” again to use all screens.', 8000);
  // In this order, and with `screen`: only then Chrome permits both with one click.
  const { currentScreen } = details;
  if (!document.fullscreenElement) await document.documentElement.requestFullscreen({ screen: currentScreen }).catch(() => {});
  screens.open(details);
  await new Promise((done) => setTimeout(done, 600)); // after the page has its new size
  if (!screens.all.length && !screens.missing.length) return; // the user closed them again
  if (showsFit() && fitAll) screens.displays(displays);
  else toggleFit(true);
  // After the message of toggleFit, which it replaces.
  if (screens.missing.length) {
    // A page cannot open the settings or change them.
    toast(
      `The browser opens only one window for each click. To open all at once: go to chrome://settings/content/popups, add ${location.origin} to the allowed sites, then reload this page. For now, click the new window to open the next one.`,
      25000,
    );
  }
}
let fitTap = 0; // the timer of a tap that can become a double tap
$('fit').addEventListener('click', () => {
  const double = fitTap;
  clearTimeout(fitTap);
  fitTap = 0;
  if (double) return hasMoreScreens() && (screens.missing.length || !(showsFit() && fitAll)) ? fitScreens() : toggleFit(true);
  fitTap = setTimeout(() => {
    fitTap = 0;
    toggleFit(false);
  }, DOUBLE_TAP);
});
function refit() {
  const view = current?.role === false; // the Mac can have made a display for this screen
  if (!fitted && !view) return;
  toggleKeys(false);
  clearTimeout(refit.timer);
  refit.timer = setTimeout(view ? sendScreen : sendFit, 600); // after the page has its new size
}
for (const id of ['fit-zoom', 'fps']) $(id).addEventListener('change', refit);
screen.orientation?.addEventListener('change', refit);
document.addEventListener('fullscreenchange', refit);

// The active window is as large as the display. This device remembers the choice.
const FILL = 'expose-desk fill';
let fill = (localStorage.getItem(FILL) ?? String(coarse)) === 'true';
$('fill').setAttribute('aria-pressed', fill);
function setFill(on) {
  fill = on;
  localStorage.setItem(FILL, fill);
  $('fill').setAttribute('aria-pressed', fill);
  send('FillWindows', { on: fill });
}
$('fill').addEventListener('click', () => {
  setFill(!fill);
  toast(fill ? 'The active window fills the display' : 'Windows have their old size', 2000);
});

function setAudio(on) {
  audioOn = on;
  $('audio').setAttribute('aria-pressed', on);
  if (on) audio.start();
  else audio.stop();
  requestStream();
}
$('audio').addEventListener('click', () => {
  setAudio(!audioOn);
  localStorage.setItem(AUDIO, audioOn);
});
$('audio').hidden = !audioSupported();
$('audio').setAttribute('aria-pressed', audioOn);
// The decoder needs the audio context now, but the browser plays no sound before a user action.
if (audioOn) audio.start();
for (const type of ['keydown', 'pointerup']) addEventListener(type, () => audioOn && audio.start(), true);

$('fullscreen').addEventListener('click', () => {
  if (coarse || current?.role === false) {
    // Also without the full screen of the browser, such as on an iPhone, the buttons go.
    immersed = !immersed;
    placeBars();
    if (!document.fullscreenEnabled) return refit();
    if (immersed === !!document.fullscreenElement) return refit();
  }
  if (document.fullscreenElement) document.exitFullscreen();
  else document.documentElement.requestFullscreen().catch(() => {});
});
document.addEventListener('fullscreenchange', () => {
  // Lets the page receive keys such as Esc and Cmd+W, where the browser supports it.
  if (document.fullscreenElement) navigator.keyboard?.lock?.().catch(() => {});
  else navigator.keyboard?.unlock?.();
});

// Picture in picture: a small window above all others. It only shows the picture.
$('pip').hidden = !document.pictureInPictureEnabled || !$('screen').captureStream;
function fillSmall() {
  $('small').srcObject = $('screen').captureStream();
  send('KeyframeRequest'); // a static screen has no new picture
  return $('small').play();
}
/** iOS permits picture in picture only in Safari, not in a home screen app. Safari does not share the password. */
function popInSafari() {
  toast('Opening Safari… If nothing happens, open this page in Safari yourself.', 8000);
  const bits = crypto.getRandomValues(new Uint8Array(16));
  const code = btoa(String.fromCharCode(...bits)).replace(/\+/g, '-').replace(/\//g, '_').slice(0, 22);
  send('AddCode', { text: code });
  const id = showsFit() ? fitSource : shown; // the fitted display ends with this session
  const hash = wsUrl ? `ws=${encodeURIComponent(wsUrl)}&code=${encodeURIComponent(code)}` : code;
  location.href = `x-safari-${location.origin}${location.pathname}?pip=${id}#${hash}`;
}
// A browser starts picture in picture only after a tap.
$('pop').addEventListener('click', () => {
  popDisplay = null;
  $('pop').hidden = true;
  $('pip').click();
});
$('pip').addEventListener('click', async () => {
  if (navigator.standalone && navigator.maxTouchPoints) return popInSafari();
  if (document.pictureInPictureElement) return document.exitPictureInPicture();
  try {
    await fillSmall();
    await $('small').requestPictureInPicture();
  } catch (e) {
    $('small').srcObject = null;
    toast(`Picture in picture does not work: ${e.message}`);
  }
});
$('small').addEventListener('enterpictureinpicture', () => $('pip').setAttribute('aria-pressed', true));
$('small').addEventListener('leavepictureinpicture', () => {
  $('pip').setAttribute('aria-pressed', false);
  $('small').srcObject = null;
});

function toggleKeys(open) {
  closePassword(false);
  input.soft = open;
  $('keys').classList.toggle('open', open);
  $('keyboard').setAttribute('aria-pressed', open);
  if (open) focusMac();
  else if (coarse) document.activeElement.blur(); // the text field or the password field
}
$('keyboard').addEventListener('click', () => toggleKeys(!input.soft));

/** The text field is not visible, so this shows the letters for an input method, for example Pinyin. */
function showComposing(text) {
  $('composing').hidden = !text;
  $('composing').firstChild.textContent = text;
}

// A password field in place of the keys. The page has only this field or the text field, never both: a password
// manager also fills the text field, and that would go to the Mac.
const sink = $('sink');
const passwordForm = $('password-form');
const macPassword = $('mac-password');
const passwordShow = $('password-show');
$('password-open').addEventListener('click', () => {
  input.local = true;
  $('keys').prepend(passwordForm);
  macPassword.focus({ preventScroll: true }); // before the text field goes away, so that the soft keyboard stays open
  sink.remove();
});
function showPassword(on) {
  macPassword.type = on ? 'text' : 'password';
  passwordShow.setAttribute('aria-pressed', on);
}
function closePassword(focus = true) {
  if (!input.local) return;
  $('keys').prepend(sink);
  if (focus) focusMac();
  macPassword.value = '';
  showPassword(false);
  passwordForm.remove();
  input.local = false;
}
function sendPassword() {
  input.text(macPassword.value);
  closePassword();
}
$('password-send').addEventListener('click', sendPassword);
$('password-cancel').addEventListener('click', () => closePassword());
passwordShow.addEventListener('click', () => showPassword(macPassword.type === 'password'));
macPassword.addEventListener('keydown', (e) => {
  if (e.key !== 'Enter' && e.key !== 'Escape') return;
  e.preventDefault();
  e.stopPropagation(); // the focus moves to the Mac, but this key is not for it
  if (e.key === 'Enter') sendPassword();
  else closePassword();
});
passwordForm.remove();

function showSticky() {
  for (const b of document.querySelectorAll('[data-mod]')) b.setAttribute('aria-pressed', input.sticky.has(b.dataset.mod));
}
// Keep the focus in the text field, so that the soft keyboard stays open.
for (const type of ['pointerdown', 'mousedown']) {
  $('keys').addEventListener(type, (e) => e.target !== macPassword && e.preventDefault());
  for (const id of ['top', 'bottom', 'shade', 'window-menu', 'display-menu']) {
    $(id).addEventListener(type, (e) => input.soft && !e.target.closest('select, input, label') && e.preventDefault());
  }
}
$('keys').addEventListener('click', ({ target }) => {
  const { mod, key } = target.closest('button')?.dataset ?? {};
  if (mod) input.toggleSticky(mod);
  else if (key) input.tap(key);
});
// Shift, Option and Cmd are for all keys of one drag, for example to select text.
let arrowUsed = false;
// The finger covers the button, so the last key shows above the key bar.
function showArrow(code) {
  const hint = $('arrow-hint');
  hint.hidden = false;
  hint.dataset.key = code;
  hint.querySelector('use').setAttribute('href', code ? '#i-arrow' : '#i-arrows');
  if (code) hint.animate([{ scale: 1.25 }, { scale: 1 }], 120); // each key, also if it is the same one
}
$('arrows').addEventListener('pointerdown', (e) => e.button || showArrow(''));
dragArrows(
  $('arrows'),
  (code) => {
    arrowUsed = true;
    input.tapHeld(code);
    showArrow(code);
  },
  () => {
    $('arrow-hint').hidden = true;
    if (arrowUsed) input.releaseSticky();
    arrowUsed = false;
  },
);

for (const b of document.querySelectorAll('[data-combo]')) {
  b.addEventListener('click', () => input.shortcut(...b.dataset.combo.split(' ')));
}
async function paste() {
  try {
    if (sync && !toMac(await navigator.clipboard.readText())) return;
  } catch {
    // Not permitted. Paste what the Mac has.
  }
  input.shortcut('MetaLeft', 'KeyV');
}
showShortcuts(
  {
    list: $('shortcuts-list'),
    edit: $('shortcuts-edit'),
    form: $('shortcuts-form'),
    key: $('shortcuts-key'),
    name: $('shortcuts-name'),
    reset: $('shortcuts-reset'),
  },
  (combo) => (combo === 'MetaLeft KeyV' ? paste() : input.shortcut(...combo.split(' '))),
);

$('pick').addEventListener('click', () => $('picker').click());
$('picker').addEventListener('change', () => {
  files.upload([...$('picker').files]);
  $('picker').value = '';
});
$('get').addEventListener('click', () => send('FileRequest'));
addEventListener('dragover', (e) => {
  e.preventDefault();
  $('stage').classList.add('drop');
});
addEventListener('dragleave', (e) => e.relatedTarget || $('stage').classList.remove('drop'));
addEventListener('drop', (e) => {
  e.preventDefault();
  $('stage').classList.remove('drop');
  if (ready() && controls) files.upload([...e.dataTransfer.files]);
});

// Saved settings
$('swap').checked = !/Mac|iPhone|iPad/.test(navigator.platform);
$('hidpi').checked = devicePixelRatio > 1;
$('touch-mode').value = coarse ? 'trackpad' : 'finger';
$('touch').hidden = !navigator.maxTouchPoints;
for (const el of document.querySelectorAll('[data-save]')) {
  const key = 'expose-desk ' + el.id;
  const field = el.type === 'checkbox' ? 'checked' : 'value';
  const saved = localStorage.getItem(key);
  if (saved !== null) el[field] = field === 'checked' ? saved === 'true' : saved;
  const apply = () => {
    input.swap = $('swap').checked;
    for (const e of screens.all) e.input.swap = input.swap;
    const mode = $('touch-mode');
    touch.trackpad = mode.value === 'trackpad';
    touch.touchscreen = mode.value === 'touchscreen';
    touch.direct = mode.value === 'direct';
    showCursor();
    $('mode').querySelector('use').setAttribute('href', `#i-${mode.value}`);
    const { text, dataset } = mode.selectedOptions[0];
    $('touch-hint').textContent = dataset.hint;
    $('mode').title = $('mode').ariaLabel = `${text}: ${dataset.hint}`;
    touch.scrollSpeed = Number($('scroll-speed').value);
    const route = $('route').value;
    if (route === 'servers' && !/\w/.test($('servers').value)) $('servers').value = STUN;
    $('servers-row').hidden = route !== 'servers';
    $('route-hint').textContent = {
      default: 'Tries a direct way to the Mac, without a STUN or TURN server.',
      servers: 'Also finds a way through most routers.',
      off: 'All data goes through the expose server.',
    }[route];
  };
  apply();
  el.addEventListener('change', () => {
    localStorage.setItem(key, el[field]);
    apply();
  });
}

// iOS does not resize the page for the soft keyboard. Only in home screen apps on an iPhone, its values can be wrong.
const HEIGHTS = 'expose-desk keyboard size';
const keyboard =
  navigator.standalone && /iPhone/.test(navigator.userAgent) ? new Keyboard(JSON.parse(localStorage.getItem(HEIGHTS)) ?? {}) : null;
const fit = () => {
  const { height } = visualViewport;
  const typing = !!document.activeElement?.matches('textarea, input:not([type=checkbox], [type=file])');
  const visible =
    keyboard?.visible(
      { width: innerWidth, height, typing, screen: [screen.width, screen.height].sort((a, b) => a - b), now: performance.now() },
      (sizes) => localStorage.setItem(HEIGHTS, JSON.stringify(sizes)),
    ) ?? height;
  covered = Math.max(0, (keyboard?.page ?? document.documentElement.clientHeight) - visible);
  $('app').style.height = `${visible}px`;
  if (scrollY) scrollTo(0, 0); // iOS can scroll the page to show the text field
  // After the keyboard closes, iOS can keep an old offset.
  const space = document.documentElement.clientHeight - height;
  $('app').style.top = `${Math.max(0, Math.min(visualViewport.offsetTop, space))}px`;
};
visualViewport.addEventListener('resize', fit);
visualViewport.addEventListener('scroll', fit);
// During these events, iOS can still have the old values (WebKit bugs 237851 and 218983), and no other event comes.
if (coarse) setInterval(fit, 250);

// ---- Start ----

const fromLink = takeSecret();
if (!fromLink) {
  secret = sessionStorage.getItem(SECRET) ?? localStorage.getItem(SECRET) ?? '';
  const savedWs = sessionStorage.getItem(WS_URL) ?? localStorage.getItem(WS_URL) ?? '';
  wsUrl = validWsUrl(savedWs) ? savedWs : '';
}
if (!isSecureContext) card('This page needs HTTPS.');
else if (!(codecs = await supportedCodecs())) {
  card('This browser cannot show the video (WebCodecs with H.264 or HEVC). Use a current version of Chrome, Edge, Safari or Firefox.');
} else if (wsUrl && isExternalWs(wsUrl)) {
  // Always confirm the target host when connecting from an external static viewer (e.g. GitHub Pages).
  const target = new URL(wsUrl).host;
  card(`Ready to connect to ${target}. Only continue if you trust this server.`, 'Connect');
} else if (secret) {
  connect();
} else if (!location.hostname.endsWith('.github.io') && location.hostname !== 'wingu.se') {
  // On self-hosted origins, probe once for mTLS certificate login.
  connect();
} else {
  card(SCAN_HINT, 'Connect');
}
