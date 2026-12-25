// The healing measure on known input. `node --test bench/arena/lib/healing.test.js`
import assert from 'node:assert/strict';
import test from 'node:test';
import { recovery, scoreHealing } from './healing.mjs';
import { SLOT_MS, sequence } from './signal.mjs';

const sentAt = 1000;
const badAt = 11_000;
const healAt = 26_000;
const to = healAt + 25_000;

// A call that is good, bad from `badAt`, and back `after` ms past `healAt`; `again` is a second
// spell, in ms past healing, in which it is bad once more.
function call({ camera = 0, screen = 0, voice = 0, sharp = 0, again = null }) {
  const bad = (at, after) => (at >= badAt && at < healAt + after) || (again && at >= healAt + again[0] && at < healAt + again[1]);
  const frames = { camera: [], screen: [] };
  for (let n = 0, at = sentAt; at < to; n++, at = sentAt + (n * 1000) / 30) frames.camera.push(bad(at, camera) ? [at + 50, n, 160, 90] : [at + 50, n, 640, 360]);
  for (let n = 0, at = sentAt; at < to; n++, at = sentAt + n * 200) {
    if (!bad(at, screen)) frames.screen.push([at + 50, n, 1280, 720, bad(at, sharp) ? 12 : 3]);
  }
  const symbols = sequence(Math.ceil((to - sentAt) / SLOT_MS) + 10);
  const detections = [];
  symbols.forEach((s, i) => {
    const at = sentAt + i * SLOT_MS;
    const delay = bad(at, voice) ? 400 : 100;
    for (let ms = 0; ms < SLOT_MS; ms += 5) detections.push([at + ms + delay, ms < 30 ? s : -1]);
  });
  detections.sort((a, b) => a[0] - b[0]);
  const listener = [];
  for (let at = sentAt; at < to + 1000; at += 250) listener.push({ at, inAudio: (at - sentAt) * 5, inAudioPackets: (at - sentAt) / 20 });
  return scoreHealing({ detections, frames, sentAt, badAt, healAt, to, direction: 'down', samples: { listener, speaker: [] } });
}

test('a call that never went bad is back at once', () => {
  const out = call({ camera: -15_000, screen: -15_000, voice: -15_000 });
  for (const kind of ['camera', 'screen', 'voice']) assert.equal(out[kind].back, 0, kind);
  assert.equal(out.camera.falls, 0);
});

test('each kind is timed from the healing, and sharpness counts', () => {
  const out = call({ camera: 3000, screen: 0, sharp: 7000, voice: 1000 });
  assert.ok(Math.abs(out.camera.back - 3) <= 0.2, String(out.camera.back));
  assert.ok(Math.abs(out.screen.back - 6) <= 1.2, String(out.screen.back));
  assert.ok(Math.abs(out.voice.back - 1) <= 0.2, String(out.voice.back));
  assert.equal(out.camera.settled, out.camera.back);
});

test('falling back is counted', () => {
  const out = call({ camera: 1000, again: [8000, 10_000] });
  assert.equal(out.camera.falls, 1);
  assert.ok(out.camera.lostS >= 2, String(out.camera.lostS));
  assert.ok(out.camera.settled > 9.9);
});

test('never', () => {
  assert.equal(recovery(() => false, 1000, 0, 5000).back, null);
});
