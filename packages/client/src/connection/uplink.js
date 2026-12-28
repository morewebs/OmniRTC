// What a narrow uplink gives up so that voice gets through: the camera first, then the screen.
//
// The browser shares out its own estimate of the uplink, but video has a floor below which it
// does not go, and on a link that narrow the video queues and drops the voice behind it.

// Below this estimate (bit/s) the camera stops, and below the second the screen as well.
const NEEDS = [150_000, 70_000];
// A camera that `SendQueue` holds to little costs little: it stops only below this.
const CAPPED_CAMERA_NEEDS = 100_000;
const ROOM = 1.5; // this much over a need before what was stopped is started again
const SHORT_MS = 2000; // below a need this long, and no longer climbing: give way
const CLIMB = 1.05;
const AMPLE_MS = 5000; // above it this long: take back
// An estimate with only voice to measure may never rise. So now and then video is tried again,
// less often each time the try fails.
const RETRY_MS = 20_000;
// The first time soon, once the round trip is short again: a link that dipped for a moment has
// healed by then, and with only voice to measure the estimate stays far below what it carries.
const FIRST_RETRY_MS = 2000;
const MAX_RETRY_MS = 320_000;

export class UplinkGate {
  constructor() {
    this.reset();
  }

  /** Forget what was learned about the path. */
  reset() {
    this.level = 0; // how many of the needs are not met
    this.short = 0; // since when the estimate has been short, or ample
    this.best = 0; // the estimate that the time it has been short runs from
    this.ample = 0;
    this.changedAt = 0;
    this.tried = false; // whether the last change was a try
    this.retry = FIRST_RETRY_MS;
  }

  get camera() {
    return this.level < 1;
  }

  get screen() {
    return this.level < 2;
  }

  /**
   * `capped` says that the camera is held to little (see `SendQueue`).
   * `estimate` is in bit/s; `undefined` where the browser gives none. `sending` says which of
   * camera and screen there is a track for. `calm` says that no queue stands on the path.
   * `clear` says that nothing waits or is lost on the uplink: then a short estimate alone, as
   * delay that only jumps makes it, takes nothing away. Video that crowds a link does both.
   * True if what may be sent changed.
   */
  update(estimate, now, sending = { camera: true, screen: true }, capped = false, calm = true, clear = false) {
    const needs = capped ? [CAPPED_CAMERA_NEEDS, NEEDS[1]] : NEEDS;
    if (estimate === undefined) return false;
    // Only what there is to send is given up: stopping and trying what is not there shows
    // nothing, and would leave the camera off behind a screen that nobody shares.
    const most = sending.screen ? 2 : sending.camera ? 1 : 0;
    if (this.level > most) return this.to(most, now, false);
    const next = this.level < most ? needs[this.level] : undefined;
    // An estimate that is still climbing has not shown what the link carries.
    if (next === undefined || estimate >= next || clear) this.short = 0;
    else if (!this.short || estimate > this.best * CLIMB) [this.short, this.best] = [now, estimate];
    this.ample = this.level > 0 && estimate >= needs[this.level - 1] * ROOM ? this.ample || now : 0;
    if (this.short && now - this.short >= SHORT_MS) {
      // Soon after taking something back: that try failed.
      if (now - this.changedAt < RETRY_MS && this.tried) this.retry = Math.min(Math.max(this.retry * 2, RETRY_MS), MAX_RETRY_MS);
      // Short of even the screen's needs as well: no passing matter.
      if (this.level === 1) this.retry = Math.max(this.retry, RETRY_MS);
      return this.to(this.level + 1, now, false);
    }
    // A try that has held: the next bad spell starts from the short wait again.
    if (this.tried && this.level === 0 && !this.short && now - this.changedAt >= RETRY_MS) this.retry = FIRST_RETRY_MS;
    if (this.ample && now - this.ample >= AMPLE_MS) {
      this.retry = FIRST_RETRY_MS;
      return this.to(this.level - 1, now, false);
    }
    // Both at once: a shared screen standing still sends next to nothing, so trying it alone
    // would show nothing and the camera would never get its turn.
    // The first try waits out a standing queue: made into one, it fails, and the next is far off.
    const due = now - this.changedAt >= this.retry && (calm || this.retry > FIRST_RETRY_MS || now - this.changedAt >= RETRY_MS);
    if (this.level > 0 && !this.short && due) return this.to(0, now, true);
    return false;
  }

  to(level, now, tried) {
    Object.assign(this, { level, tried, changedAt: now, short: 0, ample: 0 });
    return true;
  }
}

// On an uplink that cannot carry even the voice as the browser makes it (50 packets a second of
// redundant audio are about 90 kbit/s on the wire), the queue starves the signalling too. Told by
// an estimate under what that voice takes together with a queue standing: a link that only loses
// packets keeps its short round trip, and keeps its copies.
const LEAN_BELOW = 100_000;
const LEAN_QUEUED_S = 0.2;
const LEAN_SHORT_MS = 500;
const LEAN_OVER = 200_000; // this much for AMPLE_MS: the uplink carries the voice and its copies again

export class LeanVoice {
  constructor() {
    this.reset();
  }

  reset() {
    this.on = false;
    this.since = 0;
  }

  /** `estimate` in bit/s, `rtt` in seconds. True if `on` changed. */
  update(estimate, rtt, now) {
    if (estimate === undefined) return false;
    const turning = this.on ? estimate >= LEAN_OVER : estimate < LEAN_BELOW && rtt >= LEAN_QUEUED_S;
    this.since = turning ? this.since || now : 0;
    if (!turning || now - this.since < (this.on ? AMPLE_MS : LEAN_SHORT_MS)) return false;
    this.on = !this.on;
    this.since = 0;
    return true;
  }
}

// A browser sends video hardly faster than its own estimate of the uplink (a shared screen makes
// it exactly that), and what it makes beyond that waits inside the browser. On an uplink that
// loses heavily, the copies of the voice and the resends put a camera seconds behind, and there
// it stays. How long packets waited says so: the camera is then capped until the queue has gone.
const QUEUE_EACH_MS = 1000;
const QUEUE_LONG_S = 0.6; // a packet waited this long on average, twice running
const QUEUE_SHORT_S = 0.2;
const QUEUE_HOLD_MS = 6000; // short for this long before the cap is lifted, while loss goes on
const QUEUE_HOLD_MAX_MS = 60_000;
const QUEUE_AGAIN_MS = 20_000; // long again this soon: the cap was lifted too early
const QUEUE_HEAVY = 0.25; // lost on the way up; below the second, none to speak of
const QUEUE_HEALED = 0.02;

export class SendQueue {
  constructor() {
    this.seen = { at: 0, delay: 0, packets: 0 };
    this.long = 0; // readings in a row
    this.clear = 0; // since when it has been short
    this.hold = QUEUE_HOLD_MS;
    this.liftedAt = -Infinity;
    this.capped = false;
  }

  /**
   * `outbound` is the outbound-rtp reports, `lost` the share lost on the way up.
   * True if `capped` changed.
   */
  update(outbound, now, lost = 0) {
    if (now - this.seen.at < QUEUE_EACH_MS) return false;
    let delay = 0;
    let packets = 0;
    for (const report of outbound) {
      if (report.kind !== 'video') continue;
      delay += report.totalPacketSendDelay || 0;
      packets += report.packetsSent || 0;
    }
    const sent = packets - this.seen.packets;
    const each = (delay - this.seen.delay) / sent;
    this.seen = { at: now, delay, packets };
    if (!(sent > 0 && each >= 0)) return false;
    // A link that loses little drains its queue by itself, and keeps its camera.
    this.long = each > QUEUE_LONG_S && lost >= QUEUE_HEAVY ? this.long + 1 : 0;
    this.clear = each < QUEUE_SHORT_S ? this.clear || now : 0;
    if (!this.capped) {
      if (this.long < 2) return false;
      this.hold = now - this.liftedAt < QUEUE_AGAIN_MS ? Math.min(this.hold * 2, QUEUE_HOLD_MAX_MS) : QUEUE_HOLD_MS;
      this.capped = true;
      return true;
    }
    // A link that has healed is not waited on.
    if (!this.clear || (lost > QUEUE_HEALED && now - this.clear < this.hold)) return false;
    this.capped = false;
    this.long = 0;
    this.liftedAt = now;
    return true;
  }
}
