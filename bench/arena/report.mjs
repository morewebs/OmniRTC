// Puts the rounds together: node bench/arena/report.mjs <results dir> <dir with *.jsonl>...
// Writes results.json (every call) and table.md (median and range over the rounds).
import { mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const [out, ...from] = process.argv.slice(2);
const files = (dir) => readdirSync(dir).flatMap((name) => {
  const path = join(dir, name);
  return statSync(path).isDirectory() ? files(path) : name.endsWith('.jsonl') ? [path] : [];
});
const rows = from.flatMap(files).flatMap((f) => readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)));
mkdirSync(out, { recursive: true });
writeFileSync(join(out, 'results.json'), `[\n${rows.map((r) => JSON.stringify(r)).join(',\n')}\n]\n`);

const COLUMNS = [
  ['audio heard %', 'audio_heard_pct', 0],
  ['longest gap s', 'longest_gap_s', 2],
  ['audio delay ms', 'audio_delay_ms', 0],
  ['video frozen %', 'video_frozen_pct', 0],
  ['video fps', 'video_fps', 1],
  ['video size', 'video_size'],
  ['video delay ms', 'video_delay_ms', 0],
  ['screen frozen %', 'screen_frozen_pct', 0],
  ['join sound s', 'join_audio_s', 1],
  ['join picture s', 'join_video_s', 1],
  ['sound back s', 'recovery_audio_s', 1],
  ['picture back s', 'recovery_video_s', 1],
  ['speech MOS', 'speech_mos', 2],
  ['speech delay ms', 'speech_delay_ms', 0],
  ['video SSIM', 'camera_ssim', 3],
  ['video PSNR dB', 'camera_psnr_db', 1],
  ['screen size', 'screen_size'],
  ['screen fps', 'screen_fps', 1],
  ['screen SSIM', 'screen_ssim', 3],
  ['screen text read %', 'screen_text_pct', 0],
  ['server CPU %', 'server_cpu_pct', 1],
  ['CPU % per listener', 'server_cpu_per_listener_pct', 2],
  ['machine CPU %', 'machine_cpu_pct', 0],
  ['wire kbit/s', 'wire_kbps', 0],
  ['overhead %', 'overhead_pct', 0],
];

const median = (v) => {
  const s = [...v].sort((a, b) => a - b);
  return s.length % 2 ? s[s.length >> 1] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
};
function cell(list, key, digits) {
  const values = list.map((r) => r[key]).filter((v) => v !== null && v !== undefined);
  if (!values.length) return '-';
  if (digits === undefined) return [...new Set(values)].join(' / ');
  // -1 means it never happened; say so instead of averaging it in.
  const numbers = key.startsWith('join_') || key.startsWith('recovery_') ? values.filter((v) => v >= 0) : values;
  const never = values.length - numbers.length;
  if (!numbers.length) return 'never';
  const [lo, mid, hi] = [Math.min(...numbers), median(numbers), Math.max(...numbers)].map((v) => v.toFixed(digits));
  return `${mid}${lo === hi ? '' : ` (${lo}–${hi})`}${never ? ` never ${never}x` : ''}`;
}

const unique = (key) => [...new Set(rows.map((r) => r[key]))];
const engines = unique('engine');
let md = `Median and range over rounds ${unique('round').sort().join(', ')}. Engine ${engines.join(', ')}.\n`;
const { CONDITIONS } = await import('./lib/conditions.mjs');
for (const direction of ['down', 'up']) {
  md += `\n## Impaired: ${direction === 'down' ? "the listener's downlink" : "the speaker's uplink"}\n\n`;
  md += `| condition | engine | n | ${COLUMNS.map((c) => c[0]).join(' | ')} |\n|${'---|'.repeat(COLUMNS.length + 3)}\n`;
  for (const condition of Object.keys(CONDITIONS)) {
    for (const contestant of unique('contestant').sort()) {
      const list = rows.filter((r) => r.condition === condition && r.direction === direction && r.contestant === contestant);
      if (!list.length) continue;
      const good = list.filter((r) => !r.error);
      md += `| ${condition} | ${contestant} | ${good.length}${good.length < list.length ? ` (+${list.length - good.length} failed)` : ''} | ${COLUMNS.map(([, k, d]) => cell(good, k, d)).join(' | ')} |\n`;
    }
  }
}
writeFileSync(join(out, 'table.md'), md);
console.log(md);
