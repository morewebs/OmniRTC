// The page side of the channel, with the browser around it faked.
import test, { mock } from 'node:test';
import assert from 'node:assert/strict';
import { createVoice } from './engine.js';

mock.timers.enable({ apis: ['setInterval'] });
let worker;
let clock = 1000;
performance.now = () => clock;
Object.assign(globalThis, {
  RTCRtpScriptTransform: class {},
  AudioEncoder: class {},
  AudioDecoder: class {},
  AudioWorkletNode: class {},
  AudioContext: class {
    resume() { return Promise.resolve(); }
    createGain() { return {}; }
    audioWorklet = { addModule: () => new Promise(() => {}) };
    close() { return Promise.resolve(); }
  },
  Worker: class {
    posted = [];
    constructor() { worker = this; }
    postMessage(message) { this.posted.push(message); }
    terminate() {}
  },
});

/** A channel whose relay socket has answered once. */
function open() {
  const sent = [];
  const told = [];
  const socket = { readyState: WebSocket.OPEN, send: (data) => sent.push(data), close() {} };
  const voice = createVoice({ openRelay: () => socket, onPaths: (paths) => told.push(paths) });
  const hear = (message) => socket.onmessage({ data: JSON.stringify(message) });
  hear({ type: 'pong' });
  const relaying = () => worker.posted.findLast((m) => m.type === 'relaying').on;
  return { voice, sent, told, hear, relaying };
}

test('the paths are not reported before media has ever been up', () => {
  const { voice, told } = open();
  // The relay is usually first: it must not read as a broken media path.
  assert.deepEqual(told, []);
  voice.setMediaUp(true);
  voice.setMediaUp(false);
  assert.deepEqual(told, [{ media: true, relay: true }, { media: false, relay: true }]);
  voice.close();
});

test('asking for a quiet speaker does not send my own voice twice', () => {
  const { voice, sent, hear, relaying } = open();
  voice.setMediaUp(true);
  // Somebody stopped coming over media, muted perhaps: ask for them, and for nothing else.
  worker.onmessage({ data: { type: 'paths', missing: true, failing: false } });
  assert.equal(sent.at(-1), '{"type":"want","relay":true}');
  assert.equal(relaying(), false);
  // Mine goes over the relay when they ask for it, or once my path is proven broken.
  hear({ type: 'send_relay', on: true });
  assert.equal(relaying(), true);
  hear({ type: 'send_relay', on: false });
  worker.onmessage({ data: { type: 'paths', missing: true, failing: true } });
  assert.equal(relaying(), true);
  voice.close();
});

const tick = (ms) => {
  for (let at = 0; at < ms; at += 200) {
    clock += 200;
    mock.timers.tick(200);
  }
};

/** A channel whose relay sockets are kept; the first has answered and then says nothing more. */
function moved() {
  const sockets = [];
  const voice = createVoice({
    openRelay: () => {
      const socket = { readyState: WebSocket.OPEN, send() {}, close() { this.readyState = WebSocket.CLOSED; } };
      sockets.push(socket);
      return socket;
    },
  });
  clock += 100;
  sockets[0].onmessage({ data: '{"type":"pong"}' });
  tick(1200);
  assert.equal(sockets.length, 2, 'a replacement is raced');
  return { voice, sockets };
}

test('another relay socket is tried when the replacement fails and the old one stays dead', () => {
  const { voice, sockets } = moved();
  // The new network is not up yet.
  sockets[1].readyState = WebSocket.CLOSED;
  sockets[1].onclose();
  tick(2000);
  assert.ok(sockets.length > 2, `only ${sockets.length} sockets ever opened`);
  voice.close();
});

test('a replacement that hangs is given up, and one that is only slow is kept', () => {
  const { voice, sockets } = moved();
  tick(3000);
  assert.equal(sockets.length, 2, 'a slow link takes seconds to open a socket');
  tick(4000);
  assert.equal(sockets.length, 3);
  assert.equal(sockets[1].readyState, WebSocket.CLOSED);
  voice.close();
});

test('a browser without what the channel needs gets one that stays out of the way', async () => {
  const { RTCRtpScriptTransform } = globalThis;
  delete globalThis.RTCRtpScriptTransform;
  let opened = 0;
  const voice = createVoice({ openRelay: () => { opened += 1; return {}; } });
  const [sender, receiver] = [{}, {}];
  await voice.ready;
  voice.setTrack({});
  voice.useSender(sender);
  voice.useReceiver(receiver, 'a', 'them');
  voice.setMediaUp(true);
  voice.setOutputDevice('');
  assert.deepEqual((await voice.stats()).speakers, {});
  voice.close();
  assert.equal(opened, 0);
  assert.deepEqual([sender, receiver], [{}, {}], 'the browser plays and sends the voice itself');
  globalThis.RTCRtpScriptTransform = RTCRtpScriptTransform;
});
