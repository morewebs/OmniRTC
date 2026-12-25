// From what the listener decoded to the numbers in the table. Nothing here asks an engine
// what it did.
import { SLOT_MS, sequence } from './signal.mjs';

/** The length of a heard slot's run of detections when nothing is wrong (20 ms window, 40 ms slot). */
export const FULL_MS = 25;
const MAX_DELAY = 5000;
const NEAR_MS = 150;

/** [[wallMs, symbol|-1]] every 5 ms into runs of one tone. */
export function runs(detections, hop = 5) {
  const out = [];
  let run = null;
  for (const [t, s] of detections) {
    if (run && s === run.symbol && t - run.end < 3 * hop) run.end = t;
    else {
      if (run && run.symbol >= 0) out.push(run);
      run = { symbol: s, start: t, end: t };
    }
  }
  if (run && run.symbol >= 0) out.push(run);
  return out
    .map((r) => ({ symbol: r.symbol, at: r.start, ms: r.end - r.start + hop }))
    .filter((r) => r.ms >= 10);
}

// Best order-keeping pairing of heard runs with sent slots, inside the allowed delay.
function align(heard, sentAt, symbols, allowed) {
  const n = heard.length;
  const m = symbols.length;
  const lo = heard.map((h) => Math.max(0, Math.floor((h.at - sentAt - MAX_DELAY) / SLOT_MS)));
  const hi = heard.map((h) => Math.min(m - 1, Math.floor((h.at - sentAt + 100) / SLOT_MS)));
  // A chain of matches, longest total weight first, kept as a Fenwick tree of best chains by slot.
  const tree = new Array(m + 1).fill(null);
  const best = (slot) => {
    let top = null;
    for (let i = slot; i > 0; i -= i & -i) if (tree[i] && (!top || tree[i].score > top.score)) top = tree[i];
    return top;
  };
  const put = (slot, node) => {
    for (let i = slot + 1; i <= m; i += i & -i) if (!tree[i] || tree[i].score < node.score) tree[i] = node;
  };
  let last = null;
  for (let j = 0; j < n; j++) {
    const h = heard[j];
    const made = [];
    for (let i = lo[j]; i <= hi[j]; i++) {
      if (symbols[i] !== h.symbol) continue;
      const delay = h.at - (sentAt + i * SLOT_MS);
      if (!allowed(h, delay)) continue;
      const before = best(i);
      // Among equal chains the shorter delay is the likelier one.
      made.push({ slot: i, run: j, delay, before, score: (before?.score ?? 0) + Math.min(h.ms, FULL_MS) - delay * 1e-6 });
    }
    for (const node of made) {
      put(node.slot, node);
      if (!last || node.score > last.score) last = node;
    }
  }
  const chain = [];
  for (let node = last; node; node = node.before) chain.push(node);
  return chain.reverse();
}

const median = (values) => {
  if (!values.length) return null;
  const s = [...values].sort((a, b) => a - b);
  return s[s.length >> 1];
};

/**
 * `sentAt` is the wall time of slot 0. Scores the slots sent between `from` and `to`.
 */
export function scoreAudio(detections, { sentAt, from, to, seed = 1 }) {
  const heard = runs(detections);
  const slots = Math.ceil((to - sentAt) / SLOT_MS) + 1;
  const symbols = sequence(Math.max(1, slots), seed);
  // First pass with any delay, second with delay close to what the neighbourhood shows.
  const rough = align(heard, sentAt, symbols, () => true);
  const local = new Map();
  let lo = 0;
  for (let j = 0; j < heard.length; j++) {
    const at = heard[j].at;
    while (lo < rough.length && heard[rough[lo].run].at < at - 700) lo++;
    const around = [];
    for (let k = lo; k < rough.length && heard[rough[k].run].at <= at + 700; k++) around.push(rough[k].delay);
    local.set(heard[j], median(around));
  }
  const chain = align(heard, sentAt, symbols, (h, delay) => local.get(h) !== null && Math.abs(delay - local.get(h)) <= NEAR_MS);

  const first = Math.max(0, Math.ceil((from - sentAt) / SLOT_MS));
  const last = Math.floor((to - sentAt) / SLOT_MS);
  const got = new Map(chain.map((c) => [c.slot, c]));
  let full = 0;
  let gap = 0;
  let longest = 0;
  const delays = [];
  for (let i = first; i < last; i++) {
    const c = got.get(i);
    if (c) {
      full += Math.min(heard[c.run].ms, FULL_MS);
      delays.push(c.delay);
      gap = 0;
    } else {
      gap += 1;
      longest = Math.max(longest, gap);
    }
  }
  const count = Math.max(1, last - first);
  return {
    heard: (100 * full) / (count * FULL_MS),
    longestGapS: (longest * SLOT_MS) / 1000,
    delayMs: median(delays),
    matches: chain.map((c) => ({ sent: sentAt + c.slot * SLOT_MS, at: heard[c.run].at })),
  };
}

/**
 * Frames are [arrivalWallMs, counter, width, height] of one track kind, in arrival order.
 * A picture is frozen while the newest frame is older than `freezeMs`.
 */
export function scoreVideo(frames, { from, to, freezeMs = 500, sentAt, fps }) {
  let newest = -1;
  const fresh = [];
  for (const f of frames) {
    if (f[1] > newest) {
      newest = f[1];
      fresh.push(f);
    }
  }
  let frozen = 0;
  // With nothing shown before the window, the window starts frozen.
  let previous = fresh.filter((f) => f[0] < from).at(-1)?.[0] ?? -Infinity;
  const inside = fresh.filter((f) => f[0] >= from && f[0] < to);
  for (const t of [...inside.map((f) => f[0]), to]) {
    if (t - previous > freezeMs) frozen += t - Math.max(from, previous + freezeMs);
    previous = t;
  }
  const sizes = inside.map((f) => `${f[2]}x${f[3]}`);
  const size = sizes.length ? [...new Set(sizes)].sort((a, b) => sizes.filter((s) => s === b).length - sizes.filter((s) => s === a).length)[0] : null;
  return {
    frozen: Math.max(0, Math.min(100, (100 * frozen) / (to - from))),
    fps: (inside.length * 1000) / (to - from),
    size,
    delayMs: sentAt ? median(inside.map((f) => f[0] - (sentAt + (f[1] * 1000) / fps))) : null,
    firstAt: fresh[0]?.[0] ?? null,
  };
}
