// Says which tone is playing, every 5 ms, from the last 20 ms of decoded sound.
import { BANDS, SYMBOLS, toneHz } from './signal.mjs';

const WINDOW = 960;
const HOP = 240;

class Detector extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.bands = options?.processorOptions?.bands || 1;
    // With `record`, the decoded sound itself is handed over too, for the speech score.
    this.record = !!options?.processorOptions?.record;
    this.pcm = [];
    this.ring = new Float32Array(WINDOW);
    this.at = 0;
    this.since = 0;
    this.out = [];
    this.hann = Float32Array.from({ length: WINDOW }, (_, i) => 0.5 - 0.5 * Math.cos((2 * Math.PI * i) / WINDOW));
    this.coeff = Array.from({ length: BANDS }, (_, b) => Array.from({ length: SYMBOLS }, (_, s) => 2 * Math.cos((2 * Math.PI * toneHz(s, b)) / sampleRate)));
  }

  process(inputs) {
    const channel = inputs[0]?.[0];
    for (let i = 0; i < 128; i++) {
      this.ring[this.at] = channel ? channel[i] : 0;
      this.at = (this.at + 1) % WINDOW;
      if (++this.since === HOP) {
        this.since = 0;
        // [time of the middle of the window, symbol or -1 per band]
        const found = [currentTime + (i - WINDOW / 2) / sampleRate];
        for (let b = 0; b < this.bands; b++) found.push(this.detect(b));
        this.out.push(found);
      }
    }
    if (this.record) {
      this.first ??= currentTime;
      const block = new Int16Array(128);
      if (channel) for (let i = 0; i < 128; i++) block[i] = Math.max(-32768, Math.min(32767, Math.round(channel[i] * 32767)));
      this.pcm.push(block);
      if (this.pcm.length >= 64) {
        this.port.postMessage({ pcm: this.pcm, at: this.first });
        this.pcm = [];
      }
    }
    if (this.out.length >= 20) {
      this.port.postMessage(this.out);
      this.out = [];
    }
    return true;
  }

  detect(band) {
    let best = 0;
    let second = 0;
    let symbol = -1;
    for (let s = 0; s < SYMBOLS; s++) {
      const c = this.coeff[band][s];
      let a = 0;
      let b = 0;
      for (let i = 0; i < WINDOW; i++) {
        const v = this.ring[(this.at + i) % WINDOW] * this.hann[i] + c * a - b;
        b = a;
        a = v;
      }
      const power = a * a + b * b - c * a * b;
      if (power > best) {
        second = best;
        best = power;
        symbol = s;
      } else if (power > second) second = power;
    }
    // Amplitude of the winning tone under a Hann window is about 4*sqrt(power)/WINDOW.
    return (4 * Math.sqrt(best)) / WINDOW > 0.02 && best > 4 * second ? symbol : -1;
  }
}
registerProcessor('arena-detector', Detector);
