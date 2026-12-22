// How much protection to send, from what receivers report, inside a bandwidth budget.
const OVERHEAD = 70; // IP + UDP + SRTP + RTP + our header, bytes per packet
const MAX_BUDGET = 250; // kbit/s for one voice
const FRAME_MS = 20;

export function kbps({ bitrate, repairs }) {
  const frame = (bitrate * FRAME_MS) / 8000;
  return (((1 + repairs) * frame + OVERHEAD) * 8) / FRAME_MS;
}

export function chooseLevel({ loss, burst, budget }) {
  const repairs = loss < 0.01 ? 1 : loss < 0.12 ? 2 : loss < 0.25 ? 3 : loss < 0.33 ? 4 : 6;
  // A burst of B frames needs a window a few times longer to be paid back.
  const window = Math.max(8, Math.min(32, Math.round(burst * 2.5) + 6 + (loss > 0.2 ? 6 : 0)));
  let level = { bitrate: repairs <= 2 ? 24000 : 20000, repairs, window };
  if (kbps(level) <= budget) return level;
  // Short of room: smaller frames first, then less repair.
  level = { ...level, bitrate: 16000 };
  while (kbps(level) > budget && level.repairs > 1) level = { ...level, repairs: level.repairs - 1 };
  if (kbps(level) > budget) level = { ...level, bitrate: 12000 };
  return level;
}

export class Controller {
  constructor() {
    this.reports = new Map();
    this.budget = MAX_BUDGET;
    this.level = chooseLevel({ loss: 0, burst: 0, budget: this.budget });
  }

  /** One receiver's view of our stream: loss 0..1, longest gap in frames, queue build-up in ms. */
  report(from, { loss, burst, queueMs }, now) {
    this.reports.set(from, { loss, burst, queueMs, at: now });
    return this.update(now);
  }

  update(now) {
    let loss = 0;
    let burst = 0;
    let queued = false;
    for (const [from, r] of this.reports) {
      if (now - r.at > 10_000) {
        this.reports.delete(from);
        continue;
      }
      loss = Math.max(loss, r.loss);
      burst = Math.max(burst, r.burst);
      queued ||= r.queueMs > 120;
    }
    // Delay building up means the link is full: back off. Otherwise creep back.
    if (queued) {
      if (now - (this.cutAt || 0) > 1500) {
        this.budget = Math.max(48, Math.min(this.budget, kbps(this.level)) * 0.75);
        this.cutAt = now;
      }
    } else if (now - (this.cutAt || 0) > 8000) {
      this.budget = Math.min(MAX_BUDGET, this.budget * 1.05);
    }
    // Protection rises at once and falls slowly.
    this.loss = loss > (this.loss || 0) ? loss : this.loss * 0.9 + loss * 0.1;
    this.burst = burst > (this.burst || 0) ? burst : (this.burst || 0) * 0.9 + burst * 0.1;
    this.level = chooseLevel({ loss: this.loss, burst: this.burst, budget: this.budget });
    return this.level;
  }
}
