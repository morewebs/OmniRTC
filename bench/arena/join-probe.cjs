// Temporary probe: a timeline of every join, and a short measuring window so that many fit.
const fs = require('fs');
const edit = (f, a, b) => { const s = fs.readFileSync(f, 'utf8'); if (!s.includes(a)) throw new Error(f + ': ' + a); fs.writeFileSync(f, s.replace(a, b)); };
const A = 'bench/arena/adapters/omnirtc.js';
edit(A, 'let channel = null;', `let channel = null;
  const events = [];
  const seen = new Set();
  const mark = (what) => events.push([Date.now(), what]);
  const once = (what) => { if (!seen.has(what)) { seen.add(what); mark(what); } };
  mark('join');`);
edit(A, "openRelay: () => new WebSocket(`${url}/relay?id=${role}`)", "openRelay: () => { const s = new WebSocket(`${url}/relay?id=${role}`); mark('relay.new'); s.addEventListener('open', () => mark('relay.open')); s.addEventListener('message', (m) => once(typeof m.data === 'string' ? 'relay.text' : 'relay.media')); return s; }");
edit(A, 'await channel.ready;', "await channel.ready;\n    mark('voice.ready');");
edit(A, "onOpen: () => socket.send({ type: 'hello', ufrag: connection?.id }),", "onOpen: () => { mark('ws.open'); socket.send({ type: 'hello', ufrag: connection?.id }); },");
edit(A, 'onMessage: (message) => {', "onMessage: (message) => {\n      if (message.type !== 'pong') mark('rx ' + message.type);");
edit(A, 'send: (message) => socket.send(message),', "send: (message) => { mark('tx ' + message.type); return socket.send(message); },");
edit(A, 'socket.connect();', `socket.connect();
  let last = '';
  const poll = setInterval(async () => {
    const pc = connection?.pc;
    if (!pc) return;
    const state = pc.iceConnectionState + '/' + pc.connectionState;
    if (state !== last) mark('state ' + (last = state));
    const stats = await pc.getStats().catch(() => null);
    stats?.forEach((r) => {
      if (r.type === 'transport' && r.dtlsState === 'connected') once('dtls');
      if (r.type === 'inbound-rtp' && r.packetsReceived > 0) once('first ' + r.kind + ' packet ' + r.ssrc);
      if (r.type === 'inbound-rtp' && r.framesDecoded > 0) once('first frame ' + r.ssrc);
      if (r.type === 'inbound-rtp' && r.totalSamplesReceived > 0 && r.concealedSamples < r.totalSamplesReceived) once('first samples ' + r.ssrc);
    });
  }, 10);
  setTimeout(() => clearInterval(poll), 25000);`);
edit(A, 'return { notes: () => voiceStats };', 'return { notes: () => ({ voiceStats, events }) };');
edit('bench/arena/run.mjs', 'const joinedAt = Date.now();', 'const joinedAt = Date.now();');
edit('bench/arena/run.mjs', 'audio_heard_pct: audio.heard,', 'joined_at: joinedAt,\n      audio_heard_pct: audio.heard,');
if (process.env.SHORT) {
  edit('bench/arena/run.mjs', 'const WARMUP_MS = 12_000;', 'const WARMUP_MS = 7_000;');
  edit('bench/arena/lib/conditions.mjs', 'measureMs: 30_000, ...CONDITIONS[name]', 'measureMs: 3_000, ...CONDITIONS[name]');
}
