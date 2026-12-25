// The conditions on known input: each is applied as for a call, and packets are sent through it.
import { spawn } from 'node:child_process';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { condition } from './conditions.mjs';
import * as net from './net.mjs';

const probe = join(dirname(fileURLToPath(import.meta.url)), 'probe.mjs');
const N = net.PARTIES.listener;
const CLIENT_IP = `10.${N}.2.2`;

const run = (namespace, args) => {
  const command = [process.execPath, probe, ...args.map(String)];
  const child = namespace ? spawn('ip', ['netns', 'exec', namespace, ...command]) : spawn(command[0], command.slice(1));
  let out = '';
  child.stdout.on('data', (d) => { out += d; });
  const ready = new Promise((resolve) => child.stderr.once('data', resolve));
  const done = new Promise((resolve) => child.on('close', () => resolve(out)));
  return { ready, done };
};

/** Sends through the tested party's link in one direction; what left and what arrived. */
async function send(direction, { kbit, ms, bytes = 500, during }) {
  const [from, to, ip] = direction === 'down' ? [null, `cl${N}`, CLIENT_IP] : [`cl${N}`, null, net.SERVER_IP];
  const receiver = run(to, ['recv', ip, 9999, ms + 2500]);
  await receiver.ready;
  const start = performance.timeOrigin + performance.now();
  const sender = run(from, ['send', ip, 9999, kbit, ms, bytes]);
  during?.();
  const sent = Number(await sender.done);
  const got = JSON.parse(await receiver.done);
  const delays = got.map((g) => g[2] - g[1]).sort((a, b) => a - b);
  let highest = -1;
  let late = 0;
  for (const [number] of got) {
    if (number < highest) late++;
    else highest = number;
  }
  /** kbit/s that arrived between two times, in ms from the start of sending. */
  const rate = (a, b) => (8 * got.filter((g) => g[2] - start >= a && g[2] - start < b).reduce((s, g) => s + g[3] + 28, 0)) / (b - a);
  return {
    sent,
    lossPct: 100 * (1 - got.length / sent),
    reorderedPct: got.length ? (100 * late) / got.length : 0,
    delay: (p) => delays[Math.floor(p * (delays.length - 1))],
    rate,
  };
}

const tcpConnects = () => new Promise((resolve) => {
  const child = spawn('ip', ['netns', 'exec', `cl${N}`, 'timeout', '3', 'bash', '-c', `exec 3<>/dev/tcp/${net.SERVER_IP}/8000`]);
  child.on('close', (code) => resolve(code === 0));
});

export async function netCheck() {
  const must = (ok, what) => { if (!ok) throw new Error(`netcheck failed: ${what}`); };
  const f = (v) => v.toFixed(1);
  const apply = (name, direction) => net.shape(N, direction, condition(name));
  for (const direction of ['down', 'up']) {
    apply('clean', direction);
    const clean = await send(direction, { kbit: 400, ms: 3000 });
    console.log(`netcheck clean ${direction}: delay ${f(clean.delay(0.5))} ms loss ${f(clean.lossPct)}% reordered ${f(clean.reorderedPct)}%`);
    must(clean.lossPct === 0 && clean.reorderedPct === 0 && Math.abs(clean.delay(0.5) - 20) < 4, 'clean');

    apply('jitter', direction);
    const jitter = await send(direction, { kbit: 400, ms: 6000 });
    console.log(`netcheck jitter ${direction}: delay p5 ${f(jitter.delay(0.05))} p50 ${f(jitter.delay(0.5))} p95 ${f(jitter.delay(0.95))} ms reordered ${f(jitter.reorderedPct)}%`);
    must(jitter.delay(0.05) < 25 && jitter.delay(0.95) > 75 && Math.abs(jitter.delay(0.5) - 50) < 10 && jitter.reorderedPct > 20 && jitter.lossPct === 0, 'jitter');

    apply('noudp', direction);
    const blocked = await send(direction, { kbit: 400, ms: 1500 });
    const tcp = await tcpConnects();
    console.log(`netcheck noudp ${direction}: udp lost ${f(blocked.lossPct)}% tcp ${tcp ? 'connects' : 'fails'}`);
    must(blocked.lossPct === 100 && tcp, 'noudp');

    apply('step', direction);
    // The same calls a round makes, on a shorter clock: down at 3 s, up again at 6 s.
    const step = await send(direction, {
      kbit: 1500,
      ms: 9000,
      bytes: 1200,
      during: () => {
        setTimeout(() => net.changeRate(N, direction, 300_000), 3000);
        setTimeout(() => net.changeRate(N, direction, 2_000_000), 6000);
      },
    });
    console.log(`netcheck step ${direction}: arrived ${f(step.rate(1000, 3000))} then ${f(step.rate(4000, 6000))} then ${f(step.rate(7000, 9000))} kbit/s`);
    must(step.rate(1000, 3000) > 1350 && step.rate(4000, 6000) < 330 && step.rate(7000, 9000) > 1350, 'step');
  }
  for (const direction of ['down', 'up']) {
    // Both directions are bad, whichever one a call is measured in.
    apply('duplex-loss10-1mbit', 'down');
    const light = await send(direction, { kbit: 500, ms: 8000 });
    apply('duplex-loss10-1mbit', 'down');
    const flood = await send(direction, { kbit: 2000, ms: 4000, bytes: 1200 });
    console.log(`netcheck duplex ${direction}: loss ${f(light.lossPct)}% of 500 kbit/s; of 2000 offered ${f(flood.rate(1000, 4000))} kbit/s arrived`);
    must(Math.abs(light.lossPct - 10) < 4 && flood.rate(1000, 4000) < 1100, `duplex ${direction}`);
  }
  net.shape(0, 'down', condition('clean'));
}
