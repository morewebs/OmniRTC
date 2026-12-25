// One end of a packet probe, run inside a network namespace by the selfcheck:
//   probe.mjs recv <ip> <port> <ms>                 prints [[number, sent ms, arrived ms, bytes], ...]
//   probe.mjs send <ip> <port> <kbit/s> <ms> <bytes>
import dgram from 'node:dgram';

const [mode, ip, ...n] = process.argv.slice(2);
const now = () => performance.timeOrigin + performance.now();
const socket = dgram.createSocket({ type: 'udp4', recvBufferSize: 1 << 22 });

if (mode === 'recv') {
  const [port, ms] = n.map(Number);
  const got = [];
  socket.on('message', (m) => got.push([m.readUInt32BE(0), m.readDoubleBE(4), now(), m.length]));
  socket.bind(port, ip, () => {
    process.stderr.write('ready\n');
    setTimeout(() => { process.stdout.write(JSON.stringify(got)); socket.close(); }, ms);
  });
} else {
  const [port, kbit, ms, bytes] = n.map(Number);
  const gap = (bytes * 8) / kbit;
  const start = now();
  let sent = 0;
  const tick = () => {
    const elapsed = now() - start;
    while (sent * gap <= Math.min(elapsed, ms - gap)) {
      const packet = Buffer.alloc(bytes);
      packet.writeUInt32BE(sent++, 0);
      packet.writeDoubleBE(now(), 4);
      socket.send(packet, port, ip, () => {});
    }
    if (elapsed < ms) setTimeout(tick, 2);
    else setTimeout(() => { process.stdout.write(String(sent)); socket.close(); }, 100);
  };
  tick();
}
