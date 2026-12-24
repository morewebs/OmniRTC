import test from 'node:test';
import assert from 'node:assert/strict';
import { Link, PROFILES } from './link.js';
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

test('an outage is heard as a silence of its length', () => {
  const result = run(PROFILES.outage3, 1);
  assert.ok(result.silence_ms >= 2500 && result.silence_ms < 4000, `${result.silence_ms}`);
});
