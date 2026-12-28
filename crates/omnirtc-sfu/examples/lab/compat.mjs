// Each browser as sender and as viewer, with Chrome on the other end: what is negotiated, what
// setParameters refuses, which layers leave, and whether the picture decodes.
//   node compat.mjs --browser firefox [--parity 1] [--loss 0.1]
import { server, browser, join, stats, sleep, args } from './run.mjs';

const lab = await server({ client: args.client });
const chrome = await browser('chrome');
const other = await browser(args.browser || 'firefox');
const port = +(process.env.LAB_PORT || 9610);
try {
  for (const [from, to, source] of [['other', 'chrome', 'camera'], ['chrome', 'other', 'camera'], ['other', 'chrome', 'screen']]) {
    const context = { chrome: chrome.context, other: other.context };
    await lab.call('/reset');
    await lab.call(`/set?parity=${args.parity || 1}`);
    try {
      const pub = await join(context[from], { peer: 'a', source, kind: 'slide' });
      const sub = await join(context[to], { peer: 'b' });
      await sleep(6000);
      await lab.call(`/shape?peer=b&dir=down&loss=${args.loss || 0.1}&seed=1`);
      await sleep(12_000);
      const sent = await stats(pub);
      const got = await stats(sub);
      const video = got.inbound.find((r) => r.framesDecoded > 0) || got.inbound[0] || {};
      const answer = await sub.evaluate(() => window.lab.answer || '');
      const parameters = await pub.evaluate((s) => window.lab.connection[s === 'screen' ? 'shareTx' : 'videoTx'].sender.getParameters(), source);
      console.log(JSON.stringify({
        from, to, source,
        sent: sent.outbound.filter((r) => r.framesEncoded).map((r) => `${r.rid || '-'} ${r.frameWidth}x${r.frameHeight} ${r.framesEncoded}f ${Math.round(r.bytesSent / 1000)}kB ${r.scalabilityMode || ''}`),
        encodings: parameters.encodings, preference: parameters.degradationPreference,
        negotiatedParity: /a=rtpmap:118 ulpfec/.test(answer),
        decoded: video.framesDecoded, size: video.frameWidth, freezes: video.freezeCount, nacks: video.nackCount, plis: video.pliCount,
        checks: Object.values(got.checks).filter((c) => c.checked).map((c) => ({ checked: c.checked, bad: c.bad, worst: +c.worst.toFixed(1) })),
        errors: [...sent.errors, ...got.errors, ...pub.errors, ...sub.errors].filter((e) => !e.includes('404')),
      }));
      await pub.close();
      await sub.close();
    } catch (error) {
      console.log(JSON.stringify({ from, to, source, failed: String(error).slice(0, 600) }));
      for (const c of Object.values(context)) for (const p of c.pages()) if (p.url().includes(`${port}`)) await p.close();
    }
  }
} finally {
  await chrome.close();
  await other.close();
  lab.stop();
}
