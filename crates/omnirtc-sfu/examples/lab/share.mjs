// A shared screen: what the browser sends per quality, how large its keyframes are, and how
// sharp what arrives is. The publisher's uplink can be limited.
//   node share.mjs [--kind slide,document,code] [--up 0,1000000,600000] [--down 0,200000]
//                 [--camera 1] [--every 4,0] [--client <dir of another client>] [--out <dir for crops>]
import fs from 'fs';
import { server, browser, join, stats, sleep, args } from './run.mjs';

const list = (name, otherwise) => String(args[name] ?? otherwise).split(',');
const lab = await server({ client: args.client });
const a = await browser(args.browser);
const b = await browser(args.browser);
const screen = (s) => s.inbound.find((r) => r.framesDecoded > 0 && r.frameWidth === 1280) || {};
const median = (v) => v.sort((x, y) => x - y)[v.length >> 1];
try {
  for (const kind of list('kind', 'slide,document,code')) {
    for (const up of list('up', 0).map(Number)) {
      for (const down of list('down', 0).map(Number)) {
        for (const every of list('every', '4,0').map(Number)) {
          await lab.call('/reset');
          await lab.call('/set?parity=0');
          const pub = await join(a.context, { peer: 'a', source: args.camera ? 'both' : 'screen', kind, every });
          await sleep(10_000); // the estimate's climb, before any limit
          await lab.call(`/shape?peer=a&dir=up&rate=${up}`);
          const sub = await join(b.context, { peer: 'b', watchFrames: true });
          await lab.call(`/shape?peer=b&dir=down&rate=${down}`);
          await sleep(+(args.warm || 10) * 1000);
          const trace = async () => (await stats(pub)).outbound.filter((r) => r.mid === '2').sort((x, y) => (x.rid < y.rid ? -1 : 1)).map((r) => `${r.framesEncoded || 0}${r.active === false ? 'x' : ''}`).join('/');
          const seenByClient = [await trace()];
          const before = await stats(pub);
          const seen = screen(await stats(sub));
          const seconds = +(args.seconds || 20);
          const estimates = [];
          for (let t = 0; t < seconds; t += 2) {
            await sleep(2000);
            estimates.push((await stats(pub)).available);
            seenByClient.push(await trace());
          }
          const after = await stats(pub);
          const now = screen(await stats(sub));
          const sharp = every ? null : await sub.evaluate((k) => window.lab.sharpness(k), kind).catch((e) => ({ error: String(e) }));
          for (let i = 0; i < 5; i++) {
            await pub.evaluate(() => window.lab.keyframe()).catch(() => {});
            await sleep(1500);
          }
          const frames = await pub.evaluate(() => window.lab.frames);
          const layers = after.outbound.filter((r) => r.mid === '2').map((r) => {
            const old = before.outbound.find((o) => o.ssrc === r.ssrc) || {};
            const mine = frames.filter((f) => f.ssrc === r.ssrc);
            const keys = mine.filter((f) => f.type === 'key').map((f) => f.bytes);
            const deltas = mine.filter((f) => f.type !== 'key').map((f) => f.bytes);
            return {
              rid: r.rid, active: r.active, size: `${r.frameWidth}x${r.frameHeight}`, mode: r.scalabilityMode,
              kbps: Math.round(((r.bytesSent - (old.bytesSent || 0)) * 8) / seconds / 1000),
              fps: +(((r.framesEncoded || 0) - (old.framesEncoded || 0)) / seconds).toFixed(1),
              target: Math.round((r.targetBitrate || 0) / 1000), limited: r.qualityLimitationReason,
              keys: keys.length, keyBytes: keys.length ? [Math.min(...keys), median(keys), Math.max(...keys)] : null,
              deltaMedian: deltas.length ? median(deltas) : null,
            };
          });
          if (sharp?.crop) {
            if (args.out) fs.writeFileSync(`${args.out}/${kind}-up${up}-down${down}.png`, Buffer.from(sharp.crop.split(',')[1], 'base64'));
            delete sharp.crop;
          }
          console.log(JSON.stringify({
            kind, up, down, every, available: estimates.join(' '), layers,
            trace: seenByClient.join(' '), decided: await pub.evaluate(() => window.lab.log.filter(([name]) => name === 'share').map(([, data]) => data.light)),
            viewer: {
              fps: +(((now.framesDecoded || 0) - (seen.framesDecoded || 0)) / seconds).toFixed(1), size: `${now.frameWidth}x${now.frameHeight}`,
              kbps: Math.round(((now.bytesReceived - seen.bytesReceived) * 8) / seconds / 1000), freezes: now.freezeCount - seen.freezeCount, sharp,
            },
            errors: [...after.errors, ...pub.errors.filter((e) => !e.includes('404'))],
          }));
          await pub.close();
          await sub.close();
        }
      }
    }
  }
} finally {
  await a.close();
  await b.close();
  lab.stop();
}
