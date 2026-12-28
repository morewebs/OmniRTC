// Holds, silences and joins: what the listener hears around a bad moment.
import test from 'node:test';
import assert from 'node:assert/strict';
import { Decoder, Encoder } from './fec.js';
import { JitterBuffer } from './jitter.js';
import { Player } from './pcm.js';

function random(seed) {
  let s = seed;
  return () => ((s = (Math.imul(s, 1103515245) + 12345) >>> 0) / 4294967296);
}

/**
 * A sound card on a millisecond clock: it asks again when 25 ms are left, and a shortened frame
 * loses one voice cycle. `arrive(sent)` returns the arrival time of a frame, or null. With `coded`
 * the frames go through the real packet code, repairs and all.
 */
function listen(arrive, { frames = 1000, seqOf = (i) => i, watch, coded = false } = {}) {
  const buffer = new JitterBuffer();
  const encoder = new Encoder();
  const decoder = new Decoder();
  const arrivals = [];
  for (let i = 0; i < frames; i++) {
    const at = arrive(i * 20);
    const packet = coded ? encoder.pack(Uint8Array.of(0x48, i >> 8, i & 255, 0, 0, 0), 2, 16) : null;
    if (at !== null) arrivals.push({ at, seq: seqOf(i), sent: i * 20, packet });
  }
  arrivals.sort((a, b) => a.at - b.at);
  const played = []; // { sent, heard, delay }
  let k = 0;
  let until = 0;
  let rest = 0;
  for (let now = 0; now < frames * 20; now++) {
    for (; k < arrivals.length && arrivals[k].at <= now; k++) {
      const { seq, sent, packet } = arrivals[k];
      if (!coded) buffer.push(seq, { sent }, now);
      else for (const f of decoder.push(packet)) buffer.push(f.seq, { sent: (f.frame[1] * 256 + f.frame[2]) * 20 }, now, f);
    }
    if (now >= rest && until - now < 25) {
      const next = buffer.pull(now);
      if (next.action === 'idle') rest = now + 20;
      else {
        until = Math.max(until, now);
        if (next.action === 'play') played.push({ sent: next.data.sent, heard: until, delay: until - next.data.sent });
        until += next.stretch < 0 ? 13 : 20;
      }
    }
    watch?.(now, buffer);
  }
  return { buffer, played };
}

/** A link with 40 ms delay and a little jitter that holds everything between 10 s and 10 s + `ms`. */
function held(ms, seed, { lost = false } = {}) {
  const rnd = random(seed);
  return (sent) => {
    const inside = sent >= 10_000 && sent < 10_000 + ms;
    if (inside && lost) return null;
    return (inside ? 10_000 + ms : sent) + 40 + rnd() * 10;
  };
}

const worst = (played, from, to) => Math.max(...played.filter((p) => p.heard >= from && p.heard < to).map((p) => p.delay));

test('a hold is not adopted as delay: sound is current again within 2 s', () => {
  for (const ms of [800, 1400, 2000, 3000]) {
    for (const seed of [1, 2, 3]) {
      const { played, buffer } = listen(held(ms, seed));
      const release = 10_000 + ms;
      assert.ok(worst(played, release, release + 2000) < 650, `${ms}/${seed} backlog ${worst(played, release, release + 2000)}`);
      assert.ok(worst(played, release + 2000, 19_000) < 200, `${ms}/${seed} stays late`);
      assert.ok(buffer.target < 80, `${ms}/${seed} target ${buffer.target}`);
      // The newest part of what was held is still heard.
      assert.ok(played.some((p) => p.sent > release - 400 && p.sent < release), `${ms}/${seed} lost it all`);
    }
  }
});

test('after sound that never arrived, the new sound plays at once', () => {
  for (const ms of [800, 3000]) {
    for (const seed of [1, 2, 3]) {
      const { played } = listen(held(ms, seed, { lost: true }));
      const release = 10_000 + ms;
      const first = played.find((p) => p.sent >= release);
      assert.ok(first.heard - release < 200, `${ms}/${seed} ${first.heard - release}`);
      assert.ok(worst(played, release, 19_000) < 200, `${ms}/${seed}`);
    }
  }
});

test('a sender that starts its numbering again is heard', () => {
  for (const restart of [0, 30_000]) {
    const { played } = listen((sent) => (sent >= 8000 && sent < 11_000 ? null : sent + 40), {
      seqOf: (i) => (i < 550 ? 200 + i : restart + i - 550),
    });
    assert.ok(played.some((p) => p.sent >= 11_000 && p.sent < 11_200), `restart at ${restart}`);
  }
});

test('two holds close together are not adopted as delay', () => {
  for (const seed of [1, 2, 3]) {
    const rnd = random(seed);
    const release = (sent) => (sent >= 10_000 && sent < 11_500 ? 11_500 : sent >= 12_000 && sent < 13_500 ? 13_500 : sent);
    const { buffer, played } = listen((sent) => release(sent) + 40 + rnd() * 10);
    assert.ok(buffer.target < 80, `${seed} target ${buffer.target}`);
    assert.ok(worst(played, 15_000, 19_000) < 200, `${seed}`);
  }
});

test('a link that is slower and rougher after a silence is learnt', () => {
  for (const seed of [1, 2, 3]) {
    const rnd = random(seed);
    const { buffer } = listen((sent) => {
      if (sent >= 10_000 && sent < 11_000) return null;
      return sent + (sent < 10_000 ? 40 + rnd() * 10 : 340 + rnd() * 100);
    });
    assert.ok(buffer.target > 90, `${seed} target ${buffer.target}`);
  }
});

/** A report every second, as worker.js asks; `null` where there was nothing to say. */
function reporting(reports) {
  return (now, buffer) => {
    if (now % 1000 === 999) reports.push(buffer.report());
  };
}

test('a released hold is reported, and not as loss or as a queue', () => {
  for (const seed of [1, 2, 3]) {
    const reports = [];
    // Released with enough jitter that the burst is shuffled and repairs overtake originals.
    const rnd = random(seed);
    const arrive = (sent) => (sent >= 10_000 && sent < 11_500 ? 11_500 : sent) + 40 + rnd() * 40;
    listen(arrive, { coded: true, watch: reporting(reports) });
    for (const [second, r] of reports.slice(2, 20).entries()) {
      // Nothing arrives during the second that the hold swallows whole.
      if (second + 2 === 10) continue;
      assert.ok(r && r.loss === 0 && r.burst === 0 && r.queueMs < 100, `${seed} at ${second + 2}: ${JSON.stringify(r)}`);
    }
  }
});

test('a link that delivers in batches is covered, and reported on', () => {
  for (const period of [450, 600, 900, 1150]) {
    for (const seed of [1, 2, 3]) {
      const rnd = random(seed);
      const reports = [];
      // (A report cut in the middle of a batch would see its stragglers as lost; these are not cut.)
      const arrive = (sent) => Math.ceil(sent / period) * period + 60 + rnd() * 10;
      const { played } = listen(arrive, { coded: true, watch: reporting(reports) });
      const after = played.filter((p) => p.sent >= 6000 && p.sent < 16_000).length;
      assert.ok(after >= 480, `${period}/${seed} heard ${after} of 500`);
      // (Less often than every second, some seconds have nothing to report.)
      const said = reports.slice(4, 19).filter(Boolean);
      assert.ok(said.length >= 12, `${period}/${seed} ${said.length} reports`);
      for (const r of said) assert.ok(r.loss === 0 && r.queueMs < 120, `${period}/${seed} ${JSON.stringify(r)}`);
    }
  }
});

test('a hold that drains slowly is not adopted as delay either', () => {
  for (const spacing of [5, 10]) {
    for (const seed of [1, 2, 3]) {
      const hold = held(3000, seed);
      let last = 0;
      const { played, buffer } = listen((sent) => (last = Math.max(hold(sent), last + spacing)));
      assert.ok(buffer.target < 100, `${spacing}/${seed} target ${buffer.target}`);
      assert.ok(worst(played, 17_000, 19_000) < 200, `${spacing}/${seed} stays late`);
    }
  }
});

test('a hold longer than ten seconds delivered in order is not adopted either', () => {
  for (const ms of [12_000, 15_000]) {
    for (const seed of [1, 2, 3]) {
      // In order, as over a socket: nothing overtakes.
      const hold = held(ms, seed);
      let last = 0;
      const release = 10_000 + ms;
      const { played, buffer } = listen((sent) => (last = Math.max(hold(sent), last)), { frames: 1500 });
      assert.ok(buffer.target < 100, `${ms}/${seed} target ${buffer.target}`);
      assert.ok(worst(played, release + 1000, 29_000) < 200, `${ms}/${seed} stays late`);
    }
  }
});

test('a queue is reported while it lasts, however the frames are bunched', () => {
  for (const seed of [1, 2, 3]) {
    const rnd = random(seed);
    const reports = [];
    // From 5 s the link slows to one frame every 25 ms.
    let last = 0;
    listen((sent) => (last = Math.max(sent + 40 + rnd() * 10, sent < 5000 ? 0 : last + 25)), { watch: reporting(reports) });
    for (const r of reports.slice(8, 18)) assert.ok(r.queueMs > 120, `${seed} ${JSON.stringify(r)}`);
  }
});

/** A vowel with a wandering pitch, or hiss. */
function signal(kind, seed) {
  const rnd = random(seed);
  const pitch = 90 + rnd() * 200;
  let phase = 0;
  let low = 0;
  let n = 0;
  return () =>
    Float32Array.from({ length: 960 }, () => {
      if (kind === 'hiss') return (low = 0.7 * low + 0.1 * (rnd() - 0.5));
      phase += (2 * Math.PI * pitch * (1 + 0.03 * Math.sin((2 * Math.PI * 5 * n++) / 48_000))) / 48_000;
      return 0.3 * Math.sin(phase) + 0.15 * Math.sin(2 * phase + 1) + 0.08 * Math.sin(3 * phase + 2) + 0.01 * (rnd() - 0.5);
    });
}

const steepest = (x) => x.reduce((max, v, i) => (i ? Math.max(max, Math.abs(v - x[i - 1])) : 0), 0);

test('covering and skipping sound leaves no tick at the joins', () => {
  for (const kind of ['vowel', 'hiss']) {
    for (let seed = 1; seed <= 20; seed++) {
      const next = signal(kind, seed);
      const player = new Player();
      let last;
      let limit = 0;
      for (let i = 0; i < 5; i++) {
        last = player.play(next());
        limit = Math.max(limit, steepest(last));
      }
      limit *= 1.25;
      const covered = player.conceal(1920);
      assert.ok(Math.abs(covered[0] - last[959]) < limit, `${kind}/${seed} start`);
      assert.ok(steepest(covered) < limit, `${kind}/${seed} loop`);
      const before = player.play(next()).at(-1);
      for (let i = 0; i < 4; i++) next();
      player.jump();
      const after = player.play(next());
      assert.ok(Math.abs(after[0] - before) < limit, `${kind}/${seed} skip`);
    }
  }
});

test('after a mute the numbering goes on, and the speaker is heard at once', () => {
  for (const muted of [1600, 4500, 8000]) {
    // Nothing is sent while muted, so the frame after it has the next number.
    const after = (i) => (i < 300 ? i : i - muted / 20);
    const { played } = listen((sent) => (sent >= 6000 && sent < 6000 + muted ? null : sent + 40), { seqOf: after });
    const heard = played.filter((p) => p.sent >= 6000 + muted && p.sent < 8000 + muted);
    assert.ok(heard.length >= 99, `${muted}: ${heard.length} of 100`);
    assert.ok(worst(played, 6000 + muted, 20_000) < 150, `${muted}: ${worst(played, 6000 + muted, 20_000)}`);
  }
});
