// Parity on the downlink of one viewer of a camera, under loss, with and without resends.
//   node fec.mjs [--loss 0.05,0.1] [--parity 0,1] [--nack 0,1] [--seeds 1,2] [--seconds 30] [--delay 75]
// --delay: milliseconds added each way between the server and the viewer.
import { server, browser, join, stats, sleep, args } from './run.mjs';

const list = (name, otherwise) => String(args[name] ?? otherwise).split(',').map(Number);
const seconds = +(args.seconds || 30);
const lab = await server({ client: args.client });
const a = await browser(args.browser);
const b = await browser(args.browser);
const video = (s) => s.inbound.find((r) => r.framesDecoded > 0) || {};
const relayed = async () => (await lab.call('/counts?peer=b')).split('\n').filter(Boolean)
  .map((l) => l.split(' ').map(Number)).filter((l) => l[0] === 1);
const sum = (rows, pts, at) => rows.filter((r) => pts.includes(r[2])).reduce((t, r) => t + r[at], 0);
try {
  for (const loss of list('loss', '0.05,0.1,0.2')) {
    for (const nack of list('nack', '1,0')) {
      for (const parity of list('parity', '0,1')) {
        for (const seed of list('seeds', '1,2')) {
          await lab.call('/reset');
          await lab.call(`/set?parity=${parity}&nack=${nack}&pin=1`);
          const pub = await join(a.context, { peer: 'a', source: 'camera' });
          const sub = await join(b.context, { peer: 'b' });
          await sleep(6000);
          await lab.call(`/shape?peer=b&dir=down&loss=${loss}&seed=${seed}&delay=${args.delay || 0}`);
          await lab.call(`/shape?peer=b&dir=up&delay=${args.delay || 0}`);
          await sleep(3000);
          const before = await stats(sub);
          const sentBefore = await relayed();
          await sleep(seconds * 1000);
          const after = await stats(sub);
          const sent = await relayed();
          const delta = (key) => (video(after)[key] || 0) - (video(before)[key] || 0);
          const check = Object.values(after.checks).find((c) => c.checked) || {};
          const earlier = Object.values(before.checks).find((c) => c.checked) || {};
          const answer = await sub.evaluate(() => window.lab.answer || '');
          console.log(JSON.stringify({
            loss, nack, parity, seed, sentKB: Math.round((await stats(pub)).outbound.reduce((t, r) => t + r.bytesSent, 0) / 1000),
            negotiated: /a=rtpmap:118 ulpfec/.test(answer),
            decoded: delta('framesDecoded'), freezes: delta('freezeCount'), frozenS: +delta('totalFreezesDuration').toFixed(2),
            nacks: delta('nackCount'), plis: delta('pliCount'), keyframes: delta('keyFramesDecoded'),
            fecReceived: delta('fecPacketsReceived'), fecDiscarded: delta('fecPacketsDiscarded'), resent: delta('retransmittedPacketsReceived'),
            lost: delta('packetsLost'), received: delta('packetsReceived'),
            red: sum(sent, [116], 3) - sum(sentBefore, [116], 3), plain: sum(sent, [96], 3) - sum(sentBefore, [96], 3),
            rtx: sum(sent, [97, 117], 3) - sum(sentBefore, [97, 117], 3), kB: Math.round((sum(sent, [96, 97, 116, 117], 4) - sum(sentBefore, [96, 97, 116, 117], 4)) / 1000),
            bad: check.bad - earlier.bad, unreadable: check.unreadable - earlier.unreadable, worst: +(check.worst || 0).toFixed(1),
            width: video(after).frameWidth, errors: [...after.errors, ...sub.errors.filter((e) => !e.includes('404'))],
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
