// Audio thread: hands microphone sound to the voice worker and mixes what it sends back.
const LOW_WATER = 1200; // samples queued per speaker before asking for more

class Capture extends AudioWorkletProcessor {
  constructor() {
    super();
    this.chunk = new Float32Array(960);
    this.fill = 0;
    this.port.onmessage = ({ data }) => { this.out = data.port; };
  }

  process(inputs) {
    const input = inputs[0][0];
    if (!input || !this.out) return true;
    for (let i = 0; i < input.length; i++) {
      this.chunk[this.fill++] = input[i];
      if (this.fill === this.chunk.length) {
        this.out.postMessage({ pcm: this.chunk, at: currentTime }, [this.chunk.buffer]);
        this.chunk = new Float32Array(960);
        this.fill = 0;
      }
    }
    return true;
  }
}

class Playout extends AudioWorkletProcessor {
  constructor() {
    super();
    this.speakers = new Map();
    this.port.onmessage = ({ data }) => {
      this.out = data.port;
      this.out.onmessage = ({ data: m }) => this.receive(m);
    };
  }

  receive({ id, pcm, gone }) {
    if (gone) return void this.speakers.delete(id);
    let s = this.speakers.get(id);
    if (!s) this.speakers.set(id, (s = { chunks: [], queued: 0, at: 0, asked: false, rest: 0 }));
    s.asked = false;
    if (pcm) {
      s.chunks.push(pcm);
      s.queued += pcm.length;
    } else if (!s.queued) {
      s.rest = 960; // nothing to play: ask again in 20 ms
    }
  }

  process(_inputs, outputs) {
    const out = outputs[0][0];
    for (const [id, s] of this.speakers) {
      let i = 0;
      while (i < out.length && s.chunks.length) {
        const chunk = s.chunks[0];
        const n = Math.min(out.length - i, chunk.length - s.at);
        for (let k = 0; k < n; k++) out[i + k] += chunk[s.at + k];
        i += n;
        s.at += n;
        s.queued -= n;
        if (s.at === chunk.length) {
          s.chunks.shift();
          s.at = 0;
        }
      }
      if (s.rest > 0) s.rest -= out.length;
      else if (!s.asked && s.queued < LOW_WATER) {
        s.asked = true;
        this.out.postMessage({ id, queued: s.queued });
      }
    }
    return true;
  }
}

registerProcessor('omnirtc-capture', Capture);
registerProcessor('omnirtc-playout', Playout);
