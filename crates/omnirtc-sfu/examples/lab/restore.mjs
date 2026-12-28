// A screen sharer whose uplink is small for a while and then larger: which qualities leave.
//   node restore.mjs [--then 0]   (bits per second after 35 s; 0 is no limit)
import { server, browser, join, stats, sleep, args } from './run.mjs';
const lab = await server({ client: args.client });
const a = await browser();
try {
  const pub = await join(a.context, { peer: 'a', source: 'screen', kind: 'slide', every: +(args.every ?? 4) });
  await lab.call('/shape?peer=a&dir=up&rate=500000');
  for (let t = 5; t <= 100; t += 5) {
    if (t === 35) await lab.call(`/shape?peer=a&dir=up&rate=${args.then || 0}`);
    await sleep(5000);
    const s = await stats(pub);
    const share = s.outbound.filter((r) => r.mid === '2').map((r) => `${r.rid}:${r.active ? 'on' : 'off'}/${r.framesEncoded}f`);
    console.log(t, t < 35 ? 500000 : +(args.then || 0), 'est', s.available, share.join(' '));
  }
} finally {
  await a.close();
  lab.stop();
}
