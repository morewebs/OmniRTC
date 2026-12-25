// A minimal mediasoup application with the server settings of the official mediasoup-demo
// (server/config.example.mjs): its codecs, transport bitrates, UDP and TCP, consumers created
// paused and resumed by the client.
import { createRequire } from 'node:module';
import { join } from 'node:path';

const require = createRequire(join(process.env.ARENA_DEPS, 'x.js'));
const mediasoup = require('mediasoup');
const { WebSocketServer } = require('ws');
const [ip, port] = [process.env.ARENA_IP, Number(process.env.ARENA_PORT)];

const worker = await mediasoup.createWorker({ logLevel: 'warn' });
const router = await worker.createRouter({
  mediaCodecs: [
    { kind: 'audio', mimeType: 'audio/opus', clockRate: 48000, channels: 2 },
    { kind: 'video', mimeType: 'video/VP8', clockRate: 90000, parameters: { 'x-google-start-bitrate': 1000 } },
  ],
});
const webRtcServer = await worker.createWebRtcServer({
  listenInfos: [
    { protocol: 'udp', ip, port: 44444 },
    { protocol: 'tcp', ip, port: 44444 },
  ],
});
const peers = new Map(); // id -> {socket, transports, consumers, capabilities}
const producers = [];

const send = (peer, message) => peer.socket.readyState === 1 && peer.socket.send(JSON.stringify(message));

async function consume(peer, producer) {
  const transport = [...peer.transports.values()].find((t) => t.appData.direction === 'recv');
  if (!router.canConsume({ producerId: producer.id, rtpCapabilities: peer.capabilities })) return;
  const consumer = await transport.consume({ producerId: producer.id, rtpCapabilities: peer.capabilities, paused: true });
  peer.consumers.set(consumer.id, consumer);
  send(peer, { method: 'newConsumer', data: { id: consumer.id, producerId: producer.id, kind: consumer.kind, rtpParameters: consumer.rtpParameters } });
}

const methods = {
  getRouterRtpCapabilities: () => router.rtpCapabilities,
  async createTransport(peer, { direction }) {
    const t = await router.createWebRtcTransport({
      webRtcServer,
      enableUdp: true,
      enableTcp: true,
      preferUdp: true,
      initialAvailableOutgoingBitrate: 1_000_000,
      appData: { direction },
    });
    peer.transports.set(t.id, t);
    return { id: t.id, iceParameters: t.iceParameters, iceCandidates: t.iceCandidates, dtlsParameters: t.dtlsParameters };
  },
  async connectTransport(peer, { transportId, dtlsParameters }) {
    await peer.transports.get(transportId).connect({ dtlsParameters });
    return {};
  },
  async produce(peer, { transportId, kind, rtpParameters, appData }) {
    const producer = await peer.transports.get(transportId).produce({ kind, rtpParameters, appData: { ...appData, peer: peer.id } });
    producers.push(producer);
    for (const other of peers.values()) if (other !== peer && other.capabilities) await consume(other, producer);
    return { id: producer.id };
  },
  async join(peer, { rtpCapabilities }) {
    peer.capabilities = rtpCapabilities;
    const theirs = producers.filter((p) => p.appData.peer !== peer.id);
    setImmediate(async () => { for (const p of theirs) await consume(peer, p); });
    return {};
  },
  async resume(peer, { consumerId }) {
    await peer.consumers.get(consumerId)?.resume();
    return {};
  },
  async restartIce(peer, { transportId }) {
    return peer.transports.get(transportId).restartIce();
  },
  ping: () => ({}),
};

new WebSocketServer({ host: ip, port }).on('connection', (socket, request) => {
  const id = new URL(request.url, 'ws://x').searchParams.get('id');
  const peer = peers.get(id) || { id, transports: new Map(), consumers: new Map(), done: new Map() };
  peers.set(id, peer);
  peer.socket = socket;
  socket.on('message', async (raw) => {
    const { id: request, method, data } = JSON.parse(raw);
    if (method === 'ping') return send(peer, { pong: true });
    // A request repeated after a reconnect is answered once.
    if (!peer.done.has(request)) peer.done.set(request, Promise.resolve(methods[method](peer, data)));
    try {
      send(peer, { id: request, data: await peer.done.get(request) });
    } catch (error) {
      console.error(method, error.message);
    }
  });
});
console.log('ready');
