// Checks the measuring on known input. `node --test bench/arena/lib/analyze.test.js`
import assert from 'node:assert/strict';
import test from 'node:test';
import { scoreAudio, scoreVideo } from './analyze.mjs';
import { compare, spread } from '../gaps.mjs';
import { psnr, ssim, textRead } from './quality.mjs';
import { SLOT_MS, decodeBits, encodeBits, sequence, synthesize } from './signal.mjs';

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

/** The detector as the browser runs it, fed a signal: what it says for each band. */
async function detected(pcm, bands) {
  let made;
  globalThis.sampleRate = 48000;
  globalThis.currentTime = 0;
  globalThis.AudioWorkletProcessor = class {
    constructor() { this.port = { postMessage: (data) => made.push(...data) }; }
  };
  let Detector;
  globalThis.registerProcessor = (_, c) => { Detector = c; };
  await import(`./detector.worklet.js?${Math.random()}`);
  made = [];
  const node = new Detector({ processorOptions: { bands } });
  for (let at = 0; at + 128 <= pcm.length; at += 128) {
    globalThis.currentTime = at / 48000;
    node.process([[pcm.subarray(at, at + 128)]]);
  }
  return Array.from({ length: bands }, (_, b) => made.map((d) => [d[0] * 1000, d[1 + b]]));
}

test('three talkers mixed into one stream are each heard, and a missing one is not', async () => {
  const voices = [0, 1, 2].map((b) => synthesize(48000, 6, b + 1, b));
  const mix = (which) => Float32Array.from(voices[0], (_, i) => which.reduce((sum, v) => sum + voices[v][i], 0));
  const score = (bands) => bands.map((d, b) => scoreAudio(d, { sentAt: 0, from: 500, to: 5500, seed: b + 1 }).heard);
  const all = score(await detected(mix([0, 1, 2]), 3));
  assert.ok(all.every((h) => h > 98), String(all));
  const two = score(await detected(mix([0, 2]), 3));
  assert.ok(two[0] > 98 && two[2] > 98 && two[1] < 5, String(two));
});

test('sharpness: the same picture is 1, a blurred one less', () => {
  const w = 64;
  const sharp = Uint8Array.from({ length: w * w }, (_, i) => (((i % w) >> 1) + (Math.floor(i / w) >> 1)) % 2 ? 230 : 20);
  const blurred = Uint8Array.from(sharp, (_, i) => (sharp[i] + (sharp[i + 1] ?? 0) + (sharp[i + w] ?? 0) + (sharp[i + w + 1] ?? 0)) >> 2);
  assert.equal(ssim(sharp, sharp, w, w), 1);
  assert.ok(ssim(sharp, blurred, w, w) < 0.8);
  assert.ok(psnr(sharp, blurred, w, w) < 20);
  assert.equal(psnr(sharp, sharp, w, w), 60);
});

test('screen text read back', () => {
  const sent = ['12  the quick brown fox 0123', '13  jumps over (95028)'];
  assert.equal(textRead(sent, '12 the quick brown fox 0123\n13 jumps over (95028)\n'), 100);
  assert.ok(textRead(sent, '') === 0);
  assert.ok(textRead(sent, 'llll ~~ ..') < 15);
  assert.ok(Math.abs(textRead(sent, sent[0]) - 57) < 5);
});

test('the gap list: who is ahead, by which measure', () => {
  const row = (contestant, round, more) => ({ contestant, round, condition: 'clean', direction: 'down', audio_heard_pct: 100, video_frozen_pct: 0, camera_ssim: 0.9, screen_text_pct: 95, ...more });
  const rows = [1, 2, 3].flatMap((r) => [
    row('omnirtc', r, { camera_ssim: 0.7, join_audio_s: -1 }),
    row('other', r, { audio_heard_pct: 99.5, video_frozen_pct: 10 + r, join_audio_s: 1 }),
  ]);
  const { counts, lose } = compare(rows);
  assert.deepEqual(lose.map((l) => l.k).sort(), ['camera_ssim', 'join_audio_s']);
  assert.deepEqual(counts.old, { ahead: 1, level: 1, behind: 1 });
  assert.deepEqual(counts.new, { ahead: 0, level: 1, behind: 1 });
  assert.equal(spread(rows).video_frozen_pct.p90, 2);
});

test('a gap is marked only when the two ranges do not overlap', () => {
  const rows = [1, 2].flatMap((round) => [
    { contestant: 'omnirtc', round, condition: 'clean', direction: 'down', video_fps: 10 + round, camera_psnr_db: round === 1 ? 20 : 34 },
    { contestant: 'other', round, condition: 'clean', direction: 'down', video_fps: 30, camera_psnr_db: 33 },
  ]);
  const by = Object.fromEntries(compare(rows).lose.map((l) => [l.k, l.apart]));
  assert.deepEqual(by, { video_fps: true, camera_psnr_db: false });
});
