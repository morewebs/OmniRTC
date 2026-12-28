// The `redundancy` option on a simulated uplink: the real Redundancy class fed receiver reports,
// against what a browser sends alone (one copy). Frames are 60 bytes; there is no video and no
// browser bandwidth estimator, and the listener's leg is a fixed clean 40 ms.
//
//   node packages/client/scorecard/uplink.js      SEEDS=10
import { pathToFileURL } from 'node:url';
import { Redundancy, unwrap, wrap } from '../src/voice/red.js';
import { Link, PROFILES } from './link.js';

const PROFILE_FROM = 2000;
const MEASURE_FROM = 7000;
const OTHER_LEG = 40;
const PACKET_OVERHEAD = 70;
const RED = { mimeType: 'audio/red' };

const link = (rate, loss) => ({ link: { ...PROFILES.loss10.link, rate, queue: 500, loss }, steps: [], duration: 30_000 });
/** Links too narrow for many copies, though the browser's one fits. */
export const NARROW = {
  '96kbit-l5': link(96_000, 0.05),
  '100kbit-l10': link(100_000, 0.1),
  '120kbit-l5': link(120_000, 0.05),
  '120kbit-l20': link(120_000, 0.2),
};

/** The browser's packet: one copy of the frame before. */
function browserRed(previous, frame) {
  if (!previous) return wrap(111, frame);
  return Uint8Array.from([0x80 | 111, 960 >> 6, (960 << 2) & 255, previous.length, 111, ...previous, ...frame]);
}

/** Numbers of the frames a RED payload carries. */
function carried(data) {
  const lengths = [];
  let at = 0;
  for (; data[at] & 0x80; at += 4) lengths.push(((data[at + 2] & 3) << 8) | data[at + 3]);
  lengths.push(unwrap(data).frame.length);
  at++;
  return lengths.map((length) => {
    const number = new DataView(data.buffer, data.byteOffset + at).getUint32(1);
    at += length;
    return number;
  });
}

/** The browser's own stream all but fills this one: whatever is queued there stays queued. */
export const FULL = { '80kbit-l5': link(80_000, 0.05) };

/** `every` is the receiver report interval in ms; browsers take 1 to 5 s. */
export function run(profile, seed, { option = true, every = 1000 } = {}) {
  const end = MEASURE_FROM + profile.duration;
  const uplink = new Link({ delay: 40, jitter: 0, loss: 0, rate: 0, queue: 300 }, seed);
  const redundancy = new Redundancy();
  const flying = []; // [arrival, number, payload]
  const got = new Map(); // frame number -> when
  const sent = [];
  const frames = [];
  let newest = -1;
  let from = 0;
  let received = 0;
  let rtt = 80;
  let bytes = 0;
  for (let now = 0; now < end + 1000; now++) {
    if (now === PROFILE_FROM) uplink.config = profile.link;
    if (now % 20 === 0) {
      const number = sent.push(now) - 1;
      const frame = new Uint8Array(60);
      frame[0] = 0x48;
      new DataView(frame.buffer).setUint32(1, number);
      const browser = browserRed(frames.at(-1), frame);
      frames.push(frame);
      const payload = option ? redundancy.frame(browser, RED, 960 * number) : browser;
      if (now >= MEASURE_FROM && now < end) bytes += payload.length;
      const at = uplink.send(now, payload.length + PACKET_OVERHEAD);
      if (at !== null) flying.push([at, number, payload]);
    }
    for (let i = 0; i < flying.length; i++) {
      if (flying[i][0] > now) continue;
      const [[at, number, payload]] = flying.splice(i--, 1);
      received++;
      newest = Math.max(newest, number);
      rtt = at - sent[number] + OTHER_LEG;
      for (const n of carried(payload)) if (!got.has(n)) got.set(n, now + OTHER_LEG);
    }
    if (now > PROFILE_FROM && now % every === 0 && newest >= from) {
      redundancy.report({ loss: Math.max(0, 1 - received / (newest - from + 1)), rtt: rtt / 1000, redTypes: [] });
      received = 0;
      from = newest + 1;
    }
  }
  let total = 0;
  let soon = 0;
  let heard = 0;
  sent.forEach((at, number) => {
    if (at < MEASURE_FROM || at >= end) return;
    total++;
    const delay = got.get(number) - at;
    if (delay <= 300) soon++;
    if (delay <= 700) heard++;
  });
  return { soon_pct: (100 * soon) / total, heard_pct: (100 * heard) / total, bytes_per_packet: bytes / total };
}

export function score(profile, seeds, options) {
  const runs = Array.from({ length: seeds }, (_, i) => run(profile, i + 1, options));
  return Object.fromEntries(Object.keys(runs[0]).map((key) => [key, runs.reduce((sum, r) => sum + r[key], 0) / seeds]));
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const seeds = Number(process.env.SEEDS) || 10;
  const { loss5, loss10, loss20, loss30, burst, mobile } = PROFILES;
  console.log('CSV,side,profile,sender,report_ms,within300%,within700%,bytes_per_packet');
  for (const [name, profile] of Object.entries({ clean: PROFILES.clean, loss5, loss10, loss20, loss30, burst, mobile, ...NARROW, ...FULL })) {
    for (const every of [1000, 5000]) {
      for (const option of [false, true]) {
        const r = score(profile, seeds, { option, every });
        console.log(`CSV,uplink,${name},${option ? 'option' : 'browser'},${every},${r.soon_pct.toFixed(2)},${r.heard_pct.toFixed(2)},${r.bytes_per_packet.toFixed(0)}`);
      }
    }
  }
}
