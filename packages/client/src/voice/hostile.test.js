// Packets come from other people: whatever they hold, decoding must not throw. Seeded, so a
// failure repeats.
import test from 'node:test';
import assert from 'node:assert/strict';
import { Decoder, Encoder, parse } from './fec.js';

function random(seed) {
  let x = seed * 0x9e3779b9 || 1;
  return (n) => {
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
    return (x >>> 0) % n;
  };
}

test('damaged voice packets are refused or decoded, never thrown on', () => {
  for (const seed of [1, 2, 3]) {
    const below = random(seed);
    const encoder = new Encoder(below(65536));
    const decoder = new Decoder();
    for (let i = 0; i < 3000; i++) {
      const frame = Uint8Array.from({ length: 1 + below(60) }, (_, at) => (at ? below(256) : 0x48));
      let packet = encoder.pack(frame, below(4), below(49));
      const kind = below(4);
      if (kind === 0) packet = packet.slice(0, below(packet.length + 1));
      if (kind === 1) for (let n = 0; n <= below(6); n++) packet[below(packet.length)] ^= 1 << below(8);
      if (kind === 2) packet = Uint8Array.from({ length: below(80) }, () => below(256));
      if (below(200) === 0) encoder.seq = below(65536);
      for (const { frame: out } of decoder.push(packet)) assert.ok(out instanceof Uint8Array);
    }
  }
});

test('a header cut short is not a packet', () => {
  // Padding that holds the marker and nothing after it.
  assert.equal(parse(new Uint8Array([0x4b, 0x41, 1, 1, 2, 3, 4, 0xf7])), null);
});
