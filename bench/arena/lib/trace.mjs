// One row a second of a call: what the sender's browser believed, what left it, how long each
// kind of packet stood in the bottleneck, and how late the voice was heard.
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';

export function capture(ns, device, direction, file) {
  const argv = ['timeout', '100', 'tcpdump', '-n', '-U', '--immediate-mode', '-B', '8192', '-i', device, '-Q', direction, '-s', '96', '-w', file, 'udp'];
  const child = ns ? spawn('ip', ['netns', 'exec', ns, ...argv], { stdio: 'ignore' }) : spawn(argv[0], argv.slice(1), { stdio: 'ignore' });
  const done = new Promise((resolve) => { child.on('exit', resolve); child.on('error', resolve); });
  return { done, stop: () => child.kill('SIGINT') };
}

/** The RTP packets of a capture: { time (ms), ssrc, seq, pt, size }. */
function packets(file) {
  let data;
  try {
    data = readFileSync(file);
  } catch {
    return [];
  }
  const out = [];
  for (let p = 24; p + 16 <= data.length;) {
    const time = data.readUInt32LE(p) * 1000 + data.readUInt32LE(p + 4) / 1000;
    const kept = data.readUInt32LE(p + 8);
    const size = data.readUInt32LE(p + 12);
    const frame = data.subarray(p + 16, p + 16 + kept);
    p += 16 + kept;
    if (frame.length < 54 || frame.readUInt16BE(12) !== 0x800) continue;
    const rtp = 14 + (frame[14] & 15) * 4 + 8;
    if (frame.length < rtp + 12 || frame[rtp] >> 6 !== 2 || ((frame[rtp + 1] & 127) >= 72 && (frame[rtp + 1] & 127) <= 76)) continue;
    out.push({ time, ssrc: frame.readUInt32BE(rtp + 8), seq: frame.readUInt16BE(rtp + 2), pt: frame[rtp + 1] & 127, size });
  }
  return out;
}

const median = (v) => (v.length ? [...v].sort((a, b) => a - b)[v.length >> 1] : null);
const max = (v) => (v.length ? Math.max(...v) : null);
const whole = (v) => (v === null || v === undefined ? null : Math.round(v));

export function trace({ near, far, stats, matches, frames, sent, joinedAt, to }) {
  const left = packets(near);
  const came = new Map();
  for (const p of packets(far)) came.set(`${p.ssrc}:${p.seq}`, p.time);
  // What each stream is, by the sender's own counters.
  const names = new Map();
  for (const row of stats.speaker) {
    for (const o of row.out) {
      const name = o.kind === 'audio' ? 'voice' : `v${o.mid}${o.rid || ''}`;
      names.set(o.ssrc, name);
      if (o.rtx) names.set(o.rtx, `${name}+again`);
    }
  }
  const waits = [];
  for (const p of left) {
    const at = came.get(`${p.ssrc}:${p.seq}`);
    waits.push(at === undefined ? null : at - p.time);
  }
  const base = Math.min(...waits.filter((w) => w !== null));
  const seconds = [];
  const last = Math.ceil((to - joinedAt) / 1000);
  for (let s = 0; s < last; s++) {
    const [a, b] = [joinedAt + s * 1000, joinedAt + (s + 1) * 1000];
    const row = { s, kbit: {}, lost: 0 };
    const voiceWait = [];
    const videoWait = [];
    left.forEach((p, i) => {
      if (p.time < a || p.time >= b) return;
      const name = names.get(p.ssrc) || `pt${p.pt}`;
      row.kbit[name] = (row.kbit[name] || 0) + (p.size * 8) / 1000;
      if (waits[i] === null) row.lost++;
      else (name === 'voice' ? voiceWait : videoWait).push(waits[i] - base);
    });
    for (const k of Object.keys(row.kbit)) row.kbit[k] = Math.round(row.kbit[k]);
    Object.assign(row, { voiceQueue: whole(median(voiceWait)), voiceQueueMax: whole(max(voiceWait)), videoQueue: whole(median(videoWait)) });
    const speaker = stats.speaker.filter((r) => r.at >= a && r.at < b).at(-1);
    if (speaker) {
      row.estimate = whole(speaker.estimate / 1000);
      row.rtt = whole(speaker.rtt * 1000);
      row.out = speaker.out.filter((o) => o.kind === 'video').map((o) => `${o.mid}${o.rid || ''}${o.active === false ? ' off' : ''} ${o.size || '-'} t${whole((o.target || 0) / 1000)} f${o.frames} k${o.keys} ${o.why || ''}`);
    }
    const heard = stats.listener.filter((r) => r.at >= a - 1000 && r.at < b);
    const [before, after] = [heard[0]?.in[0], heard.at(-1)?.in[0]];
    if (before && after && after.emitted > before.emitted) {
      const n = after.emitted - before.emitted;
      row.buffer = whole((1000 * (after.waited - before.waited)) / n);
      row.aimed = whole((1000 * (after.aimed - before.aimed)) / n);
      row.stretched = whole((1000 * (after.stretched - before.stretched)) / 48000);
      row.cut = whole((1000 * (after.cut - before.cut)) / 48000);
    }
    // By when the sound was made.
    row.voiceDelay = whole(median(matches.filter((m) => m.sent >= a && m.sent < b).map((m) => m.at - m.sent)));
    seconds.push(row);
  }
  const video = (list, fps) => whole(median(list.filter((f) => f[0] >= joinedAt).map((f) => f[0] - (sent.videoAt + (f[1] * 1000) / fps))));
  return { seconds, camera: video(frames.camera, sent.cameraFps) };
}
