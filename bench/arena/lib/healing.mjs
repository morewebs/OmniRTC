// How soon everything is back once a bad link is good again, from what the listener decoded.
// "Back" is against the same call's own good seconds just before the link went bad: the camera
// at that size and frame rate, the screen at that size, rate and sharpness, voice at that delay,
// bytes and packets. Nothing here asks an engine what it did.
import { SLOT_MS } from './signal.mjs';
import { scoreAudio } from './analyze.mjs';

const STEP = 100;
const BASE_MS = 6000;
const HOLD_MS = 20_000;

const median = (v) => (v.length ? [...v].sort((a, b) => a - b)[v.length >> 1] : null);
const p95 = (v) => (v.length ? [...v].sort((a, b) => a - b)[Math.floor(v.length * 0.95)] : null);
const sizeOf = (frames) => {
  const n = new Map();
  for (const f of frames) n.set(`${f[2]}x${f[3]}`, (n.get(`${f[2]}x${f[3]}`) || 0) + 1);
  return [...n].sort((a, b) => b[1] - a[1])[0]?.[0] ?? null;
};
/** Frames newer than all before them, in arrival order. */
function fresh(frames) {
  let newest = -1;
  return frames.filter((f) => f[1] > newest && (newest = f[1]) >= 0);
}
const between = (list, from, to, at = (f) => f[0]) => list.filter((f) => at(f) >= from && at(f) < to);

/**
 * From `healAt`: when the first window of `ms` that passes `ok` starts, how often it failed again
 * in the 20 s after that, for how long in all, and from when on it never failed.
 */
export function recovery(ok, ms, healAt, to) {
  const results = [];
  for (let t = healAt; t + ms <= to; t += STEP) results.push([t, ok(t, t + ms)]);
  const first = results.find((r) => r[1]);
  if (!first) return { back: null, falls: 0, lostS: null, settled: null };
  const held = results.filter((r) => r[0] >= first[0] && r[0] < first[0] + HOLD_MS);
  const falls = held.filter((r, i) => i && !r[1] && held[i - 1][1]).length;
  const failed = results.filter((r) => !r[1]).at(-1);
  const settled = !failed ? 0 : failed === results.at(-1) ? null : (failed[0] + STEP - healAt) / 1000;
  return { back: (first[0] - healAt) / 1000, falls, lostS: (held.filter((r) => !r[1]).length * STEP) / 1000, settled };
}

/** Bytes or packets a second of one counter over a window of samples. */
function rate(samples, key, from, to) {
  const inside = between(samples, from, to, (s) => s.at);
  if (inside.length < 2) return null;
  const [a, b] = [inside[0], inside.at(-1)];
  return ((b[key] - a[key]) * 1000) / (b.at - a.at);
}

export function scoreHealing({ detections, frames, sentAt, badAt, healAt, to, direction, samples }) {
  const baseFrom = badAt - BASE_MS;
  const camera = fresh(frames.camera);
  const screen = fresh(frames.screen);
  const baseCamera = between(camera, baseFrom, badAt);
  const baseScreen = between(screen, baseFrom, badAt);
  const all = scoreAudio(detections, { sentAt, from: baseFrom, to });
  const delayed = all.matches.map((m) => [m.sent, m.at - m.sent]);
  // Downlink: what the listener received. Uplink: what the speaker sent.
  const voice = direction === 'down' ? samples.listener : samples.speaker;
  const [bytes, packets] = direction === 'down' ? ['inAudio', 'inAudioPackets'] : ['outAudio', 'outAudioPackets'];
  const base = {
    cameraSize: sizeOf(baseCamera),
    cameraFps: (baseCamera.length * 1000) / BASE_MS,
    screenSize: sizeOf(baseScreen),
    screenFps: (baseScreen.length * 1000) / BASE_MS,
    screenDiff: median(baseScreen.map((f) => f[4])),
    audioDelay: median(between(delayed, baseFrom, badAt, (d) => d[0]).map((d) => d[1])),
    audioBytes: rate(voice, bytes, baseFrom, badAt),
    audioPackets: rate(voice, packets, baseFrom, badAt),
  };

  const cameraOk = (from, until) => {
    const f = between(camera, from, until);
    return f.length >= Math.floor(0.8 * base.cameraFps) && f.every((x) => `${x[2]}x${x[3]}` === base.cameraSize);
  };
  const screenOk = (from, until) => {
    const f = between(screen, from, until);
    return f.length >= Math.floor((0.7 * base.screenFps * (until - from)) / 1000)
      && f.every((x) => `${x[2]}x${x[3]}` === base.screenSize)
      && median(f.map((x) => x[4])) <= base.screenDiff * 1.3 + 1;
  };
  const near = (value, normal) => value !== null && value >= normal * 0.7 && value <= normal * 1.3;
  const voiceOk = (from, until) => {
    const heard = between(delayed, from, until, (d) => d[0]);
    return heard.length >= Math.floor((0.92 * (until - from)) / SLOT_MS)
      && median(heard.map((d) => d[1])) <= base.audioDelay + 40
      && near(rate(voice, bytes, from - 250, until + 250), base.audioBytes)
      && near(rate(voice, packets, from - 250, until + 250), base.audioPackets);
  };

  const after = healAt + HOLD_MS;
  const delays = (from, until) => between(all.matches, from, until, (m) => m.sent).map((m) => m.at - m.sent);
  const cameraDelays = (from, until) => between(camera, from, until).map((f) => f[0] - sentVideo(f));
  // Frames are numbered from the start of the picture at 30 a second; only differences are used.
  const sentVideo = (f) => sentAt + (f[1] * 1000) / 30;
  const baseVideoDelay = median(cameraDelays(baseFrom, badAt));
  const badCamera = between(camera, badAt, healAt);
  const heard = (from, until) => scoreAudio(detections, { sentAt, from, to: until }).heard;

  const out = {
    base,
    camera: recovery(cameraOk, 1000, healAt, to),
    screen: recovery(screenOk, 2000, healAt, to),
    voice: recovery(voiceOk, 1000, healAt, to),
    bad: {
      heard: heard(badAt, healAt),
      audioDelayP95: p95(delays(badAt, healAt)),
      cameraSizeChanges: badCamera.filter((f, i) => i && f[2] !== badCamera[i - 1][2]).length,
      cameraFps: (badCamera.length * 1000) / (healAt - badAt),
    },
    after: {
      heard: heard(healAt, after),
      audioDelayP95: p95(delays(healAt, after)),
      videoDelayP95: baseVideoDelay === null ? null : (p95(cameraDelays(healAt, after)) ?? NaN) - baseVideoDelay,
    },
  };
  // One second at a time around the bad spell, for reading what happened.
  out.timeline = [];
  for (let t = badAt - 2000; t + 1000 <= to; t += 1000) {
    const c = between(camera, t, t + 1000);
    const s = between(screen, t, t + 1000);
    const h = between(all.matches, t, t + 1000, (m) => m.sent);
    const kbps = rate(voice, bytes, t - 250, t + 1250);
    out.timeline.push([(t - healAt) / 1000, c.length, sizeOf(c)?.split('x')[0] ?? '-', s.length, median(s.map((f) => f[4])), h.length, median(h.map((m) => Math.round(m.at - m.sent))), kbps === null ? null : Math.round((kbps * 8) / 1000)]);
  }
  const v = (r) => (r.back === null ? 'never' : `${r.back.toFixed(1)}${r.falls ? ` (fell ${r.falls}x, ${r.lostS.toFixed(1)}s)` : ''}`);
  const d = (x) => (x === null || Number.isNaN(x) ? '-' : Math.round(x));
  out.line = `camera ${v(out.camera)} screen ${v(out.screen)} voice ${v(out.voice)} | after: heard ${d(out.after.heard)}% adelay95 ${d(out.after.audioDelayP95)} vqueue95 ${d(out.after.videoDelayP95)} | bad: heard ${d(out.bad.heard)}% flips ${out.bad.cameraSizeChanges} fps ${d(out.bad.cameraFps)} | base ${base.cameraSize}@${d(base.cameraFps)} ${base.screenSize}@${base.screenFps.toFixed(1)} diff ${base.screenDiff} adelay ${d(base.audioDelay)} voice ${d((base.audioBytes * 8) / 1000)}k/${d(base.audioPackets)}pps`;
  return out;
}
