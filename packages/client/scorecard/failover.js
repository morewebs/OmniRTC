// Voice over two paths, on a virtual clock: a speaker and a listener joined by the media path
// (datagrams) and by the voice relay (a reliable, ordered WebSocket). The real Encoder, Decoder,
// JitterBuffer, MediaWatch and Recent run; the few lines of engine.js and worker.js that join
// them are mirrored here. ICE restarts and the browser reporting the connection down are left
// out, so without the watch a dead media path stays silent to the end of the run.
//
//   node packages/client/scorecard/failover.js      SEEDS=5
import { pathToFileURL } from 'node:url';
import { MediaWatch, Recent } from '../src/voice/failover.js';
import { Decoder, Encoder } from '../src/voice/fec.js';
import { JitterBuffer } from '../src/voice/jitter.js';
import { Link, PROFILES } from './link.js';

const MEASURE_FROM = 5000;
const DURATION = 20_000;
const CLEAN = { delay: 40, jitter: 0, loss: 0, rate: 0, queue: 300 };

/** A WebSocket hop: a lost packet is sent again, and everything behind it waits its turn. */
class Stream {
  constructor(link) {
    this.link = link;
    this.queue = []; // [send or arrival time, message, arrived]
    this.last = 0;
  }

  send(now, bytes, message) {
    this.queue.push({ at: now, bytes, message, arrival: null });
  }

  deliver(now) {
    const out = [];
    for (const item of this.queue) {
      if (item.arrival !== null || item.at > now) continue;
      const arrival = this.link.send(now, item.bytes + 60);
      if (arrival === null) item.at = now + 200;
      else item.arrival = this.last = Math.max(this.last, arrival);
    }
    while (this.queue.length && this.queue[0].arrival !== null && this.queue[0].arrival <= now) out.push(this.queue.shift().message);
    return out;
  }
}

/**
 * `access` is the listener's link. `kill` names whose media path dies ('listener' or 'speaker'),
 * `at` ms after MEASURE_FROM; `mute` is [from, to] in which the speaker sends nothing.
 */
export function run({ access = PROFILES.clean.link, kill, at = 2000, mute, watch = true, replay = true, delay = 40 }, seed) {
  const leg = { ...CLEAN, delay };
  const lan = { ...access, delay: access.delay - 40 + delay };
  // Both ways to the listener cross the same radio, so they share its queue, fades and stalls.
  const radio = new Link(lan, seed + 100);
  const up = new Link(leg, seed);
  let dead = null; // whose media path died
  const toServer = new Stream(new Link(leg, seed + 200)); // speaker -> server
  const toListener = new Stream(radio); // server -> listener
  const fromListener = new Stream(new Link(lan, seed + 400)); // listener -> server
  const toSpeaker = new Stream(new Link(leg, seed + 500)); // server -> speaker
  const watcher = new MediaWatch();
  const recent = new Recent();
  const encoder = new Encoder();
  const decoder = new Decoder();
  const buffer = new JitterBuffer();
  let flying = []; // { at, link, packet } on the media path
  const spoken = [];
  const played = new Map(); // frame number -> when
  let want = false; // listener asks for the relay
  let serverWants = false;
  let relaying = false; // speaker copies to the relay
  let mediaBytes = 0;
  let pullAt = 10;
  let relayBytes = 0;
  const measured = (now) => now >= MEASURE_FROM && now < MEASURE_FROM + DURATION;
  const relay = (now, packet) => {
    if (measured(now)) relayBytes += packet.length;
    toServer.send(now, packet.length, packet);
  };
  const receive = (now, packet, path) => {
    const frames = decoder.push(packet);
    watcher.heard('speaker', path, now, frames.length);
    const repair = path === 'relay' && watcher.live('speaker', now);
    for (const f of frames) buffer.push(f.seq, f.frame, now, { rebuilt: f.rebuilt || repair, frameMs: 20 });
  };

  for (let now = 0; now < MEASURE_FROM + DURATION + 1000; now++) {
    if (now === MEASURE_FROM + at) dead = kill;
    const muted = mute && now >= MEASURE_FROM + mute[0] && now < MEASURE_FROM + mute[1];
    if (now % 20 === 0) {
      spoken.push({ at: now, muted });
      if (!muted) {
        const frame = new Uint8Array(60);
        frame[0] = 0x48;
        new DataView(frame.buffer).setUint32(1, spoken.length - 1);
        const packet = encoder.pack(frame, 1, 8);
        recent.add(packet, now);
        if (measured(now)) mediaBytes += packet.length;
        const arrives = dead === 'speaker' ? null : up.send(now, packet.length + 70);
        if (arrives !== null) flying.push({ at: arrives, link: radio, packet });
        if (relaying) relay(now, packet);
      }
    }
    const still = [];
    for (const item of flying) {
      if (item.at > now) still.push(item);
      else if (item.link) {
        const arrives = dead === 'listener' ? null : item.link.send(now, item.packet.length + 70);
        if (arrives !== null) still.push({ at: arrives, packet: item.packet });
      } else receive(now, item.packet, 'media');
    }
    flying = still;
    for (const packet of toServer.deliver(now)) {
      if (serverWants) toListener.send(now, packet.length, packet);
    }
    for (const message of fromListener.deliver(now)) {
      if (message === 'ping') toListener.send(now, 4, 'pong');
      else {
        serverWants = message;
        toSpeaker.send(now, 4, message);
      }
    }
    for (const on of toSpeaker.deliver(now)) {
      if (on && !relaying && replay) for (const packet of recent.since(now)) relay(now, packet);
      relaying = on;
    }
    for (const message of toListener.deliver(now)) {
      watcher.relayAlive(now);
      if (message !== 'pong') receive(now, message, 'relay');
    }
    if (now % 200 === 0) fromListener.send(now, 4, 'ping');
    if (watch && now % 40 === 0) {
      const wanted = watcher.wanted(now);
      if (wanted !== want) fromListener.send(now, 4, (want = wanted));
    }
    if (now === pullAt) {
      const next = buffer.pull(now);
      // A shortened frame (one voice cycle dropped, taken as 5 ms) is over sooner: that is catching up.
      pullAt += next.stretch < 0 ? 15 : 20;
      if (next.action === 'play') played.set(new DataView(next.data.buffer, next.data.byteOffset).getUint32(1), now);
    }
  }

  // The longest wait for the next sound while there was something to say, and what never played.
  let gap = 0;
  let lost = 0;
  let before = null; // when the last frame was played
  let unheard = null; // when the first frame said and not played since was spoken
  spoken.forEach(({ at: said, muted }, number) => {
    if (muted) before = unheard = null;
    if (!measured(said) || muted) return;
    const when = played.get(number);
    if (when === undefined) {
      lost++;
      unheard ??= said;
    } else {
      // Nothing played yet since a mute: from the first frame that should have been.
      const since = before === null ? unheard : before + 20;
      if (since !== null) gap = Math.max(gap, when - since);
      before = when;
      unheard = null;
    }
  });
  // Nothing more to the end of the run.
  if (unheard !== null) gap = Math.max(gap, MEASURE_FROM + DURATION - (before === null ? unheard : before + 20));
  return { gap_ms: gap, lost_ms: lost * 20, relayed_pct: (100 * relayBytes) / mediaBytes };
}

// How far the moment of death is shifted: the gap depends on where it falls between the 20 ms
// frames, the 40 ms watch and the 200 ms pings.
export const PHASES = [0, 28, 56, 84, 112, 140, 168, 196];

/** Worst gap and loss, and mean relay traffic, over the seeds (and moments of death). */
export function score(options, seeds) {
  const at = options.kill ? PHASES.map((phase) => (options.at ?? 2000) + phase) : [options.at];
  const runs = at.flatMap((at) => Array.from({ length: seeds }, (_, i) => run({ ...options, at }, i + 1)));
  return {
    gap_ms: Math.max(...runs.map((r) => r.gap_ms)),
    lost_ms: Math.max(...runs.map((r) => r.lost_ms)),
    relayed_pct: runs.reduce((sum, r) => sum + r.relayed_pct, 0) / runs.length,
  };
}

export const SCENARIOS = {
  'listener-path-dies': { kill: 'listener' },
  'speaker-path-dies': { kill: 'speaker' },
  'listener-path-dies-rtt320': { kill: 'listener', delay: 80 },
  'listener-path-dies-loss10': { kill: 'listener', access: PROFILES.loss10.link },
  'mute-5s': { mute: [2000, 7000] },
  // The path dies while the speaker says nothing.
  'listener-path-dies-muted': { kill: 'listener', mute: [500, 5000] },
  'speaker-path-dies-muted': { kill: 'speaker', mute: [500, 5000] },
  ...Object.fromEntries(
    ['clean', 'jitter', 'loss2', 'loss5', 'loss10', 'loss20', 'loss30', 'burst', 'stalls', '1mbit', '80kbit', 'mobile'].map((name) => [name, { access: PROFILES[name].link }]),
  ),
};

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const seeds = Number(process.env.SEEDS) || 5;
  console.log('CSV,side,scenario,seeds,gap_ms,lost_ms,relayed_pct');
  for (const [name, options] of Object.entries(SCENARIOS)) {
    for (const [side, change] of [['no-watch', { watch: false }], ['no-replay', { replay: false }], ['watch', {}]]) {
      const r = score({ ...options, ...change }, seeds);
      console.log(`CSV,failover-${side},${name},${seeds},${r.gap_ms},${r.lost_ms},${+r.relayed_pct.toFixed(2)}`);
    }
  }
}
