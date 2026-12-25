// The simulator's link and its voice-relevant profiles, mirrored from crates/omnirtc-sim
// (lib.rs, profiles.rs) so that a name means the same thing on both sides. Times are in ms.
const clean = { delay: 40, jitter: 0, loss: 0, rate: 0, queue: 300 };
const base = { ...clean, jitter: 5 };
const narrow = (rate, queue = 500) => ({ ...base, rate, queue });
const steady = (link) => ({ link, steps: [], duration: 30_000 });
const outage = (s) => ({ link: base, steps: [[5000, 'down'], [5000 + s * 1000, 'up']], duration: (s + 20) * 1000 });

export const PROFILES = {
  clean: steady(clean),
  jitter: steady({ ...clean, jitter: 30 }),
  loss2: steady({ ...base, loss: 0.02 }),
  loss5: steady({ ...base, loss: 0.05 }),
  loss10: steady({ ...base, loss: 0.1 }),
  loss20: steady({ ...base, loss: 0.2 }),
  loss30: steady({ ...base, loss: 0.3 }),
  loss50: steady({ ...base, loss: 0.5 }),
  '1mbit-loss10': steady({ ...narrow(1_000_000), loss: 0.1 }),
  '1mbit-loss30': steady({ ...narrow(1_000_000), loss: 0.3 }),
  '300kbit-loss10': steady({ ...narrow(300_000), loss: 0.1 }),
  'far-loss20': steady({ ...base, delay: 150, loss: 0.2 }),
  burst: steady({ ...base, fades: { good: 2000, bad: 200, loss: 0.9 } }),
  stalls: steady({ ...base, stalls: { every: 6000, min: 800, max: 2500 } }),
  bufferbloat: steady(narrow(800_000, 3000)),
  '1mbit': steady(narrow(1_000_000)),
  '300kbit': steady(narrow(300_000)),
  '80kbit': steady(narrow(80_000)),
  'rate-steps': {
    link: narrow(2_000_000),
    steps: [[8000, narrow(300_000)], [18_000, narrow(1_000_000)], [26_000, narrow(150_000)], [32_000, narrow(2_000_000)]],
    duration: 45_000,
  },
  dips: {
    link: narrow(4_000_000),
    steps: [1, 2, 3, 4].flatMap((i) => [[i * 10_000, narrow(250_000)], [i * 10_000 + 1000, narrow(4_000_000)]]),
    duration: 50_000,
  },
  far: steady({ ...base, delay: 150 }),
  'far-loss': steady({ ...base, delay: 100, loss: 0.05 }),
  'far-1mbit': steady({ ...narrow(1_000_000), delay: 150 }),
  detour: { link: narrow(2_000_000), steps: [[10_000, { ...narrow(2_000_000), delay: 190 }]], duration: 30_000 },
  'detour-loss': {
    link: { ...narrow(2_000_000), loss: 0.1 },
    steps: [[10_000, { ...narrow(2_000_000), loss: 0.1, delay: 190 }]],
    duration: 30_000,
  },
  outage3: outage(3),
  outage10: outage(10),
  outage40: outage(40),
  mobile: steady({
    ...narrow(1_500_000), loss: 0.02, jitter: 40,
    fades: { good: 4000, bad: 300, loss: 0.6 },
    stalls: { every: 12_000, min: 800, max: 1500 },
  }),
};

export function random(seed) {
  // mulberry32
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = Math.imul(s ^ (s >>> 15), s | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export class Link {
  constructor(config, seed) {
    this.config = config;
    this.down = false;
    this.random = random(seed);
    this.clock = random(seed ^ 0x5deece66);
    this.busy = 0;
    this.fade = { bad: true, until: 0 };
    this.stall = { from: 0, to: 0 };
  }

  wait(mean) {
    return -Math.log(1 - this.clock()) * mean;
  }

  /** Arrival time of a packet sent at `now`, or null if it never arrives. */
  send(now, bytes) {
    const { rate, queue, delay, jitter, loss, fades, stalls } = this.config;
    if (this.down) return null;
    let leaves = now;
    if (rate) {
      const start = Math.max(this.busy, now);
      if (start - now > queue) return null;
      leaves = this.busy = start + (bytes * 8000) / rate;
    }
    if (this.random() < loss) return null;
    if (fades) {
      while (now >= this.fade.until) {
        const bad = !this.fade.bad;
        this.fade = { bad, until: this.fade.until + this.wait(bad ? fades.bad : fades.good) };
      }
      if (this.fade.bad && this.random() < fades.loss) return null;
    }
    if (stalls) {
      while (leaves >= this.stall.to) {
        const from = this.stall.to + this.wait(stalls.every);
        this.stall = { from, to: from + stalls.min + this.clock() * (stalls.max - stalls.min) };
      }
      if (leaves >= this.stall.from) leaves = this.stall.to;
    }
    return leaves + delay + this.random() * jitter;
  }
}
