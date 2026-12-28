// The details of the status indicator: a list of values, and graphs of the last 60 seconds.

const SPAN = 60000;
const GAP = 3500; // without samples for longer than this, the line has a gap
const GRAPHS = [
  { label: 'Frame rate, last 60 s', unit: 'fps', key: 'fps', least: 30 },
  { label: 'Bit rate', unit: 'Mbps', key: 'mbps', second: 'target', note: '- - target', least: 1 },
  { label: 'Delay', unit: 'ms', key: 'delay', least: 20 },
];

/** The lines for one value: lists of [x, y], both from 0 to 1. The right end is `now`. */
export function lines(samples, key, now, max) {
  const all = [];
  let last = -Infinity;
  for (const s of samples) {
    if (s[key] == null) continue;
    if (s.time - last > GAP) all.push([]);
    last = s.time;
    all.at(-1).push([1 - (now - s.time) / SPAN, s[key] / max]);
  }
  return all;
}

const short = (n) => (n < 10 && n % 1 ? n.toFixed(1) : String(Math.round(n)));
const KIND = { host: 'local', srflx: 'public', prflx: 'public or local', relay: 'relay' };
const address = (ip, port) => (ip.includes(':') ? `[${ip}]:${port}` : `${ip}:${port}`);

/** The addresses that the browser knows: of the Mac, and the kind of both. */
export function pairOf(report) {
  const all = new Map([...report.values()].map((s) => [s.id, s]));
  const transport = [...all.values()].find((s) => s.type === 'transport' && s.selectedCandidatePairId);
  const pair = all.get(transport?.selectedCandidatePairId) ?? [...all.values()].find((s) => s.type === 'candidate-pair' && s.nominated && s.state === 'succeeded');
  const [here, mac] = [all.get(pair?.localCandidateId), all.get(pair?.remoteCandidateId)];
  if (!here || !mac) return null;
  return {
    here: KIND[here.candidateType],
    mac: KIND[mac.candidateType],
    macAddress: mac.address ? address(mac.address, mac.port) : '',
    network: here.networkType === 'unknown' ? '' : here.networkType,
  };
}

export class Details {
  samples = [];
  #list;
  #graphs;

  constructor(box) {
    const add = (parent, tag, name = '') => {
      const element = document.createElement(tag);
      element.className = name;
      parent.append(element);
      return element;
    };
    this.#list = add(box, 'dl');
    const area = add(box, 'div');
    this.#graphs = GRAPHS.map((graph) => {
      const head = add(area, 'div', 'graph-head');
      add(head, 'span').textContent = graph.label + (graph.note ? ` (${graph.note})` : '');
      return { ...graph, value: add(head, 'span'), canvas: add(area, 'canvas') };
    });
  }

  /** `sample`: { time, fps, mbps, target, delay } */
  add(sample) {
    this.samples.push(sample);
    while (sample.time - this.samples[0].time > SPAN) this.samples.shift();
  }

  /** `rows`: [name, value]. Leaves out the ones without a value. */
  show(rows, now) {
    this.#list.replaceChildren(
      ...rows.filter((r) => r[1]).flatMap(([name, value]) => {
        const [dt, dd] = [document.createElement('dt'), document.createElement('dd')];
        dt.textContent = name;
        dd.textContent = value;
        return [dt, dd];
      }),
    );
    for (const graph of this.#graphs) this.#draw(graph, now);
  }

  #draw({ key, second, unit, least, value, canvas }, now) {
    const values = this.samples.map((s) => s[key]).filter((v) => v != null);
    if (!values.length) return;
    const top = Math.max(...values);
    value.textContent = `${short(values.at(-1))} ${unit} · min ${short(Math.min(...values))} · max ${short(top)}`;
    const max = Math.max(least, top, ...this.samples.map((s) => s[second] ?? 0)) * 1.05;
    const [w, h] = [canvas.clientWidth, canvas.clientHeight];
    canvas.width = w * devicePixelRatio;
    canvas.height = h * devicePixelRatio;
    const c = canvas.getContext('2d');
    c.scale(devicePixelRatio, devicePixelRatio);
    c.strokeStyle = '#fff3';
    c.beginPath();
    for (const y of [0.5, h / 2, h - 0.5]) {
      c.moveTo(0, y);
      c.lineTo(w, y);
    }
    c.stroke();
    const line = (name) => {
      c.beginPath();
      for (const points of lines(this.samples, name, now, max)) {
        points.forEach(([x, y], i) => c[i ? 'lineTo' : 'moveTo'](x * w, h - 1 - y * (h - 2)));
      }
      c.stroke();
    };
    if (second) {
      c.strokeStyle = '#fffb';
      c.setLineDash([3, 3]);
      line(second);
      c.setLineDash([]);
    }
    c.strokeStyle = '#6aa8ff';
    c.lineWidth = 2;
    c.lineJoin = 'round';
    line(key);
  }
}
