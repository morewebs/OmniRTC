// Says which tone is playing, every 5 ms, from the last 20 ms of decoded sound.
import { SYMBOLS, toneHz } from './signal.mjs';

const WINDOW = 960;
const HOP = 240;

class Detector extends AudioWorkletProcessor {
  constructor() {
    super();
    this.ring = new Float32Array(WINDOW);
    this.at = 0;
    this.since = 0;
    this.out = [];
    this.hann = Float32Array.from({ length: WINDOW }, (_, i) => 0.5 - 0.5 * Math.cos((2 * Math.PI * i) / WINDOW));
    this.coeff = Array.from({ length: SYMBOLS }, (_, s) => 2 * Math.cos((2 * Math.PI * toneHz(s)) / sampleRate));
  }

  process(inputs) {
    const channel = inputs[0]?.[0];
    for (let i = 0; i < 128; i++) {
      this.ring[this.at] = channel ? channel[i] : 0;
      this.at = (this.at + 1) % WINDOW;
      if (++this.since === HOP) {
        this.since = 0;
        // [time of the middle of the window, symbol or -1]
        this.out.push([currentTime + (i - WINDOW / 2) / sampleRate, this.detect()]);
      }
    }
    if (this.out.length >= 20) {
      this.port.postMessage(this.out);
      this.out = [];
    }
    return true;
  }

  detect() {
    let best = 0;
    let second = 0;
    let symbol = -1;
    for (let s = 0; s < SYMBOLS; s++) {
      const c = this.coeff[s];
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
