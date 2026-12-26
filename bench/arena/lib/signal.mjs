// The known audio and picture codes, shared by the sending page, the receiving page and the
// analysis. Audio: a voice-like hum plus one of 12 tones that changes every 40 ms in a fixed
// pseudo-random order, so a received stretch can be told apart from the one before it.
export const SYMBOLS = 12;
export const SLOT_MS = 40;
// Talker `band` has its own twelve tones (500-2150, 2400-4050, 4300-5950 Hz), so that several
// talkers can be told apart even when a contestant mixes them into one stream.
export const BANDS = 3;
export const toneHz = (s, band = 0) => 500 + 150 * s + 1900 * band;

/** The symbol of every slot; no two neighbours are equal. */
export function sequence(n, seed = 1) {
  let state = seed >>> 0;
  const next = () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const out = [];
  let last = -1;
  for (let i = 0; i < n; i++) {
    let s = Math.floor(next() * (SYMBOLS - 1));
    if (last >= 0 && s >= last) s++;
    s %= SYMBOLS;
    out.push(s);
    last = s;
  }
  return out;
}

export function synthesize(rate, seconds, seed = 1, band = 0) {
  const slot = (rate * SLOT_MS) / 1000;
  const slots = Math.floor((seconds * 1000) / SLOT_MS);
  const symbols = sequence(slots, seed);
  const pcm = new Float32Array(slots * slot);
  let phase = 0;
  for (let i = 0; i < pcm.length; i++) {
    const t = i / rate;
    phase += (2 * Math.PI * toneHz(symbols[Math.floor(i / slot)], band)) / rate;
    // A slow syllable-like swell; never silent, so that every missing piece is a loss.
    const swell = 0.8 + 0.2 * Math.sin(2 * Math.PI * 3.7 * t);
    const hum = band ? 0 : 0.1 * Math.sin(2 * Math.PI * 140 * t) + 0.05 * Math.sin(2 * Math.PI * 280 * t);
    pcm[i] = swell * (0.35 * Math.sin(phase) + hum);
  }
  return pcm;
}

// Picture code: a row of 22 black or white blocks: screen flag, 16-bit frame counter,
// 4-bit check, and a fixed white block.
export const BLOCKS = 22;
export const CODE_W = 616;
const check = (v) => ((v ^ (v >> 4) ^ (v >> 8) ^ (v >> 12) ^ (v >> 16) ^ 0x5) & 15);

export function encodeBits(counter, screen) {
  const value = ((screen ? 1 : 0) << 16) | (counter & 0xffff);
  const bits = [];
  for (let i = 16; i >= 0; i--) bits.push((value >> i) & 1);
  for (let i = 3; i >= 0; i--) bits.push((check(value) >> i) & 1);
  bits.push(1);
  return bits;
}

export function decodeBits(bits) {
  if (bits.length !== BLOCKS || bits[BLOCKS - 1] !== 1) return null;
  let value = 0;
  for (let i = 0; i < 17; i++) value = (value << 1) | bits[i];
  let sum = 0;
  for (let i = 17; i < 21; i++) sum = (sum << 1) | bits[i];
  return sum === check(value) ? { screen: value >> 16 === 1, counter: value & 0xffff } : null;
}
