// Redundant audio (RFC 2198) as an encoded transform sees it when `red` was negotiated: the frame
// sits behind block headers and copies of earlier frames, so our packet has to go inside.
import { parse } from './fec.js';

/** The primary block of a RED payload, or null if `data` cannot be one. */
export function unwrap(data) {
  let at = 0;
  let copies = 0;
  while (data[at] & 0x80) {
    copies += ((data[at + 2] & 3) << 8) | data[at + 3];
    at += 4;
  }
  const start = at + 1 + copies;
  return start < data.length ? { pt: data[at], frame: data.subarray(start) } : null;
}

/** A RED payload with no copies. */
export function wrap(pt, frame) {
  const out = new Uint8Array(1 + frame.length);
  out[0] = pt;
  out.set(frame, 1);
  return out;
}

/** Whether an encoded frame is a RED payload. Never guessed from the bytes: Opus can look like it. */
export function isRed(metadata, redTypes) {
  return metadata.mimeType ? /\/red$/i.test(metadata.mimeType) : redTypes.includes(metadata.payloadType);
}

/**
 * What to send for one encoded frame: its Opus frame passed through `protect`, in the same
 * wrapper. The browser's copies are dropped, ours cover them; an unprotected frame keeps them.
 */
export function repack(data, red, protect) {
  const block = red ? unwrap(data) : null;
  const frame = block ? block.frame : data;
  const packet = protect(frame);
  if (packet === frame) return data;
  return block ? wrap(block.pt, packet) : packet;
}

/** Our packet in what arrived, bare or as a RED primary; null for anyone else's. */
export function ours(data) {
  if (parse(data)) return data;
  const block = unwrap(data);
  return block && parse(block.frame) ? block.frame : null;
}

const MAX_PAYLOAD = 1000; // Chromium breaks on a larger audio payload written by a transform

/**
 * Distances back of the copies worth sending at this loss (0..1); none at 2% and below. A receiver
 * report does not say whether losses come in bursts, as the server knows for its listeners, so the
 * distant copy a burst needs is used as soon as loss is more than light.
 */
export function copiesFor(loss) {
  if (loss <= 0.02) return [];
  return loss > 0.06 ? [1, 2, 3, 12] : [1, 2];
}

// Extra copies on a link too narrow for them lose more than they repair, and nobody says how wide
// the link is. So they are added one per report, and taken away for a trial when they seem to hurt.
const QUEUE_S = 0.2; // round trip grown this much over the recent best: a queue is building
const MORE_LOSS = 0.15; // loss grown this much over what it was without the extra copies
const RTT_MEMORY = 30; // reports: long enough to see under a queue, short enough to forget a path
const TRIAL = 5; // reports without extra copies that show whether they were the cause
const STAY_OFF = 30; // reports to stay without them if so; doubles each time
const MAX_STAY_OFF = 480;
// Voice and its copies take at most this share of an uplink that carries video as well: lost to a
// full queue, more copies only fill it further. In bit/s, by what each costs with its headers.
const VOICE_SHARE = 0.45;
const VOICE_BPS = 45_000;
const COPY_BPS = 35_000;
const mean = (values) => values.reduce((sum, v) => sum + v, 0) / values.length;

/** The `redundancy` option of MediaConnection: more earlier frames in each packet of a lossy uplink. */
export class Redundancy {
  constructor() {
    this.history = []; // { timestamp, frame }, newest last
    this.redTypes = [];
    this.lean = false; // send no copy at all, the browser's own included
    this.reset();
  }

  /** Forget what was learned about the path. */
  reset() {
    this.loss = 0;
    this.distances = [];
    this.rtts = [];
    this.with = []; // recent loss with extra copies, and without
    this.without = [];
    this.off = 0; // reports left without them
    this.harm = null; // on trial: the loss that started it
    this.stayOff = STAY_OFF;
  }

  /**
   * What the server reports about our stream: loss 0..1 and the round trip in seconds. `room` is
   * the uplink in bit/s where it is known.
   */
  report({ loss, rtt, redTypes, room = Infinity }) {
    this.redTypes = redTypes;
    this.loss = loss > this.loss ? loss : this.loss * 0.7 + loss * 0.3;
    this.rtts.push(rtt || Infinity);
    if (this.rtts.length > RTT_MEMORY) this.rtts.shift();
    const queued = rtt - Math.min(...this.rtts) > QUEUE_S;
    const sending = this.distances.length > 0;
    const seen = sending ? this.with : this.without;
    seen.push(loss);
    if (seen.length > 3) seen.shift();
    if (this.off) {
      // The end of a trial: the queue gone or the loss down means it was us.
      if (!--this.off && this.harm !== null) {
        if (!queued && mean(this.without) < this.harm - 0.05) {
          this.off = this.stayOff;
          this.stayOff = Math.min(this.stayOff * 2, MAX_STAY_OFF);
        }
        this.harm = null;
      }
    } else if (sending && (queued || (this.with.length === 3 && mean(this.with) > mean(this.without) + MORE_LOSS))) {
      this.off = TRIAL;
      this.harm = queued ? Infinity : mean(this.with);
      this.with = [];
    }
    const wanted = queued || this.off ? [] : copiesFor(this.loss);
    const fit = Math.max(0, Math.floor((room * VOICE_SHARE - VOICE_BPS) / COPY_BPS));
    this.distances = wanted.slice(0, Math.min(fit, Math.max(2, this.distances.length + 1)));
  }

  /** The payload to send for `data`, which is left alone unless it is redundant audio. */
  frame(data, metadata, timestamp) {
    const block = isRed(metadata, this.redTypes) ? unwrap(data) : null;
    if (!block) return data;
    let out = this.distances.length ? this.build(block, timestamp) : data;
    if (this.lean) out = wrap(block.pt, block.frame);
    this.history.push({ timestamp, frame: block.frame.slice() });
    if (this.history.length > 16) this.history.shift();
    return out;
  }

  build({ pt, frame }, timestamp) {
    const copies = [];
    let size = 1 + frame.length;
    for (const distance of this.distances) {
      const past = this.history.at(-distance);
      if (!past) break;
      const offset = (timestamp - past.timestamp) >>> 0;
      // What the block header can say: 14 bits of timestamp offset and 10 of length.
      if (!offset || offset > 16383 || past.frame.length > 1023 || size + past.frame.length + 4 > MAX_PAYLOAD) continue;
      size += past.frame.length + 4;
      copies.unshift({ offset, frame: past.frame });
    }
    const out = new Uint8Array(size);
    let at = 0;
    for (const { offset, frame: { length } } of copies) {
      out.set([0x80 | pt, offset >> 6, ((offset << 2) | (length >> 8)) & 255, length & 255], at);
      at += 4;
    }
    out[at++] = pt;
    for (const part of [...copies.map((c) => c.frame), frame]) {
      out.set(part, at);
      at += part.length;
    }
    return out;
  }
}
