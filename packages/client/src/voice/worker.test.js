// The worker itself, with the browser around it faked.
import test, { mock } from 'node:test';
import assert from 'node:assert/strict';
import { Encoder, parse } from './fec.js';

let now = 1000;
mock.method(performance, 'now', () => now);
mock.timers.enable({ apis: ['setInterval'] });
const posted = [];
Object.assign(globalThis, {
  postMessage: (message) => posted.push(message),
  onmessage: null,
  onrtctransform: null,
  AudioDecoder: class {
    configure() {}
    decode() {}
  },
});
await import('./worker.js');

const tell = (data) => globalThis.onmessage({ data });
/** An encoded transform of the worker; returns a function that pushes one frame through it. */
function transform(options) {
  const readable = new TransformStream();
  const out = [];
  globalThis.onrtctransform({
    transformer: { options, readable: readable.readable, writable: new WritableStream({ write: (frame) => void out.push(frame) }) },
  });
  const writer = readable.writable.getWriter();
  return async (data) => {
    await writer.write({ data: data.slice().buffer, getMetadata: () => ({ mimeType: 'audio/red' }) });
    await new Promise(setImmediate);
    return out.splice(0).map((frame) => new Uint8Array(frame.data));
  };
}

// One earlier frame in front of the primary, the way a browser writes redundant audio.
const red = (frame) => Uint8Array.from([0xef, 0x0f, 0, 3, 0x6f, 0x48, 9, 9, ...frame]);
const opus = Uint8Array.of(0x48, 1, 2, 3);

test('redundant audio is protected, relayed and received', async () => {
  const send = transform({ direction: 'send' });
  tell({ type: 'relaying', on: true });
  const [sent] = await send(red(opus));
  assert.equal(sent[0], 0x6f, 'still redundant audio, without the copies');
  assert.ok(parse(sent.subarray(1)), 'our packet is inside');
  assert.ok(parse(posted.find((m) => m.type === 'relay').packet), 'and goes to the relay');

  tell({ type: 'speaker', mid: '1', id: 'a' });
  const receive = transform({ direction: 'recv', mid: '1' });
  const packet = new Encoder().pack(opus, 0, 8);
  assert.deepEqual(await receive(Uint8Array.of(0x6f, ...packet)), [], 'kept from the browser');
  assert.ok(posted.some((m) => m.type === 'media'));
  // The watch works on it: silence on media asks for the relay.
  now += 200;
  mock.timers.tick(40);
  assert.deepEqual(posted.findLast((m) => m.type === 'paths'), { type: 'paths', missing: true, failing: false });
});

test('after a mute nothing from before it is repaired under the new numbers', async () => {
  const send = transform({ direction: 'send' });
  // A listener losing packets, so that repairs are sent at all.
  tell({ type: 'report', from: 'b', report: { loss: 0.3, burst: 2, queueMs: 0 } });
  const packets = async (count) => {
    const out = [];
    for (let i = 0; i < count; i++) {
      now += 20;
      const [sent] = await send(red(opus));
      out.push(parse(sent.subarray(1)));
    }
    return out;
  };
  const before = await packets(20);
  assert.ok(before.at(-1).repairs.length > 0);
  now += 3000;
  // The numbering moves on over the silence; earlier frames would be rebuilt inside it and
  // played, ahead of what is being said now.
  const after = await packets(3);
  assert.deepEqual(after.map((p) => p.window), [0, 1, 2]);
});
