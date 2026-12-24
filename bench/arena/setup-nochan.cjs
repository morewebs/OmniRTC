// Not part of a round: adds contestants whose listener plays channel voice without the channel.
//   omnirtc-voice-nochan   its page never loads the channel
//   omnirtc-voice-nofeat   it asks for the channel in a browser lacking encoded transforms
// Every listener also reports how many of its answers said it plays voice without the channel.
const fs = require('fs');
const path = require('path');
const dir = path.join(__dirname, 'adapters');
let s = fs.readFileSync(path.join(dir, 'omnirtc.js'), 'utf8');
const swap = (from, to) => {
  if (!s.includes(from)) throw new Error(`missing ${from}`);
  s = s.replace(from, to);
};
swap('if (voice) {', `if (voice?.without === 'page' && role === 'listener') voice = null;
  if (voice?.without === 'feature' && role === 'listener') delete window.RTCRtpScriptTransform;
  let marked = 0;
  let answers = 0;
  if (voice) {`);
swap('send: (message) => socket.send(message),', `send: (message) => {
        if (message.type === 'answer') {
          answers += 1;
          if (message.sdp.includes('plain-voice')) marked += 1;
        }
        return socket.send(message);
      },`);
swap('notes: () => voiceStats', 'notes: () => ({ ...voiceStats, answers, marked })');
fs.writeFileSync(path.join(dir, 'omnirtc.js'), s);
for (const [name, without] of [['nochan', 'page'], ['nofeat', 'feature']]) {
  fs.writeFileSync(path.join(dir, `omnirtc-voice-${name}.js`), `import { join as base } from './omnirtc.js';
export const join = (options) => base(options, { without: '${without}' });
`);
}
