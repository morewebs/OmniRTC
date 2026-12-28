// One speaker's jitter buffer: decides, each time the sound card wants more, what to play.
// The delay follows how late frames really become usable (network jitter and repair alike).
const HISTORY_MS = 5000;
const MAX_DELAY_MS = 700; // the furthest behind the link the sound is ever played
const STALE_MS = 1500; // arriving this late says nothing about the link
const REPAIR_WAIT_MS = 300; // a repair slower than this is not worth holding everything back for
// Nothing for this long and then late frames is a hold. One or two are not worth staying late
// for; a third, each less than CALM_MS after the last, is how the link delivers: cover it.
const HOLD_MS = 400;
const CALM_MS = 1000;
const BURST_MS = 100; // a burst comes shuffled: an on-time frame this early does not end it
const DRAIN_MS = 1000; // held frames that stop gaining on the clock are a delay, not a backlog
const KEEP_MS = 500; // how far behind is still caught up by playing faster; older sound is skipped
const DRIFT = 0.001; // how fast the best-ever trip is forgotten: clocks differ, routes change

export class JitterBuffer {
  constructor() {
    this.stats = { received: 0, rebuilt: 0, played: 0, concealed: 0, late: 0 };
    this.reset();
  }

  reset() {
    this.frames = new Map();
    this.samples = []; // { at, offset, rebuilt, held }
    this.next = null;
    this.first = null; // oldest frame that came straight from the link
    this.frameMs = 20;
    this.lastArrival = 0;
    this.newest = -Infinity;
    this.floor = Infinity;
    this.floorAt = 0;
    this.backlog = null; // what a silence left to arrive: { since, excused, best, bestAt }
    this.heldAt = -Infinity; // when a frame that had been held last arrived
    this.holds = 0; // in quick succession, before this one
    this.resumed = -Infinity; // first frame heard after the last silence
    this.jumped = false;
    this.clean = true; // the speaker has been told of no loss, so sends no repairs
    this.target = 60;
    // For the report to the speaker.
    this.gap = { first: null, last: null, seen: new Set(), fastest: Infinity };
    this.settled = false; // the first report covers the connection starting up
  }

  push(seq, data, now, { rebuilt = false, frameMs = this.frameMs } = {}) {
    // A held burst carries on the old timeline; only a sender that started over does not.
    const ahead = this.floor === Infinity ? 0 : now - seq * this.frameMs - this.floor;
    const moved = ahead < -10_000 || (ahead > 10_000 && this.newest - seq > 100);
    if (moved || (now - this.lastArrival > 1500 && seq <= this.newest)) this.reset();
    this.lastArrival = now;
    // Repairs in the first packets reach back before we were listening: that is not lateness.
    if (rebuilt && (this.first === null || seq < this.first)) return;
    this.first ??= seq;
    this.newest = Math.max(this.newest, seq);
    if (frameMs !== this.frameMs) {
      this.frameMs = frameMs;
      this.samples = [];
    }
    const offset = now - seq * this.frameMs;
    if (!rebuilt) this.observe(seq, offset);
    else this.stats.rebuilt++;
    this.stats.received++;
    const held = this.held(seq, offset, now, rebuilt);
    // The best trip ever seen, so that a queue that stays is still seen as a queue.
    if (!rebuilt) {
      this.floor = Math.min(this.floor + (now - this.floorAt) * DRIFT, offset);
      this.floorAt = now;
    }
    // Repairs reaching back into a silence say when the silence ended, not how long repair takes.
    const late = offset - this.baseline() > (rebuilt ? REPAIR_WAIT_MS : STALE_MS);
    if (!late && !(rebuilt && seq < this.resumed)) this.samples.push({ at: now, offset, rebuilt, held });
    while (this.samples.length && now - this.samples[0].at > HISTORY_MS) this.samples.shift();
    if (this.next !== null && seq < this.next) {
      this.stats.late++;
      return;
    }
    this.frames.set(seq, data);
  }

  /** Whether this frame's lateness comes from a rare hold, and so says nothing about the next. */
  held(seq, offset, now, rebuilt) {
    if (!rebuilt && now - this.floorAt >= HOLD_MS) {
      this.resumed = seq;
      this.holds = this.floorAt - this.heldAt < CALM_MS ? this.holds + 1 : 0;
      this.backlog = { since: now, excused: this.holds < 2, best: Infinity, bestAt: now };
    }
    const backlog = this.backlog;
    if (!backlog) return false;
    const late = offset - Math.min(this.baseline(), this.floor);
    if (late >= HOLD_MS / 2) this.heldAt = now;
    if (late <= this.target) {
      if (now - backlog.since >= BURST_MS) this.backlog = null;
      return false;
    }
    if (!rebuilt && late < backlog.best - this.frameMs) Object.assign(backlog, { best: late, bestAt: now });
    if (now - backlog.bestAt > DRAIN_MS) this.backlog = null;
    return backlog.excused;
  }

  observe(seq, offset) {
    const g = this.gap;
    // A very long hole is a muted spell or an outage, not packet loss.
    if (g.first !== null && seq - g.last > 75) Object.assign(g, { first: null, last: null, seen: new Set() });
    g.first ??= seq;
    g.last = Math.max(g.last ?? seq, seq);
    // A burst comes in any order: loss and gaps are counted over what is here at report time.
    if (seq >= g.first) g.seen.add(seq);
    g.fastest = Math.min(g.fastest, offset);
  }

  /** Loss before repair and longest gap since the last call, plus how much delay is queuing up. */
  report() {
    const g = this.gap;
    if (g.first === null || g.last <= g.first) return null;
    const expected = g.last - g.first + 1;
    let longest = 0;
    for (let seq = g.first, run = 0; seq <= g.last; seq++) {
      run = g.seen.has(seq) ? 0 : run + 1;
      longest = Math.max(longest, run);
    }
    const out = {
      loss: Math.max(0, 1 - g.seen.size / expected),
      burst: longest,
      // A queue delays every frame; a hold or jitter leaves at least one that came straight through.
      queueMs: Number.isFinite(g.fastest) ? Math.max(0, g.fastest - this.floor) : 0,
    };
    this.gap = { first: g.last + 1, last: g.last, seen: new Set(), fastest: Infinity };
    const first = !this.settled;
    if (!first) this.clean = !out.loss;
    this.settled = true;
    return first ? null : out;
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
    const late = this.samples.filter((s) => !s.held).map((s) => s.offset - base).sort((a, b) => a - b);
    if (!late.length) return this.target;
    const p = late[Math.min(late.length - 1, Math.floor(late.length * 0.98))];
    const wanted = Math.min(MAX_DELAY_MS, Math.max(20, p) + 20);
    // Grow at once, shrink steadily: about 150 ms per second.
    this.target = wanted > this.target ? wanted : Math.max(wanted, this.target - 3);
    return this.target;
  }

  /**
   * action: 'idle' (nobody speaking), 'play' (decode data), 'wait' (cover without moving on),
   * 'lost' (cover and move on). `stretch` is -1 to shorten what is played; `jump` says sound was
   * skipped just before it, so the join needs smoothing. `awaited(seq)` says whether a repair for
   * a missing frame is still on its way.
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
    // brought late is still heard. Never past what has arrived: after a mute the numbering goes on
    // where it stopped, which looks like lateness, and missing frames may still be repeated.
    const spare = this.newest - this.next - Math.floor(KEEP_MS / this.frameMs);
    if (delay > target + KEEP_MS && spare > 0) {
      const skip = Math.min(spare, Math.ceil((delay - target - KEEP_MS) / this.frameMs));
      this.next += skip;
      this.jumped = true;
      delay -= skip * this.frameMs;
      for (const k of this.frames.keys()) if (k < this.next) this.frames.delete(k);
    }
    // Still inside a silence that is over (never sent, or gone for good): do not cover all of it.
    if (this.next < this.resumed && this.frames.size && !this.frames.has(this.next)) {
      const oldest = Math.min(...this.frames.keys());
      const after = now - (base + oldest * this.frameMs);
      if (oldest >= this.resumed && after >= target) {
        this.next = oldest;
        delay = after;
        this.jumped = true;
      }
    }
    if (delay < target - this.frameMs) return { action: 'wait' };
    const data = this.frames.get(this.next);
    if (data) {
      this.frames.delete(this.next++);
      this.stats.played++;
      const jump = this.jumped;
      this.jumped = false;
      // Shortening with nothing queued behind would only bring the next gap closer.
      const behind = delay > target + this.frameMs + 5 && this.frames.size > 0;
      return { action: 'play', data, stretch: behind ? -1 : 0, jump };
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
    // The first loss on a clean link is worth telling at once, not at the next report.
    const first = this.clean;
    this.clean = false;
    return { action: 'lost', first };
  }
}
