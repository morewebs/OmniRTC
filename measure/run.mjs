import { readFileSync, writeFileSync, appendFileSync, mkdirSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
const require = createRequire(process.env.DEPS + '/x.js');
const puppeteer = require('puppeteer-core');
createServer((q, r) => {
  const files = { '/': '<script type="module" src="/page.js"></script>', '/page.js': readFileSync('measure/page.js'), '/lib/signal.mjs': readFileSync('measure/signal.mjs') };
  r.writeHead(files[q.url] ? 200 : 404, { 'content-type': q.url === '/' ? 'text/html' : 'text/javascript' });
  r.end(files[q.url]);
}).listen(8011);
const browser = await puppeteer.launch({ executablePath: '/usr/bin/google-chrome', headless: true, args: ['--no-sandbox', '--mute-audio', '--autoplay-policy=no-user-gesture-required', '--disable-features=WebRtcHideLocalIpsWithMdns', '--disable-background-timer-throttling', '--disable-renderer-backgrounding'] });
const page = await browser.newPage();
page.on('pageerror', (e) => console.log('pageerror', e.message));
await page.goto('http://localhost:8011/');
await page.waitForFunction('window.ready');
console.log(await browser.version());
const L = { rid: 'l', scaleResolutionDownBy: 1, maxBitrate: 100_000, maxFramerate: 3, scalabilityMode: 'L1T1', active: true };
const H = { rid: 'h', scaleResolutionDownBy: 1, maxBitrate: 1_200_000, maxFramerate: 15, scalabilityMode: 'L1T3', active: true };
const av1 = (kbps, mode = 'L1T1') => ['av1', [{ scaleResolutionDownBy: 1, maxBitrate: kbps * 1000, maxFramerate: 15, scalabilityMode: mode, active: true }]];
const CONFIGS = { 'av1-100': av1(100), 'av1-150': av1(150) };
// One machine for each page at each size.
mkdirSync('out', { recursive: true });
for (const [kind, width] of [['text', 1280], ['slide', 1280]]) for (let n = 0; n < 4; n++) {
  for (const [name, [codec, encodings]] of Object.entries(CONFIGS)) {
    try {
      const r = await page.evaluate((c) => window.run(c), { codec, hint: 'text', encodings, page: kind, width });
      console.log('GAP', kind, name, 'key', Math.round(r.keyGapMs), 'other', Math.round(r.otherGapMs), 'settled', r.settledPsnr?.toFixed(1), 'kbps', Math.round(r.out[0].kbps));
      appendFileSync('out/measure.jsonl', JSON.stringify({ kind, width, name, n, ...r }) + '\n');
    } catch (e) {
      console.log(name, 'FAILED', e.message);
    }
  }
  console.log(kind, 'round', n, 'done');
}
await browser.close();
process.exit(0);
