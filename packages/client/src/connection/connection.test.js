import assert from 'node:assert/strict';
import test from 'node:test';
import { MediaConnection } from './media.js';
import { restartAnswer } from './sdp.js';
import { SignalSocket } from './socket.js';

const sdp = (parts) => parts.join('\r\n') + '\r\n';

test('a restart is answered with the server sections in the offered order and its first DTLS role', () => {
  const first = sdp(['v=0', 'm=audio 9 X 111', 'a=mid:a', 'a=setup:passive', 'a=recvonly', 'm=video 9 X 96', 'a=mid:v', 'a=setup:passive', 'a=simulcast:recv l;h']);
  const latest = sdp(['v=0', 'm=audio 9 X 111', 'a=mid:a', 'a=setup:actpass', 'a=recvonly', 'm=video 9 X 96', 'a=mid:v', 'a=setup:actpass', 'm=audio 9 X 111', 'a=mid:s', 'a=setup:actpass', 'a=sendonly']);
  const offer = sdp(['v=0', 'm=audio', 'a=mid:a', 'm=video', 'a=mid:v', 'm=audio', 'a=mid:s']);
  const answer = restartAnswer(first, latest, offer);
  assert.ok(answer.includes('a=simulcast:recv l;h'));
  assert.ok(answer.includes('a=mid:s\r\na=setup:passive\r\na=sendonly'));
  assert.ok(!answer.includes('actpass'));
});

test('the signalling socket retries after a loss and replaces one that stays silent when probed', async () => {
  const made = [];
  class Fake {
    constructor() {
      this.readyState = 0;
      this.sent = [];
      made.push(this);
    }
    send(text) { this.sent.push(JSON.parse(text)); }
    close() { this.readyState = 3; }
    accept() { this.readyState = 1; this.onopen(); }
  }
  let lost = 0;
  const socket = new SignalSocket({ url: () => 'ws://x', onOpen: () => {}, onMessage: () => {}, onLost: () => { lost += 1; }, WebSocket: Fake });
  socket.connect();
  made[0].accept();
  made[0].onclose();
  assert.equal(lost, 1);
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(made.length, 2);
  made[1].accept();
  socket.probe(30);
  await new Promise((resolve) => setTimeout(resolve, 900));
  assert.equal(lost, 2);
  assert.equal(made[1].readyState, 3);
  assert.ok(made.length >= 3);
  socket.stop();
});

/** A connection whose restarts are only counted, on a clock of its own. */
function watched(t) {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: class {} });
  media.firstAnswer = 'x';
  media.enqueue = () => Promise.resolve();
  let restarts = 0;
  media.log = (what) => { restarts += what === 'restart' ? 1 : 0; };
  return {
    media,
    restarts: () => restarts,
    /** Poll for `ms`; `pairs` are the bytes each path has received so far. */
    run(ms, pairs) {
      for (let passed = 0; passed < ms; passed += 100) {
        t.mock.timers.tick(100);
        const now = pairs();
        media.watchPath([...now.values()].reduce((a, b) => a + b, 0), Date.now(), now);
      }
    },
  };
}

test('a dead path is given up within half a second, every time', (t) => {
  const { run, restarts } = watched(t);
  const got = new Map([['a', 0]]);
  const flow = (id) => () => { got.set(id, (got.get(id) || 0) + 100); return new Map(got); };
  run(4000, flow('a'));
  run(500, () => new Map(got));
  assert.equal(restarts(), 1);
  run(2000, flow('b'));
  run(500, () => new Map(got));
  assert.equal(restarts(), 2);
});

test('a path that was only late is not given up again and again', (t) => {
  const { media, run, restarts } = watched(t);
  const got = new Map([['a', 0]]);
  const flow = () => { got.set('a', got.get('a') + 100); return new Map(got); };
  run(4000, flow);
  for (let stall = 0; stall < 8; stall += 1) {
    run(1500, () => new Map(got));
    run(500, flow);
  }
  assert.equal(restarts(), 2);
  // Told that the network is another one, it is quick again.
  media.moved('online');
  run(1500, flow);
  run(500, () => new Map(got));
  assert.equal(restarts(), 4);
});

/** A sender that keeps the first `kept` encodings it was offered, as older browsers keep one. */
function senders(kept) {
  return class {
    constructor() { this.transceivers = []; }
    addTransceiver(kind, { sendEncodings = [{}] }) {
      let parameters = { encodings: sendEncodings.slice(0, kept).map(({ rid }) => (kept > 1 ? { rid } : {})) };
      const sender = {
        track: null,
        replaceTrack: async (track) => { sender.track = track; },
        getParameters: () => structuredClone(parameters),
        setParameters: async (next) => { parameters = next; },
      };
      this.transceivers.push({ sender, offered: sendEncodings });
      return this.transceivers.at(-1);
    }
    async createOffer() { return {}; }
    async setLocalDescription() { this.localDescription = { sdp: '' }; }
    close() {}
  };
}

async function shared(kept) {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(kept) });
  const share = { contentHint: '' };
  await media.start({ share });
  media.close();
  const { sender, offered } = media.shareTx;
  return { share, offered, parameters: sender.getParameters() };
}

test('the screen is sent sharp in two qualities, or as one where the browser keeps only one', async () => {
  const two = await shared(2);
  assert.deepEqual(two.offered.map((e) => [e.rid, e.scaleResolutionDownBy]), [['l', 1], ['h', 1]]);
  const [slow, fast] = two.parameters.encodings;
  assert.ok(slow.maxBitrate < fast.maxBitrate && slow.maxFramerate < fast.maxFramerate);
  assert.equal(two.parameters.degradationPreference, 'maintain-resolution');
  assert.equal(two.share.contentHint, 'text');
  assert.deepEqual(two.parameters.encodings.map((e) => e.priority), ['medium', undefined]);

  const one = await shared(1);
  assert.equal(one.parameters.encodings.length, 1);
  assert.equal(one.parameters.encodings[0].maxBitrate, 1_200_000);
  assert.equal(one.parameters.encodings[0].maxFramerate, 15);
});
