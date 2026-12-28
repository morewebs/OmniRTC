import test from 'node:test';
import assert from 'node:assert/strict';
import { Decoder, Encoder, parse } from './fec.js';
import { JitterBuffer } from './jitter.js';
import { Controller, FIRST_LOSS, chooseLevel, kbps } from './adapt.js';
import { Redundancy, copiesFor, isRed, ours, repack, unwrap, wrap } from './red.js';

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

test('a healthy link is sent nothing extra, and protection starts with the first lost frame', () => {
  const controller = new Controller();
  controller.update(0);
  controller.report('b', { loss: 0, burst: 0, queueMs: 0 }, 1000);
  assert.equal(controller.level.repairs, 0);
  const buffer = new JitterBuffer();
  const told = [];
  for (let now = 0, seq = 0; now < 1000; now += 20, seq++) {
    if (seq !== 20 && seq !== 30) buffer.push(seq, [seq], now);
    const next = buffer.pull(now);
    if (next.first) told.push(now);
  }
  // Told once, when the first hole is given up, and not again for the second.
  assert.equal(told.length, 1);
  assert.ok(told[0] < 600, `${told[0]}`);
  assert.equal(controller.report('b', FIRST_LOSS, 1500).repairs, 1);
});

test('protection follows loss and stays inside the budget', () => {
  assert.ok(chooseLevel({ loss: 0.4, burst: 3, budget: 250 }).repairs > chooseLevel({ loss: 0.05, burst: 1, budget: 250 }).repairs);
  assert.ok(kbps(chooseLevel({ loss: 0.4, burst: 10, budget: 80 })) <= 80);
  const controller = new Controller();
  for (let t = 0; t < 20000; t += 1000) controller.report('b', { loss: 0.2, burst: 2, queueMs: 400 }, t);
  assert.ok(kbps(controller.level) <= 60, String(kbps(controller.level)));
});

test('a burst is waited out while its repairs are still arriving, then caught up', () => {
  const encoder = new Encoder();
  const decoder = new Decoder();
  const buffer = new JitterBuffer();
  const heard = new Set();
  let delay = 0;
  // 300 ms gone every 4 s, then 9 s of calm: a burst's first frames are repaired 420 ms late.
  const lost = (i) => i < 750 && i % 200 >= 100 && i % 200 < 115;
  for (let i = 0, pullAt = 0; i < 1200; i++) {
    const frame = new Uint8Array(60);
    frame[0] = 0x48;
    new DataView(frame.buffer).setUint32(1, i);
    const packet = encoder.pack(frame, 3, 32);
    if (!lost(i)) for (const f of decoder.push(packet)) buffer.push(f.seq, f.frame, i * 20 + 40, { rebuilt: f.rebuilt });
    for (; pullAt <= i * 20 + 40; ) {
      const next = buffer.pull(pullAt, (seq) => decoder.awaits(seq));
      if (next.action === 'play') {
        const number = new DataView(next.data.buffer, next.data.byteOffset).getUint32(1);
        heard.add(number);
        delay = pullAt - number * 20;
        assert.ok(delay <= 760, `frame ${number} after ${delay} ms`);
      }
      pullAt += next.stretch < 0 ? 15 : 20;
    }
  }
  // Every frame but the last few, which are still in the buffer when the loop ends.
  assert.deepEqual([...Array(1170).keys()].filter((n) => !heard.has(n)), []);
  assert.ok(delay < 150, `still ${delay} ms behind long after the last burst`);
});

// What a browser hands the transform with `red` negotiated: one copy of the frame before.
function redPayload(previous, frame) {
  // One block header (type 111, timestamp offset 960, length), then the primary's type.
  return Uint8Array.from([0xef, 0x0f, 0, previous.length, 0x6f, ...previous, ...frame]);
}

test('our repairs travel inside redundant audio, and a lost frame is rebuilt through it', () => {
  const source = frames(3, random(9));
  const encoder = new Encoder();
  const sent = source.map((frame, i) => repack(redPayload(source[i - 1] ?? frame, frame), true, (f) => encoder.pack(f, 1, 8)));
  for (const data of sent) assert.equal(data[0], 0x6f); // the primary's type, no copies
  const decoder = new Decoder();
  const got = [sent[0], sent[2]].flatMap((data) => decoder.push(ours(data)));
  assert.deepEqual(got.map((f) => f.frame), [source[0], source[2], source[1]]);
  // A plain sender's audio is left alone, redundant or not, and so is a frame we cannot protect.
  assert.equal(ours(redPayload(source[0], source[1])), null);
  assert.equal(ours(source[0]), null);
  const unprotected = redPayload(source[0], source[1]);
  assert.equal(repack(unprotected, true, (f) => f), unprotected);
});

test('redundant audio is told by the frame metadata, not by its bytes', () => {
  assert.ok(isRed({ mimeType: 'audio/red', payloadType: 63 }, []));
  assert.ok(!isRed({ mimeType: 'audio/opus', payloadType: 111 }, [111]));
  assert.ok(isRed({ payloadType: 63 }, [63]));
  assert.ok(!isRed({ payloadType: 111 }, [63]));
});

test('a packet with its repairs stays under 1000 bytes', () => {
  const encoder = new Encoder();
  const big = Array.from({ length: 12 }, () => new Uint8Array(300).fill(1, 1));
  let packet;
  for (const frame of big) packet = encoder.pack(Object.assign(frame, { 0: 0x48 }), 5, 8);
  assert.ok(packet.length <= 999, `${packet.length}`);
  assert.equal(parse(packet).repairs.length, 2);
});

test('uplink redundancy writes what the server reads, and nothing on a healthy link', () => {
  const redundancy = new Redundancy();
  const metadata = { mimeType: 'audio/red' };
  const send = (n) => {
    const browser = wrap(111, Uint8Array.of(0x48, n));
    return [browser, redundancy.frame(browser, metadata, 960 * n)];
  };
  for (const n of [1, 2]) {
    const [browser, out] = send(n);
    assert.equal(out, browser);
  }
  redundancy.report({ loss: 0.05, rtt: 0.08, redTypes: [] });
  // The same bytes as omnirtc-core's red::build (red.rs, the_client_writes_the_same_bytes).
  assert.deepEqual([...send(3)[1]], [0xef, 30, 0, 2, 0xef, 15, 0, 2, 0x6f, 0x48, 1, 0x48, 2, 0x48, 3]);
  // The round trip has grown by a queue.
  redundancy.report({ loss: 0.3, rtt: 0.5, redTypes: [] });
  const [browser, out] = send(4);
  assert.equal(out, browser);
  // Plain Opus is never touched.
  const plain = Uint8Array.of(0x48, 9);
  assert.equal(redundancy.frame(plain, { mimeType: 'audio/opus' }, 0), plain);
  assert.deepEqual(copiesFor(0.02, false), []);
  assert.equal(copiesFor(0.3, false).length, 4);
});

test('deep copies stay under 1000 bytes and reach back 240 ms', () => {
  const redundancy = new Redundancy();
  redundancy.report({ loss: 0.3, rtt: 0.08, redTypes: [63] });
  let out;
  for (let n = 1; n <= 20; n++) out = redundancy.frame(wrap(111, new Uint8Array(300).fill(n)), { payloadType: 63 }, 960 * n);
  assert.ok(out.length <= 1000 && out.length > 900, `${out.length}`);
  assert.equal(unwrap(out).frame[0], 20);
});

test('copies are added one report at a time, out to the distant one a burst needs', () => {
  const redundancy = new Redundancy();
  const seen = [1, 2, 3, 4].map(() => {
    redundancy.report({ loss: 0.08, rtt: 0.08, redTypes: [] });
    return redundancy.distances;
  });
  assert.deepEqual(seen, [[1, 2], [1, 2, 3], [1, 2, 3, 12], [1, 2, 3, 12]]);
});

test('beside video, voice takes no more copies than fit in its share of the uplink', () => {
  const copies = (room) => {
    const redundancy = new Redundancy();
    for (let i = 0; i < 4; i++) redundancy.report({ loss: 0.3, rtt: 0.08, redTypes: [], room });
    return redundancy.distances.length;
  };
  assert.deepEqual([80_000, 270_000, 1_000_000, undefined].map(copies), [0, 2, 4, 4]);
});

test('a longer round trip on a new network does not turn the extra copies off for good', () => {
  const redundancy = new Redundancy();
  redundancy.report({ loss: 0.3, rtt: 0.08, redTypes: [] });
  for (let i = 0; i < 100; i++) redundancy.report({ loss: 0.3, rtt: 0.35, redTypes: [] });
  assert.equal(redundancy.distances.length, 4);
});

test('frames repeated after a hole are played, not skipped before they arrive', () => {
  const buffer = new JitterBuffer();
  const played = [];
  const pull = (now) => {
    const next = buffer.pull(now);
    if (next.action === 'play') played.push(next.data[0]);
  };
  // A clean link, nothing from 1 s to 1.4 s, then the missing frames all at once as repairs.
  for (let now = 0; now < 2000; now += 10) {
    const live = (now % 20 === 0 && now < 1000) || (now % 20 === 0 && now > 1400);
    if (live) buffer.push(now / 20, [now / 20], now);
    if (now === 1400) for (let seq = 50; seq <= 70; seq++) buffer.push(seq, [seq], now, { rebuilt: true });
    if (now % 20 === 10) pull(now);
  }
  assert.ok(played.includes(55), `after 49 came ${played[played.indexOf(49) + 1]}`);
});

test('lean, a packet leaves with its frame alone, without the copy the browser made', () => {
  const redundancy = new Redundancy();
  redundancy.lean = true;
  // The browser's RED: one earlier frame of 100 bytes, 20 ms back, then this one.
  const packet = Uint8Array.of(0xef, 15, 0, 100, 0x6f, ...new Uint8Array(100).fill(6), ...new Uint8Array(100).fill(7));
  assert.equal(unwrap(packet).frame[0], 7);
  const out = redundancy.frame(packet, { mimeType: 'audio/red' }, 1920);
  assert.equal(out.byteLength, 101);
  assert.equal(unwrap(out).frame[0], 7);
});
