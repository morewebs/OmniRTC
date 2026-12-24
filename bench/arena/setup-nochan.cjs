// Adds two contestants: the speaker runs the voice channel, the listener does not.
const fs = require('fs');
const path = require('path');
const dir = path.join(__dirname, 'adapters');
let s = fs.readFileSync(path.join(dir, 'omnirtc.js'), 'utf8');
const swap = (from, to) => {
  if (!s.includes(from)) throw new Error(`missing ${from}`);
  s = s.replace(from, to);
};
swap('const mine = role ===', 'let mine = role ===');
swap('{ voice = null } = {}', '{ voice = null, mic = false } = {}');
swap('if (voice) {', `if (voice?.listenerWithout && role === 'listener') voice = null;
  if (mic && role === 'listener') {
    const ctx = new AudioContext({ sampleRate: 48000 });
    const out = ctx.createMediaStreamDestination();
    const osc = ctx.createOscillator();
    osc.connect(out);
    osc.start();
    await ctx.resume();
    mine = { ...mine, audio: out.stream.getAudioTracks()[0] };
  }
  if (voice) {`);
fs.writeFileSync(path.join(dir, 'omnirtc.js'), s);
for (const [name, mic] of [['nochan', false], ['nochanmic', true]]) {
  fs.writeFileSync(path.join(dir, `omnirtc-voice-${name}.js`), `// Speaker runs the voice channel, listener does not (a browser without it).
import { join as base } from './omnirtc.js';
export const join = (options) => base(options, { voice: { listenerWithout: true }, mic: ${mic} });
`);
}
