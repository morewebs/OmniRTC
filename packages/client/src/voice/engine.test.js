// The page side of the channel, with the browser around it faked.
import test, { mock } from 'node:test';
import assert from 'node:assert/strict';
import { createVoice } from './engine.js';

mock.timers.enable({ apis: ['setInterval'] });
let worker;
Object.assign(globalThis, {
  AudioContext: class {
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
