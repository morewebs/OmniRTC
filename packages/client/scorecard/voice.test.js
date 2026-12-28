import test from 'node:test';
import assert from 'node:assert/strict';
import { Link, PROFILES } from './link.js';
import { FULL, NARROW, score } from './uplink.js';
import { run } from './voice.js';

test('the link loses its share, keeps to its rate, and repeats exactly', () => {
  for (const seed of [1, 2, 3]) {
    const arrivals = () => {
      const link = new Link(PROFILES.loss10.link, seed);
      return Array.from({ length: 20_000 }, (_, i) => link.send(i * 20, 100));
    };
    const first = arrivals();
    assert.ok(Math.abs(first.filter((a) => a === null).length / 20_000 - 0.1) < 0.01);
    assert.deepEqual(first, arrivals());
    const slow = new Link(PROFILES['80kbit'].link, seed);
    const through = Array.from({ length: 4000 }, (_, i) => slow.send(i * 5, 100)).filter((a) => a !== null && a < 20_000);
    const bps = (through.length * 800) / 20;
    assert.ok(bps > 72_000 && bps <= 80_000, `${bps}`);
  }
});

test('a clean link plays every frame once, soon', () => {
  const result = run(PROFILES.clean, 1);
  assert.equal(result.heard_pct, 100);
  assert.ok(result.p95_ms < 200, `${result.p95_ms}`);
});

test('a narrow link that keeps pausing still gets the sender to make room', () => {
  for (const [rate, every, min] of [[64_000, 200, 450], [64_000, 200, 700], [50_000, 1000, 700]]) {
    for (const seed of [1, 2, 3]) {
      const link = { delay: 40, jitter: 5, loss: 0, rate, queue: 3000, stalls: { every, min, max: min + 300 } };
      const result = run({ link, steps: [], duration: 30_000 }, seed);
      assert.ok(result.heard_pct > 93, `${rate}/${every}/${min}/${seed} heard ${result.heard_pct}`);
    }
  }
});

test('an outage is heard as a silence of its length', () => {
  const result = run(PROFILES.outage3, 1);
  assert.ok(result.silence_ms >= 2500 && result.silence_ms < 4000, `${result.silence_ms}`);
});

test('300 ms bursts and 30% random loss: 97% heard without a resend', () => {
  const burst = { link: { ...PROFILES.burst.link, fades: { good: 2000, bad: 300, loss: 0.9 } }, steps: [], duration: 30_000 };
  for (const profile of [burst, PROFILES.loss30]) {
    const runs = [1, 2, 3, 4, 5, 6, 7, 8].map((seed) => run(profile, seed));
    const mean = (key) => runs.reduce((sum, r) => sum + r[key], 0) / runs.length;
    assert.ok(mean('heard_pct') >= 97, `heard ${mean('heard_pct')}`);
    assert.ok(mean('p95_ms') < 700, `p95 ${mean('p95_ms')}`);
  }
});

test('uplink redundancy helps a lossy upload', () => {
  for (const every of [1000, 5000]) {
    assert.ok(score(PROFILES.loss30, 5, { every }).soon_pct > 96);
    const browser = score(PROFILES.burst, 5, { every, option: false });
    assert.ok(score(PROFILES.burst, 5, { every }).heard_pct > browser.heard_pct + 1);
  }
});

test('uplink redundancy gives up on a link too narrow for it', () => {
  for (const [name, profile] of Object.entries(NARROW)) {
    for (const every of [1000, 5000]) {
      const browser = score(profile, 5, { every, option: false });
      const option = score(profile, 5, { every });
      assert.ok(option.soon_pct > browser.soon_pct - 25, `${name} ${every}: ${option.soon_pct} within 300 ms`);
      assert.ok(option.heard_pct > browser.heard_pct - 0.5, `${name} ${every}: ${option.heard_pct} heard`);
    }
  }
  // Not within 300 ms here (about half at 5 s reports), but nothing more is lost.
  for (const every of [1000, 5000]) {
    assert.ok(score(FULL['80kbit-l5'], 5, { every }).heard_pct > 99.5);
  }
});
