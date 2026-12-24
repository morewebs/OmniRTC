// Everything between the microphone, the two paths and the speakers, off the page's main thread.
import { Controller, FIRST_LOSS } from './adapt.js';
import { MediaWatch, Recent } from './failover.js';
import { Decoder, Encoder } from './fec.js';
import { JitterBuffer } from './jitter.js';
import { opusFrameMs } from './opus.js';
import { Player } from './pcm.js';
import { isRed, ours, repack } from './red.js';

const controller = new Controller();
const packer = new Encoder(Math.floor(Math.random() * 65536));
const speakers = new Map();
const watch = new MediaWatch();
const recent = new Recent();
const mids = new Map();
const counts = { sent: 0, spare: 0, unprotected: 0, media: 0, relay: 0, plain: 0 };
let level = controller.level;
let encoder = null; // only for when the media path produces nothing
let relaying = false;
let redTypes = []; // payload types that mean redundant audio, for browsers whose frames name no codec
let missing = false; // voice the media path should be bringing
let failing = false;
let playout = null;
let timestamp = 0;
let carriedAt = 0;
let packedAt = 0;

function configure() {
  encoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 1,
    bitrate: level.bitrate,
    opus: { application: 'voip', signal: 'voice' },
  });
}

function adopt(next) {
  const changed = next.bitrate !== level.bitrate;
  level = next;
  if (!changed) return;
  if (encoder) configure();
  postMessage({ type: 'bitrate', bitrate: level.bitrate });
}

/** One 20 ms Opus frame in, our packet out, copied to the relay when that is wanted. */
function protect(frame) {
  const now = performance.now();
  // A muted spell moves the numbering on, so it does not look like network delay.
  if (packedAt && now - packedAt > 200) packer.seq = (packer.seq + Math.round((now - packedAt) / 20)) & 0xffff;
  packedAt = now;
  counts.sent++;
  controller.frameBytes = (controller.frameBytes ?? frame.length) * 0.98 + frame.length * 0.02;
  // Only single-frame packets can carry the extra data; anything else goes out as it is.
  if ((frame[0] & 3) !== 0) {
    counts.unprotected++;
    return frame;
  }
  const packet = packer.pack(frame, level.repairs, level.window);
  recent.add(packet, now);
  if (relaying) postMessage({ type: 'relay', packet });
  return packet;
}

/** Microphone sound, used only while no media connection is taking the browser's own frames. */
function capture({ pcm }) {
  if (!relaying || performance.now() - carriedAt < 300) return;
  if (!encoder) {
    encoder = new AudioEncoder({
      output: (chunk) => {
        const frame = new Uint8Array(chunk.byteLength);
        chunk.copyTo(frame);
        counts.spare++;
        protect(frame);
      },
      error: (e) => postMessage({ type: 'error', message: e.message }),
    });
    configure();
  }
  const data = new AudioData({ format: 'f32-planar', sampleRate: 48000, numberOfFrames: pcm.length, numberOfChannels: 1, timestamp, data: pcm });
  timestamp += (pcm.length * 1000) / 48;
  encoder.encode(data);
  data.close();
}

function speaker(id) {
  let s = speakers.get(id);
  if (s) return s;
  s = { fec: new Decoder(), buffer: new JitterBuffer(), player: new Player(), ops: [], stamp: 0 };
  s.decoder = new AudioDecoder({
    output: (audio) => {
      const pcm = new Float32Array(audio.numberOfFrames);
      audio.copyTo(pcm, { planeIndex: 0, format: 'f32-planar' });
      audio.close();
      const op = s.ops.shift();
      if (op?.jump) s.player.jump();
      give(id, s.player.play(pcm, op?.stretch));
      drain(id, s);
    },
    error: () => { speakers.delete(id); },
  });
  s.decoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 1 });
  speakers.set(id, s);
  playout?.postMessage({ id });
  return s;
}

const give = (id, pcm) => playout.postMessage({ id, pcm }, pcm ? [pcm.buffer] : []);

function drain(id, s) {
  while (s.ops.length && !s.ops[0].decode) give(id, s.player.conceal(s.ops.shift().length));
}

function pull(id) {
  const s = speakers.get(id);
  if (!s) return playout.postMessage({ id, gone: true });
  const next = s.buffer.pull(performance.now(), (seq) => s.fec.awaits(seq));
  if (next.action === 'idle') return give(id, null);
  if (next.action === 'play') {
    s.ops.push({ decode: true, stretch: next.stretch, jump: next.jump });
    s.decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: (s.stamp += 20000), data: next.data }));
  } else {
    if (next.first) postMessage({ type: 'report', to: id, ...FIRST_LOSS });
    s.ops.push({ length: Math.round(s.buffer.frameMs * 48) });
    drain(id, s);
  }
  return undefined;
}

function receive(id, packet, path) {
  const s = speaker(id);
  counts[path]++;
  const now = performance.now();
  const frames = s.fec.push(packet);
  watch.heard(id, path, now, frames.length);
  const repair = path === 'relay' && watch.live(id, now);
  for (const f of frames) {
    s.buffer.push(f.seq, f.frame, now, { rebuilt: f.rebuilt || repair, frameMs: opusFrameMs(f.frame[0]) });
  }
}

setInterval(() => {
  const now = performance.now();
  for (const [id, s] of speakers) {
    if (now - s.buffer.lastArrival > 1500) continue;
    const report = s.buffer.report();
    if (report) postMessage({ type: 'report', to: id, ...report });
  }
  adopt(controller.update(now));
}, 1000);

// Far more often than the once a second above: every moment here is silence on a dead path.
setInterval(() => {
  const now = performance.now();
  const wanted = watch.wanted(now);
  const broken = watch.failing(now);
  if (wanted === missing && broken === failing) return;
  missing = wanted;
  failing = broken;
  postMessage({ type: 'paths', missing, failing });
}, 40);

const handlers = {
  ports: ({ capturePort, playoutPort }) => {
    capturePort.onmessage = ({ data }) => capture(data);
    playout = playoutPort;
    playout.onmessage = ({ data }) => pull(data.id);
    for (const id of speakers.keys()) playout.postMessage({ id });
  },
  relaying: ({ on }) => {
    if (on && !relaying) for (const packet of recent.since(performance.now())) postMessage({ type: 'relay', packet, replay: true });
    relaying = on;
  },
  red: ({ types }) => { redTypes = types; },
  relayAlive: () => watch.relayAlive(performance.now()),
  relayed: ({ from, packet }) => receive(from, packet, 'relay'),
  report: ({ from, report }) => adopt(controller.report(from, report, performance.now())),
  speaker: ({ mid, id }) => { mids.set(mid, id); },
  stats: () => postMessage({
    type: 'stats',
    counts,
    level,
    speakers: Object.fromEntries([...speakers].map(([id, s]) => [id, { ...s.buffer.stats, delayTarget: Math.round(s.buffer.target) }])),
  }),
};
onmessage = ({ data }) => handlers[data.type](data);

// Packets ride inside the browser's own audio RTP stream: same encryption, ICE and relays,
// and no retransmission or queue that could stall voice behind a lost packet.
onrtctransform = ({ transformer }) => {
  const { direction, mid } = transformer.options;
  const work = new TransformStream({
    transform(frame, controllerOut) {
      if (direction === 'send') {
        carriedAt = performance.now();
        const data = new Uint8Array(frame.data);
        const out = repack(data, isRed(frame.getMetadata(), redTypes), protect);
        if (out !== data) frame.data = out.slice().buffer;
        controllerOut.enqueue(frame);
        return;
      }
      const packet = ours(new Uint8Array(frame.data));
      const id = mids.get(mid);
      if (packet) {
        if (id) receive(id, packet, 'media');
        postMessageSoon();
      } else {
        counts.plain++;
        controllerOut.enqueue(frame); // a plain sender: let the browser play it
      }
    },
  });
  transformer.readable.pipeThrough(work).pipeTo(transformer.writable).catch(() => {});
};

// Tell the page, at most ten times a second, that the media path is delivering.
let told = 0;
function postMessageSoon() {
  const now = performance.now();
  if (now - told < 100) return;
  told = now;
  postMessage({ type: 'media' });
}
