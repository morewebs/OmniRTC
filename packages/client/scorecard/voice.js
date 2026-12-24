// Scorecard of the browser voice channel: the real Encoder, Decoder, JitterBuffer and Controller
// over one simulated access link (plus a fixed 40 ms for the other, clean, leg), on a virtual
// clock. One direction, one speaker, one listener; reports return reliably, as over the relay.
// The server, the media path's own redundancy and the fallback relay are not in it.
// silence_ms counts frames that are never played; gap_ms is the longest the listener waits with
// nothing to play, which waiting for a repair lengthens even when the frame then arrives.
//
//   node packages/client/scorecard/voice.js [profile,...]      SEEDS=5
import { pathToFileURL } from 'node:url';
import { Controller, FIRST_LOSS } from '../src/voice/adapt.js';
import { Decoder, Encoder } from '../src/voice/fec.js';
import { JitterBuffer } from '../src/voice/jitter.js';
import { Link, PROFILES } from './link.js';

const PROFILE_FROM = 2000;
const MEASURE_FROM = 7000;
const OTHER_LEG = 40;
const PACKET_OVERHEAD = 70;
// As worklet.js asks for more; a shortened frame loses one voice cycle (150 Hz here).
const LOW_WATER = 25;
const CYCLE = 1000 / 150;

export function run(profile, seed) {
  const end = MEASURE_FROM + profile.duration;
  const link = new Link({ delay: 40, jitter: 0, loss: 0, rate: 0, queue: 300 }, seed);
  const controller = new Controller();
  const encoder = new Encoder();
  const decoder = new Decoder();
  const buffer = new JitterBuffer();
  const flying = []; // [arrival, packet]
  const reports = []; // [arrival, report]
  const spoken = []; // capture time per frame number
  const played = new Map(); // frame number -> when
  const steps = [...profile.steps];
  let level = controller.level;
  let media = 0;
  let repair = 0;
  let rebuilt = 0;
  let until = 10; // when the sound handed to the playout runs out
  let rest = 0;
  let quiet = 0;
  let gap = 0;
  for (let now = 0; now < end + 1000; now++) {
    if (now === PROFILE_FROM) link.config = profile.link;
    while (steps.length && MEASURE_FROM + steps[0][0] <= now) {
      const [, step] = steps.shift();
      if (step === 'down') link.down = true;
      else if (step === 'up') link.down = false;
      else link.config = step;
    }
    const measuring = now >= MEASURE_FROM && now < end;
    if (now % 20 === 0) {
      const number = spoken.length;
      const frame = new Uint8Array(Math.max(6, Math.round((level.bitrate * 20) / 8000)));
      frame[0] = 0x48; // a 20 ms Opus TOC, one frame
      new DataView(frame.buffer).setUint32(1, number);
      spoken.push(now);
      controller.frameBytes = (controller.frameBytes ?? frame.length) * 0.98 + frame.length * 0.02;
      const packet = encoder.pack(frame, level.repairs, level.window);
      if (measuring) {
        media += frame.length;
        repair += packet.length - frame.length;
      }
      const at = link.send(now, packet.length + PACKET_OVERHEAD);
      if (at !== null) flying.push([at + OTHER_LEG, packet]);
    }
    for (let i = 0; i < flying.length; i++) {
      if (flying[i][0] > now) continue;
      const [[, packet]] = flying.splice(i--, 1);
      for (const f of decoder.push(packet)) {
        if (f.rebuilt && measuring) rebuilt += f.frame.length + 2;
        buffer.push(f.seq, f.frame, now, { rebuilt: f.rebuilt, frameMs: 20 });
      }
    }
    if (now >= rest && until - now < LOW_WATER) {
      const next = buffer.pull(now, (seq) => decoder.awaits(seq));
      // A shortened frame is over sooner: that is catching up.
      const length = next.stretch < 0 ? 20 - CYCLE : 20;
      quiet = next.action === 'play' || !measuring ? 0 : quiet + length;
      gap = Math.max(gap, quiet);
      if (next.first) reports.push([now + 80, FIRST_LOSS]);
      if (next.action === 'idle') rest = now + 20;
      else {
        until = Math.max(until, now);
        if (next.action === 'play') {
          const number = new DataView(next.data.buffer, next.data.byteOffset).getUint32(1);
          if (!played.has(number)) played.set(number, until);
        }
        until += length;
      }
    }
    if (now % 1000 === 999) {
      const report = buffer.report();
      if (report) reports.push([now + 80, report]);
      level = controller.update(now);
    }
    if (!link.down && reports.length && reports[0][0] <= now) {
      const rr = reports.shift()[1];
      level = controller.report("listener", rr, now);
      if (process.env.T && rr !== FIRST_LOSS) console.log(now, "loss", rr.loss.toFixed(2), "burst", rr.burst, "q", rr.queueMs|0, "->", level.bitrate, level.repairs, level.window, "budget", controller.budget|0, "floor", buffer.floor|0);
    }
  }

  let heard = 0;
  let total = 0;
  let silence = 0;
  let longest = 0;
  const delays = [];
  spoken.forEach((at, number) => {
    if (at < MEASURE_FROM || at >= end) return;
    total++;
    if (played.has(number)) {
      heard++;
      silence = 0;
      delays.push(played.get(number) - at);
    } else {
      silence += 20;
      longest = Math.max(longest, silence);
    }
  });
  delays.sort((a, b) => a - b);
  return {
    heard_pct: (100 * heard) / total,
    silence_ms: longest,
    gap_ms: gap,
    p95_ms: delays[Math.floor(delays.length * 0.95)] ?? 0,
    redundant_pct: (100 * repair) / media,
    // Repair bytes that did not turn into a frame.
    needless_pct: (100 * Math.max(0, repair - rebuilt)) / media,
  };
}

/** Mean over seeds; the longest silence and gap are the worst seen. */
export function score(name, seeds) {
  const runs = Array.from({ length: seeds }, (_, i) => run(PROFILES[name], i + 1));
  const out = {};
  for (const key of Object.keys(runs[0])) {
    const values = runs.map((r) => r[key]);
    out[key] = key === 'silence_ms' || key === 'gap_ms' ? Math.max(...values) : values.reduce((a, b) => a + b) / seeds;
  }
  return out;
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const names = process.argv[2]?.split(',') ?? Object.keys(PROFILES);
  const seeds = Number(process.env.SEEDS) || 5;
  const keys = ['heard_pct', 'silence_ms', 'gap_ms', 'p95_ms', 'redundant_pct', 'needless_pct'];
  console.log(`CSV,side,profile,seeds,${keys.join()}`);
  for (const name of names) {
    const result = score(name, seeds);
    console.log(`CSV,browser-voice,${name},${seeds},${keys.map((k) => +result[k].toFixed(2)).join()}`);
  }
}
