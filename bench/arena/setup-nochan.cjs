// Not part of a round: adds contestants whose speaker runs the voice channel and whose listener
// plays it without.
//   omnirtc-voice-nochan      listens only, its page never loads the channel
//   omnirtc-voice-nochanmic   the same, but it sends a tone of its own
//   omnirtc-voice-nofeat      listens only, asks for the channel in a browser lacking transforms
// Each page reports how many of its answers said it plays voice without the channel, and whether
// it ran the channel, so a run shows what was in fact compared.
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
swap('if (voice) {', `const without = role === 'listener' ? voice?.without : null;
  if (without === 'page') voice = null;
  if (without === 'feature') delete window.RTCRtpScriptTransform;
  if (role === 'listener' && mic) {
    const context = new AudioContext({ sampleRate: 48000 });
    const out = context.createMediaStreamDestination();
    const tone = context.createOscillator();
    tone.connect(out);
    tone.start();
    await context.resume();
    mine = { ...mine, audio: out.stream.getAudioTracks()[0] };
  }
  let marked = 0;
  let answers = 0;
  if (voice) {`);
swap(`if (role === 'listener') hearNode(`, `if (role === 'listener' && without !== 'feature') hearNode(`);
swap('send: (message) => socket.send(message),', `send: (message) => {
        if (message.type === 'answer') {
          answers += 1;
          if (message.sdp.includes('plain-voice')) marked += 1;
        }
        return socket.send(message);
      },`);
swap('notes: () => voiceStats', 'notes: () => ({ ...voiceStats, answers, marked, channel: Boolean(channel) })');
fs.writeFileSync(path.join(dir, 'omnirtc.js'), s);
for (const [name, without, mic] of [['nochan', 'page', false], ['nochanmic', 'page', true], ['nofeat', 'feature', false]]) {
  fs.writeFileSync(path.join(dir, `omnirtc-voice-${name}.js`), `import { join as base } from './omnirtc.js';
export const join = (options) => base(options, { voice: { without: '${without}' }, mic: ${mic} });
`);
}
