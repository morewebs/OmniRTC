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
function signalling(t, begin) {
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
  const socket = new SignalSocket({ url: () => 'ws://x', onOpen: () => {}, onMessage: () => {}, onLost: () => {}, WebSocket: Fake });
  return { socket, made, run(ms, each) { for (let passed = 0; passed < ms; passed += 100) { t.mock.timers.tick(100); each?.(passed + 100); } } };
}

// Media can stay silent for a long time while signalling is reachable, only slowly.
for (const patience of [undefined, 4000]) {
  test(`probing again and again does not stop a slow handshake (patience ${patience})`, (t) => {
    const { socket, made, run } = signalling(t, (fake) => setTimeout(() => {
      if (fake.readyState !== 0) return;
      fake.readyState = 1;
      fake.onopen();
    }, 7000));
    socket.connect();
    run(7000, (passed) => { if (passed % 1500 === 0) socket.probe(patience); });
    assert.equal(socket.open, true);
    assert.equal(made.length, 1);
    socket.stop();
  });
}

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
