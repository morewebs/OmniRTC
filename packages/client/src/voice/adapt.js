// How much protection to send, from what receivers report, inside a bandwidth budget.
const OVERHEAD = 70; // IP + UDP + SRTP + RTP + our header, bytes per packet
const MAX_BUDGET = 250; // kbit/s for one voice
const FRAME_MS = 20;
const CLEAN_LOSS = 0.005; // below this a link counts as healthy, and nothing extra is sent
/** What a receiver reports the moment it first loses a frame: enough to start protecting. */
export const FIRST_LOSS = { loss: 0.01, burst: 1, queueMs: 0 };

/** `frameBytes` is what the encoder really produces, which can be well above its target. */
export function kbps({ bitrate, repairs }, frameBytes = (bitrate * FRAME_MS) / 8000) {
  const frame = frameBytes;
  return (((1 + repairs) * frame + OVERHEAD) * 8) / FRAME_MS;
}

export function chooseLevel({ loss, burst, budget, frameBytes }) {
  const repairs = loss < CLEAN_LOSS ? 0 : loss < 0.08 ? 1 : loss < 0.17 ? 2 : loss < 0.27 ? 3 : loss < 0.37 ? 4 : 5;
  const size = (level) => kbps(level, frameBytes && (frameBytes * level.bitrate) / 24000);
  // A burst of B frames needs a window a few times longer to be paid back.
  const window = Math.max(10, Math.min(32, Math.round(burst * 1.5) + 8));
  let level = { bitrate: repairs <= 2 ? 24000 : 20000, repairs, window };
  if (size(level) <= budget) return level;
  // Short of room: smaller frames first, then less repair.
  level = { ...level, bitrate: 16000 };
  // On a link this narrow our own repairs are part of what fills it.
  const least = budget < 70 || !repairs ? 0 : 1;
  while (size(level) > budget && level.repairs > least) level = { ...level, repairs: level.repairs - 1 };
  if (size(level) > budget) level = { ...level, bitrate: 12000 };
  return level;
}

export class Controller {
  constructor() {
    this.reports = new Map();
    this.budget = MAX_BUDGET;
    this.loss = 0;
    this.burst = 0;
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
        this.budget = Math.max(40, Math.min(this.budget, kbps(this.level, this.frameBytes)) * 0.7);
        this.cutAt = now;
      }
    } else if (now - (this.cutAt || 0) > 8000 && kbps(this.level, this.frameBytes) > 0.8 * this.budget) {
      // Only what the link has been carrying shows it may carry more: frames alone, on a
      // healthy spell, show nothing about room for repairs.
      this.budget = Math.min(MAX_BUDGET, this.budget * 1.05);
    }
    // Protection rises at once and falls slowly.
    this.loss = loss > this.loss ? loss : this.loss * 0.9 + loss * 0.1;
    this.burst = burst > this.burst ? burst : this.burst * 0.9 + burst * 0.1;
    this.level = chooseLevel({ loss: this.loss, burst: this.burst, budget: this.budget, frameBytes: this.frameBytes });
    return this.level;
  }
}
