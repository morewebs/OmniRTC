// Experiment only: open signalling before the voice channel opens its relay socket.
const fs = require('fs');
const f = 'bench/arena/adapters/omnirtc.js';
let s = fs.readFileSync(f, 'utf8');
const from = s.indexOf('  if (voice) {\n    const { createVoice }');
const to = s.indexOf('  function changed(change) {');
if (from < 0 || to < 0) throw new Error('voice block');
const block = s.slice(from, to);
s = s.slice(0, from) + s.slice(to);
if (!s.includes('  socket.connect();\n')) throw new Error('connect');
s = s.replace('  socket.connect();\n', () => '  socket.connect();\n' + block);
fs.writeFileSync(f, s);
