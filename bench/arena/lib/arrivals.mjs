// Where the voice's delay is: what the listener's jitter buffer holds (its own counters) and when
// each voice packet reached the listener (a capture of the RTP headers, which are not encrypted).
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';

/** Capture what comes in to the namespace `ns`, headers only, until `stop` or 90 s. */
export function capture(ns, file) {
  const child = spawn('ip', ['netns', 'exec', ns, 'timeout', '90', 'tcpdump', '-n', '-U', '-i', 'eth0', '-Q', 'in', '-s', '96', '-w', file, 'udp'], { stdio: 'ignore' });
  const done = new Promise((resolve) => { child.on('exit', resolve); child.on('error', resolve); });
  return { done, stop: () => child.kill('SIGINT') };
}

const at = (sorted, q) => (sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))] : null);
const round = (v) => (v === null ? null : Math.round(v * 10) / 10);

/**
 * Of the voice packets (streams `ssrcs`) that arrived between `from` and `to`: how much later
 * than the quickest each was for the time its sound starts at (ms), how many came after a later
 * number (`late`) or a second time, and their size.
 */
export function arrivals(file, ssrcs, from, to) {
  let data;
  try {
    data = readFileSync(file);
  } catch {
    return {};
  }
  const streams = new Map();
  for (let p = 24; p + 16 <= data.length;) {
    const time = data.readUInt32LE(p) * 1000 + data.readUInt32LE(p + 4) / 1000;
    const kept = data.readUInt32LE(p + 8);
    const length = data.readUInt32LE(p + 12);
    const frame = data.subarray(p + 16, p + 16 + kept);
    p += 16 + kept;
    // Ethernet, IPv4, UDP, then RTP (version 2; RTCP has 72..76 where RTP has its payload type).
    if (frame.length < 54 || frame.readUInt16BE(12) !== 0x800) continue;
    const rtp = 14 + (frame[14] & 15) * 4 + 8;
    if (frame.length < rtp + 12 || frame[rtp] >> 6 !== 2 || ((frame[rtp + 1] & 127) >= 72 && (frame[rtp + 1] & 127) <= 76)) continue;
    const ssrc = frame.readUInt32BE(rtp + 8);
    if (!ssrcs.has(ssrc) || time < from || time >= to) continue;
    let stream = streams.get(ssrc);
    if (!stream) streams.set(ssrc, (stream = []));
    stream.push({ time, seq: frame.readUInt16BE(rtp + 2), stamp: frame.readUInt32BE(rtp + 4), size: length });
  }
  const spread = [];
  const sizes = [];
  let late = 0;
  let again = 0;
  let count = 0;
  for (const packets of streams.values()) {
    const first = packets[0];
    const transit = packets.map((p) => p.time - ((p.stamp - first.stamp) | 0) / 48);
    const quickest = Math.min(...transit);
    spread.push(...transit.map((t) => t - quickest));
    let newest = first.seq;
    const seen = new Set();
    for (const p of packets) {
      if (seen.has(p.seq)) again++;
      else if (((p.seq - newest) & 0xffff) > 0x8000) late++;
      else newest = p.seq;
      seen.add(p.seq);
      sizes.push(p.size);
      count++;
    }
  }
  spread.sort((a, b) => a - b);
  sizes.sort((a, b) => a - b);
  return {
    arrival_packets: count,
    arrival_late_pct: count ? round((100 * late) / count) : null,
    arrival_again_pct: count ? round((100 * again) / count) : null,
    arrival_spread_p50_ms: round(at(spread, 0.5)),
    arrival_spread_p95_ms: round(at(spread, 0.95)),
    arrival_spread_p99_ms: round(at(spread, 0.99)),
    arrival_size_p50: at(sizes, 0.5),
  };
}

/**
 * The jitter buffer between `from` and `to`, from the once-a-second counters: what a sample
 * emitted then had waited (ms), what the browser aimed at, the least it was told to hold and the
 * application asked for, and how much sound it made up, stretched or cut.
 */
export function buffered(samples, from, to) {
  const streams = new Map();
  for (const s of samples) {
    if (!streams.has(s.id)) streams.set(s.id, []);
    streams.get(s.id).push(s);
  }
  const total = {};
  const held = [];
  const target = [];
  const least = [];
  const asked = [];
  for (const list of streams.values()) {
    for (let i = 1; i < list.length; i++) {
      const [a, b] = [list[i - 1], list[i]];
      if (b.at < from || b.at >= to) continue;
      const d = (k) => (b[k] ?? 0) - (a[k] ?? 0);
      for (const k of ['jitterBufferDelay', 'jitterBufferTargetDelay', 'jitterBufferMinimumDelay', 'jitterBufferEmittedCount', 'totalSamplesReceived', 'concealedSamples', 'silentConcealedSamples', 'insertedSamplesForDeceleration', 'removedSamplesForAcceleration', 'packetsDiscarded']) total[k] = (total[k] ?? 0) + d(k);
      const n = d('jitterBufferEmittedCount');
      if (n > 0) {
        held.push((1000 * d('jitterBufferDelay')) / n);
        target.push((1000 * d('jitterBufferTargetDelay')) / n);
        least.push((1000 * d('jitterBufferMinimumDelay')) / n);
        asked.push(b.asked ?? 0);
      }
    }
  }
  const n = total.jitterBufferEmittedCount;
  if (!n) return {};
  const ms = (k) => round((1000 * total[k]) / n);
  const share = (v) => round((100 * v) / Math.max(1, total.totalSamplesReceived));
  return {
    buffer_ms: ms('jitterBufferDelay'),
    buffer_target_ms: ms('jitterBufferTargetDelay'),
    buffer_minimum_ms: ms('jitterBufferMinimumDelay'),
    buffer_asked_ms: round(asked.reduce((a, b) => a + b, 0) / asked.length),
    buffer_concealed_pct: share(total.concealedSamples - total.silentConcealedSamples),
    buffer_stretched_pct: share(total.insertedSamplesForDeceleration),
    buffer_cut_pct: share(total.removedSamplesForAcceleration),
    buffer_discarded: total.packetsDiscarded,
    buffer_seconds: { held: held.map(round), target: target.map(round), least: least.map(round), asked },
  };
}
