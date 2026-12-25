// What a narrow uplink gives up so that voice gets through: the camera first, then the screen.
//
// The browser shares out its own estimate of the uplink, but video has a floor below which it
// does not go, and on a link that narrow the video queues and drops the voice behind it.

// Below this estimate (bit/s) the camera stops, and below the second the screen as well.
const NEEDS = [150_000, 70_000];
const ROOM = 1.5; // this much over a need before what was stopped is started again
const SHORT_MS = 2000; // below a need this long, and no longer climbing: give way
const CLIMB = 1.05;
const AMPLE_MS = 5000; // above it this long: take back
// An estimate with only voice to measure may never rise. So now and then video is tried again,
// less often each time the try fails.
const RETRY_MS = 20_000;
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
    this.retry = RETRY_MS;
  }

  get camera() {
    return this.level < 1;
  }

  get screen() {
    return this.level < 2;
  }

  /**
   * `estimate` is in bit/s; `undefined` where the browser gives none. `sending` says which of
   * camera and screen there is a track for. True if what may be sent changed.
   */
  update(estimate, now, sending = { camera: true, screen: true }) {
    if (estimate === undefined) return false;
    // Only what there is to send is given up: stopping and trying what is not there shows
    // nothing, and would leave the camera off behind a screen that nobody shares.
    const most = sending.screen ? 2 : sending.camera ? 1 : 0;
    if (this.level > most) return this.to(most, now, false);
    const next = this.level < most ? NEEDS[this.level] : undefined;
    // An estimate that is still climbing has not shown what the link carries.
    if (next === undefined || estimate >= next) this.short = 0;
    else if (!this.short || estimate > this.best * CLIMB) [this.short, this.best] = [now, estimate];
    this.ample = this.level > 0 && estimate >= NEEDS[this.level - 1] * ROOM ? this.ample || now : 0;
    if (this.short && now - this.short >= SHORT_MS) {
      // Soon after taking something back: that try failed.
      if (now - this.changedAt < RETRY_MS && this.tried) this.retry = Math.min(this.retry * 2, MAX_RETRY_MS);
      return this.to(this.level + 1, now, false);
    }
    if (this.ample && now - this.ample >= AMPLE_MS) {
      this.retry = RETRY_MS;
      return this.to(this.level - 1, now, false);
    }
    // Both at once: a shared screen standing still sends next to nothing, so trying it alone
    // would show nothing and the camera would never get its turn.
    if (this.level > 0 && !this.short && now - this.changedAt >= this.retry) return this.to(0, now, true);
    return false;
  }

  to(level, now, tried) {
    Object.assign(this, { level, tried, changedAt: now, short: 0, ample: 0 });
    return true;
  }
}
