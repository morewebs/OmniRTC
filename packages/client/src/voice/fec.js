// OmniRTC voice packet: an ordinary Opus packet whose padding carries a sliding-window erasure code
// (RFC 6716 3.2.5 padding, RFC 8681 idea). A plain WebRTC receiver skips the padding and plays
// the frame; ours also rebuilds lost frames. Not cryptography: DTLS/SRTP and TLS do that.
const MAGIC = 0xf7;
export const MAX_WINDOW = 48;
// Chromium breaks on a larger audio payload written by a transform; the RED byte takes one.
const MAX_PACKET = 999;

const EXP = new Uint8Array(512);
const LOG = new Uint8Array(256);
for (let i = 0, x = 1; i < 255; i++) {
  EXP[i] = EXP[i + 255] = x;
  LOG[x] = i;
  x <<= 1;
  if (x & 256) x ^= 0x11d;
}
const inv = (a) => EXP[255 - LOG[a]];

/** target ^= factor * source over GF(256). */
function addScaled(target, source, factor) {
  const f = LOG[factor];
  for (let i = 0; i < source.length; i++) if (source[i]) target[i] ^= EXP[f + LOG[source[i]]];
}

/** Coefficient of frame `seq` in repair `index` of packet `packet`: both ends derive it. */
function coefficient(packet, index, seq) {
  let h = Math.imul((packet << 16) ^ (index << 8) ^ (seq & 0xffff) ^ 0x5bd1e995, 0x2c1b3c6d);
  h = Math.imul(h ^ (h >>> 15), 0x297a2d39);
  return ((h ^ (h >>> 16)) >>> 0) % 255 + 1;
}

// A coded symbol is the frame with its length in front, so a rebuilt frame knows its size.
function symbol(frame) {
  const s = new Uint8Array(frame.length + 2);
  s[0] = frame.length >> 8;
  s[1] = frame.length & 255;
  s.set(frame, 2);
  return s;
}

export class Encoder {
  constructor(seq = 0) {
    this.seq = seq;
    this.history = [];
  }

  /**
   * Move the numbering on over `frames` never sent. A repair names earlier frames by their distance,
   * so what was kept from before would be rebuilt inside the hole and played late: it is dropped.
   */
  skip(frames) {
    this.seq = (this.seq + frames) & 0xffff;
    this.history = [];
  }

  /** `frame` is one single-frame Opus packet (TOC code 0); returns the packet to send. */
  pack(frame, repairs, window) {
    const seq = this.seq;
    this.seq = (this.seq + 1) & 0xffff;
    const past = this.history.slice(-Math.min(window, MAX_WINDOW));
    const width = past.reduce((max, s) => Math.max(max, s.length), 0);
    // 12 bytes is the most our header and the padding lengths take.
    const fit = Math.max(0, Math.floor((MAX_PACKET - frame.length - 12) / (width + 2)));
    const count = past.length ? Math.min(repairs, fit) : 0;
    const extension = new Uint8Array(5 + count * (width + 2));
    extension.set([MAGIC, seq >> 8, seq & 255, past.length, count]);
    let at = 5;
    for (let r = 0; r < count; r++) {
      extension[at++] = width >> 8;
      extension[at++] = width & 255;
      const out = extension.subarray(at, at + width);
      for (let i = 0; i < past.length; i++) {
        addScaled(out, past[i], coefficient(seq, r, (seq - past.length + i) & 0xffff));
      }
      at += width;
    }
    this.history.push(symbol(frame));
    if (this.history.length > MAX_WINDOW) this.history.shift();
    return pad(frame, extension);
  }
}

function pad(frame, extension) {
  const lengths = [];
  let left = extension.length;
  while (left >= 255) {
    lengths.push(255);
    left -= 254;
  }
  lengths.push(left);
  const out = new Uint8Array(1 + 1 + lengths.length + (frame.length - 1) + extension.length);
  out[0] = (frame[0] & 0xfc) | 3;
  out[1] = 0x41; // padding present, one frame
  out.set(lengths, 2);
  out.set(frame.subarray(1), 2 + lengths.length);
  out.set(extension, 2 + lengths.length + frame.length - 1);
  return out;
}

/** Returns null for anything that is not one of our packets. */
export function parse(data) {
  if (data.length < 8 || (data[0] & 3) !== 3 || data[1] !== 0x41) return null;
  let at = 2;
  let padding = 0;
  while (data[at] === 255) {
    padding += 254;
    at++;
  }
  padding += data[at++];
  const start = data.length - padding;
  if (start < at || start + 5 > data.length || data[start] !== MAGIC) return null;
  const frame = new Uint8Array(1 + start - at);
  frame[0] = data[0] & 0xfc;
  frame.set(data.subarray(at, start), 1);
  const seq = (data[start + 1] << 8) | data[start + 2];
  const window = data[start + 3];
  const repairs = [];
  let p = start + 5;
  for (let r = 0; r < data[start + 4]; r++) {
    const width = (data[p] << 8) | data[p + 1];
    p += 2;
    if (width < 2 || p + width > data.length) return null;
    repairs.push(data.slice(p, p + width));
    p += width;
  }
  if (window > MAX_WINDOW) return null;
  return { seq, window, frame, repairs };
}

/** Signed distance a - b between 16-bit sequence numbers, unwrapped. */
export const seqDiff = (a, b) => ((a - b) << 16) >> 16;

export class Decoder {
  constructor() {
    this.reset();
  }

  reset() {
    this.known = new Map(); // unwrapped seq -> symbol
    this.rows = new Map(); // pivot seq -> { c: Map(seq -> coefficient), d: bytes }
    this.guessed = new Set(); // rebuilt, and the packet itself not seen
    this.newest = null;
    this.window = 0; // how far back the newest packet's repairs reach
  }

  unwrap(seq) {
    return this.newest === null ? seq : this.newest + seqDiff(seq, this.newest & 0xffff);
  }

  /** A repair seen for this frame may still be solved: packets still to come cover it too. */
  awaits(seq) {
    if (this.newest - seq >= this.window) return false;
    for (const row of this.rows.values()) if (row.c.has(seq)) return true;
    return false;
  }

  /**
   * Returns every frame that became available, as [{ seq, frame, rebuilt }]. A rebuilt frame whose
   * own packet turns up after all is returned again: it was late, not lost.
   */
  push(data) {
    const packet = parse(data);
    if (!packet) return [];
    let seq = this.unwrap(packet.seq);
    if (this.newest !== null && Math.abs(seq - this.newest) > 500) {
      this.reset();
      seq = packet.seq;
    }
    if (this.newest === null || seq > this.newest) {
      this.newest = seq;
      this.window = packet.window;
    }
    const horizon = this.newest - 2 * MAX_WINDOW;
    for (const k of this.known.keys()) if (k < horizon) this.known.delete(k);
    for (const k of this.guessed) if (k < horizon) this.guessed.delete(k);
    for (const [k, row] of this.rows) if (Math.min(...row.c.keys()) < horizon) this.rows.delete(k);

    const out = [];
    if (seq >= horizon && !this.known.has(seq)) this.learn(seq, symbol(packet.frame), false, out);
    else if (this.guessed.delete(seq)) out.push({ seq, frame: packet.frame, rebuilt: false });
    packet.repairs.forEach((bytes, index) => {
      const c = new Map();
      const d = bytes.slice();
      for (let s = seq - packet.window; s < seq; s++) {
        const factor = coefficient(packet.seq, index, s & 0xffff);
        const have = this.known.get(s);
        if (have) addScaled(d, have.subarray(0, d.length), factor);
        else if (s >= horizon && s >= 0) c.set(s, factor);
        else return; // depends on a frame we can no longer solve for
      }
      this.insert({ c, d }, out);
    });
    return out;
  }

  learn(seq, value, rebuilt, out) {
    this.known.set(seq, value);
    if (rebuilt) this.guessed.add(seq);
    const length = (value[0] << 8) | value[1];
    out.push({ seq, frame: value.slice(2, 2 + length), rebuilt });
    const freed = [];
    for (const [pivot, row] of this.rows) {
      const factor = row.c.get(seq);
      if (!factor) continue;
      row.d = widen(row.d, value.length);
      addScaled(row.d, value, factor);
      row.c.delete(seq);
      if (pivot === seq) {
        this.rows.delete(pivot);
        freed.push(row);
      }
    }
    for (const row of freed) this.insert(row, out);
    this.solve(out);
  }

  /** Gaussian elimination, one equation at a time (reduced row echelon form). */
  insert(row, out) {
    for (const [pivot, other] of this.rows) {
      const factor = row.c.get(pivot);
      if (factor) combine(row, other, factor);
    }
    if (!row.c.size) return;
    const pivot = Math.min(...row.c.keys());
    scale(row, inv(row.c.get(pivot)));
    for (const other of this.rows.values()) {
      const factor = other.c.get(pivot);
      if (factor) combine(other, row, factor);
    }
    this.rows.set(pivot, row);
    this.solve(out);
  }

  solve(out) {
    for (const [pivot, row] of this.rows) {
      if (row.c.size !== 1) continue;
      this.rows.delete(pivot);
      if (!this.known.has(pivot)) this.learn(pivot, row.d, true, out);
      return this.solve(out);
    }
    return undefined;
  }
}

function widen(bytes, length) {
  if (bytes.length >= length) return bytes;
  const wider = new Uint8Array(length);
  wider.set(bytes);
  return wider;
}

function combine(row, other, factor) {
  row.d = widen(row.d, other.d.length);
  addScaled(row.d, other.d, factor);
  for (const [seq, c] of other.c) {
    const next = (row.c.get(seq) || 0) ^ EXP[LOG[factor] + LOG[c]];
    if (next) row.c.set(seq, next);
    else row.c.delete(seq);
  }
}

function scale(row, factor) {
  const d = new Uint8Array(row.d.length);
  addScaled(d, row.d, factor);
  row.d = d;
  for (const [seq, c] of row.c) row.c.set(seq, EXP[LOG[c] + LOG[factor]]);
}
