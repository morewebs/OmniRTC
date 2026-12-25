import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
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
const layers = process.env.LAYERS ? JSON.parse(process.env.LAYERS) : { l: [L], h: [H], sim: [L, H] };
const rows = [];
for (const codec of (process.env.CODECS || 'vp8,vp9,av1').split(','))
  for (const hint of (process.env.HINTS || 'detail,text').split(','))
    for (const [name, encodings] of Object.entries({ ...layers, ...(hint === 'text' && codec !== 'av1' && !process.env.LAYERS ? { l5: [{ ...L, maxFramerate: 5 }], l60: [{ ...L, maxBitrate: 60_000, maxFramerate: 5 }] } : {}) })) {
      if (name === 'sim' && hint === 'detail') continue;
      try {
        const r = await page.evaluate((c) => window.run(c), { codec, hint, encodings });
        rows.push({ codec, hint, name, ...r });
        console.log(JSON.stringify({ codec, hint, name, ...r }));
      } catch (e) {
        console.log(codec, hint, name, 'FAILED', e.message);
      }
    }
mkdirSync('out', { recursive: true });
writeFileSync('out/measure.json', JSON.stringify(rows));
await browser.close();
process.exit(0);
