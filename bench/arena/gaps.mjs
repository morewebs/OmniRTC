// node gaps.mjs <results.json|dir with *.jsonl> [ours=omnirtc] : every measure where a rival is ahead by more than the margin
// node gaps.mjs <...> --spread : how far identical runs land from each other, per measure
import fs from 'fs'; import path from 'path'; import { pathToFileURL } from 'url';

// measure: [direction of better, margin that counts as a real difference, cells it is compared in]
// The first ten are the old contest's, with its margins, so its counts stay comparable. See the
// README for the spread behind each margin.
const OLD = { audio_heard_pct: [1, 1], longest_gap_s: [-1, .1], audio_delay_ms: [-1, 20], video_frozen_pct: [-1, 3], video_delay_ms: [-1, 30], screen_frozen_pct: [-1, 3], join_audio_s: [-1, .2], join_video_s: [-1, .2], recovery_audio_s: [-1, .2], recovery_video_s: [-1, .2] };
const NEW = { speech_mos: [1, .2], speech_delay_ms: [-1, 40], camera_ssim: [1, .02], screen_ssim: [1, .02], screen_text_pct: [1, 5], server_cpu_per_listener_pct: [-1, .5, /^(clean|room-)/], video_fps: [1, 2], screen_fps: [1, .5], camera_psnr_db: [1, 1], screen_psnr_db: [1, 1], overhead_pct: [-1, 5] };
export const M = { ...OLD, ...NEW };
const OLD_CELLS = /^(clean|loss(5|10|20|30)|burst|1mbit|300kbit|80kbit|300kbit-loss10|rtt200-loss5|outage5|newaddress)$/;

const BAD = 99;
const val = (x, k) => { const v = x[k]; if (typeof v === 'number') return v < 0 && /^(join|recovery)_/.test(k) ? BAD : v; if (v === 'never') return BAD; return null; };
const med = (a) => { a = a.filter((v) => v != null).sort((x, y) => x - y); return a.length ? a[(a.length - 1) >> 1] * .5 + a[a.length >> 1] * .5 : null; };

export function group(rows) {
  const cells = new Map();
  for (const x of rows) {
    if (x.error) continue;
    const c = `${x.direction} ${x.condition}`;
    ((cells.get(c) || cells.set(c, {}).get(c))[x.contestant] ??= []).push(x);
  }
  return cells;
}

export function compare(rows, ours = 'omnirtc') {
  const counts = { old: { ahead: 0, level: 0, behind: 0 }, new: { ahead: 0, level: 0, behind: 0 } };
  const lose = [];
  for (const [cell, by] of group(rows)) {
    if (!by[ours]) continue;
    const condition = cell.split(' ')[1];
    for (const [k, [s, m, only]] of Object.entries(M)) {
      if (only && !only.test(condition)) continue;
      const o = med(by[ours].map((x) => val(x, k)));
      if (o == null) continue;
      let best = null;
      let who;
      for (const r of Object.keys(by)) {
        if (r.startsWith('omnirtc')) continue;
        const v = med(by[r].map((x) => val(x, k)));
        if (v != null && (best == null || s * (v - best) > 0)) { best = v; who = r; }
      }
      if (best == null) continue;
      const d = s * (o - best);
      const set = counts[k in OLD && OLD_CELLS.test(condition) ? 'old' : 'new'];
      if (d > m) set.ahead++;
      else if (d >= -m) set.level++;
      else {
        set.behind++;
        // Apart: our best round is still worse than the rival's worst, so it is not the run-to-run
        // noise of one cell. Needs at least two rounds of each.
        const all = (list) => list.map((x) => val(x, k)).filter((v) => v != null).map((v) => s * v);
        const [a, b] = [all(by[ours]), all(by[who])];
        const apart = a.length > 1 && b.length > 1 && Math.max(...a) < Math.min(...b);
        lose.push({ cell, k, ours: o, best, who, by: -d / m, apart, mine: by[ours], theirs: by[who] });
      }
    }
  }
  return { counts, lose };
}

/** For each measure: the range over rounds of one engine in one cell, over all cells and engines. */
export function spread(rows) {
  const out = {};
  for (const k of Object.keys(M)) {
    const ranges = [];
    for (const by of group(rows).values()) {
      for (const list of Object.values(by)) {
        const v = list.map((x) => val(x, k)).filter((x) => x != null && x !== BAD);
        if (v.length > 1) ranges.push(Math.max(...v) - Math.min(...v));
      }
    }
    ranges.sort((a, b) => a - b);
    if (ranges.length) out[k] = { n: ranges.length, median: ranges[ranges.length >> 1], p75: ranges[Math.floor(ranges.length * .75)], p90: ranges[Math.floor(ranges.length * .9)], margin: M[k][1] };
  }
  return out;
}

export function load(src) {
  const walk = (d) => (fs.statSync(d).isDirectory() ? fs.readdirSync(d).flatMap((f) => walk(path.join(d, f))) : [d]);
  return src.endsWith('.json') ? JSON.parse(fs.readFileSync(src, 'utf8')) : walk(src).filter((f) => /results.*\.jsonl$/.test(f)).flatMap((f) => fs.readFileSync(f, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)));
}

const f = (v) => +v.toFixed(3);
/** A frozen figure says nothing without the picture it is about. */
const picture = (list, kind) => {
  const size = list.map((x) => x[`${kind}_size`] || 'none').sort();
  return `${size[size.length >> 1]}@${f(+med(list.map((x) => x[`${kind}_fps`])).toFixed(1))}`;
};

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [src, ...rest] = process.argv.slice(2);
  const rows = load(src);
  if (rest.includes('--spread')) {
    console.log('range over rounds of identical runs, per measure (cells x contestants = n)');
    for (const [k, s] of Object.entries(spread(rows))) console.log(`  ${k.padEnd(28)} n ${String(s.n).padEnd(4)} median ${String(f(s.median)).padEnd(8)} p75 ${String(f(s.p75)).padEnd(8)} p90 ${String(f(s.p90)).padEnd(8)} margin ${s.margin}`);
  } else {
    const ours = rest[0] || 'omnirtc';
    const { counts, lose } = compare(rows, ours);
    const total = (k) => counts.old[k] + counts.new[k];
    console.log(`${ours}: ahead ${total('ahead')}, level ${total('level')}, behind ${total('behind')} (against the best rival in each cell)`);
    for (const [set, label] of [['old', "the old contest's measures and conditions"], ['new', 'what was added']]) console.log(`  ${label}: ahead ${counts[set].ahead}, level ${counts[set].level}, behind ${counts[set].behind}`);
    lose.sort((a, b) => (a.k < b.k ? -1 : a.k > b.k ? 1 : b.by - a.by));
    console.log(`  behind in every round (the two ranges do not overlap): ${lose.filter((l) => l.apart).length} of ${lose.length}, marked *`);
    let last;
    for (const l of lose) {
      if (l.k !== last) console.log(`\n${(last = l.k)}`);
      const kind = { video_frozen_pct: 'video', screen_frozen_pct: 'screen' }[l.k];
      console.log(`${l.apart ? '*' : ' '} ${l.cell.padEnd(28)} ours ${String(f(l.ours)).padEnd(8)} best ${String(f(l.best)).padEnd(8)} ${l.who}${kind ? `   ours ${picture(l.mine, kind)}  theirs ${picture(l.theirs, kind)}` : ''}`);
    }
  }
}
