// The healing results side by side: node bench/arena/healtable.mjs <dir with *.jsonl>...
// Median of the rounds, with the range; `-` is never.
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';

const files = (dir) => (statSync(dir).isDirectory() ? readdirSync(dir).flatMap((n) => files(join(dir, n))) : dir.endsWith('.jsonl') ? [dir] : []);
const rows = process.argv.slice(2).flatMap(files).flatMap((f) => readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)));
const cells = new Map();
for (const r of rows.filter((r) => r.healing || r.error)) {
  const key = `${r.condition} ${r.direction} ${r.contestant}`;
  cells.set(key, [...(cells.get(key) || []), r.healing]);
}
const spread = (values, digits = 1) => {
  const v = values.map((x) => (x === null || x === undefined || Number.isNaN(x) ? Infinity : x)).sort((a, b) => a - b);
  const f = (x) => (x === Infinity ? '-' : x.toFixed(digits));
  return v[0] === v.at(-1) ? f(v[0]) : `${f(v[v.length >> 1])} (${f(v[0])}..${f(v.at(-1))})`;
};
console.log('| condition dir contestant | n | camera back s | screen back s | voice back s | falls | after: heard % | after: voice delay p95 ms | after: video queue p95 ms | bad: heard % | bad: size flips |');
console.log('|---|---|---|---|---|---|---|---|---|---|---|');
for (const [key, all] of [...cells].sort()) {
  const h = all.filter(Boolean);
  const get = (f, d) => (h.length ? spread(h.map(f), d) : 'error');
  console.log(`| ${key} | ${h.length} | ${get((x) => x.camera.back)} | ${get((x) => x.screen.back)} | ${get((x) => x.voice.back)} | ${get((x) => x.camera.falls + x.screen.falls + x.voice.falls, 0)} | ${get((x) => x.after.heard, 0)} | ${get((x) => x.after.audioDelayP95, 0)} | ${get((x) => x.after.videoDelayP95, 0)} | ${get((x) => x.bad.heard, 0)} | ${get((x) => x.bad.cameraSizeChanges, 0)} |`);
}
