// Checks the measuring on known input. `node --test bench/arena/lib/analyze.test.js`
import assert from 'node:assert/strict';
import test from 'node:test';
import { scoreAudio, scoreVideo } from './analyze.mjs';
import { SLOT_MS, decodeBits, encodeBits, sequence } from './signal.mjs';

// What the detector says for a stream of slots: each tone clear for 30 ms of its 40.
function heardAs(symbols, sentAt, delay, keep = () => true) {
  const out = [];
  symbols.forEach((s, i) => {
    for (let ms = 0; ms < SLOT_MS; ms += 5) out.push([sentAt + i * SLOT_MS + ms + delay(i), ms < 30 && keep(i) ? s : -1]);
  });
  return out;
}
const opts = { sentAt: 1000, from: 3000, to: 33_000 };
const symbols = sequence(1000);

test('a clean stream reads as fully heard, a cut link as nothing', () => {
  const clean = scoreAudio(heardAs(symbols, 1000, () => 120), opts);
  assert.ok(clean.heard > 99);
  assert.equal(clean.delayMs, 120);
  assert.equal(scoreAudio(heardAs(symbols, 1000, () => 120, () => false), opts).heard, 0);
});

test('a hole and a changing delay are measured', () => {
  const r = scoreAudio(heardAs(symbols, 1000, (i) => (i < 500 ? 100 : 400), (i) => i < 250 || i >= 375), opts);
  assert.ok(Math.abs(r.heard - 100 * (1 - 125 / 750)) < 2, String(r.heard));
  assert.ok(Math.abs(r.longestGapS - 5) < 0.2);
});

test('someone else\'s audio does not count', () => {
  const r = scoreAudio(heardAs(sequence(1000, 99), 1000, () => 120), opts);
  assert.ok(r.heard < 60, String(r.heard));
});

test('picture code round trip, freezes and frame rate', () => {
  assert.deepEqual(decodeBits(encodeBits(1234, true)), { screen: true, counter: 1234 });
  const bits = encodeBits(77, false);
  bits[5] ^= 1;
  assert.equal(decodeBits(bits), null);
  const frames = [];
  for (let n = 0; n < 900; n++) if (n < 300 || n >= 450) frames.push([n * 100 / 3, n, 640, 360]);
  const v = scoreVideo(frames, { from: 0, to: 30_000 });
  assert.ok(Math.abs(v.frozen - 100 * (4533 / 30_000)) < 1, String(v.frozen));
  assert.ok(Math.abs(v.fps - 25) < 0.1);
});
