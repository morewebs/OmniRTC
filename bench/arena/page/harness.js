// The part of the page that is the same for every contestant: the sent sound and pictures, and
// the measuring of what arrives. A contestant's adapter only joins a call and hands over tracks.
import { BLOCKS, CODE_W, decodeBits, encodeBits, synthesize } from '/lib/signal.mjs';

const wall = () => performance.timeOrigin + performance.now();
const CAMERA_FPS = 30;
const SCREEN_FPS = 5;

// Every connection the contestant's library makes, so the browser's own counters can be read.
const connections = [];
const Native = window.RTCPeerConnection;
window.RTCPeerConnection = class extends Native {
  constructor(...args) {
    super(...args);
    connections.push(this);
  }
};

function drawCode(g, counter, screen, width, height) {
  const block = width / BLOCKS;
  encodeBits(counter, screen).forEach((bit, i) => {
    g.fillStyle = bit ? '#fff' : '#000';
    g.fillRect(i * block, 0, block + 1, height);
  });
}

/** A face-sized shape that moves over a textured, slowly shifting room. */
function cameraTrack() {
  const canvas = Object.assign(document.createElement('canvas'), { width: 640, height: 360 });
  const g = canvas.getContext('2d');
  const noise = new OffscreenCanvas(704, 424);
  const n = noise.getContext('2d');
  let seed = 7;
  const rnd = () => (seed = (seed * 48271) % 2147483647) / 2147483647;
  for (let y = 0; y < 424; y += 8) {
    for (let x = 0; x < 704; x += 8) {
      const v = 70 + Math.floor(rnd() * 50) + Math.floor(y / 8);
      n.fillStyle = `rgb(${v},${v - 10},${v - 25})`;
      n.fillRect(x, y, 8, 8);
    }
  }
  const track = canvas.captureStream(0).getVideoTracks()[0];
  let counter = 0;
  const draw = () => {
    const t = counter / CAMERA_FPS;
    g.drawImage(noise, -32 + 24 * Math.sin(t * 0.7), -32 + 16 * Math.sin(t * 1.1));
    const x = 320 + 130 * Math.sin(t * 1.3);
    const y = 210 + 40 * Math.sin(t * 2.1);
    g.fillStyle = '#d9a27c';
    g.beginPath();
    g.ellipse(x, y, 75, 95, 0.15 * Math.sin(t * 2), 0, 7);
    g.fill();
    g.fillStyle = '#222';
    g.fillRect(x - 38, y - 30, 18, 10);
    g.fillRect(x + 20, y - 30, 18, 10);
    g.fillStyle = '#7a2f2f';
    g.beginPath();
    g.ellipse(x, y + 35, 26, 4 + 12 * Math.abs(Math.sin(t * 9)), 0, 0, 7);
    g.fill();
    drawCode(g, counter++, false, CODE_W, 40);
    track.requestFrame();
  };
  return { track, draw, fps: CAMERA_FPS };
}

/** The screen's picture number `counter`, without its code strip. */
function drawText(g, counter) {
  g.fillStyle = '#f4f4f4';
  g.fillRect(0, 0, 1280, 720);
  g.fillStyle = '#222';
  g.font = '22px monospace';
  const top = Math.floor(counter / (2 * SCREEN_FPS));
  for (let i = 0; i < 20; i++) g.fillText(`${top + i}  the quick brown fox jumps over the lazy dog 0123456789 (${(top + i) * 7919})`, 30, 120 + i * 30);
}

// How far a decoded screen is from the one that was sent: the mean difference of the text's
// pixels, redrawn here from the frame's number. Blur and coarse coding both raise it.
const TEXT = { x: 30, y: 100, w: 800, h: 610 };
const reference = new Map();
const full = new OffscreenCanvas(1280, 720);
const fullG = full.getContext('2d', { willReadFrequently: true });
function difference(image, counter) {
  const top = Math.floor(counter / (2 * SCREEN_FPS));
  if (!reference.has(top)) {
    drawText(fullG, counter);
    reference.set(top, fullG.getImageData(TEXT.x, TEXT.y, TEXT.w, TEXT.h).data);
  }
  fullG.drawImage(image, 0, 0, 1280, 720);
  const got = fullG.getImageData(TEXT.x, TEXT.y, TEXT.w, TEXT.h).data;
  const want = reference.get(top);
  let sum = 0;
  for (let i = 1; i < got.length; i += 4) sum += Math.abs(got[i] - want[i]);
  return Math.round((sum / (got.length / 4)) * 100) / 100;
}

/** The sharpness measure on known input: the sent picture itself, and blurred by a half and a quarter. */
function checkDifference() {
  const sent = new OffscreenCanvas(1280, 720);
  drawText(sent.getContext('2d'), 0);
  return [1, 2, 4].map((by) => {
    const small = new OffscreenCanvas(1280 / by, 720 / by);
    small.getContext('2d').drawImage(sent, 0, 0, 1280 / by, 720 / by);
    return difference(small, 0);
  });
}

/** A page of text that scrolls a line every two seconds. */
function screenTrack() {
  const canvas = Object.assign(document.createElement('canvas'), { width: 1280, height: 720 });
  const g = canvas.getContext('2d');
  const track = canvas.captureStream(0).getVideoTracks()[0];
  track.contentHint = 'detail';
  let counter = 0;
  const draw = () => {
    drawText(g, counter);
    drawCode(g, counter++, true, CODE_W * 2, 80);
    track.requestFrame();
  };
  return { track, draw, fps: SCREEN_FPS };
}

async function sources() {
  const context = new AudioContext({ sampleRate: 48000 });
  const out = context.createMediaStreamDestination();
  const pcm = synthesize(48000, 150);
  const buffer = context.createBuffer(1, pcm.length, 48000);
  buffer.copyToChannel(pcm, 0);
  const player = context.createBufferSource();
  player.buffer = buffer;
  player.connect(out);
  await context.resume();
  const startAt = context.currentTime + 0.1;
  player.start(startAt);
  const audioAt = wall() + (startAt - context.currentTime) * 1000;
  const pictures = [cameraTrack(), screenTrack()];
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
    tracks: { audio: out.stream.getAudioTracks()[0], video: pictures[0].track, screen: pictures[1].track },
    sent: { audioAt, videoAt, cameraFps: CAMERA_FPS, screenFps: SCREEN_FPS },
  };
}

// ---- what arrives ----
const detections = [];
const frames = { camera: [], screen: [] };
let undecodable = 0;

async function detectorOn(context) {
  await context.audioWorklet.addModule('/lib/detector.worklet.js');
  const node = new AudioWorkletNode(context, 'arena-detector', { numberOfOutputs: 0, channelCount: 1, channelCountMode: 'explicit' });
  node.port.onmessage = ({ data }) => {
    const offset = wall() - context.currentTime * 1000;
    for (const [at, symbol] of data) detections.push([Math.round((offset + at * 1000) * 10) / 10, symbol]);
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
  const { context, node } = await detector(shared);
  context.createMediaStreamSource(new MediaStream([track])).connect(node);
}

/** A contestant with its own playout graph: its output goes to the detector as well. */
function hearNode(context, output) {
  detector(context).then(({ node }) => output.connect(node));
}

const watched = new Set();
async function watch(track, element) {
  if (watched.has(track)) return;
  watched.add(track);
  const video = element || Object.assign(document.createElement('video'), { muted: true, autoplay: true, playsInline: true });
  if (!element) video.srcObject = new MediaStream([track]);
  if (!video.isConnected) document.body.append(video);
  video.play().catch(() => {});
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
      const row = [Math.round(at), code.counter, w, h];
      if (code.screen && measureSharpness) row.push(difference(frame, code.counter));
      frames[code.screen ? 'screen' : 'camera'].push(row);
    } else undecodable++;
    frame.close();
  }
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

let measureSharpness = false;

/** What the browser says of itself at one moment, for a timeline. */
async function sample() {
  const s = { at: Math.round(wall()), inAudio: 0, inAudioPackets: 0, outAudio: 0, outAudioPackets: 0, fec: 0, resent: 0, layers: {}, up: null, buffer: null };
  for (const pc of connections) {
    if (pc.connectionState === 'closed') continue;
    (await pc.getStats()).forEach((r) => {
      if (r.type === 'inbound-rtp') {
        s.fec += r.fecBytesReceived || 0;
        s.resent += r.retransmittedBytesReceived || 0;
        if (r.kind !== 'audio') return;
        s.inAudio += r.bytesReceived || 0;
        s.inAudioPackets += r.packetsReceived || 0;
        if (r.jitterBufferEmittedCount) s.buffer = [r.jitterBufferDelay, r.jitterBufferEmittedCount];
      }
      if (r.type === 'outbound-rtp') {
        s.resent += r.retransmittedBytesSent || 0;
        if (r.kind === 'audio') {
          s.outAudio += r.bytesSent || 0;
          s.outAudioPackets += r.packetsSent || 0;
        } else s.layers[`${r.mid}${r.rid || ''}`] = [r.frameWidth || 0, r.framesEncoded || 0, r.bytesSent || 0, Math.round((r.targetBitrate || 0) / 1000), r.active === false ? 0 : 1, r.qualityLimitationReason || ''];
      }
      if (r.type === 'candidate-pair' && r.availableOutgoingBitrate && r.state === 'succeeded') s.up = Math.round(r.availableOutgoingBitrate / 1000);
    });
  }
  return s;
}

let call = null;
let made = null;
window.arena = {
  async prepare(contestant, role) {
    this.adapter = await import(`/adapters/${contestant}.js`);
    if (role === 'speaker') made = await sources();
    // Everything the page itself needs is loaded now, while the network is still clean: a real
    // application has its own files before the call, and the measuring must not wait on the
    // link it measures.
    for (const file of PRELOAD) await (await fetch(file)).arrayBuffer();
    if (role === 'listener' && contestant !== 'omnirtc-voice' && contestant !== 'omnirtc-voice-red') await detector();
    return made?.sent;
  },
  /** Not awaited by the runner: on a bad link joining takes a while, or never finishes. */
  join(options) {
    this.adapter
      .join({ ...options, tracks: made?.tracks || {}, hearTrack, hearNode, watch })
      .then((c) => { call = c; })
      .catch((e) => console.error(`join failed: ${e?.stack || e?.message || e}`));
  },
  snapshot: counters,
  sample,
  sharpness() {
    measureSharpness = true;
    return checkDifference();
  },
  notes: () => call?.notes?.(),
  results: () => ({ detections, frames, undecodable, heardTracks }),
};
window.arenaReady = true;
