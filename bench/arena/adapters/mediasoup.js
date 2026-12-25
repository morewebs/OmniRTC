// mediasoup-client with the produce settings of the official mediasoup-demo. mediasoup leaves
// signalling to the application: this is a small one that reconnects, and restarts ICE when a
// transport says it is disconnected or failed, as the mediasoup documentation asks.
const { Device } = window.mediasoupClient;

function signalling(url, onNotice, onReconnected) {
  let socket;
  let next = 1;
  let heard = 0;
  const waiting = new Map();
  let opened;
  const open = () => new Promise((resolve) => {
    socket = new WebSocket(url);
    heard = Date.now();
    socket.onopen = () => resolve();
    socket.onmessage = ({ data }) => {
      heard = Date.now();
      const message = JSON.parse(data);
      if (message.id) {
        waiting.get(message.id)?.resolve(message.data);
        waiting.delete(message.id);
      } else if (message.method) onNotice(message);
    };
    socket.onclose = () => lost(socket);
  });
  const lost = (which) => {
    if (which !== socket) return;
    socket.onclose = socket.onmessage = null;
    socket.close();
    socket = null;
    setTimeout(() => {
      opened = open().then(() => {
        for (const [id, w] of waiting) socket.send(JSON.stringify({ id, method: w.method, data: w.data }));
        onReconnected();
      });
    }, 300);
  };
  opened = open();
  setInterval(() => {
    if (socket?.readyState !== 1) {
      if (socket && Date.now() - heard > 5000) lost(socket);
      return;
    }
    if (Date.now() - heard > 6000) lost(socket);
    else socket.send('{"method":"ping"}');
  }, 2000);
  return {
    async request(method, data) {
      await opened;
      const id = next++;
      return new Promise((resolve) => {
        waiting.set(id, { resolve, method, data });
        if (socket?.readyState === 1) socket.send(JSON.stringify({ id, method, data }));
      });
    },
  };
}

export async function join({ role, id = role, room, server, tracks, hearTrack, watch }) {
  const device = new Device();
  const sends = role === 'speaker';
  // In a room everybody hears everybody, as with the other contestants, whose servers subscribe
  // every participant.
  const receives = !sends || room;
  const transports = {};
  let consumerQueue = Promise.resolve();
  let ready;
  const isReady = new Promise((resolve) => { ready = resolve; });
  const restarting = new Set();
  const restart = async (transport) => {
    if (restarting.has(transport) || !transport || transport.closed) return;
    restarting.add(transport);
    while (['disconnected', 'failed'].includes(transport.connectionState)) {
      const iceParameters = await signal.request('restartIce', { transportId: transport.id });
      await transport.restartIce({ iceParameters });
      await new Promise((r) => setTimeout(r, 2000));
    }
    restarting.delete(transport);
  };
  const signal = signalling(
    `ws://${server.ip}:${server.port}/?id=${id}`,
    (notice) => {
      if (notice.method !== 'newConsumer') return;
      consumerQueue = consumerQueue.then(async () => {
        await isReady;
        const consumer = await transports.recv.consume(notice.data);
        if (consumer.kind === 'video') watch(consumer.track);
        else hearTrack(consumer.track);
        await signal.request('resume', { consumerId: consumer.id });
      });
    },
    () => Object.values(transports).forEach(restart),
  );

  const capabilities = await signal.request('getRouterRtpCapabilities');
  await device.load({ routerRtpCapabilities: capabilities });
  const create = async (direction) => {
    const info = await signal.request('createTransport', { direction });
    const transport = direction === 'send' ? device.createSendTransport(info) : device.createRecvTransport(info);
    transport.on('connect', ({ dtlsParameters }, done, failed) => {
      signal.request('connectTransport', { transportId: transport.id, dtlsParameters }).then(done, failed);
    });
    transport.on('connectionstatechange', (state) => {
      if (state === 'disconnected' || state === 'failed') restart(transport);
    });
    transports[direction] = transport;
    return transport;
  };
  if (receives) {
    await create('recv');
    await signal.request('join', { rtpCapabilities: device.recvRtpCapabilities });
    ready();
  }
  if (sends) {
    const transport = await create('send');
    transport.on('produce', ({ kind, rtpParameters, appData }, done, failed) => {
      signal.request('produce', { transportId: transport.id, kind, rtpParameters, appData }).then(done, failed);
    });
    await transport.produce({ track: tracks.audio, stopTracks: false, codecOptions: { opusStereo: true, opusDtx: true, opusFec: true, opusNack: true } });
    if (tracks.video) await transport.produce({
      track: tracks.video,
      stopTracks: false,
      // The demo sends three layers from a 720p camera (/4, /2, full). From this 640x360 source
      // Chrome sends only two, so these are the demo's smallest and full ones.
      encodings: [
        { scaleResolutionDownBy: 4, maxBitrate: 500_000, scalabilityMode: 'L1T3' },
        { scaleResolutionDownBy: 1, maxBitrate: 5_000_000, scalabilityMode: 'L1T3' },
      ],
      codecOptions: { videoGoogleStartBitrate: 1000 },
    });
    if (tracks.screen) await transport.produce({
      track: tracks.screen,
      stopTracks: false,
      appData: { screen: true },
      encodings: [{ maxBitrate: 5_000_000, scalabilityMode: 'L1T3' }],
      codecOptions: { videoGoogleStartBitrate: 1000 },
    });
  }
  return { notes: () => ({ state: Object.values(transports).map((t) => t.connectionState).join(' ') }) };
}
