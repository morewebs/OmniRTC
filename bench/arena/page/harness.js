// The part of the page that is the same for every contestant: the sent sound and pictures, and
// the measuring of what arrives. A contestant's adapter only joins a call and hands over tracks.
import { CAMERA_FPS, SCREEN_FPS, SHOWN, cameraPainter, screenLines, screenPainter } from '/lib/pictures.mjs';
import { luma, psnr, ssim } from '/lib/quality.mjs';
import { BANDS, BLOCKS, CODE_W, decodeBits, synthesize } from '/lib/signal.mjs';

const wall = () => performance.timeOrigin + performance.now();

// Every connection the contestant's library makes, so the browser's own counters can be read.
const connections = [];
const Native = window.RTCPeerConnection;
window.RTCPeerConnection = class extends Native {
  constructor(...args) {
    super(...args);
    connections.push(this);
  }
};

function pictureTrack(width, height, fps, paint, hint) {
  const canvas = Object.assign(document.createElement('canvas'), { width, height });
  const g = canvas.getContext('2d');
  const track = canvas.captureStream(0).getVideoTracks()[0];
  if (hint) track.contentHint = hint;
  let counter = 0;
  const draw = () => {
    paint(g, counter++);
    track.requestFrame();
  };
  return { track, draw, fps };
}

/** `speech`: recorded speech instead of the tone. `band`: which talker's tones. */
async function sources({ speech = false, band = 0, pictures: withPictures = true } = {}) {
  const context = new AudioContext({ sampleRate: 48000 });
  const out = context.createMediaStreamDestination();
  const player = context.createBufferSource();
  if (speech) {
    player.buffer = await context.decodeAudioData(await (await fetch('/vendor/speech.wav')).arrayBuffer());
    player.loop = true;
  } else {
    const pcm = synthesize(48000, 150, band + 1, band);
    player.buffer = context.createBuffer(1, pcm.length, 48000);
    player.buffer.copyToChannel(pcm, 0);
  }
  player.connect(out);
  await context.resume();
  const startAt = context.currentTime + 0.1;
  player.start(startAt);
  const audioAt = wall() + (startAt - context.currentTime) * 1000;
  const pictures = withPictures
    ? [pictureTrack(640, 360, CAMERA_FPS, cameraPainter()), pictureTrack(1280, 720, SCREEN_FPS, screenPainter(), 'detail')]
    : [];
  const videoAt = wall();
  for (const picture of pictures) {
    // Paced on the clock, so a late timer does not slow the counter down.
    let drawn = 0;
    setInterval(() => {
      if (drawn * (1000 / picture.fps) <= wall() - videoAt) {
        picture.draw();
        drawn++;
      }
    }, 1000 / picture.fps / 4);
  }
  return {
    tracks: { audio: out.stream.getAudioTracks()[0], video: pictures[0]?.track, screen: pictures[1]?.track },
    sent: { audioAt, videoAt, cameraFps: CAMERA_FPS, screenFps: SCREEN_FPS },
  };
}

// ---- what arrives ----
const detections = Array.from({ length: BANDS }, () => []);
const frames = { camera: [], screen: [] };
let undecodable = 0;
let options = { measure: true };
const recorded = { blocks: [], startAt: null, rate: 48000 };

async function detectorOn(context) {
  await context.audioWorklet.addModule('/lib/detector.worklet.js');
  const node = new AudioWorkletNode(context, 'arena-detector', {
    numberOfOutputs: 0,
    channelCount: 1,
    channelCountMode: 'explicit',
    processorOptions: { bands: options.bands, record: options.record },
  });
  node.port.onmessage = ({ data }) => {
    const offset = wall() - context.currentTime * 1000;
    if (data.pcm) {
      recorded.startAt ??= offset + data.at * 1000;
      recorded.rate = context.sampleRate;
      recorded.blocks.push(...data.pcm);
      return;
    }
    for (const [at, ...symbols] of data) {
      const time = Math.round((offset + at * 1000) * 10) / 10;
      symbols.forEach((symbol, band) => detections[band].push([time, symbol]));
    }
  };
  await context.resume();
  return node;
}

const PRELOAD = ['/lib/signal.mjs', '/lib/detector.worklet.js', ...['index', 'engine', 'worker', 'worklet', 'adapt', 'fec', 'jitter', 'opus', 'pcm', 'failover', 'red', 'red-worker'].map((f) => `/client/voice/${f}.js`)];
let ownAudio = null;
/** The one detector, in `shared` if the contestant plays through a context of its own. */
function detector(shared) {
  ownAudio ||= (async () => {
    const context = shared || new AudioContext({ sampleRate: 48000 });
    return { context, node: await detectorOn(context) };
  })();
  return ownAudio;
}
let heardTracks = 0;
/** Feed a received audio track into the detector (in `context`, if the contestant plays in its own). */
async function hearTrack(track, shared) {
  heardTracks++;
  // Chrome only decodes a remote track that something plays.
  const element = Object.assign(new Audio(), { srcObject: new MediaStream([track]), muted: true });
  element.play().catch(() => {});
  if (!options.measure) return;
  const { context, node } = await detector(shared);
  context.createMediaStreamSource(new MediaStream([track])).connect(node);
}

/** A contestant with its own playout graph: its output goes to the detector as well. */
function hearNode(context, output) {
  if (options.measure) detector(context).then(({ node }) => output.connect(node));
}

/** The newest decoded frame of each kind: what is on the display now. */
const shown = { camera: null, screen: null };
const samples = [];
let taken = 0;
setInterval(() => {
  if (!options.measure || !frames.camera.length) return;
  taken++;
  for (const kind of ['camera', 'screen']) {
    const newest = shown[kind];
    if (!newest) continue;
    const sample = { at: wall(), kind, counter: newest.counter };
    samples.push(sample);
    createImageBitmap(newest.frame).then((bitmap) => { sample.bitmap = bitmap; }).catch(() => {});
  }
}, 1000);

const watched = new Set();
async function watch(track, element) {
  if (watched.has(track)) return;
  watched.add(track);
  const video = element || Object.assign(document.createElement('video'), { muted: true, autoplay: true, playsInline: true });
  if (!element) video.srcObject = new MediaStream([track]);
  if (!video.isConnected) document.body.append(video);
  video.play().catch(() => {});
  if (!options.measure) return;
  const canvas = new OffscreenCanvas(640, 40);
  const g = canvas.getContext('2d', { willReadFrequently: true });
  const reader = new MediaStreamTrackProcessor({ track }).readable.getReader();
  for (;;) {
    const { value: frame, done } = await reader.read();
    if (done) return;
    const at = wall();
    const { displayWidth: w, displayHeight: h } = frame;
    g.drawImage(frame, 0, 0, w, (h * 40) / 360, 0, 0, 640, 40);
    const data = g.getImageData(0, 20, 640, 1).data;
    const block = ((CODE_W / 640) * 640) / BLOCKS;
    const bits = Array.from({ length: BLOCKS }, (_, i) => (data[Math.floor((i + 0.5) * block) * 4 + 1] > 127 ? 1 : 0));
    const code = decodeBits(bits);
    if (code) {
      const kind = code.screen ? 'screen' : 'camera';
      frames[kind].push([Math.round(at), code.counter, w, h]);
      if (!shown[kind] || code.counter > shown[kind].counter) {
        shown[kind]?.frame.close();
        shown[kind] = { counter: code.counter, frame: frame.clone() };
      }
    } else undecodable++;
    frame.close();
  }
}

// ---- how good what arrived looks ----
const painters = {};
/** The sent frame `counter` at display size, as luma. */
function sourceFrame(kind, counter) {
  const { width, height } = SHOWN[kind];
  const canvas = new OffscreenCanvas(width, height);
  const g = canvas.getContext('2d', { willReadFrequently: true });
  painters[kind] ||= kind === 'camera' ? cameraPainter() : screenPainter();
  painters[kind](g, counter);
  return { canvas, luma: luma(g.getImageData(0, 0, width, height).data) };
}
/** A received picture, stretched to display size as a video element stretches it. */
function atDisplaySize(kind, image) {
  const { width, height } = SHOWN[kind];
  const canvas = new OffscreenCanvas(width, height);
  const g = canvas.getContext('2d', { willReadFrequently: true });
  g.drawImage(image, 0, 0, width, height);
  return { canvas, luma: luma(g.getImageData(0, 0, width, height).data) };
}
/** The text part of a screen picture as a PNG, for the OCR reader (the code strip is cut off). */
async function textPng(canvas) {
  const cut = new OffscreenCanvas(1280, 720 - 90);
  cut.getContext('2d').drawImage(canvas, 0, -90);
  const bytes = new Uint8Array(await (await cut.convertToBlob({ type: 'image/png' })).arrayBuffer());
  let binary = '';
  for (const b of bytes) binary += String.fromCharCode(b);
  return btoa(binary);
}
const median = (v) => (v.length ? [...v].sort((a, b) => a - b)[v.length >> 1] : null);

/** Sharpness of what was on the display, sampled every second of the window. */
async function quality(from, to) {
  const out = {};
  const texts = [];
  for (const kind of ['camera', 'screen']) {
    const { width, height, code } = SHOWN[kind];
    const inside = samples.filter((s) => s.kind === kind && s.bitmap && s.at >= from && s.at < to);
    const s = [];
    const p = [];
    for (const [i, sample] of inside.entries()) {
      const source = sourceFrame(kind, sample.counter);
      const got = atDisplaySize(kind, sample.bitmap);
      s.push(ssim(source.luma, got.luma, width, height, code));
      p.push(psnr(source.luma, got.luma, width, height, code));
      // About six screens of each call are read.
      if (kind === 'screen' && i % Math.max(1, Math.floor(inside.length / 6)) === 0 && texts.length < 6) {
        texts.push({ sent: screenLines(sample.counter), png: await textPng(got.canvas) });
      }
    }
    out[kind] = { ssim: median(s), psnr: median(p), samples: inside.length };
  }
  return { ...out, texts };
}

/** The picture measures on known input: the source itself, and the source sent at quarter size. */
async function selfCheck() {
  const out = {};
  for (const kind of ['camera', 'screen']) {
    const { width, height, code } = SHOWN[kind];
    const source = sourceFrame(kind, 120);
    const check = async (w, h) => {
      const small = await createImageBitmap(source.canvas, { resizeWidth: w, resizeHeight: h, resizeQuality: 'high' });
      const got = atDisplaySize(kind, small);
      return {
        ssim: ssim(source.luma, got.luma, width, height, code),
        psnr: psnr(source.luma, got.luma, width, height, code),
        text: kind === 'screen' ? { sent: screenLines(120), png: await textPng(got.canvas) } : null,
      };
    };
    out[kind] = { same: await check(width, height), half: await check(width / 2, height / 2), quarter: await check(width / 4, height / 4), sixth: await check(width / 6, height / 6) };
  }
  return out;
}

async function counters() {
  const sum = { inBytes: 0, inRepair: 0, outBytes: 0, outRepair: 0, concealed: 0, samples: 0, pair: null, codecs: [], rtp: {} };
  for (const pc of connections) {
    if (pc.connectionState === 'closed') continue;
    const stats = await pc.getStats();
    stats.forEach((r) => {
      if (r.type === 'inbound-rtp') {
        const k = (sum.rtp[r.kind] ||= { packets: 0, lost: 0, bytes: 0, decoded: 0, nack: 0 });
        k.packets += r.packetsReceived || 0;
        k.lost += r.packetsLost || 0;
        k.bytes += r.bytesReceived || 0;
        k.decoded += r.kind === 'audio' ? r.totalSamplesReceived || 0 : r.framesDecoded || 0;
        k.nack += r.nackCount || 0;
        sum.inBytes += r.bytesReceived || 0;
        sum.inRepair += (r.retransmittedBytesReceived || 0) + (r.fecBytesReceived || 0);
        if (r.kind === 'audio') {
          sum.concealed += (r.concealedSamples || 0) - (r.silentConcealedSamples || 0);
          sum.samples += r.totalSamplesReceived || 0;
        }
      }
      if (r.type === 'outbound-rtp') {
        sum.outBytes += r.bytesSent || 0;
        sum.outRepair += r.retransmittedBytesSent || 0;
      }
      if (r.type === 'codec') sum.codecs.push(r.mimeType);
      if (r.type === 'transport' && r.selectedCandidatePairId) {
        const pair = stats.get(r.selectedCandidatePairId);
        const remote = pair && stats.get(pair.remoteCandidateId);
        if (remote) sum.pair = `${remote.protocol} ${remote.address}:${remote.port}`;
      }
    });
  }
  sum.codecs = [...new Set(sum.codecs)];
  return sum;
}

function recordedPcm() {
  if (!recorded.blocks.length) return null;
  const all = new Int16Array(recorded.blocks.length * 128);
  recorded.blocks.forEach((b, i) => all.set(b, i * 128));
  const bytes = new Uint8Array(all.buffer);
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  return { base64: btoa(binary), startAt: recorded.startAt, rate: recorded.rate };
}

let call = null;
let made = null;
window.arena = {
  /** `send`: what a speaker sends. `receive`: {measure, bands, record}. */
  async prepare(contestant, role, { send = {}, receive = {} } = {}) {
    this.adapter = await import(`/adapters/${contestant}.js`);
    options = { measure: role === 'listener', bands: 1, record: false, ...receive };
    if (role === 'speaker') made = await sources(send);
    // Everything the page itself needs is loaded now, while the network is still clean: a real
    // application has its own files before the call, and the measuring must not wait on the
    // link it measures.
    for (const file of PRELOAD) await (await fetch(file)).arrayBuffer();
    if (options.measure && contestant !== 'omnirtc-voice' && contestant !== 'omnirtc-voice-red') await detector();
    return made?.sent;
  },
  /** Not awaited by the runner: on a bad link joining takes a while, or never finishes. */
  join(joining) {
    this.adapter
      .join({ id: joining.role, ...joining, tracks: made?.tracks || {}, hearTrack, hearNode, watch })
      .then((c) => { call = c; })
      .catch((e) => console.error(`join failed: ${e?.stack || e?.message || e}`));
  },
  snapshot: counters,
  async trace() {
    const out = [];
    for (const pc of connections) {
      if (pc.connectionState === 'closed') continue;
      (await pc.getStats()).forEach((r) => {
        const keep = (keys) => Object.fromEntries(keys.split(' ').filter((k) => r[k] !== undefined).map((k) => [k, r[k]]));
        if (r.type === 'outbound-rtp' && r.kind === 'video') out.push({ t: 'out', id: r.id, ...keep('rid frameWidth frameHeight framesPerSecond framesEncoded framesSent keyFramesEncoded packetsSent bytesSent retransmittedPacketsSent nackCount pliCount firCount totalPacketSendDelay totalEncodeTime targetBitrate qualityLimitationReason hugeFramesSent scalabilityMode qpSum encoderImplementation active') });
        if (r.type === 'inbound-rtp' && r.kind === 'video') out.push({ t: 'in', id: r.id, ...keep('mid frameWidth framesDecoded framesDropped framesReceived keyFramesDecoded packetsReceived packetsLost nackCount pliCount jitterBufferDelay jitterBufferTargetDelay jitterBufferMinimumDelay jitterBufferEmittedCount freezeCount totalFreezesDuration retransmittedPacketsReceived framesAssembledFromMultiplePackets totalAssemblyTime totalProcessingDelay') });
        if (r.type === 'remote-inbound-rtp' && r.kind === 'video') out.push({ t: 'remote', id: r.id, ...keep('roundTripTime fractionLost packetsLost') });
        if (r.type === 'candidate-pair' && r.nominated) out.push({ t: 'pair', ...keep('availableOutgoingBitrate currentRoundTripTime') });
      });
    }
    return out;
  },
  notes: () => call?.notes?.(),
  results: () => ({ detections, frames, undecodable, heardTracks, pcm: recordedPcm() }),
  quality,
  selfCheck,
};
window.arenaReady = true;
