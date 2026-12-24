import test from 'node:test';
import assert from 'node:assert/strict';
import { Decoder, Encoder, parse } from './fec.js';
import { JitterBuffer } from './jitter.js';
import { Controller, chooseLevel, kbps } from './adapt.js';

function random(seed) {
  let s = seed;
  return () => ((s = (Math.imul(s, 1103515245) + 12345) >>> 0) / 4294967296);
}
function frames(n, rnd) {
  return Array.from({ length: n }, () => {
    const f = new Uint8Array(40 + Math.floor(rnd() * 30)).map(() => rnd() * 256);
    f[0] = 0x48; // a 20 ms Opus TOC, code 0
    return f;
  });
}

/** Send 2000 frames over a lossy link; return the share never recovered within `deadline` frames. */
function simulate({ repairs, window, lost, deadline = 16, start = 0 }) {
  const rnd = random(7);
  const source = frames(2000, rnd);
  const encoder = new Encoder(start);
  const decoder = new Decoder();
  const got = new Map();
  source.forEach((frame, i) => {
    const packet = encoder.pack(frame, repairs, window);
    if (lost(i, rnd)) return;
    for (const f of decoder.push(packet)) {
      const index = f.seq - start;
      assert.deepEqual(f.frame, source[index], `frame ${index} is exact`);
      if (i - index <= deadline) got.set(index, true);
    }
  });
  return 1 - got.size / source.length;
}

test('a packet is an ordinary padded Opus packet and round-trips', () => {
  const [a, b] = frames(2, random(1));
  const encoder = new Encoder();
  encoder.pack(a, 2, 8);
  const packet = encoder.pack(b, 2, 8);
  assert.equal(packet[0] & 3, 3);
  assert.equal(packet[1], 0x41);
  assert.deepEqual(parse(packet).frame, b);
  assert.equal(parse(a), null);
});

test('long packets use multi-byte padding lengths', () => {
  const encoder = new Encoder();
  const source = frames(20, random(3));
  let packet;
  for (const f of source) packet = encoder.pack(f, 6, 16);
  assert.ok(packet.length > 255);
  assert.deepEqual(parse(packet).frame, source.at(-1));
});

test('random loss is repaired', () => {
  const loss = (p) => (_, rnd) => rnd() < p;
  assert.ok(simulate({ repairs: 2, window: 12, lost: loss(0.1) }) < 0.001);
  assert.ok(simulate({ repairs: 3, window: 16, lost: loss(0.2) }) < 0.002);
  assert.ok(simulate({ repairs: 4, window: 20, lost: loss(0.3) }) < 0.005);
  assert.ok(simulate({ repairs: 6, window: 24, lost: loss(0.4) }) < 0.01);
});

test('a 200 ms burst is repaired, across the sequence wrap too', () => {
  const lost = (i) => i % 200 >= 100 && i % 200 < 110;
  assert.ok(simulate({ repairs: 2, window: 32, lost, deadline: 24, start: 65000 }) < 0.001);
});

test('no repair means the link loss shows', () => {
  const left = simulate({ repairs: 0, window: 8, lost: (_, rnd) => rnd() < 0.2 });
  assert.ok(left > 0.17 && left < 0.23);
});

/** Frames arrive per `delayOf`; the sound card pulls every 20 ms. */
function play({ delayOf, count = 500, rate = 1 }) {
  const buffer = new JitterBuffer();
  const arrivals = [];
  for (let i = 0; i < count; i++) {
    const delay = delayOf(i);
    if (delay !== null) arrivals.push({ at: i * 20 * rate + delay, seq: i });
  }
  arrivals.sort((a, b) => a.at - b.at);
  const actions = { play: 0, wait: 0, lost: 0, idle: 0 };
  let k = 0;
  let played = [];
  for (let now = 0; now < count * 20 * rate; now += 20) {
    while (k < arrivals.length && arrivals[k].at <= now) buffer.push(arrivals[k].seq, { seq: arrivals[k++].seq }, now);
    const out = buffer.pull(now);
    actions[out.action]++;
    if (out.action === 'play') {
      played.push(out.data.seq);
      // A shortened frame finishes early, which is how the buffer catches up.
      if (out.stretch < 0) now -= 5;
    }
  }
  return { buffer, actions, played };
}

test('steady arrival plays everything with a small delay', () => {
  const { buffer, actions } = play({ delayOf: () => 30 });
  assert.equal(actions.lost, 0);
  assert.ok(actions.play > 490);
  assert.ok(buffer.target <= 40);
});

test('jitter raises the delay instead of losing frames', () => {
  const rnd = random(5);
  const { buffer, played } = play({ delayOf: () => 30 + rnd() * 80 });
  assert.ok(played.length > 470, String(played.length));
  assert.ok(buffer.target > 70 && buffer.target < 140, String(buffer.target));
});

test('a late burst at the start is forgotten within seconds', () => {
  const { buffer } = play({ delayOf: (i) => (i < 50 ? 800 - i * 15 : 30), count: 600 });
  assert.ok(buffer.target < 60, String(buffer.target));
});

test('a queue that stays is still reported', () => {
  const buffer = new JitterBuffer();
  for (let i = 0; i < 1000; i++) {
    buffer.push(i, {}, i * 20 + (i < 100 ? 30 : 430));
    buffer.pull(i * 20 + 500);
    if (i % 50 === 49 && i < 999) buffer.report();
  }
  buffer.gap.first = 900;
  assert.ok(buffer.report().queueMs > 300);
});

test('order is kept and a lost frame is covered once', () => {
  const { actions, played } = play({ delayOf: (i) => (i % 50 === 25 ? null : 30) });
  assert.ok(actions.lost >= 8 && actions.lost <= 10);
  assert.deepEqual(played, [...played].sort((a, b) => a - b));
});

test('a sender clock 0.1% fast does not build up delay', () => {
  const { buffer, played } = play({ delayOf: () => 30, count: 6000, rate: 0.999 });
  assert.ok(played.length > 5900, String(played.length));
  assert.ok(buffer.target < 80);
});

test('a clean link keeps the protection light', () => {
  const controller = new Controller();
  controller.update(0);
  controller.report('b', { loss: 0, burst: 0, queueMs: 0 }, 1000);
  assert.equal(controller.level.repairs, 1);
});

test('protection follows loss and stays inside the budget', () => {
  assert.ok(chooseLevel({ loss: 0.4, burst: 3, budget: 250 }).repairs > chooseLevel({ loss: 0.05, burst: 1, budget: 250 }).repairs);
  assert.ok(kbps(chooseLevel({ loss: 0.4, burst: 10, budget: 80 })) <= 80);
  const controller = new Controller();
  for (let t = 0; t < 20000; t += 1000) controller.report('b', { loss: 0.2, burst: 2, queueMs: 400 }, t);
  assert.ok(kbps(controller.level) <= 60, String(kbps(controller.level)));
});
