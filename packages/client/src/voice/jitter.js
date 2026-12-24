// One speaker's jitter buffer: decides, each time the sound card wants more, what to play.
// The delay follows how late frames really become usable (network jitter and repair alike).
const HISTORY_MS = 5000;
const MAX_DELAY_MS = 700; // the furthest behind the link the sound is ever played
const STALE_MS = 1500; // arriving this late says nothing about the link
const REPAIR_WAIT_MS = 300; // a repair slower than this is not worth holding everything back for
const DRIFT = 0.001; // how fast the best-ever trip is forgotten: clocks differ, routes change

export class JitterBuffer {
  constructor() {
    this.stats = { received: 0, rebuilt: 0, played: 0, concealed: 0, late: 0 };
    this.reset();
  }

  reset() {
    this.frames = new Map();
    this.samples = []; // { at, offset, rebuilt }
    this.next = null;
    this.first = null; // oldest frame that came straight from the link
    this.frameMs = 20;
    this.lastArrival = 0;
    this.floor = Infinity;
    this.floorAt = 0;
    this.target = 60;
    // For the report to the speaker.
    this.gap = { first: null, last: null, direct: 0, longest: 0 };
    this.settled = false; // the first report covers the connection starting up
  }

  push(seq, data, now, { rebuilt = false, frameMs = this.frameMs } = {}) {
    if (now - this.lastArrival > 1500) this.reset();
    this.lastArrival = now;
    // Repairs in the first packets reach back before we were listening: that is not lateness.
    if (rebuilt && (this.first === null || seq < this.first)) return;
    this.first ??= seq;
    if (frameMs !== this.frameMs) {
      this.frameMs = frameMs;
      this.samples = [];
    }
    if (!rebuilt) this.observe(seq);
    else this.stats.rebuilt++;
    this.stats.received++;
    const offset = now - seq * this.frameMs;
    // The best trip ever seen, so that a queue that stays is still seen as a queue.
    if (!rebuilt) {
      this.floor = Math.min(this.floor + (now - this.floorAt) * DRIFT, offset);
      this.floorAt = now;
    }
    if (!(offset - this.baseline() > (rebuilt ? REPAIR_WAIT_MS : STALE_MS))) this.samples.push({ at: now, offset, rebuilt });
    while (this.samples.length && now - this.samples[0].at > HISTORY_MS) this.samples.shift();
    if (this.next !== null && seq < this.next) {
      this.stats.late++;
      return;
    }
    this.frames.set(seq, data);
  }

  observe(seq) {
    const g = this.gap;
    // A very long hole is a muted spell or an outage, not packet loss.
    if (g.first !== null && seq - g.last > 100) Object.assign(g, { first: null, last: null, direct: 0 });
    if (g.first === null) g.first = seq;
    else if (seq > g.last) g.longest = Math.max(g.longest, seq - g.last - 1);
    g.last = Math.max(g.last ?? seq, seq);
    g.direct++;
  }

  /** Loss before repair and longest gap since the last call, plus how much delay is queuing up. */
  report() {
    const g = this.gap;
    if (g.first === null || g.last <= g.first) return null;
    const expected = g.last - g.first + 1;
    const direct = this.samples.filter((s) => !s.rebuilt).map((s) => s.offset);
    const recent = direct.slice(-25).sort((a, b) => a - b);
    const out = {
      loss: Math.max(0, 1 - g.direct / expected),
      burst: g.longest,
      queueMs: recent.length ? Math.max(0, recent[recent.length >> 1] - this.floor) : 0,
    };
    this.gap = { first: g.last + 1, last: g.last, direct: 0, longest: 0 };
    const first = !this.settled;
    this.settled = true;
    if (first) return null;
    return out;
  }

  /** The fastest recent trip: what "on time" is measured from. Follows clock drift. */
  baseline() {
    let min = Infinity;
    for (const s of this.samples) if (!s.rebuilt && s.offset < min) min = s.offset;
    return min;
  }

  retarget() {
    const base = this.baseline();
    if (!Number.isFinite(base)) return this.target;
    const late = this.samples.map((s) => s.offset - base).sort((a, b) => a - b);
    const p = late[Math.min(late.length - 1, Math.floor(late.length * 0.98))];
    const wanted = Math.min(MAX_DELAY_MS, Math.max(20, p) + 20);
    // Grow at once, shrink steadily: about 150 ms per second.
    this.target = wanted > this.target ? wanted : Math.max(wanted, this.target - 3);
    return this.target;
  }

  /**
   * action: 'idle' (nobody speaking), 'play' (decode data), 'wait' (cover without moving on),
   * 'lost' (cover and move on). `stretch` is -1 to shorten, +1 to lengthen what is played.
   * `awaited(seq)` says whether a repair for a missing frame is still on its way.
   */
  pull(now, awaited = () => false) {
    if (now - this.lastArrival > 800 && !this.frames.size) return { action: 'idle' };
    const base = this.baseline();
    if (!Number.isFinite(base)) return { action: 'idle' };
    const target = this.retarget();
    if (this.next === null) {
      const first = Math.min(...this.frames.keys());
      if (now - (base + first * this.frameMs) < target) return { action: 'idle' };
      this.next = first;
    }
    // How long after the fastest possible moment the next frame would be heard.
    let delay = now - (base + this.next * this.frameMs);
    // Far behind: drop frames. Less than that is caught up by shortening them, so what a repair
    // brought late is still heard.
    if (delay > Math.max(target + 240, MAX_DELAY_MS)) {
      const skip = Math.floor((delay - target) / this.frameMs);
      this.next += skip;
      delay -= skip * this.frameMs;
      for (const k of this.frames.keys()) if (k < this.next) this.frames.delete(k);
    }
    if (delay < target - this.frameMs) return { action: 'wait' };
    const data = this.frames.get(this.next);
    if (data) {
      this.frames.delete(this.next++);
      this.stats.played++;
      return { action: 'play', data, stretch: delay > target + this.frameMs + 5 ? -1 : 0 };
    }
    // Missing. Give a repair the chance to arrive before giving the frame up.
    if (delay < target) return { action: 'wait' };
    if (!this.frames.size) return { action: 'wait' };
    // After a burst the next packets carry the repair: wait for it, then catch up.
    if (delay < MAX_DELAY_MS && awaited(this.next)) {
      this.target = Math.max(this.target, delay);
      return { action: 'wait' };
    }
    this.next++;
    this.stats.concealed++;
    return { action: 'lost' };
  }
}
