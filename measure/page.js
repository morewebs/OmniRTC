import { BLOCKS, CODE_W, decodeBits, encodeBits } from '/lib/signal.mjs';

const SCREEN_FPS = 5;
let W = 1280, H = 720, PAGE = 'text';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
/** How many frames one picture of the page stays. */
const lasting = () => (PAGE === 'text' ? 2 : 5) * SCREEN_FPS;
const photos = new Map();
function photo(n) {
  if (!photos.has(n)) {
    const c = new OffscreenCanvas(480, 360), g = c.getContext('2d');
    let seed = 11 + n * 97;
    const rnd = () => (seed = (seed * 48271) % 2147483647) / 2147483647;
    const sky = g.createLinearGradient(0, 0, 480, 360);
    sky.addColorStop(0, `hsl(${rnd() * 360},60%,70%)`);
    sky.addColorStop(1, `hsl(${rnd() * 360},50%,30%)`);
    g.fillStyle = sky;
    g.fillRect(0, 0, 480, 360);
    for (let i = 0; i < 220; i++) {
      g.fillStyle = `hsla(${rnd() * 360},50%,${20 + rnd() * 60}%,0.5)`;
      g.beginPath();
      g.ellipse(rnd() * 480, rnd() * 360, 4 + rnd() * 50, 4 + rnd() * 30, rnd() * 3, 0, 7);
      g.fill();
    }
    for (let y = 0; y < 360; y += 3) for (let x = 0; x < 480; x += 3) { const v = rnd(); g.fillStyle = v > 0.5 ? 'rgba(255,255,255,0.08)' : 'rgba(0,0,0,0.08)'; g.fillRect(x, y, 3, 3); }
    photos.set(n, c);
  }
  return photos.get(n);
}
function drawPage(g, counter) {
  const k = W / 1280;
  g.save();
  g.scale(k, k);
  g.fillStyle = '#f4f4f4';
  g.fillRect(0, 0, 1280, 720);
  g.fillStyle = '#222';
  const top = Math.floor(counter / lasting());
  if (PAGE === 'text') {
    g.font = '22px monospace';
    for (let i = 0; i < 20; i++) g.fillText(`${top + i}  the quick brown fox jumps over the lazy dog 0123456789 (${(top + i) * 7919})`, 30, 120 + i * 30);
  } else {
    g.font = 'bold 48px sans-serif';
    g.fillText(`Quarterly review, part ${top + 1}`, 60, 170);
    g.font = '28px sans-serif';
    for (let i = 0; i < 6; i++) g.fillText(`- point ${top * 6 + i}: figures for region ${(top * 31 + i * 7) % 89}`, 60, 250 + i * 60);
    g.drawImage(photo(top % 8), 740, 240);
  }
  const block = (CODE_W * 2) / BLOCKS;
  encodeBits(counter, true).forEach((bit, i) => { g.fillStyle = bit ? '#fff' : '#000'; g.fillRect(i * block, 0, block + 1, 80); });
  g.restore();
}

const canvasOf = () => Object.assign(document.createElement('canvas'), { width: W, height: H });
const median = (a) => (a.length ? [...a].sort((x, y) => x - y)[Math.floor(a.length / 2)] : null);

window.run = async ({ codec, hint, encodings, seconds = 25, width = 1280, page = 'text' }) => {
  W = width;
  H = (width * 9) / 16;
  PAGE = page;
  const canvas = canvasOf();
  const g = canvas.getContext('2d');
  const track = canvas.captureStream(0).getVideoTracks()[0];
  track.contentHint = hint;
  const simulcast = encodings.length > 1;
  const a = new RTCPeerConnection({ encodedInsertableStreams: true });
  const b = new RTCPeerConnection({ encodedInsertableStreams: true });
  a.onicecandidate = (e) => e.candidate && b.addIceCandidate(e.candidate);
  b.onicecandidate = (e) => e.candidate && a.addIceCandidate(e.candidate);
  const transceiver = a.addTransceiver(track, { direction: 'sendonly', sendEncodings: encodings });
  const all = RTCRtpSender.getCapabilities('video').codecs;
  const want = all.filter((c) => c.mimeType.toLowerCase() === `video/${codec}` && (codec !== 'vp9' || /profile-id=0/.test(c.sdpFmtpLine || 'profile-id=0')));
  transceiver.setCodecPreferences([...want, ...all.filter((c) => /rtx/i.test(c.mimeType))]);
  const video = Object.assign(document.createElement('video'), { muted: true, autoplay: true, playsInline: true });
  document.body.append(video);
  const received = new Map(); // rtp timestamp -> {bytes, type, at}
  const sent = [];
  const pipe = ({ readable, writable }, see) => readable.pipeThrough(new TransformStream({ transform(frame, c) { see(frame); c.enqueue(frame); } })).pipeTo(writable).catch(() => {});
  b.ontrack = ({ track: t, receiver }) => {
    pipe(receiver.createEncodedStreams(), (f) => received.set(f.getMetadata().rtpTimestamp ?? f.timestamp, { bytes: f.data.byteLength, type: f.type, at: performance.now() }));
    video.srcObject = new MediaStream([t]);
    video.play().catch(() => {});
  };
  pipe(transceiver.sender.createEncodedStreams(), (f) => {
    const m = f.getMetadata();
    sent.push({ ssrc: m.synchronizationSource, spatial: m.spatialIndex, tid: m.temporalIndex, bytes: f.data.byteLength, type: f.type, width: m.width });
  });
  await a.setLocalDescription();
  await b.setRemoteDescription(a.localDescription);
  await b.setLocalDescription();
  let answer = b.localDescription.sdp;
  if (simulcast) {
    // A browser does not take simulcast: say so for it. Only the sender's counters are read then.
    const rids = encodings.map((e) => e.rid);
    answer = `${answer.trimEnd()}\r\n${rids.map((r) => `a=rid:${r} recv\r\n`).join('')}a=simulcast:recv ${rids.join(';')}\r\n`;
  }
  await a.setRemoteDescription({ type: 'answer', sdp: answer });
  const p = transceiver.sender.getParameters();
  p.degradationPreference = 'maintain-resolution';
  p.encodings.forEach((e, i) => { const { rid, ...rest } = encodings[i]; Object.assign(e, rest); });
  p.encodings[0].priority = 'medium';
  await transceiver.sender.setParameters(p);

  // Quality: each shown picture against the page as drawn for the counter it carries.
  const shown = [];
  const seen = canvasOf().getContext('2d', { willReadFrequently: true });
  const ref = canvasOf().getContext('2d', { willReadFrequently: true });
  const psnr = (counter) => {
    drawPage(ref, counter);
    const y0 = (100 * W) / 1280;
    const x = seen.getImageData(0, y0, W, H - y0).data;
    const y = ref.getImageData(0, y0, W, H - y0).data;
    let sum = 0;
    for (let i = 1; i < x.length; i += 4) sum += (x[i] - y[i]) ** 2;
    const mse = sum / (x.length / 4);
    return mse ? 10 * Math.log10((255 * 255) / mse) : 99;
  };
  const onFrame = (_, meta) => {
    seen.drawImage(video, 0, 0, W, H);
    const k = W / 1280;
    const data = seen.getImageData(0, 40 * k, CODE_W * 2 * k, 1).data;
    const block = (CODE_W * 2 * k) / BLOCKS;
    const code = decodeBits(Array.from({ length: BLOCKS }, (_, i) => (data[Math.floor((i + 0.5) * block) * 4 + 1] > 127 ? 1 : 0)));
    if (code) shown.push({ counter: code.counter, ts: meta.rtpTimestamp, w: meta.width, psnr: psnr(code.counter), at: performance.now() });
    video.requestVideoFrameCallback(onFrame);
  };
  if (!simulcast) video.requestVideoFrameCallback(onFrame);

  const start = performance.now();
  let counter = 0;
  const forced = [seconds * 0.45, seconds * 0.75];
  while (performance.now() - start < seconds * 1000) {
    if (counter * (1000 / SCREEN_FPS) <= performance.now() - start) {
      drawPage(g, counter++);
      track.requestFrame();
    }
    if (forced.length && performance.now() - start > forced[0] * 1000) {
      forced.shift();
      const q = transceiver.sender.getParameters();
      await transceiver.sender.setParameters(q, { encodingOptions: q.encodings.map(() => ({ keyFrame: true })) }).catch(() => {});
    }
    await sleep(20);
  }
  const stats = await transceiver.sender.getStats();
  let decodeMs = null;
  (await b.getStats()).forEach((x) => { if (x.type === 'inbound-rtp' && x.framesDecoded) decodeMs = (1000 * x.totalDecodeTime) / x.framesDecoded; });
  const dd = /dependency-descriptor/.test(a.localDescription.sdp) && /dependency-descriptor/.test(a.remoteDescription.sdp);
  const out = [];
  stats.forEach((r) => {
    if (r.type !== 'outbound-rtp') return;
    out.push({
      rid: r.rid || '-', frames: r.framesEncoded, keys: r.keyFramesEncoded, qp: r.qpSum / r.framesEncoded, encodeMs: (1000 * r.totalEncodeTime) / r.framesEncoded,
      fps: r.framesEncoded / seconds, kbps: (r.bytesSent * 8) / seconds / 1000, width: r.frameWidth, height: r.frameHeight, mode: r.scalabilityMode, impl: r.encoderImplementation, ssrc: r.ssrc,
      codec: stats.get(r.codecId)?.mimeType,
    });
  });
  for (const o of out) {
    const mine = sent.filter((f) => f.ssrc === o.ssrc);
    o.keyBytes = median(mine.filter((f) => f.type === 'key').map((f) => f.bytes));
    o.deltaBytes = median(mine.filter((f) => f.type !== 'key').map((f) => f.bytes));
    delete o.ssrc;
  }
  let result = { out, sentFrames: sent.length };
  if (!simulcast) {
    // After the first five seconds, so the start of the rate control is not counted.
    const rows = shown.map((s, i) => ({ ...s, ...received.get(s.ts), scrolled: i > 0 && Math.floor(s.counter / lasting()) !== Math.floor(shown[i - 1].counter / lasting()), gap: shown[i + 1] ? shown[i + 1].at - s.at : null }));
    const steady = rows.filter((r) => r.at - start > 5000);
    const scroll = steady.filter((r) => r.scrolled && r.type === 'delta');
    const still = steady.filter((r) => !r.scrolled && r.type === 'delta');
    const settled = steady.filter((r) => steady[steady.indexOf(r) + 1]?.scrolled);
    const keys = rows.filter((r) => r.type === 'key');
    result = {
      ...result, matched: rows.filter((r) => r.bytes).length, shown: rows.length, temporal: [...new Set(sent.map((f) => f.tid))],
      firstKey: keys[0]?.bytes, keyBytes: median(keys.map((r) => r.bytes)), keys: keys.map((r) => r.bytes), keyPsnr: median(keys.map((r) => r.psnr)),
      scrollBytes: median(scroll.map((r) => r.bytes)), scrollAll: scroll.map((r) => r.bytes), scrollPsnr: median(scroll.map((r) => r.psnr)),
      stillBytes: median(still.map((r) => r.bytes)), settledPsnr: median(settled.map((r) => r.psnr)),
      keyGapMs: Math.max(0, ...steady.filter((r) => keys.some((k) => r.at >= k.at - 1 && r.at - k.at < 4000)).map((r) => r.gap || 0)), otherGapMs: Math.max(0, ...steady.filter((r) => !keys.some((k) => r.at >= k.at - 1500 && r.at - k.at < 4000)).map((r) => r.gap || 0)), gapAfterScrollMs: median(scroll.map((r) => r.gap).filter(Boolean)), maxGapMs: Math.max(...steady.map((r) => r.gap || 0)),
    };
  }
  Object.assign(result, { decodeMs, dd, av1fmtp: a.remoteDescription.sdp.split('\n').filter((l) => /AV1|profile=|level-idx/i.test(l)).map((l) => l.trim()).slice(0, 6) });
  a.close();
  b.close();
  video.remove();
  return result;
};
window.ready = true;
