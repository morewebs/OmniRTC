import assert from 'node:assert/strict';
import test from 'node:test';
import { MediaConnection } from './media.js';
import { restartAnswer } from './sdp.js';
import { SignalSocket } from './socket.js';
import { UplinkGate } from './uplink.js';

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
