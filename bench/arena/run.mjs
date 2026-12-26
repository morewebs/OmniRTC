// Runs the calls: sudo node bench/arena/run.mjs [--round 1] [--shard 1/1] [--out out]
//   [--contestants a,b] [--conditions x,y] [--directions down,up]
// Needs the built servers and downloaded clients that run.sh puts in $ARENA_DEPS.
import { spawn } from 'node:child_process';
import { createHmac } from 'node:crypto';
import { appendFileSync, chmodSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { gzipSync } from 'node:zlib';
import { dirname, extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';
import { runs, scoreAudio, scoreVideo } from './lib/analyze.mjs';
import { CONDITIONS, NOT_IN_A_ROUND, condition } from './lib/conditions.mjs';
import { scoreHealing } from './lib/healing.mjs';
import * as net from './lib/net.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const deps = process.env.ARENA_DEPS;
const require = createRequire(join(deps, 'x.js'));
const puppeteer = require('puppeteer-core');

const args = Object.fromEntries(process.argv.slice(2).join(' ').split('--').filter(Boolean).map((a) => a.trim().split(/[ =]+/)));
const list = (value, all) => (value ? value.split(',') : all);
const round = Number(args.round || 1);
const [shard, shards] = (args.shard || '1/1').split('/').map(Number);
const out = args.out || 'out';
const contestants = list(args.contestants, ['omnirtc', 'omnirtc-voice', 'livekit', 'mediasoup']);
const conditions = list(args.conditions, Object.keys(CONDITIONS).filter((c) => !NOT_IN_A_ROUND.includes(c)));
const directions = list(args.directions, ['down', 'up']);
const WARMUP_MS = 12_000;
const HTTP_PORT = 8000;

const sleep = (ms) => new Promise((r) => setTimeout(r, Math.max(0, ms)));
const secret = 'arena-secret-used-only-inside-one-ci-job';

function token(identity) {
  const part = (o) => Buffer.from(JSON.stringify(o)).toString('base64url');
  const now = Math.floor(Date.now() / 1000);
  const body = `${part({ alg: 'HS256', typ: 'JWT' })}.${part({ iss: 'arena', sub: identity, nbf: now - 10, exp: now + 3600, video: { roomJoin: true, room: 'arena' } })}`;
  return `${body}.${createHmac('sha256', secret).update(body).digest('base64url')}`;
}

// ---- files the pages load ----
const roots = {
  '/page/': join(here, 'page'),
  '/lib/': join(here, 'lib'),
  '/adapters/': join(here, 'adapters'),
  '/client/': join(here, '../../packages/client/src'),
  '/vendor/': join(deps, 'vendor'),
};
function serveFiles() {
  return new Promise((resolve) => {
    createServer((request, response) => {
      const path = new URL(request.url, 'http://x').pathname;
      try {
        if (path === '/') {
          const html = readFileSync(join(here, 'page/index.html'), 'utf8').replace('<script', '<script src="/vendor/livekit-client.umd.js"></script><script src="/vendor/mediasoup-client.js"></script><script');
          response.writeHead(200, { 'content-type': 'text/html' });
          return response.end(html);
        }
        const [prefix, root] = Object.entries(roots).find(([p]) => path.startsWith(p));
        const file = normalize(join(root, path.slice(prefix.length)));
        if (!file.startsWith(root)) throw new Error('outside');
        response.writeHead(200, { 'content-type': ['.js', '.mjs'].includes(extname(file)) ? 'text/javascript' : 'text/plain', 'cache-control': 'max-age=3600' });
        response.end(readFileSync(file));
      } catch {
        response.writeHead(404).end();
      }
    }).listen(HTTP_PORT, net.SERVER_IP, resolve);
  });
}

// ---- the contestants' servers ----
const SERVERS = {
  omnirtc: { port: 7000, command: () => [join(deps, 'arena-omnirtc'), []] },
  livekit: {
    port: 7880,
    command: () => {
      const config = join(deps, 'livekit.yaml');
      const lines = [
        'port: 7880',
        `bind_addresses: [${net.SERVER_IP}]`,
        'rtc:',
        '  tcp_port: 7881',
        '  udp_port: 7882',
        '  use_external_ip: false',
        `  node_ip: ${net.SERVER_IP}`,
        '  ips:',
        `    includes: [${net.SERVER_IP}/32]`,
        'keys:',
        `  arena: ${secret}`,
        'logging:',
        '  level: warn',
      ];
      writeFileSync(config, lines.join('\n'));
      return [join(deps, 'livekit'), ['--config', config, '--node-ip', net.SERVER_IP]];
    },
  },
  mediasoup: { port: 3000, command: () => [process.execPath, [join(here, 'servers/mediasoup.mjs')]] },
};
const serverOf = (contestant) => (contestant.startsWith('omnirtc') ? 'omnirtc' : contestant);

async function startServer(name, log) {
  const { port, command } = SERVERS[name];
  const [bin, argv] = command();
  const child = spawn(bin, argv, { env: { ...process.env, ARENA_IP: net.SERVER_IP, ARENA_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let text = '';
  let rest = '';
  const trace = [];
  const keep = (chunk) => { const whole = rest + String(chunk); const cut = whole.lastIndexOf('\n') + 1; rest = whole.slice(cut); const d = whole.slice(0, cut); for (const m of d.matchAll(/^TRACE (\d+) (\S+) (.*)$/gm)) trace.push([Number(m[1]), m[2], ...m[3].split(' ').map(Number)]); text += d.replace(/^TRACE .*\n/gm, ''); if (text.length > 200_000) text = text.slice(-100_000); };
  child.stdout.on('data', keep);
  child.stderr.on('data', keep);
  const exited = new Promise((r) => child.on('exit', r));
  const until = Date.now() + 15_000;
  for (;;) {
    if (child.exitCode !== null) throw new Error(`${name} server exited: ${text.slice(-2000)}`);
    try {
      execPort(port);
      break;
    } catch {
      if (Date.now() > until) throw new Error(`${name} server did not listen: ${text.slice(-2000)}`);
      await sleep(100);
    }
  }
  return {
    ip: net.SERVER_IP,
    port,
    trace: () => trace,
    async stop() {
      child.kill('SIGTERM');
      await Promise.race([exited, sleep(3000).then(() => child.kill('SIGKILL'))]);
      appendFileSync(log, text.slice(-20_000));
    },
  };
}
const { execFileSync } = await import('node:child_process');
const execPort = (port) => {
  if (!execFileSync('ss', ['-ltnH', `sport = :${port}`], { encoding: 'utf8' }).trim()) throw new Error('not yet');
};

// ---- the browsers ----
async function browser(party, messages) {
  const n = net.PARTIES[party];
  const wrapper = join(deps, `chrome-cl${n}`);
  writeFileSync(wrapper, `#!/bin/sh\nexec ip netns exec cl${n} /usr/bin/google-chrome "$@"\n`);
  chmodSync(wrapper, 0o755);
  const instance = await puppeteer.launch({
    executablePath: wrapper,
    pipe: true,
    headless: true,
    // Room for the camera and the full-size screen side by side, so that both count as visible.
    defaultViewport: { width: 1920, height: 1080 },
    args: [
      '--no-sandbox',
      '--mute-audio',
      '--autoplay-policy=no-user-gesture-required',
      `--unsafely-treat-insecure-origin-as-secure=http://${net.SERVER_IP}:${HTTP_PORT}`,
      '--disable-features=WebRtcHideLocalIpsWithMdns',
      '--disable-background-timer-throttling',
      '--disable-renderer-backgrounding',
    ],
  });
  const page = await instance.newPage();
  const note = (text) => messages.length < 60 && messages.push(`${party}: ${text.replace(/access_token=[^'& ]+/g, 'access_token=...')}`.slice(0, 300));
  page.on('console', (m) => ['error', 'warn'].includes(m.type()) && note(m.text()));
  page.on('pageerror', (e) => note(e.message));
  await page.goto(`http://${net.SERVER_IP}:${HTTP_PORT}/`);
  await page.waitForFunction('window.arenaReady', { timeout: 20_000 });
  return { instance, page, version: await instance.version() };
}

// ---- one call ----
async function call(contestant, name, direction) {
  const spec = condition(name);
  const tested = direction === 'down' ? 'listener' : 'speaker';
  const other = direction === 'down' ? 'speaker' : 'listener';
  const n = net.PARTIES[tested];
  const messages = [];
  const browsers = {};
  let server;
  const timers = [];
  try {
    net.shape(0, direction, spec);
    const heal = spec.heal;
    const healed = heal ? (heal.both ? ['up', 'down'] : [direction]) : [];
    server = await startServer(serverOf(contestant), join(out, `${serverOf(contestant)}-server.log`));
    const options = { ip: server.ip, port: server.port, tokens: { speaker: token('speaker'), listener: token('listener') } };
    for (const party of ['speaker', 'listener']) browsers[party] = await browser(party, messages);
    const sent = await browsers.speaker.page.evaluate((c) => window.arena.prepare(c, 'speaker'), contestant);
    await browsers.listener.page.evaluate((c) => window.arena.prepare(c, 'listener'), contestant);
    const joinAs = (party) => browsers[party].page.evaluate((o) => window.arena.join(o), { role: party, server: options });

    // The untested side joins on a clean network, then the tested one under the condition.
    await joinAs(other);
    await sleep(4000);
    net.shape(n, direction, spec);
    for (const d of healed) net.openLimit(n, d);
    let checked = null;
    if (heal) checked = await browsers.listener.page.evaluate(() => window.arena.sharpness());
    const joinedAt = Date.now();
    await joinAs(tested);

    let fading = !!spec.fades;
    const from = joinedAt + WARMUP_MS;
    // Healing: 3 s more of good link for the baseline, the bad spell, then 25 s to come back in.
    const badAt = from + 3000;
    const healAt = heal ? badAt + heal.forMs : 0;
    const to = heal ? healAt + 25_000 : from + spec.measureMs;
    const samples_ = { listener: [], speaker: [] };
    if (heal) {
      const set = (bad) => healed.forEach((d) => net.limit(n, d, { delayMs: spec.delayMs, ...(bad ? heal : {}) }));
      const at = (time, bad) => timers.push(setTimeout(() => set(bad), time - Date.now()));
      const dip = heal.dip || { forMs: heal.forMs, everyMs: heal.forMs };
      for (let t = 0; t < heal.forMs; t += dip.everyMs) {
        at(badAt + t, true);
        at(badAt + t + dip.forMs, false);
      }
      for (const party of ['listener', 'speaker']) {
        let busy = false;
        timers.push(setInterval(async () => {
          if (busy) return;
          busy = true;
          await browsers[party].page.evaluate(() => window.arena.sample()).then((s) => samples_[party].push(s), () => {});
          busy = false;
        }, 250));
      }
    }
    if (spec.fades) {
      (async () => {
        // Seeded, so every contestant meets the same fades in the same round.
        let state = round * 7919;
        const exp = (mean) => -mean * Math.log(1 - ((state = (state * 48271) % 2147483647) / 2147483647));
        await sleep(from - 2000 - Date.now());
        let at = from - 2000;
        while (fading && at < to) {
          at += exp(spec.fades.goodMs);
          await sleep(at - Date.now());
          if (!fading) break;
          net.setNetem(n, direction, { delayMs: spec.delayMs, loss: spec.fades.loss });
          at += exp(spec.fades.badMs);
          await sleep(at - Date.now());
          if (!fading) break;
          net.setNetem(n, direction, { delayMs: spec.delayMs, loss: spec.loss });
        }
      })();
    }
    let restoredAt = null;
    if (spec.outage) {
      const cut = (loss) => ['up', 'down'].forEach((d) => net.setNetem(n, d, { delayMs: spec.delayMs, loss: loss }));
      timers.push(setTimeout(() => cut(100), from + spec.outage.atMs - Date.now()));
      timers.push(setTimeout(() => { cut(0); restoredAt = Date.now(); }, from + spec.outage.atMs + spec.outage.forMs - Date.now()));
    }
    if (spec.newAddressAtMs !== undefined) {
      timers.push(setTimeout(() => { net.newAddress(n); restoredAt = Date.now(); }, from + spec.newAddressAtMs - Date.now()));
    }

    const listener = browsers.listener.page;
    const tester = browsers[tested].page;
    await sleep(from - Date.now());
    const before = { net: net.counters(n, direction), browser: await tester.evaluate(() => window.arena.snapshot()) };
    await sleep(to - Date.now());
    const after = { net: net.counters(n, direction), browser: await tester.evaluate(() => window.arena.snapshot()) };
    // What was sent in the last moments still has to arrive.
    await sleep(2500);
    fading = false;
    const { detections, frames, undecodable, heardTracks } = await listener.evaluate(() => window.arena.results());
    const notes = await listener.evaluate(() => window.arena.notes());
    const speakerNotes = await browsers.speaker.page.evaluate(() => window.arena.notes());

    const audio = scoreAudio(detections, { sentAt: sent.audioAt, from: from - 2500, to: to - 2500 });
    const camera = scoreVideo(frames.camera, { from, to, sentAt: sent.videoAt, fps: sent.cameraFps });
    const screen = scoreVideo(frames.screen, { from, to, freezeMs: 1000, sentAt: sent.videoAt, fps: sent.screenFps });
    // Join: from the tested party's join to the first sound and picture that left after it.
    const firstSound = scoreAudio(detections, { sentAt: sent.audioAt, from: joinedAt, to }).matches.find((m) => m.sent >= joinedAt - 200);
    const firstPicture = (list) => list.find((f) => f[0] >= joinedAt)?.[0];
    let recoveryAudio = null;
    let recoveryVideo = null;
    if (restoredAt) {
      // Only what was sent after the link was usable again; changing an address takes a moment.
      const since = restoredAt + (spec.newAddressAtMs !== undefined ? 100 : 0);
      const back = audio.matches.find((m) => m.sent >= since);
      recoveryAudio = back ? (back.at - restoredAt) / 1000 : -1;
      const made = (f) => sent.videoAt + (f[1] * 1000) / sent.cameraFps;
      const picture = frames.camera.find((f) => made(f) >= since);
      recoveryVideo = picture ? (picture[0] - restoredAt) / 1000 : -1;
    }

    writeFileSync(join(out, `fb-${name}-${direction}-r${round}.json.gz`), gzipSync(JSON.stringify({ name, direction, round, from, to, badAt: heal ? badAt : null, healAt: heal ? healAt : null, trace: server.trace() })));
    let healing;
    if (heal) {
      const trace = server.trace().filter(([at]) => at >= badAt - 6000);
      healing = scoreHealing({ detections, frames, sentAt: sent.audioAt, videoAt: sent.videoAt, badAt, healAt, to, direction, samples: samples_ });
      healing.sharpness_check = checked;
      healing.trace = trace.map(([at, ...rest]) => [at - healAt, ...rest]);
      healing.browser = samples_.speaker.filter((s) => s.at >= badAt - 1000).map((s) => [s.at - healAt, s.up, s.layers]);
    }

    const delta = (key) => after.net[key] - before.net[key];
    const b = (key) => Math.max(0, after.browser[key] - before.browser[key]);
    const seconds = (to - from) / 1000;
    const wireKbps = (delta('wireBytes') * 8) / seconds / 1000;
    const media = direction === 'down' ? b('inBytes') - b('inRepair') : b('outBytes') - b('outRepair');
    const mediaKbps = (media * 8) / seconds / 1000;
    const offered = delta('netemPackets') + delta('netemDrops');
    const samples = b('samples');
    return {
      healing,
      audio_heard_pct: audio.heard,
      longest_gap_s: audio.longestGapS,
      audio_delay_ms: audio.delayMs,
      audio_delay_p95: audio.matches.map((m) => m.at - m.sent).sort((a, b) => a - b)[Math.floor(audio.matches.length * 0.95)] ?? null,
      browser_concealed_pct: direction === 'down' && samples ? (100 * b('concealed')) / samples : null,
      video_frozen_pct: camera.frozen,
      video_fps: camera.fps,
      video_size: camera.size,
      video_delay_ms: camera.delayMs,
      screen_frozen_pct: screen.frozen,
      screen_fps: screen.fps,
      screen_size: screen.size,
      join_audio_s: firstSound ? (firstSound.at - joinedAt) / 1000 : -1,
      join_video_s: firstPicture(frames.camera) ? (firstPicture(frames.camera) - joinedAt) / 1000 : -1,
      recovery_audio_s: recoveryAudio,
      recovery_video_s: recoveryVideo,
      wire_kbps: wireKbps,
      media_kbps: mediaKbps,
      // On the uplink the browser counts what it sent, lost packets included, so there is nothing
      // to compare the arriving bytes with.
      overhead_pct: direction === 'down' && mediaKbps > 5 ? (100 * (wireKbps - mediaKbps)) / mediaKbps : null,
      link_loss_pct: offered ? (100 * delta('netemDrops')) / offered : 0,
      queue_drops: delta('rateDrops'),
      packet_bytes: delta('wirePackets') ? Math.round(delta('wireBytes') / delta('wirePackets')) : null,
      pair: after.browser.pair,
      codecs: after.browser.codecs,
      undecodable_frames: undecodable,
      audio_tracks: heardTracks,
      detected_runs: runs(detections).length,
      // Lifetime totals of the tested browser, by kind.
      rtp: after.browser.rtp,
      notes: { listener: notes, speaker: speakerNotes },
      messages,
    };
  } finally {
    timers.forEach(clearTimeout);
    timers.length = 0;
    for (const b of Object.values(browsers)) await b.instance.close().catch(() => {});
    await server?.stop();
    net.restoreAddress(n);
  }
}

// ---- the round ----
function shuffled(items, seed) {
  const copy = [...items];
  let state = seed;
  for (let i = copy.length - 1; i > 0; i--) {
    state = (state * 48271) % 2147483647;
    const j = state % (i + 1);
    [copy[i], copy[j]] = [copy[j], copy[i]];
  }
  return copy;
}

mkdirSync(out, { recursive: true });
const results = join(out, `results-r${round}-s${shard}.jsonl`);
const cells = conditions.flatMap((c) => directions.map((d) => [c, d]));
net.setup();
await serveFiles();
let failures = 0;
for (const [index, [name, direction]] of cells.entries()) {
  if (index % shards !== shard - 1) continue;
  for (const contestant of shuffled(contestants, round * 1000 + index + 17)) {
    const row = { engine: process.env.ARENA_ENGINE || 'unknown', round, condition: name, direction, contestant };
    for (let attempt = 1; ; attempt++) {
      try {
        Object.assign(row, await call(contestant, name, direction));
        break;
      } catch (error) {
        row.error = String(error.message || error).slice(0, 500);
        // The harness failing is tried once more; a contestant doing badly is a result.
        if (attempt === 2) { failures++; break; }
        delete row.error;
      }
    }
    appendFileSync(results, `${JSON.stringify(row)}\n`);
    const f = (v, d = 0) => (typeof v === 'number' ? v.toFixed(d) : '-');
    if (row.healing) console.log(`HEAL ${round} ${name} ${direction} ${contestant}: ${row.healing.line}`);
    console.log(`${name} ${direction} ${contestant}: heard ${f(row.audio_heard_pct)}% gap ${f(row.longest_gap_s, 2)}s adelay ${f(row.audio_delay_ms)} frozen ${f(row.video_frozen_pct)}% fps ${f(row.video_fps, 1)} ${row.video_size || '-'} scr ${f(row.screen_frozen_pct)}% join ${f(row.join_audio_s, 1)}/${f(row.join_video_s, 1)} rec ${f(row.recovery_audio_s, 1)}/${f(row.recovery_video_s, 1)} wire ${f(row.wire_kbps)} media ${f(row.media_kbps)} loss ${f(row.link_loss_pct, 1)}% qd ${f(row.queue_drops)} pkt ${f(row.packet_bytes)} ${row.pair || ''}${row.error ? ` ERROR ${row.error}` : ''}`);
  }
}
net.teardown();
console.log(`done, ${failures} calls failed in the harness`);
process.exit(0);
