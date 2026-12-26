// A real call with listeners that do and do not take AV1, on a clean network:
//   node bench/arena/mixed.mjs   (after run.sh has built the server into $ARENA_DEPS)
// The speaker shares a page; `a` listens from the start; `b`, with AV1 taken out of its codec
// preferences, joins mid-share and leaves again. Prints what each received when.
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { networkInterfaces } from 'node:os';
import { dirname, extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const deps = process.env.ARENA_DEPS;
const puppeteer = createRequire(join(deps, 'x.js'))('puppeteer-core');
const ip = Object.values(networkInterfaces()).flat().find((i) => i.family === 'IPv4' && !i.internal).address;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const roots = { '/lib/': join(here, 'lib'), '/adapters/': join(here, 'adapters'), '/client/': join(here, '../../packages/client/src') };
createServer((q, r) => {
  const path = new URL(q.url, 'http://x').pathname;
  if (path === '/') return r.writeHead(200, { 'content-type': 'text/html' }).end('<body></body>');
  const [prefix, root] = Object.entries(roots).find(([p]) => path.startsWith(p)) || [];
  try {
    const file = readFileSync(join(root, path.slice(prefix.length)));
    r.writeHead(200, { 'content-type': ['.js', '.mjs'].includes(extname(path)) ? 'text/javascript' : 'text/plain' }).end(file);
  } catch {
    r.writeHead(404).end();
  }
}).listen(8000);
const server = spawn(join(deps, 'arena-omnirtc'), [], { env: { ...process.env, ARENA_IP: ip, ARENA_PORT: '7000', ARENA_LEAVE_ON_CLOSE: '1' }, stdio: ['ignore', 'inherit', 'inherit'] });
// Whatever ends this script, the server goes with it, or the job waits for it.
process.on('exit', () => server.kill('SIGKILL'));
await sleep(1000);

const browser = await puppeteer.launch({ executablePath: '/usr/bin/google-chrome', headless: true, args: ['--no-sandbox', '--mute-audio', '--autoplay-policy=no-user-gesture-required', '--disable-features=WebRtcHideLocalIpsWithMdns', '--disable-background-timer-throttling', '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows'] });
const start = Date.now();
const at = () => ((Date.now() - start) / 1000).toFixed(1);

async function open(role, id, noAv1) {
  const context = await browser.createBrowserContext();
  const page = await context.newPage();
  page.on('pageerror', (e) => console.log(id, 'pageerror', e.message));
  page.on('console', (m) => ['error', 'warn'].includes(m.type()) && console.log(id, m.text().slice(0, 200)));
  await page.goto('http://localhost:8000/');
  await page.evaluate(async ({ role, id, noAv1, ip }) => {
    const { decodeBits, encodeBits, BLOCKS, CODE_W } = await import('/lib/signal.mjs');
    const { MediaConnection } = await import('/client/index.js');
    window.MC = MediaConnection;
    if (role === 'speaker') {
      // Every change of the screen's parameters: what the client believed and whether it was taken.
      const send = MediaConnection.prototype.sendParameters;
      MediaConnection.prototype.sendParameters = function () {
        const sender = this.shareTx?.sender;
        if (sender && !sender.told) {
          const set = sender.setParameters.bind(sender);
          sender.told = true;
          sender.setParameters = (p) => {
            const what = `av1=${this.screenAv1} ${p.encodings.map((e) => `${e.rid}:${e.active}:${e.maxBitrate}`).join(' ')}`;
            return set(p).then(() => console.warn('set', what), (error) => { console.warn('refused', what, error.message); throw error; });
          };
        }
        return send.call(this);
      };
    }
    const native = window.RTCPeerConnection;
    window.pcs = [];
    window.RTCPeerConnection = class extends native {
      constructor(...args) {
        super(...args);
        window.pcs.push(this);
      }
      async setRemoteDescription(d) {
        await super.setRemoteDescription(d);
        if (!noAv1 || d.type !== 'offer') return;
        for (const t of this.getTransceivers()) {
          if (t.receiver.track.kind === 'video' && t.direction === 'recvonly') t.setCodecPreferences(RTCRtpReceiver.getCapabilities('video').codecs.filter((c) => !/AV1/i.test(c.mimeType)));
        }
      }
    };
    window.seen = []; // [time, counter] of every screen picture
    const watch = async (track) => {
      const canvas = new OffscreenCanvas(1280, 80);
      const g = canvas.getContext('2d', { willReadFrequently: true });
      const reader = new MediaStreamTrackProcessor({ track }).readable.getReader();
      for (;;) {
        const { value: frame, done } = await reader.read();
        if (done) return;
        g.drawImage(frame, 0, 0, frame.displayWidth, (frame.displayHeight * 80) / 720, 0, 0, 1280, 80);
        frame.close();
        const data = g.getImageData(0, 40, CODE_W * 2, 1).data;
        const block = (CODE_W * 2) / BLOCKS;
        const code = decodeBits(Array.from({ length: BLOCKS }, (_, i) => (data[Math.floor((i + 0.5) * block) * 4 + 1] > 127 ? 1 : 0)));
        if (code?.screen) window.seen.push([Date.now(), code.counter]);
      }
    };
    let screen = null;
    const context = new AudioContext();
    const sound = context.createMediaStreamDestination();
    const tone = context.createOscillator();
    tone.connect(sound);
    tone.start();
    if (role === 'speaker') {
      const canvas = Object.assign(document.createElement('canvas'), { width: 1280, height: 720 });
      const g = canvas.getContext('2d');
      screen = canvas.captureStream(0).getVideoTracks()[0];
      let counter = 0;
      setInterval(() => {
        g.fillStyle = '#f4f4f4';
        g.fillRect(0, 0, 1280, 720);
        g.fillStyle = '#222';
        g.font = '22px monospace';
        const top = Math.floor(counter / 10);
        for (let i = 0; i < 20; i++) g.fillText(`${top + i}  the quick brown fox jumps over the lazy dog 0123456789 (${(top + i) * 7919})`, 30, 120 + i * 30);
        const block = (CODE_W * 2) / BLOCKS;
        encodeBits(counter++, true).forEach((bit, i) => { g.fillStyle = bit ? '#fff' : '#000'; g.fillRect(i * block, 0, block + 1, 80); });
        screen.requestFrame();
      }, 200);
    }
    const { join } = await import('/adapters/omnirtc.js');
    await join({ role, id, server: { ip, port: 7000 }, tracks: { audio: sound.stream.getAudioTracks()[0], screen }, watch, hearTrack: () => {} });
  }, { role, id, noAv1, ip });
  console.log(at(), id, 'joined');
  return { context, page, id };
}

/** Codec of the screen and frames so far, from whichever side this page is on. */
const state = (party) => party.page.evaluate(async (party) => {
  const out = [];
  for (const pc of window.pcs) {
    if (pc.connectionState === 'closed') continue;
    const stats = await pc.getStats();
    stats.forEach((r) => {
      if (r.type === 'candidate-pair' && r.nominated && r.availableOutgoingBitrate && party) out.push(`est=${Math.round(r.availableOutgoingBitrate / 1000)}k`);
      if (r.type === 'outbound-rtp' && r.kind === 'video' && r.framesEncoded) out.push(`${r.rid}:key=${r.keyFramesEncoded}:sent=${Math.round(r.bytesSent / 1000)}kB`);
      if ((r.type === 'inbound-rtp' || r.type === 'outbound-rtp') && r.kind === 'video') {
        const frames = r.framesDecoded ?? r.framesEncoded;
        if (frames) out.push(`${r.rid || r.mid}:${stats.get(r.codecId)?.mimeType.slice(6)}:${frames}:${r.frameWidth}x${r.frameHeight}${r.active === false ? ':off' : ''}`);
      }
    });
  }
  return out.join(' ');
}, party.id === 'speaker');

const speaker = await open('speaker', 'speaker');
await sleep(2000);
const a = await open('listener', 'a');
const parties = [speaker, a];
const events = {};
let b = null;
for (let second = 1; second <= Number(process.env.SECONDS_RUN || 90); second++) {
  await sleep(1000);
  if (second === 15) {
    events.bJoins = Date.now();
    b = await open('listener', 'b', true);
    parties.push(b);
  }
  if (second === 25) {
    events.restart = Date.now();
    // The speaker's network changes while its screen is in the fallback codec.
    await speaker.page.evaluate(() => window.pcs.at(-1) && window.dispatchEvent(new Event('online')));
  }
  if (second === 35) {
    events.bLeaves = Date.now();
    await b.context.close();
    parties.splice(parties.indexOf(b), 1);
  }
  if (second === 75) {
    events.aGivesUp = Date.now();
    // As a decoder that cannot keep up would, from the inside: the client's own flag and request.
    await a.page.evaluate(() => {
      window.MC.prototype.watchDecoding = function () {
        if (window.MC.cannotPlayAv1) return;
        window.MC.cannotPlayAv1 = true;
        this.send({ type: 'subscribe' });
      };
    });
  }
  if (second % 3 === 0 || (second >= 15 && second <= 20) || (second >= 75 && second <= 79)) {
    for (const p of parties) console.log(at(), p.id, await state(p));
  }
  if (second === 34) {
    const seen = await b.page.evaluate(() => window.seen);
    console.log('b first screen after', seen.length ? ((seen[0][0] - events.bJoins) / 1000).toFixed(2) : 'never', 's, pictures', seen.length);
  }
}
const seen = await a.page.evaluate(() => window.seen);
const gap = (from, to) => {
  const times = [from, ...seen.map((s) => s[0]).filter((t) => t > from && t < to), to];
  return (Math.max(...times.slice(1).map((t, i) => t - times[i])) / 1000).toFixed(2);
};
console.log('a longest gap: before b', gap(events.bJoins - 10_000, events.bJoins), 's; 8 s from b joining', gap(events.bJoins, events.bJoins + 8000), 's; 8 s from the restart', gap(events.restart, events.restart + 8000), 's; 45 s after b left (AV1 returns)', gap(events.bLeaves, events.bLeaves + 40_000), 's; after a gives up', gap(events.aGivesUp, events.aGivesUp + 12_000), 's; pictures', seen.length);
await browser.close();
server.kill();
process.exit(0);
