import assert from 'node:assert/strict';
import test from 'node:test';
import { MediaConnection, screenCodecs } from './media.js';
import { firstCodec, restartAnswer } from './sdp.js';
import { SignalSocket } from './socket.js';
import { LeanVoice, SendQueue, UplinkGate } from './uplink.js';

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
  const begun = Date.now();
  const restartedAt = [];
  let failedAt = null;
  media.log = (what) => { if (what === 'restart') restartedAt.push(Date.now() - begun); };
  media.onFailed = () => { failedAt ??= Date.now() - begun; };
  return {
    media,
    restarts: () => restartedAt.length,
    restartedAt,
    failedAt: () => failedAt,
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
  // One for the first stall, before there was anything to learn from, and none since.
  assert.equal(restarts(), 1);
  // Told that the network is another one, it is quick again.
  media.moved('online');
  run(1500, flow);
  run(500, () => new Map(got));
  assert.equal(restarts(), 3);
});

/** A fresh connection that has been flowing for 5 s, and the means to silence it. */
function flowing(t) {
  const world = watched(t);
  let bytes = 0;
  world.flow = (ms) => world.run(ms, () => new Map([['a', (bytes += 100)]]));
  world.silence = (ms) => world.run(ms, () => new Map([['a', bytes]]));
  world.flow(5000);
  return world;
}

for (const hold of [300, 800, 1500, 2000, 2500]) {
  test(`packets held for ${hold} ms cost one restart, not a storm`, (t) => {
    const { flow, silence, restarts, failedAt } = flowing(t);
    silence(hold);
    flow(1000);
    assert.equal(restarts(), 1);
    assert.equal(failedAt(), null);
  });
}

test('a dead path is tried again every 1.5 s once no hold would explain it', (t) => {
  const { media, silence, restartedAt } = flowing(t);
  const heard = Date.now();
  media.signalHeardAt = () => heard;
  silence(40_000);
  const gaps = restartedAt.slice(1).map((at, i) => at - restartedAt[i]);
  assert.equal(restartedAt[0], 5300);
  assert.deepEqual(gaps.slice(0, 3), [2500, 1500, 1500]);
  assert.ok(Math.max(...gaps.slice(1)) === 1500, String(gaps));
});

test('an outage without signalling does not throw the connection away', (t) => {
  const { media, silence, failedAt } = flowing(t);
  const heard = Date.now();
  media.signalHeardAt = () => heard;
  silence(45_000);
  assert.equal(failedAt(), null);
});

test('one late signalling message during an outage is not a reason to replace the connection', (t) => {
  const { media, silence, failedAt } = flowing(t);
  const heard = Date.now();
  media.signalHeardAt = () => heard;
  silence(1500);
  media.resync();
  silence(30_000);
  assert.equal(failedAt(), null);
});

test('a connection that stays dead beside working signalling is replaced', (t) => {
  const { media, silence, failedAt } = flowing(t);
  // Answers a ping every 4 s, as the server does.
  media.signalHeardAt = () => Date.now() - (Date.now() % 4000);
  silence(20_000);
  assert.ok(failedAt() !== null && failedAt() - 5000 < 12_000, String(failedAt()));
});

test('with signalling silent too, a dead connection is replaced after a minute', (t) => {
  const { media, silence, failedAt } = flowing(t);
  const heard = Date.now();
  media.signalHeardAt = () => heard;
  silence(63_000);
  assert.ok(failedAt() - 5000 >= 60_000 && failedAt() - 5000 < 62_000, String(failedAt()));
});

test('a network reported just after a restart is not forgotten', (t) => {
  const { media, silence, restartedAt } = flowing(t);
  silence(500);
  media.moved('online');
  silence(500);
  assert.deepEqual(restartedAt, [5300, 5700]);
});

/** Signalling sockets on a clock of their own; each does what `begin` says. */
function signalling(t, begin, options) {
  t.mock.timers.enable({ apis: ['Date', 'setTimeout', 'setInterval'], now: 1_000_000 });
  const made = [];
  class Fake {
    constructor() {
      this.readyState = 0;
      made.push(this);
      begin(this);
    }
    send() {}
    close() { this.readyState = 3; }
  }
  const socket = new SignalSocket({ url: () => 'ws://x', onOpen: () => {}, onMessage: () => {}, onLost: () => {}, WebSocket: Fake, ...options });
  return { socket, made, run(ms, each) { for (let passed = 0; passed < ms; passed += 100) { t.mock.timers.tick(100); each?.(passed + 100); } } };
}

// Media can stay silent for a long time while signalling is reachable, only slowly.
for (const patience of [undefined, 4000]) {
  test(`probing again and again does not stop a slow handshake (patience ${patience})`, (t) => {
    const { socket, made, run } = signalling(t, (fake) => setTimeout(() => {
      if (fake.readyState !== 0) return;
      fake.readyState = 1;
      fake.onopen();
    }, 7000), { openPatienceMs: [] });
    socket.connect();
    run(7000, (passed) => { if (passed % 1500 === 0) socket.probe(patience); });
    assert.equal(socket.open, true);
    assert.equal(made.length, 1);
    socket.stop();
  });
}

test('an attempt that is slow to open is made anew, sooner at first', (t) => {
  const at = [];
  const { socket, made, run } = signalling(t, (fake) => {
    at.push(Date.now());
    // The third gets through.
    if (at.length === 3) setTimeout(() => { fake.readyState = 1; fake.onopen(); }, 100);
  });
  socket.connect();
  run(20_000);
  assert.equal(socket.open, true);
  assert.deepEqual(at.map((when) => when - at[0]), [0, 600, 1200]);
  assert.equal(made[0].readyState, 3);
  socket.stop();
});

test('attempts that fail at once are never further apart than a few seconds', (t) => {
  const failedAt = [];
  const { socket, run } = signalling(t, (fake) => setTimeout(() => {
    failedAt.push(Date.now());
    fake.onclose();
  }, 0));
  t.mock.method(Math, 'random', () => 0.999);
  socket.connect();
  run(60_000);
  assert.ok(Math.max(...failedAt.slice(1).map((at, i) => at - failedAt[i])) <= 5300);
  socket.stop();
});

test('an application that cannot say whether signalling answers gets a dead connection replaced in seconds', (t) => {
  const { silence, failedAt } = flowing(t);
  silence(10_000);
  assert.equal(failedAt() - 5000, 7300);
});

test('a restart for a new network that is lost is retried soon', (t) => {
  const { media, silence, restartedAt } = flowing(t);
  media.moved('online');
  silence(1300);
  assert.deepEqual(restartedAt, [5000, 6200]);
});

test('a new network reported in the middle of a silence is retried soon too', (t) => {
  const { media, silence, restartedAt } = flowing(t);
  silence(1000);
  media.moved('online');
  silence(1300);
  assert.deepEqual(restartedAt, [5300, 6000, 7200]);
});

test('two events for one change of network make one restart', (t) => {
  const { media, silence, restartedAt } = flowing(t);
  media.moved('online');
  silence(100);
  media.moved('change');
  silence(900);
  assert.deepEqual(restartedAt, [5000]);
});

test('a network event while joining restarts nothing later', (t) => {
  const { media, run, restarts } = watched(t);
  const answer = media.firstAnswer;
  media.firstAnswer = '';
  media.moved('online');
  media.firstAnswer = answer;
  let bytes = 0;
  run(1000, () => new Map([['a', (bytes += 100)]]));
  assert.equal(restarts(), 0);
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

test('the small camera quality is about 180 lines, whatever the camera gives', async () => {
  for (const [size, scale] of [[{ width: 640, height: 360 }, 2], [{ width: 1280, height: 720 }, 4], [{ width: 360, height: 640 }, 2], [{ width: 160, height: 120 }, 1], [{}, 2]]) {
    const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(2) });
    await media.start({ video: { getSettings: () => size } });
    media.close();
    const [small, large] = media.videoTx.sender.getParameters().encodings;
    assert.equal(small.scaleResolutionDownBy, scale, JSON.stringify(size));
    assert.equal(large.scaleResolutionDownBy, 1);
    assert.ok(small.maxBitrate < large.maxBitrate);
  }
});

test('the camera goes before the screen only while the uplink has room', async () => {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(2) });
  await media.start({ video: { getSettings: () => ({ width: 640, height: 360 }) } });
  const priority = () => media.videoTx.sender.getParameters().encodings[0].priority;
  const seen = [undefined, 500_000, 700_000, 500_000, 400_000, 500_000].map((estimate) => {
    media.weighCamera(estimate);
    return priority();
  });
  media.close();
  assert.deepEqual(seen, ['low', 'low', 'high', 'high', 'low', 'low']);
});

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

test('a healthy uplink that is holding video back has its limit raised, so that Chrome probes it', async () => {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(2) });
  await media.start({ video: {} });
  media.close();
  const top = () => media.videoTx.sender.getParameters().encodings.at(-1).maxBitrate;
  const sending = { camera: true, screen: false };
  const pair = (availableOutgoingBitrate, currentRoundTripTime = 0.05) => ({ availableOutgoingBitrate, currentRoundTripTime });
  const nudge = (at, stats, sent) => {
    const before = top();
    media.nudge(stats, sent, at, sending);
    return top() > before;
  };
  for (let at = 100; at <= 3000; at += 100) assert.ok(!nudge(at, pair(5_000_000)), 'nothing is held back');
  assert.ok(!nudge(3100, pair(300_000, 0.2)), 'something waits on the way');
  assert.ok(!nudge(3200, pair(300_000), { fractionLost: 0.1 }), 'it loses packets');
  assert.ok(nudge(4000, pair(300_000)));
  assert.ok(!nudge(5000, pair(300_000)), 'too soon again');
  assert.ok(nudge(7000, pair(300_000)));
  // It found nothing: the next one is later.
  assert.ok(!nudge(12_000, pair(300_000)));
  assert.ok(nudge(13_000, pair(300_000)));
  // Nor do the next ones, and after about a minute it is left alone for a minute at a time.
  let last = 13_000;
  const seen = [];
  for (let at = 13_100; at <= 300_000; at += 100) if (nudge(at, pair(300_000))) { seen.push(at - last); last = at; }
  assert.deepEqual(seen, [8000, 8000, 8000, 8000, 8000, 60_000, 60_000, 60_000, 60_000]);
});

test('an uplink that has always been narrow is probed once a minute', async () => {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(2) });
  await media.start({ video: {} });
  media.close();
  const top = () => media.videoTx.sender.getParameters().encodings.at(-1).maxBitrate;
  const nudges = [];
  for (let at = 100; at <= 130_000; at += 100) {
    const before = top();
    // Chrome's first guess is high for a moment.
    media.nudge({ availableOutgoingBitrate: at < 1000 ? 900_000 : 300_000, currentRoundTripTime: 0.05 }, undefined, at, { camera: true, screen: false });
    if (top() !== before) nudges.push(at);
  }
  assert.deepEqual(nudges, [60_100, 120_100]);
});

test('an estimate fallen far is probed at once when video is taken back, not on a link merely narrow', async () => {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(2) });
  await media.start({ video: {} });
  media.close();
  const top = () => media.videoTx.sender.getParameters().encodings.at(-1).maxBitrate;
  const before = top();
  media.nudge({ availableOutgoingBitrate: 80_000, currentRoundTripTime: 0.02 }, undefined, 1000, { camera: true, screen: false });
  assert.equal(top(), before, 'nothing says this link carries more');
  media.nudged.quick = 10_000; // as when the gate has just taken video back
  media.nudge({ availableOutgoingBitrate: 80_000, currentRoundTripTime: 0.02 }, undefined, 3000, { camera: true, screen: false });
  assert.ok(top() > before);
});

test('the first try after video is given up comes soon, a later one not', () => {
  const gate = new UplinkGate();
  const clock = { now: 1_000_000 };
  feed(gate, clock, 80_000, 2500);
  assert.ok(!gate.camera);
  feed(gate, clock, 80_000, 3500);
  assert.ok(gate.camera);
  feed(gate, clock, 80_000, 2500);
  assert.ok(!gate.camera);
  feed(gate, clock, 80_000, 15_000);
  assert.ok(!gate.camera);
});

test('video stopped by the gate is held back, whatever the limit of an AV1 screen beside it', async () => {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(2) });
  await media.start({ video: {}, share: { contentHint: '' } });
  media.close();
  media.screenAv1 = true;
  media.sendParameters();
  const top = () => media.shareTx.sender.getParameters().encodings.at(-1).maxBitrate;
  const pair = { availableOutgoingBitrate: 150_000, currentRoundTripTime: 0.05 };
  const before = top();
  assert.equal(before, 100_000);
  media.carried.most = 1_000_000;
  media.nudge(pair, undefined, 1000, { camera: false, screen: true });
  assert.equal(top(), before, 'the AV1 screen alone has all it may send');
  media.uplink.to(1, 1500, false);
  media.sendParameters();
  media.nudge(pair, undefined, 2000, { camera: true, screen: true });
  assert.ok(top() > before, 'the camera is stopped, and the screen carries the raised limit');
});

test('the raised limit and the camera going first are set together, neither undoing the other', async () => {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(2) });
  await media.start({ video: {} });
  media.close();
  const encodings = () => media.videoTx.sender.getParameters().encodings;
  media.sendParameters();
  const limit = encodings().at(-1).maxBitrate;
  media.carried.most = 2_000_000;
  media.nudge({ availableOutgoingBitrate: 700_000, currentRoundTripTime: 0.05 }, undefined, 1000, { camera: true, screen: false });
  const raised = encodings().at(-1).maxBitrate;
  assert.ok(raised > limit);
  media.weighCamera(700_000);
  assert.equal(encodings()[0].priority, 'high');
  assert.equal(encodings().at(-1).maxBitrate, raised);
  media.weighCamera(300_000);
  assert.equal(encodings()[0].priority, 'low');
  assert.equal(encodings().at(-1).maxBitrate, raised);
});

/** Feed the gate a steady estimate every 100 ms for `ms`. */
function feed(gate, clock, estimate, ms) {
  for (const end = clock.now + ms; clock.now < end; clock.now += 100) gate.update(estimate, clock.now);
  return [gate.camera, gate.screen];
}

test('a narrow uplink gives up the camera, then the screen, and takes them back with room to spare', () => {
  const gate = new UplinkGate();
  const clock = { now: 1_000_000 };
  assert.deepEqual(feed(gate, clock, 1_000_000, 10_000), [true, true]);
  // A dip shorter than two seconds changes nothing.
  assert.deepEqual(feed(gate, clock, 100_000, 1500), [true, true]);
  assert.deepEqual(feed(gate, clock, 1_000_000, 1000), [true, true]);
  assert.deepEqual(feed(gate, clock, 100_000, 2500), [false, true]);
  assert.deepEqual(feed(gate, clock, 50_000, 2500), [false, false]);
  // Just over the need is not room enough; well over it is, one step at a time.
  assert.deepEqual(feed(gate, clock, 80_000, 8000), [false, false]);
  assert.deepEqual(feed(gate, clock, 400_000, 5500), [false, true]);
  assert.deepEqual(feed(gate, clock, 400_000, 5500), [true, true]);
});

test('a camera that is held to little stops only on a far narrower uplink', () => {
  const gate = new UplinkGate();
  const clock = { now: 1_000_000 };
  const capped = (estimate, ms) => {
    for (const end = clock.now + ms; clock.now < end; clock.now += 100) gate.update(estimate, clock.now, undefined, true);
    return [gate.camera, gate.screen];
  };
  assert.deepEqual(capped(120_000, 10_000), [true, true]);
  assert.deepEqual(capped(90_000, 2500), [false, true]);
  // And it is taken back with less room to spare.
  assert.deepEqual(capped(160_000, 5500), [true, true]);
});

test('video that was given up is tried again, more rarely each time it does not fit', () => {
  const gate = new UplinkGate();
  const clock = { now: 1_000_000 };
  // The estimate says no more than what is sent: it shows nothing until video is back.
  const tries = [];
  for (let was = gate.camera; clock.now < 1_200_000; clock.now += 100) {
    gate.update(100_000, clock.now);
    if (gate.camera && !was) tries.push(clock.now);
    was = gate.camera;
  }
  const gaps = tries.slice(1).map((at, i) => at - tries[i]);
  assert.ok(tries.length >= 2 && gaps.every((gap, i) => i === 0 || gap > gaps[i - 1]), `${gaps}`);
  // A browser that gives no estimate is left alone.
  const other = new UplinkGate();
  assert.equal(other.update(undefined, 1), false);
  assert.ok(other.camera && other.screen);
});

test('a retry that held does not leave the next one minutes away', () => {
  const gate = new UplinkGate();
  const clock = { now: 1_000_000 };
  // Long narrow: the tries grow far apart.
  feed(gate, clock, 100_000, 800_000);
  // The link heals to less than what counts as ample, so only a try brings the camera back.
  feed(gate, clock, 200_000, 400_000);
  assert.ok(gate.camera);
  feed(gate, clock, 100_000, 3000);
  assert.ok(!gate.camera);
  assert.deepEqual(feed(gate, clock, 200_000, 25_000), [true, true]);
});

test('the connection stops sending camera and screen when the browser estimates a narrow uplink', async (t) => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const sender = () => {
    const parameters = { encodings: [{}] };
    return { getParameters: () => parameters, setParameters: async () => {}, track: {} };
  };
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: class {} });
  media.firstAnswer = 'x';
  media.enqueue = () => Promise.resolve();
  [media.audioTx, media.videoTx, media.shareTx] = [{ sender: sender() }, { sender: sender() }, { sender: sender() }];
  let bytes = 0;
  media.pc.getStats = async () => new Map([
    ['t', { type: 'transport', selectedCandidatePairId: 'p', bytesReceived: (bytes += 100) }],
    ['p', { id: 'p', type: 'candidate-pair', availableOutgoingBitrate: 90_000 }],
  ]);
  for (let i = 0; i < 30; i += 1) {
    t.mock.timers.tick(100);
    await media.poll();
  }
  assert.equal(media.videoTx.sender.getParameters().encodings[0].active, false);
  assert.notEqual(media.shareTx.sender.getParameters().encodings[0].active, false);
});

test('an uplink whose estimate only falls keeps its video, until something waits or is lost on it', async (t) => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const sender = () => {
    const parameters = { encodings: [{}] };
    return { getParameters: () => parameters, setParameters: async () => {}, track: {} };
  };
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: class {} });
  media.firstAnswer = 'x';
  media.enqueue = () => Promise.resolve();
  [media.audioTx, media.videoTx, media.shareTx] = [{ sender: sender() }, { sender: sender() }, { sender: sender() }];
  let bytes = 0;
  let pair = { availableOutgoingBitrate: 2_000_000, currentRoundTripTime: 0.04 };
  let report = null;
  media.pc.getStats = async () => new Map([
    ['t', { type: 'transport', selectedCandidatePairId: 'p', bytesReceived: (bytes += 100) }],
    ['p', { id: 'p', type: 'candidate-pair', ...pair }],
    ...(report ? [['r', report]] : []),
  ]);
  const run = async (seconds, each = () => {}) => {
    for (let i = 0; i < seconds * 10; i += 1) {
      t.mock.timers.tick(100);
      each(i);
      await media.poll();
    }
  };
  const camera = () => media.videoTx.sender.getParameters().encodings[0].active;
  await run(10);
  // The estimate falls, and now and then a round trip is long: delay that jumps.
  await run(20, (i) => (pair = { availableOutgoingBitrate: 90_000, currentRoundTripTime: i % 40 < 25 ? 0.15 : 0.04 }));
  assert.notEqual(camera(), false);
  // Loss with it: now the estimate is believed.
  report = { type: 'remote-inbound-rtp', kind: 'video', fractionLost: 0.1, timestamp: Date.now() + 60_000 };
  await run(4);
  assert.equal(camera(), false);
});

test('an uplink on which a queue stands gives up its video', async (t) => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const sender = () => {
    const parameters = { encodings: [{}] };
    return { getParameters: () => parameters, setParameters: async () => {}, track: {} };
  };
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: class {} });
  media.firstAnswer = 'x';
  media.enqueue = () => Promise.resolve();
  [media.audioTx, media.videoTx, media.shareTx] = [{ sender: sender() }, { sender: sender() }, { sender: sender() }];
  let bytes = 0;
  let pair = { availableOutgoingBitrate: 2_000_000, currentRoundTripTime: 0.04 };
  media.pc.getStats = async () => new Map([
    ['t', { type: 'transport', selectedCandidatePairId: 'p', bytesReceived: (bytes += 100) }],
    ['p', { id: 'p', type: 'candidate-pair', ...pair }],
  ]);
  for (let i = 0; i < 100; i += 1) {
    t.mock.timers.tick(100);
    await media.poll();
  }
  pair = { availableOutgoingBitrate: 90_000, currentRoundTripTime: 0.15 };
  let off = 0;
  for (let i = 0; i < 100 && !off; i += 1) {
    t.mock.timers.tick(100);
    await media.poll();
    if (media.videoTx.sender.getParameters().encodings[0].active === false) off = i / 10;
  }
  // Seen to stand after five seconds, then the gate's own two.
  assert.ok(off > 5 && off < 8, String(off));
});

test('delay that jumps from the start of a call does not take its video', async (t) => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const sender = () => {
    const parameters = { encodings: [{}] };
    return { getParameters: () => parameters, setParameters: async () => {}, track: {} };
  };
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: class {} });
  media.firstAnswer = 'x';
  media.enqueue = () => Promise.resolve();
  [media.audioTx, media.videoTx, media.shareTx] = [{ sender: sender() }, { sender: sender() }, { sender: sender() }];
  let bytes = 0;
  // The first round trip is read before any media, and the estimate has fallen within a second.
  let pair = { availableOutgoingBitrate: 300_000, currentRoundTripTime: 0.036 };
  media.pc.getStats = async () => new Map([
    ['t', { type: 'transport', selectedCandidatePairId: 'p', bytesReceived: (bytes += 100) }],
    ['p', { id: 'p', type: 'candidate-pair', ...pair }],
  ]);
  for (let i = 0; i < 300; i += 1) {
    t.mock.timers.tick(100);
    if (i >= 8) pair = { availableOutgoingBitrate: 130_000, currentRoundTripTime: i % 50 < 25 ? 0.14 : 0.036 };
    await media.poll();
    assert.notEqual(media.videoTx.sender.getParameters().encodings[0].active, false, `at ${i / 10} s`);
  }
});

/** Seconds the camera stays off after three seconds at `low`. The estimate grows only while the
 * camera is sent: a shared screen standing still does not move it. */
function offAfterDip(low, sending) {
  const gate = new UplinkGate();
  let estimate = 1_000_000;
  let off = 0;
  for (let now = 1000; now < 601_000; now += 100) {
    if (now > 10_000 && now < 13_000) estimate = low;
    else if (gate.camera) estimate = Math.min(1_000_000, estimate * 1.0077);
    gate.update(estimate, now, sending);
    if (!gate.camera) off += 0.1;
  }
  return off;
}

test('a short dip does not cost the camera for long, with no screen shared', () => {
  for (const low of [60_000, 100_000, 130_000]) {
    const off = offAfterDip(low, { camera: true, screen: false });
    assert.ok(off < 30, `dip to ${low}: camera off ${off.toFixed(0)} s`);
  }
});

test('a short dip with a screen shared is recovered from too', () => {
  for (const low of [60_000, 100_000]) {
    const off = offAfterDip(low, { camera: true, screen: true });
    assert.ok(off < 60, `dip to ${low}: camera off ${off.toFixed(0)} s`);
  }
});

test('with no video to send there is nothing to give up', () => {
  const gate = new UplinkGate();
  for (let now = 1000; now < 30_000; now += 100) gate.update(30_000, now, { camera: false, screen: false });
  assert.ok(gate.camera && gate.screen);
});

/** Enough of a peer connection for `start` to set up its senders. */
function voiceSender() {
  const made = [];
  class Peer {
    addTransceiver() {
      const sender = { track: null, replaceTrack: async () => {}, getParameters: () => ({}), setParameters: async () => {} };
      made.push(sender);
      return { sender, mid: String(made.length - 1) };
    }
    async createOffer() { return { type: 'offer', sdp: '' }; }
    async setLocalDescription(d) { this.localDescription = d; }
    close() {}
  }
  return { Peer, made };
}

async function startedWith(t, globals) {
  const before = Object.fromEntries(Object.keys(globals).map((k) => [k, globalThis[k]]));
  Object.assign(globalThis, globals);
  t.after(() => Object.assign(globalThis, before));
  const { Peer, made } = voiceSender();
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: Peer });
  t.after(() => media.close());
  await media.start({});
  return made[0];
}

class Transform {
  constructor(worker) { this.worker = worker; }
}

/** A redundancy worker that says nothing until the test does it for it. */
function idleWorker() {
  const made = [];
  class Worker {
    constructor() { made.push(this); }
    terminate() { this.terminated = true; }
    postMessage() {}
  }
  return { Worker, made };
}

test('a connection closed while it starts leaves no timer behind', async (t) => {
  const interval = t.mock.method(globalThis, 'setInterval', () => 0);
  const { Peer } = voiceSender();
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: Peer });
  const started = media.start({});
  media.close();
  await started;
  assert.equal(interval.mock.callCount(), 0);
});

test('the uplink voice is protected without being asked for, once the worker says it runs', async (t) => {
  const { Worker, made } = idleWorker();
  const audio = await startedWith(t, { Worker, RTCRtpScriptTransform: Transform });
  // Until then a worker that never loads would swallow every frame.
  assert.equal(audio.transform, undefined);
  made[0].onmessage({ data: 'ready' });
  assert.ok(audio.transform instanceof Transform);
});

test('a redundancy worker that fails to load or dies leaves plain audio, and says so once', async (t) => {
  const { Worker, made } = idleWorker();
  const before = [globalThis.Worker, globalThis.RTCRtpScriptTransform];
  Object.assign(globalThis, { Worker, RTCRtpScriptTransform: Transform });
  t.after(() => Object.assign(globalThis, { Worker: before[0], RTCRtpScriptTransform: before[1] }));
  for (const loads of [false, true]) {
    const { Peer, made: senders } = voiceSender();
    const logged = [];
    const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: Peer, log: (what) => logged.push(what) });
    t.after(() => media.close());
    await media.start({});
    const worker = made.at(-1);
    if (loads) worker.onmessage({ data: 'ready' });
    worker.onerror({});
    worker.onerror({});
    worker.onmessage({ data: 'ready' });
    assert.ok(!senders[0].transform, `loads: ${loads}`);
    assert.ok(worker.terminated);
    assert.deepEqual(logged, ['no-uplink-protection']);
  }
});

test('a worker that is ready only after the voice flows is not attached outside Chromium', async (t) => {
  const { Worker, made } = idleWorker();
  const before = [globalThis.Worker, globalThis.RTCRtpScriptTransform];
  Object.assign(globalThis, { Worker, RTCRtpScriptTransform: Transform });
  t.after(() => Object.assign(globalThis, { Worker: before[0], RTCRtpScriptTransform: before[1] }));
  const { Peer, made: senders } = voiceSender();
  const logged = [];
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: Peer, log: (what, detail) => logged.push([what, detail.error]) });
  t.after(() => media.close());
  await media.start({});
  media.pc.connectionState = 'connected';
  made[0].onmessage({ data: 'ready' });
  assert.equal(senders[0].transform, undefined);
  assert.ok(made[0].terminated);
  assert.deepEqual(logged, [['no-uplink-protection', 'late']]);
});

test('a connection closed while the worker loads is left alone', async (t) => {
  const { Worker, made } = idleWorker();
  const before = [globalThis.Worker, globalThis.RTCRtpScriptTransform];
  Object.assign(globalThis, { Worker, RTCRtpScriptTransform: Transform });
  t.after(() => Object.assign(globalThis, { Worker: before[0], RTCRtpScriptTransform: before[1] }));
  const { Peer, made: senders } = voiceSender();
  const logged = [];
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: Peer, log: (what) => logged.push(what) });
  await media.start({});
  media.close();
  made[0].onmessage({ data: 'ready' });
  made[0].onerror({});
  assert.equal(senders[0].transform, undefined);
  assert.deepEqual(logged, []);
});

test('a browser or page that cannot run the worker sends the voice as it is', async (t) => {
  const none = await startedWith(t, { Worker: undefined, RTCRtpScriptTransform: undefined });
  assert.equal(none.transform, undefined);
  class Refused {
    constructor() { throw new Error('blocked by the content policy'); }
  }
  const blocked = await startedWith(t, { Worker: Refused, RTCRtpScriptTransform: Transform });
  assert.equal(blocked.transform, undefined);
});

/** A sharing connection fed one stats reading a second: `sharp` and `slow` pictures encoded in each. */
async function sharing(tracks = {}) {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: senders(2) });
  await media.start({ share: { contentHint: '' }, ...tracks });
  media.close();
  media.shareTx.mid = '2';
  let now = 0;
  let sharp = 0;
  let slow = 0;
  const light = () => media.shareTx.sender.getParameters().encodings[0].active;
  const run = (seconds, perSharp, perSlow, available) => {
    for (let i = 0; i < seconds; i += 1) {
      sharp += perSharp;
      slow += perSlow;
      media.watchShare([{ mid: '2', rid: 'h', framesEncoded: sharp }, { mid: '2', rid: 'l', framesEncoded: slow }], { availableOutgoingBitrate: available }, (now += 1000));
    }
  };
  /** Seconds of a roomy uplink until both qualities are sent again. */
  const wait = () => {
    let seconds = 0;
    for (; !light() && seconds < 300; seconds += 1) run(1, 15, 0, 2_000_000);
    return seconds;
  };
  /** The browser stops the sharp quality. */
  const squeeze = () => run(14, 0, 3, 450_000);
  return { media, light, run, wait, squeeze };
}

test('the sharp screen quality goes alone where the browser cannot send both', async () => {
  const { light, run } = await sharing();
  run(20, 15, 3, 2_000_000);
  run(20, 0, 0, 100_000); // a still screen
  assert.equal(light(), true);
  // A lone sharp picture now and then, as a browser lets through, changes nothing.
  run(3, 0, 1, 450_000);
  run(1, 1, 1, 450_000);
  run(10, 0, 1, 450_000);
  assert.equal(light(), false);
  run(60, 12, 0, 450_000);
  assert.equal(light(), false);
  // A 1 Mbit/s uplink: Chrome still cannot send both over it, though it has room for more than one.
  run(60, 15, 0, 970_000);
  assert.equal(light(), false);
  run(20, 15, 0, 1_500_000);
  assert.equal(light(), true);
});

test('on an uplink with room for nothing else the light screen quality stays', async () => {
  const { light, run } = await sharing();
  run(60, 0, 2, 270_000);
  assert.equal(light(), true);
  run(14, 0, 3, 450_000);
  assert.equal(light(), false);
});

test('a browser that refuses scalability modes is still given a call, with its limits set', async () => {
  // As one WebKit build does: naming a mode fails the whole sender, or the whole change.
  const named = (encodings) => encodings.some((e) => 'scalabilityMode' in e);
  const Refusing = class extends senders(2) {
    addTransceiver(kind, init) {
      if (named(init.sendEncodings || [])) throw new DOMException('unsupported', 'OperationError');
      const transceiver = super.addTransceiver(kind, init);
      const set = transceiver.sender.setParameters;
      transceiver.sender.setParameters = async (next) => (named(next.encodings) ? Promise.reject(new Error('unsupported')) : set(next));
      return transceiver;
    }
  };
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: Refusing });
  await media.start({ share: { contentHint: '' } });
  media.close();
  assert.equal(media.pc.transceivers.length, 3);
  for (const { sender } of [media.videoTx, media.shareTx]) assert.ok(sender.getParameters().encodings.every((e) => e.maxBitrate > 0));
});

test('both screen qualities are tried again soon, and later only while they keep failing', async () => {
  const { media, run, wait, squeeze } = await sharing();
  squeeze();
  const first = wait();
  assert.ok(first <= 10, `first wait ${first} s`);
  squeeze(); // it did not last
  const second = wait();
  assert.ok(second > first + 4, `second wait ${second} s`);
  run(200, 15, 3, 2_000_000); // it lasted
  squeeze();
  assert.ok(wait() <= 10, 'a long success was not remembered');
  squeeze();
  wait();
  squeeze();
  media.moved('change'); // another network
  assert.ok(wait() <= 10, 'the old network still counted');
});

test('a camera that is on takes its share of the room both screen qualities need', async () => {
  const { media, light, run, squeeze } = await sharing({ video: {} });
  squeeze();
  run(60, 15, 0, 1_500_000);
  assert.equal(light(), false);
  media.tracks.video = null;
  run(20, 15, 0, 1_500_000);
  assert.equal(light(), true);
});

test('a browser that says nothing of its uplink loses the light quality only when the sharp one stops', async () => {
  const { light, run, squeeze } = await sharing();
  run(20, 9, 2, undefined);
  assert.equal(light(), true);
  squeeze();
  assert.equal(light(), false);
  run(60, 9, 0, undefined); // nothing says there is room again
  assert.equal(light(), false);
});

test('an answer says when this page plays voice without the voice channel', async () => {
  const sent = [];
  class Pc {
    async setRemoteDescription() {}
    async createAnswer() { return { type: 'answer', sdp: sdp(['v=0', 'm=audio 9 X 111', 'a=mid:s']) }; }
    async setLocalDescription(description) { this.localDescription = description; }
  }
  const media = new MediaConnection({ iceServers: [], send: (message) => sent.push(message), onChange: () => {}, onFailed: () => {}, PeerConnection: Pc });
  const receiver = { transform: null };
  media.receiving.set('s', { track: { kind: 'audio' }, receiver });
  await media.signal({ type: 'offer', sdp: 'x' });
  assert.ok(sent.at(-1).sdp.endsWith('\r\na=x-omnirtc-plain-voice\r\n'));
  // The channel takes the receiver's frames as soon as the application hands it over.
  receiver.transform = {};
  await media.signal({ type: 'offer', sdp: 'x' });
  assert.ok(!sent.at(-1).sdp.includes('plain-voice'));
});

test('the screen goes out in AV1 only from a browser it was measured in', () => {
  const brands = (version) => [{ brand: 'Not A Brand', version: '99' }, { brand: 'Chromium', version }];
  assert.deepEqual(screenCodecs(brands('159')), ['av1', 'vp8', 'rtx']);
  assert.deepEqual(screenCodecs(brands('120')), ['vp8', 'rtx']);
  // Firefox and Safari name no brands.
  assert.deepEqual(screenCodecs(undefined), ['vp8', 'rtx']);
});

const videoSection = (mid, pts) => [`m=video 9 X ${pts}`, `a=mid:${mid}`, 'a=rtpmap:45 AV1/90000', 'a=rtpmap:96 VP8/90000'];

test('the first codec named for a section is the one in use, after a restart too', () => {
  const av1 = sdp(['v=0', ...videoSection('s', '45 96'), 'a=setup:passive', 'a=simulcast:recv l;h']);
  const vp8 = sdp(['v=0', ...videoSection('s', '96'), 'a=setup:actpass']);
  assert.equal(firstCodec(av1, 's'), 'av1');
  assert.equal(firstCodec(vp8, 's'), 'vp8');
  assert.equal(firstCodec(vp8, 'x'), undefined);
  assert.equal(firstCodec('', 's'), undefined);
  const answer = restartAnswer(av1, vp8, sdp(['v=0', 'm=video', 'a=mid:s']));
  assert.equal(firstCodec(answer, 's'), 'vp8');
  assert.ok(answer.includes('a=simulcast:recv l;h'));
});

/** A publisher's connection with a two-quality screen sender whose parameters are kept. */
function screenSender() {
  const media = new MediaConnection({ iceServers: [], send: () => true, onChange: () => {}, onFailed: () => {}, PeerConnection: class {} });
  const sender = () => {
    let parameters = { encodings: [{ rid: 'l' }, { rid: 'h' }] };
    return { getParameters: () => structuredClone(parameters), setParameters: async (p) => { parameters = p; }, track: {} };
  };
  media.videoTx = { sender: sender() };
  media.audioTx = { sender: sender() };
  media.shareTx = { mid: 's', sender: sender() };
  return media;
}

test('in AV1 the screen is one sharp quality; in VP8 the two of before', () => {
  const media = screenSender();
  const sent = () => media.shareTx.sender.getParameters().encodings;
  media.screenAv1 = true;
  media.sendParameters();
  assert.deepEqual(sent().map((e) => e.active), [false, true]);
  assert.equal(sent()[1].maxBitrate, 100_000);
  media.screenAv1 = false;
  media.sendParameters();
  assert.deepEqual(sent().map((e) => e.active), [true, true]);
  assert.equal(sent()[1].maxBitrate, 1_200_000);
});

test('a slow quality that came back beside the AV1 one is switched off again', () => {
  const media = screenSender();
  const sender = media.shareTx.sender;
  media.screenAv1 = true;
  media.sendParameters();
  media.keepOneQuality();
  assert.equal(sender.getParameters().encodings[0].active, false);
  const changed = sender.getParameters();
  changed.encodings[0].active = true;
  sender.setParameters(changed);
  media.keepOneQuality();
  assert.equal(sender.getParameters().encodings[0].active, false);
});

test('a decoder that cannot keep up with an AV1 screen asks once for another codec', (t) => {
  t.after(() => { MediaConnection.cannotPlayAv1 = false; });
  const asked = [];
  const media = screenSender();
  media.send = (message) => asked.push(message.type);
  media.manifest.set('r', { kind: 'screen_share' });
  const stats = new Map([['c', { mimeType: 'video/AV1' }]]);
  const report = (frames, decoded, seconds) => [{ kind: 'video', mid: 'r', codecId: 'c', framesReceived: frames, framesDecoded: decoded, totalDecodeTime: seconds }];
  // Keeping up, then a still screen, then one bad window: nothing.
  media.watchDecoding(stats, report(0, 0, 0), 0);
  media.watchDecoding(stats, report(40, 40, 0.4), 4000);
  media.watchDecoding(stats, report(42, 40, 0.4), 8000);
  media.watchDecoding(stats, report(62, 41, 0.4), 12_000);
  media.watchDecoding(stats, report(82, 61, 0.6), 16_000);
  assert.deepEqual(asked, []);
  media.watchDecoding(stats, report(102, 62, 0.6), 20_000);
  media.watchDecoding(stats, report(122, 63, 0.6), 24_000);
  assert.deepEqual(asked, ['subscribe']);
  assert.match(media.sayWhatCannotBePlayed('v=0\r\n'), /a=x-omnirtc-no-av1/);
  media.watchDecoding(stats, report(200, 63, 0.6), 30_000);
  assert.deepEqual(asked, ['subscribe']);
});

test('a camera is capped only while heavy loss keeps a queue in the sender, and freed at once when it heals', () => {
  const queue = new SendQueue();
  let now = 0;
  let delay = 0;
  let packets = 0;
  // A second of sending in which each packet waited `each` seconds.
  const second = (each, lost) => {
    now += 1000;
    delay += each * 50;
    packets += 50;
    return queue.update([{ kind: 'video', totalPacketSendDelay: delay, packetsSent: packets }], now, lost);
  };
  second(0, 0);
  for (let i = 0; i < 5; i++) second(2, 0.02);
  assert.equal(queue.capped, false, 'a narrow link without loss keeps its camera');
  second(2, 0.3);
  assert.equal(queue.capped, false, 'one long second is not a queue');
  second(2, 0.3);
  assert.equal(queue.capped, true);
  second(0.05, 0.3);
  assert.equal(queue.capped, true, 'not lifted while the loss goes on');
  assert.equal(second(0.05, 0), true);
  assert.equal(queue.capped, false);
});

test('voices held long on a calm link are said to the server in one message a second', (t) => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const said = [];
  const media = new MediaConnection({ iceServers: [], send: (message) => said.push(message), onChange: () => {}, onFailed: () => {}, PeerConnection: class {} });
  const voice = { type: 'inbound-rtp', kind: 'audio', mid: '0', jitter: 0.005, jitterBufferDelay: 0, jitterBufferEmittedCount: 0 };
  /** 100 ms polls of a voice held `held` seconds. */
  const run = (ms, held, jitter = 0.005) => {
    for (let passed = 0; passed < ms; passed += 100) {
      t.mock.timers.tick(100);
      voice.jitterBufferEmittedCount += 4800;
      voice.jitterBufferDelay += 4800 * held;
      media.watchHeld([{ ...voice, jitter }, { ...voice, jitter, mid: '1' }], Date.now());
    }
  };
  run(5000, 0.04);
  assert.equal(said.length, 0);
  run(2000, 0.4, 0.06);
  run(2500, 0.4);
  assert.equal(said.length, 0, 'the link was uneven just now');
  run(2000, 0.4);
  assert.ok(said.length >= 1 && said.length <= 2, `${said.length}`);
  assert.deepEqual(said.at(-1), { type: 'answer', sdp: 'a=x-omnirtc-held:0 400\r\na=x-omnirtc-held:1 400\r\n' });
});

test('voice goes without its copies only on an uplink under what they take, with a queue standing on it', () => {
  const lean = new LeanVoice();
  let now = 1000;
  /** Whether it turns within `ms` of 100 ms polls; stops at the turn. */
  const turns = (ms, estimate, rtt) => {
    for (const until = now + ms; now < until; now += 100) if (lean.update(estimate, rtt, now)) return true;
    return false;
  };
  assert.equal(turns(5000, 70_000, 0.04), false, 'loss alone leaves the round trip short');
  assert.equal(turns(5000, 300_000, 1), false);
  assert.equal(turns(1000, 70_000, 1), true);
  assert.equal(lean.on, true);
  assert.equal(turns(10_000, 90_000, 0.05), false, 'the queue gone is not the link grown');
  assert.equal(turns(10_000, 400_000, 0.05), true);
  assert.equal(lean.on, false);
});
