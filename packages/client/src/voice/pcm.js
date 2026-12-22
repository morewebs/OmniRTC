// Covering missing sound and nudging playout speed, on 48 kHz mono samples.
const MIN_LAG = 120; // 400 Hz
const MAX_LAG = 720; // 67 Hz
const FADE = 240;

/** The length of the last voice cycle in `x`. */
export function period(x) {
  const n = Math.min(480, x.length - MAX_LAG);
  let best = MIN_LAG;
  let score = -Infinity;
  for (let lag = MIN_LAG; lag <= MAX_LAG; lag += 2) {
    let dot = 0;
    let energy = 1e-9;
    for (let i = x.length - n; i < x.length; i += 2) {
      dot += x[i] * x[i - lag];
      energy += x[i - lag] * x[i - lag];
    }
    const s = dot / Math.sqrt(energy);
    if (s > score) {
      score = s;
      best = lag;
    }
  }
  return best;
}

export class Player {
  constructor() {
    this.history = new Float32Array(2400);
    this.concealed = 0; // samples made up in a row
    this.lag = 0;
    this.tail = null;
  }

  keep(x) {
    const h = this.history;
    if (x.length >= h.length) h.set(x.subarray(x.length - h.length));
    else {
      h.copyWithin(0, x.length);
      h.set(x, h.length - x.length);
    }
    return x;
  }

  /** Repeat the last cycle, fading to silence over 40-100 ms. */
  conceal(length) {
    if (!this.concealed) {
      this.lag = period(this.history);
      this.cycle = this.history.slice(-this.lag);
    }
    const out = new Float32Array(length);
    for (let i = 0; i < length; i++) {
      const at = this.concealed + i;
      const gain = Math.max(0, 1 - Math.max(0, at - 1920) / 2880);
      out[i] = this.cycle[at % this.lag] * gain;
    }
    this.concealed += length;
    // What would have come next, to blend into the real sound when it returns.
    this.tail = new Float32Array(FADE);
    const gain = Math.max(0, 1 - Math.max(0, this.concealed - 1920) / 2880);
    for (let i = 0; i < FADE; i++) this.tail[i] = this.cycle[(this.concealed + i) % this.lag] * gain;
    return this.keep(out);
  }

  play(x, stretch = 0) {
    if (this.concealed && this.tail) {
      for (let i = 0; i < Math.min(FADE, x.length); i++) {
        const w = i / FADE;
        x[i] = x[i] * w + this.tail[i] * (1 - w);
      }
      this.concealed = 0;
    }
    return this.keep(stretch < 0 ? shorten(x) : x);
  }
}

/** Drop one voice cycle with a crossfade, so catching up is not heard as a click. */
export function shorten(x) {
  if (x.length < 960) return x;
  const lag = Math.min(period(x), x.length >> 1);
  const out = new Float32Array(x.length - lag);
  for (let i = 0; i < out.length; i++) {
    const w = i / out.length;
    out[i] = x[i] * (1 - w) + x[i + lag] * w;
  }
  return out;
}
