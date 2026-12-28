// Camera layers switched by a downlink that loses and recovers: does the picture keep coming?
//   node layers.mjs [--loss 0.25] [--seed 1] [--parity 0]
import { server, browser, join, stats, sleep, args } from './run.mjs';

const lab = await server({ client: args.client });
const a = await browser(args.browser);
const b = await browser(args.browser);
const loss = +(args.loss || 0.25);
try {
  await lab.call(`/set?parity=${args.parity || 0}&pin=1`);
  const pub = await join(a.context, { peer: 'a', source: 'camera' });
  const sub = await join(b.context, { peer: 'b' });
  await sleep(8000);
  let last = {};
  for (const [name, level, seconds] of [['clean', 0, 6], ['lossy', loss, 12], ['clean', 0, 14], ['lossy', loss, 12], ['clean', 0, 14]]) {
    await lab.call(`/shape?peer=b&dir=down&loss=${level}&seed=${args.seed || 1}`);
    const widths = [];
    const from = (await stats(sub)).inbound.find((r) => r.framesDecoded > 0);
    let stalled = 0;
    for (let t = 0; t < seconds; t++) {
      await sleep(1000);
      const now = (await stats(sub)).inbound.find((r) => r.framesDecoded > 0);
      widths.push(now.frameWidth);
      if (now.framesDecoded === last.framesDecoded) stalled++;
      last = now;
    }
    const check = Object.values((await stats(sub)).checks).find((c) => c.checked);
    console.log(JSON.stringify({
      name, loss: level, widths: widths.join(' '), decoded: last.framesDecoded - from.framesDecoded, stalledSeconds: stalled,
      freezes: last.freezeCount - from.freezeCount, keyframes: last.keyFramesDecoded - from.keyFramesDecoded,
      bad: check.bad, unreadable: check.unreadable, worst: +check.worst.toFixed(1),
    }));
  }
  console.log([...pub.errors, ...sub.errors].filter((e) => !e.includes('404')));
} finally {
  await a.close();
  await b.close();
  lab.stop();
}
