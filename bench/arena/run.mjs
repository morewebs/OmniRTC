// Runs the calls: sudo node bench/arena/run.mjs [--round 1] [--shard 1/1] [--out out]
//   [--contestants a,b] [--conditions x,y] [--directions down,up] [--selfcheck] [--lane 0/1] [--rooms skip|only]
// Needs the built servers and downloaded clients that run.sh puts in $ARENA_DEPS.
import { spawn } from 'node:child_process';
import { createHmac } from 'node:crypto';
import { appendFileSync, chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { dirname, extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';
import { runs, scoreAudio, scoreVideo } from './lib/analyze.mjs';
import { capture, trace } from './lib/trace.mjs';
import { CONDITIONS, NOT_IN_A_ROUND, condition } from './lib/conditions.mjs';
import * as net from './lib/net.mjs';
import { netCheck } from './lib/netcheck.mjs';
import { textRead } from './lib/quality.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const deps = process.env.ARENA_DEPS;
const require = createRequire(join(deps, 'x.js'));
const puppeteer = require('puppeteer-core');

const args = Object.fromEntries(process.argv.slice(2).join(' ').split('--').filter(Boolean).map((a) => { const [k, v = true] = a.trim().split(/[ =]+/); return [k, v]; }));
const list = (value, all) => (value ? value.split(',') : all);
const round = Number(args.round || 1);
const [shard, shards] = (args.shard || '1/1').split('/').map(Number);
// A machine beyond the count would run nothing and report success.
if (!(shard >= 1 && shard <= shards)) throw new Error(`shard ${shard} of ${shards}: set SHARDS to the number of machines`);
const out = args.out || 'out';
const contestants = list(args.contestants, ['omnirtc', 'omnirtc-voice', 'livekit', 'mediasoup', 'janus', 'jitsi']);
const conditions = list(args.conditions, Object.keys(CONDITIONS).filter((c) => !NOT_IN_A_ROUND.includes(c)));
const directions = list(args.directions, ['down', 'up']);
// A machine runs several lanes side by side, each a process of this file in its own network and
// mount namespaces (run.sh). Lane 0 stays in the machine's own, where Jitsi's services live.
const [lane, lanes] = (args.lane || '0/1').split('/').map(Number);
const WARMUP_MS = 12_000;
const HTTP_PORT = 8000;

const sleep = (ms) => new Promise((r) => setTimeout(r, Math.max(0, ms)));
const secret = 'arena-secret-used-only-inside-one-ci-job';

function token(identity) {
  // (identity is the participant's name in the room)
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
          const html = readFileSync(join(here, 'page/index.html'), 'utf8').replace('<script', [...['livekit-client.umd.js', 'mediasoup-client.js', 'adapter.js', 'janus.js'].filter((f) => existsSync(join(deps, 'vendor', f))).map((f) => `<script src="/vendor/${f}"></script>`), '<script'].join(''));
          response.writeHead(200, { 'content-type': 'text/html' });
          return response.end(html);
        }
        const [prefix, root] = Object.entries(roots).find(([p]) => path.startsWith(p));
        const file = normalize(join(root, path.slice(prefix.length)));
        if (!file.startsWith(root)) throw new Error('outside');
        const body = readFileSync(file);
        response.writeHead(200, { 'content-type': ['.js', '.mjs'].includes(extname(file)) ? 'text/javascript' : 'text/plain', 'cache-control': 'max-age=3600' });
        response.end(body);
      } catch {
        if (!path.endsWith('favicon.ico')) console.log(`not served: ${path}`);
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
      const config = join(deps, `livekit-l${lane}.yaml`);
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
  janus: {
    port: 8188,
    netns: net.NAMESPACE,
    ip: net.NAMESPACE_IP,
    command: (spec) => {
      const config = join(deps, `janus-conf-l${lane}`);
      mkdirSync(config, { recursive: true });
      const write = (name, lines) => writeFileSync(join(config, name), lines.join('\n'));
      // The sample configuration's settings, except: the interface and address, no REMB cap on the room, as the sample asks for
      // simulcast, and where no UDP passes, ICE-TCP with ICE Lite, as its comments ask. ICE-TCP is off by default and stays
      // off elsewhere: with it on, Chrome ran the whole call over TCP with UDP open, and lost it at 20% loss.
      write('janus.jcfg', ['general: {', `  plugins_folder = "${join(deps, 'janus/lib/janus/plugins')}"`, `  transports_folder = "${join(deps, 'janus/lib/janus/transports')}"`, '  debug_level = 3', '  reclaim_session_timeout = 30', '}',
        'nat: {', ...(spec.udpBlocked ? ['  ice_lite = true', '  ice_tcp = true'] : []), '  ice_enforce_list = "eth0"', '}']);
      write('janus.transport.websockets.jcfg', ['general: {', '  ws = true', '  ws_port = 8188', `  ws_ip = "${net.NAMESPACE_IP}"`, '}']);
      write('janus.plugin.videoroom.jcfg', ['room-1234: {', '  publishers = 8', '  bitrate = 0', '  fir_freq = 10', '  videocodec = "vp8"', '}']);
      return [join(deps, 'janus/bin/janus'), ['-F', config, '-C', join(config, 'janus.jcfg')]];
    },
  },
};
/** Jitsi's servers are system services, restarted fresh for each call like the others. */
async function startJitsi(log) {
  const services = 'prosody jicofo jitsi-videobridge2 coturn nginx';
  execFileSync('sh', ['-c', `systemctl restart ${services}`]);
  const healthy = () => {
    // Up when the bridge says so, the focus has found it, and the web server is listening.
    execFileSync('sh', ['-c', `curl -sf -m 2 http://127.0.0.1:8080/about/health && curl -sf -m 2 http://127.0.0.1:8888/stats | grep -qE '"bridge_count": *1' && systemctl is-active -q nginx`], { stdio: 'ignore' });
  };
  for (const until = Date.now() + 60_000; ; await sleep(300)) {
    try {
      healthy();
      break;
    } catch {
      if (Date.now() > until) throw new Error(`jitsi is not healthy: ${execFileSync('sh', ['-c', 'systemctl is-active prosody jicofo jitsi-videobridge2 nginx; curl -s -m 2 http://127.0.0.1:8888/stats | head -c 600; journalctl -u nginx -n 5 --no-pager; true'], { encoding: 'utf8' }).slice(-1500)}`);
    }
  }
  return {
    ip: net.SERVER_IP,
    port: 443,
    // The bridge only: the signalling services carry no media.
    pids: () => [Number(execFileSync('systemctl', ['show', '-p', 'MainPID', '--value', 'jitsi-videobridge2'], { encoding: 'utf8' }))],
    async stop() {
      appendFileSync(log, execFileSync('sh', ['-c', 'tail -n 100 /var/log/jitsi/jvb.log /var/log/jitsi/jicofo.log'], { encoding: 'utf8' }));
      execFileSync('sh', ['-c', `systemctl stop ${services}`]);
    },
  };
}
const serverOf = (contestant) => (contestant.startsWith('omnirtc') ? 'omnirtc' : contestant);

async function startServer(name, log, spec) {
  if (name === 'jitsi') return startJitsi(log);
  const { port, command, netns, ip = net.SERVER_IP } = SERVERS[name];
  const [program, its] = command(spec);
  const [bin, argv] = netns ? ['ip', ['netns', 'exec', netns, program, ...its]] : [program, its];
  const child = spawn(bin, argv, { env: { ...process.env, ARENA_IP: ip, ARENA_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let text = '';
  const keep = (d) => { text += d; if (text.length > 200_000) text = text.slice(-100_000); };
  child.stdout.on('data', keep);
  child.stderr.on('data', keep);
  const exited = new Promise((r) => child.on('exit', r));
  const until = Date.now() + 15_000;
  for (;;) {
    if (child.exitCode !== null) throw new Error(`${name} server exited: ${text.slice(-2000)}`);
    try {
      execPort(port, netns);
      break;
    } catch {
      if (Date.now() > until) throw new Error(`${name} server did not listen: ${text.slice(-2000)}`);
      await sleep(100);
    }
  }
  return {
    ip,
    port,
    pids: () => [child.pid],
    async stop() {
      child.kill('SIGTERM');
      await Promise.race([exited, sleep(3000).then(() => child.kill('SIGKILL'))]);
      appendFileSync(log, text.slice(-20_000));
    },
  };
}
const { execFileSync } = await import('node:child_process');
const execPort = (port, netns) => {
  const ss = ['ss', '-ltnH', `sport = :${port}`];
  const [bin, ...argv] = netns ? ['ip', 'netns', 'exec', netns, ...ss] : ss;
  if (!execFileSync(bin, argv, { encoding: 'utf8' }).trim()) throw new Error('not yet');
};

// ---- processor time ----
/** Seconds of processor time of these processes and everything they started. */
function cpuSeconds(roots) {
  const all = new Map();
  for (const pid of readdirSync('/proc').filter((d) => /^\d+$/.test(d))) {
    try {
      const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
      const f = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      all.set(Number(pid), { parent: Number(f[1]), ticks: Number(f[11]) + Number(f[12]) });
    } catch {
      // gone meanwhile
    }
  }
  const mine = new Set(roots);
  for (let grew = true; grew;) {
    grew = false;
    for (const [pid, p] of all) if (!mine.has(pid) && mine.has(p.parent)) grew = !!mine.add(pid);
  }
  let ticks = 0;
  for (const pid of mine) ticks += all.get(pid)?.ticks || 0;
  return ticks / 100;
}
/** The whole machine's busy and total ticks, to see whether the browsers had room to work. */
function machineTicks() {
  const f = readFileSync('/proc/stat', 'utf8').split('\n')[0].split(/\s+/).slice(1, 9).map(Number);
  const total = f.reduce((a, b) => a + b, 0);
  return { total, busy: total - f[3] - f[4] };
}

// ---- the browsers ----
async function browser(party, n, messages) {
  const wrapper = join(deps, `chrome-cl${n}-l${lane}`);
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
      // A contestant whose server has a self-signed certificate, as a fresh install does.
      '--ignore-certificate-errors',
    ],
  });
  const page = await instance.newPage();
  const note = (text) => messages.length < 60 && messages.push(`${party}: ${text.replace(/access_token=[^'& ]+/g, 'access_token=...')}`.slice(0, 300));
  page.on('console', (m) => ['error', 'warn'].includes(m.type()) && note(m.text()));
  page.on('pageerror', (e) => note(e.message));
  // Chrome drops a load that starts as its new namespace's addresses appear (ERR_NETWORK_CHANGED).
  for (let attempt = 1; ; attempt++) {
    try {
      await page.goto(`http://${net.SERVER_IP}:${HTTP_PORT}/`);
      break;
    } catch (error) {
      if (attempt === 3 || !error.message.includes('ERR_NETWORK_CHANGED')) throw error;
      await sleep(500);
    }
  }
  await page.waitForFunction('window.arenaReady', { timeout: 20_000 });
  return { instance, page, version: await instance.version() };
}

// ---- speech and pictures, scored after the call ----
function scoreSpeech(pcm, { sentAt, from, to }) {
  if (!pcm) return { speech_mos: 1, speech_delay_ms: null };
  const dir = mkdtempSync(join(tmpdir(), 'speech-'));
  try {
    writeFileSync(join(dir, 'heard.pcm'), Buffer.from(pcm.base64, 'base64'));
    writeFileSync(join(dir, 'job.json'), JSON.stringify({ speech: join(deps, 'vendor/speech.wav'), pcm: join(dir, 'heard.pcm'), rate: pcm.rate, rec_start: pcm.startAt, sent_at: sentAt, from, to }));
    return JSON.parse(execFileSync('python3', [join(here, 'lib/speech.py'), 'score', join(dir, 'job.json')], { encoding: 'utf8', maxBuffer: 1 << 20 }).trim().split('\n').at(-1));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
function ocr({ sent, png }) {
  const dir = mkdtempSync(join(tmpdir(), 'ocr-'));
  try {
    writeFileSync(join(dir, 'screen.png'), Buffer.from(png, 'base64'));
    return textRead(sent, execFileSync('tesseract', [join(dir, 'screen.png'), 'stdout', '--psm', '6'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
      // One thread each: with several lanes, Tesseract's own threads fight and it takes minutes.
      env: { ...process.env, OMP_THREAD_LIMIT: '1' },
      timeout: 60_000,
    }));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
const mean = (v) => (v.length ? v.reduce((a, b) => a + b, 0) / v.length : null);

// ---- one call ----
async function call(contestant, name, direction) {
  const spec = condition(name);
  const tested = direction === 'down' ? 'listener' : 'speaker';
  const other = direction === 'down' ? 'speaker' : 'listener';
  const n = net.PARTIES[tested];
  const talkers = spec.talkers || 1;
  const listeners = spec.listeners || 1;
  const room = talkers > 1 || listeners > 1;
  const messages = [];
  const browsers = {};
  let server;
  const timers = [];
  // Closing the browsers makes a hung call fail on its next step, so that it cleans up after itself.
  call.abort = () => Promise.all(Object.values(browsers).map((b) => b.instance.close().catch(() => {})));
  // Where the call has got to, for the message if it never ends.
  const at = (stage) => { call.stage = stage; if (args.trace) console.log(`lane ${lane} ${contestant} ${name} ${direction}: ${stage}`); };
  try {
    at('network');
    net.shape(0, direction, spec);
    at('server');
    server = await startServer(serverOf(contestant), join(out, `${serverOf(contestant)}-server-l${lane}.log`), spec);
    const options = (id) => ({ ip: server.ip, port: server.port, tokens: { speaker: token(id), listener: token(id) } });
    const prepare = async (id, role, at, what) => {
      browsers[id] = await browser(id, at, messages);
      return browsers[id].page.evaluate((c, r, w) => window.arena.prepare(c, r, w), contestant, role, what);
    };
    at('browsers');
    const receive = { bands: talkers, record: !!spec.speech };
    const sent = await prepare('speaker', 'speaker', net.PARTIES.speaker, { send: { speech: !!spec.speech } });
    await prepare('listener', 'listener', net.PARTIES.listener, { receive });
    // The rest of a room sits behind the speaker's router, which only an uplink condition shapes,
    // and rooms are run downlink only.
    const extras = [];
    for (let i = 1; i < talkers; i++) {
      extras.push({ id: `speaker${i + 1}`, role: 'speaker', sent: await prepare(`speaker${i + 1}`, 'speaker', net.PARTIES.speaker, { send: { band: i, pictures: false } }) });
    }
    for (let i = 1; i < listeners; i++) {
      await prepare(`listener${i + 1}`, 'listener', net.PARTIES.speaker, { receive: { measure: false } });
      extras.push({ id: `listener${i + 1}`, role: 'listener' });
    }
    const joinAs = (id, role) => browsers[id].page.evaluate((o) => window.arena.join(o), { role, id, room, server: options(id) });

    at('joining');
    // The untested side joins on a clean network, then the tested one under the condition.
    await joinAs(other, other);
    for (const extra of extras) {
      await sleep(500);
      await joinAs(extra.id, extra.role);
    }
    await sleep(4000);
    net.shape(n, direction, spec);
    const joinedAt = Date.now();
    // Both ends of the tested side's bottleneck: as packets leave the client and as they come out of its queue.
    const seen = [join(out, `l${lane}-near.pcap`), join(out, `l${lane}-far.pcap`)];
    const captures = tested === 'speaker'
      ? [capture(`cl${n}`, 'eth0', 'out', seen[0]), capture(null, `r${n}`, 'in', seen[1])]
      : [capture(`rt${n}`, 'down0', 'out', seen[1]), capture(null, `r${n}`, 'out', seen[0])];
    timers.push(setTimeout(() => captures.forEach((c) => c.stop()), WARMUP_MS + spec.measureMs + 2000));
    await joinAs(tested, tested);

    let fading = !!spec.fades;
    const from = joinedAt + WARMUP_MS;
    const to = from + spec.measureMs;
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
    for (const [at, rate] of spec.steps || []) {
      timers.push(setTimeout(() => net.changeRate(n, direction, rate), from + at - Date.now()));
    }

    at('measuring');
    const listener = browsers.listener.page;
    const tester = browsers[tested].page;
    await sleep(from - Date.now());
    // A room's other listeners must be receiving too, or the cost per listener means nothing.
    const others = extras.filter((e) => e.role === 'listener');
    const received = () => Promise.all(others.map((e) => browsers[e.id].page.evaluate(() => window.arena.snapshot().then((s) => s.inBytes))));
    const receivedBefore = await received();
    const before = { net: net.counters(n, direction), browser: await tester.evaluate(() => window.arena.snapshot()), cpu: cpuSeconds(server.pids()), machine: machineTicks() };
    await sleep(to - Date.now());
    const after = { net: net.counters(n, direction), browser: await tester.evaluate(() => window.arena.snapshot()), cpu: cpuSeconds(server.pids()), machine: machineTicks() };
    const receiving = (await received()).filter((bytes, i) => bytes - receivedBefore[i] > 10_000).length;
    // What was sent in the last moments still has to arrive.
    await sleep(2500);
    fading = false;
    at('results');
    const { detections, frames, undecodable, heardTracks, pcm } = await listener.evaluate(() => window.arena.results());
    await Promise.all(captures.map((c) => c.done));
    const stats = { speaker: await browsers.speaker.page.evaluate(() => window.arena.traced()), listener: await listener.evaluate(() => window.arena.traced()) };
    const notes = await listener.evaluate(() => window.arena.notes());
    const speakerNotes = await browsers.speaker.page.evaluate(() => window.arena.notes());
    const look = await listener.evaluate((a, b) => window.arena.quality(a, b), from, to);

    at('scoring');
    const window_ = { from: from - 2500, to: to - 2500 };
    const voices = [sent, ...extras.filter((e) => e.role === 'speaker').map((e) => e.sent)];
    const scored = voices.map((v, i) => scoreAudio(detections[i] || [], { sentAt: v.audioAt, seed: i + 1, ...window_ }));
    const audio = scored[0];
    const camera = scoreVideo(frames.camera, { from, to, sentAt: sent.videoAt, fps: sent.cameraFps });
    const screen = scoreVideo(frames.screen, { from, to, freezeMs: 1000, sentAt: sent.videoAt, fps: sent.screenFps });
    // Join: from the tested party's join to the first sound and picture that left after it.
    const firstSound = scoreAudio(detections[0] || [], { sentAt: sent.audioAt, from: joinedAt, to }).matches.find((m) => m.sent >= joinedAt - 200);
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
    const speech = spec.speech ? scoreSpeech(pcm, { sentAt: sent.audioAt, ...window_ }) : {};
    const read = look.texts.map(ocr);
    const serverCpu = (100 * (after.cpu - before.cpu)) / (spec.measureMs / 1000);
    // A picture that never showed is as far from the source as one can be.
    const sharp = (kind, key, list) => (list.length ? look[kind][key] : 0);
    const extra = {
      camera_ssim: sharp('camera', 'ssim', frames.camera),
      camera_psnr_db: sharp('camera', 'psnr', frames.camera),
      screen_ssim: sharp('screen', 'ssim', frames.screen),
      screen_psnr_db: sharp('screen', 'psnr', frames.screen),
      screen_text_pct: frames.screen.length ? mean(read) : 0,
      picture_samples: look.camera.samples,
      server_cpu_pct: serverCpu,
      server_cpu_per_listener_pct: receiving === others.length ? serverCpu / listeners : null,
      listeners_receiving: listeners > 1 ? receiving + 1 : undefined,
      machine_cpu_pct: (100 * (after.machine.busy - before.machine.busy)) / (after.machine.total - before.machine.total),
      talkers_heard: talkers > 1 ? scored.map((s) => Math.round(s.heard * 10) / 10) : undefined,
      ...speech,
    };

    const delta = (key) => after.net[key] - before.net[key];
    const b = (key) => Math.max(0, after.browser[key] - before.browser[key]);
    const seconds = spec.measureMs / 1000;
    const wireKbps = (delta('wireBytes') * 8) / seconds / 1000;
    const media = direction === 'down' ? b('inBytes') - b('inRepair') : b('outBytes') - b('outRepair');
    const mediaKbps = (media * 8) / seconds / 1000;
    const offered = delta('netemPackets') + delta('netemDrops');
    const samples = b('samples');
    return {
      // The tone's measures mean nothing when speech is sent: see speech_mos then.
      audio_heard_pct: spec.speech ? null : mean(scored.map((s) => s.heard)),
      longest_gap_s: spec.speech ? null : Math.max(...scored.map((s) => s.longestGapS)),
      audio_delay_ms: spec.speech ? null : mean(scored.map((s) => s.delayMs).filter((d) => d !== null)),
      browser_concealed_pct: direction === 'down' && samples ? (100 * b('concealed')) / samples : null,
      video_frozen_pct: camera.frozen,
      video_fps: camera.fps,
      video_size: camera.size,
      video_delay_ms: camera.delayMs,
      screen_frozen_pct: screen.frozen,
      screen_fps: screen.fps,
      screen_size: screen.size,
      join_audio_s: spec.speech ? null : firstSound ? (firstSound.at - joinedAt) / 1000 : -1,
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
      detected_runs: runs(detections[0] || []).length,
      ...extra,
      trace: trace({ near: seen[0], far: seen[1], stats, matches: audio.matches, frames, sent, joinedAt, to }),
      // Lifetime totals of the tested browser, by kind.
      rtp: after.browser.rtp,
      notes: { listener: notes, speaker: speakerNotes },
      messages,
    };
  } finally {
    timers.forEach(clearTimeout);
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

/** The picture and speech measures on known input, in the real browser and the real tools. */
async function selfCheck() {
  execFileSync('python3', [join(here, 'lib/speech.py'), 'selfcheck', join(deps, 'vendor/speech.wav')], { stdio: 'inherit' });
  await netCheck();
  // The processor meter on a program that burns a known amount.
  const busy = spawn(process.execPath, ['-e', 'for (;;);']);
  await sleep(300);
  const started = cpuSeconds([busy.pid]);
  await sleep(2000);
  const burnt = cpuSeconds([busy.pid]) - started;
  busy.kill('SIGKILL');
  console.log(`selfcheck cpu: ${burnt.toFixed(2)} s in 2 s of one core`);
  if (Math.abs(burnt - 2) > 0.3) throw new Error('selfcheck failed: processor time');
  const page = await browser('speaker', net.PARTIES.speaker, []);
  try {
    const got = await page.page.evaluate(() => window.arena.selfCheck());
    for (const [kind, sizes] of Object.entries(got)) {
      for (const [size, m] of Object.entries(sizes)) {
        const text = m.text ? ocr(m.text) : null;
        m.read = text;
        console.log(`selfcheck ${kind} ${size}: ssim ${m.ssim.toFixed(3)} psnr ${m.psnr.toFixed(1)}${text === null ? '' : ` text read ${text.toFixed(1)}%`}`);
      }
    }
    const must = (ok, what) => { if (!ok) throw new Error(`selfcheck failed: ${what}`); };
    for (const kind of ['camera', 'screen']) {
      const { same, half, quarter } = got[kind];
      must(same.ssim > 0.999 && half.ssim < same.ssim - 0.01 && quarter.ssim < half.ssim - 0.02, `${kind} sharpness does not fall with size`);
    }
    must(got.screen.same.read > 95 && got.screen.quarter.read < 90 && got.screen.sixth.read < 40, 'the screen text reading does not tell sharp from unreadable');
  } finally {
    await page.instance.close();
  }
}

mkdirSync(out, { recursive: true });
net.setup();
await serveFiles();
if (args.selfcheck) {
  await selfCheck();
  net.teardown();
  process.exit(0);
}
const results = join(out, `results-r${round}-s${shard}-l${lane}.jsonl`);
const isRoom = (c) => (condition(c).talkers || 1) > 1 || (condition(c).listeners || 1) > 1;
const cells = conditions
  .flatMap((c) => directions.filter((d) => !condition(c).only || condition(c).only === d).map((d) => [c, d]));
// Longest cells first, each to the machine with the least to do: every machine works about as
// long, and a cell's contestants stay on one machine.
const load = new Array(shards).fill(0);
const mine = [];
const cost = ([c]) => {
  const spec = condition(c);
  return spec.measureMs / 1000 + 25 + 8 * ((spec.listeners || 1) + (spec.talkers || 1) - 2);
};
// What a cell costs the machine: a room runs alone, the rest share it with two others.
const weight = (cell) => cost(cell) * (isRoom(cell[0]) ? 3 : 1);
for (const [index, cell] of [...cells.entries()].sort((a, b) => weight(b[1]) - weight(a[1]) || a[0] - b[0])) {
  const least = load.indexOf(Math.min(...load));
  load[least] += weight(cell);
  // The machines are shared out over all cells first; each run then takes its own kind of them.
  if (least === shard - 1 && (!args.rooms || isRoom(cell[0]) === (args.rooms === 'only'))) mine.push([index, cell]);
}
// This machine's calls, dealt out to its lanes: Jitsi's to lane 0, which alone can run it, then
// each of the others to the lane with the least to do.
const calls = mine.flatMap(([index, cell]) => shuffled(contestants, round * 1000 + index + 17).map((contestant) => ({ cell, contestant })));
const laneLoad = new Array(lanes).fill(0);
const give = (c, to) => {
  c.lane = to;
  laneLoad[to] += cost(c.cell);
};
calls.filter((c) => c.contestant === 'jitsi').forEach((c) => give(c, 0));
calls.filter((c) => c.contestant !== 'jitsi').forEach((c) => give(c, laneLoad.indexOf(Math.min(...laneLoad))));
let failures = 0;
for (const { cell: [name, direction], contestant } of calls.filter((c) => c.lane === lane)) {
    const row = { engine: process.env.ARENA_ENGINE || 'unknown', round, condition: name, direction, contestant };
    const began = Date.now();
    for (let attempt = 1; ; attempt++) {
      try {
        // A call that hangs must not take the machine's whole round with it.
        const limit = condition(name).measureMs + 180_000;
        let alarm;
        const running = call(contestant, name, direction);
        try {
          Object.assign(row, await Promise.race([running, new Promise((_, fail) => { alarm = setTimeout(() => fail(new Error(`hung at ${call.stage}`)), limit); })]));
        } catch (error) {
          // Never go on while the old call is alive: its cleanup would stop the next one's server.
          await call.abort?.();
          await running.catch(() => {});
          throw error;
        } finally {
          clearTimeout(alarm);
        }
        break;
      } catch (error) {
        row.error = String(error.message || error).slice(0, 500);
        console.log(`${name} ${direction} ${contestant}: attempt ${attempt} failed at ${call.stage}: ${row.error.slice(0, 300)}`);
        // The harness failing is tried once more; a contestant doing badly is a result.
        if (attempt === 2) { failures++; break; }
        delete row.error;
      }
    }
    row.call_s = Math.round((Date.now() - began) / 1000);
    appendFileSync(results, `${JSON.stringify(row)}\n`);
    const f = (v, d = 0) => (typeof v === 'number' ? v.toFixed(d) : '-');
    console.log(`${name} ${direction} ${contestant}: heard ${f(row.audio_heard_pct)}% gap ${f(row.longest_gap_s, 2)}s adelay ${f(row.audio_delay_ms)} mos ${f(row.speech_mos, 2)} frozen ${f(row.video_frozen_pct)}% fps ${f(row.video_fps, 1)} ${row.video_size || '-'} ssim ${f(row.camera_ssim, 3)} scr ${f(row.screen_frozen_pct)}% ssim ${f(row.screen_ssim, 3)} text ${f(row.screen_text_pct)}% join ${f(row.join_audio_s, 1)}/${f(row.join_video_s, 1)} rec ${f(row.recovery_audio_s, 1)}/${f(row.recovery_video_s, 1)} wire ${f(row.wire_kbps)} media ${f(row.media_kbps)} loss ${f(row.link_loss_pct, 1)}% qd ${f(row.queue_drops)} cpu ${f(row.server_cpu_pct, 1)}/${f(row.machine_cpu_pct)}% ${row.pair || ''}${row.listeners_receiving ? ` listeners ${row.listeners_receiving}` : ''}${row.talkers_heard ? ` talkers ${row.talkers_heard}` : ''} ${row.call_s}s${row.error ? ` ERROR ${row.error}` : ''}${row.messages?.length && row.join_video_s < 0 ? ` ${row.messages.slice(0, 4).join(' | ')}` : ''}`);
}
net.teardown();
console.log(`done, ${failures} calls failed in the harness`);
process.exit(0);
