// The page's side of the voice channel: audio graph, carrier stream and the fallback relay socket.
const PING_MS = 200;
const STALL_MS = 700; // silence on the relay this long means the network changed under us
const REPLACE_MS = 5000; // a replacement socket still silent after this is given up for another

/** True when this browser has what the channel needs; without it `createVoice` does nothing. */
export function voiceSupported() {
  return ['RTCRtpScriptTransform', 'AudioEncoder', 'AudioDecoder', 'AudioWorkletNode'].every((name) => name in globalThis);
}

function withoutChannel() {
  const context = new AudioContext({ sampleRate: 48000, latencyHint: 'interactive' });
  return {
    ready: Promise.resolve(),
    context,
    output: context.createGain(),
    setTrack() { context.resume().catch(() => {}); },
    useSender() {},
    useReceiver() {},
    setMediaUp() {},
    setOutputDevice(id) { context.setSinkId?.(id || '').catch(() => {}); },
    stats: () => Promise.resolve({ counts: {}, level: null, speakers: {} }),
    close() { context.close().catch(() => {}); },
  };
}

/**
 * openRelay() returns a new WebSocket that is authenticated (or authenticates itself) to a relay
 * speaking the protocol in relay.md.
 *
 * onPaths({media, relay}) is told, once media has first been up, when either of the two ways for
 * voice starts or stops working. `media: false` with `relay: true` means the network carries but
 * the media path brings nobody, so a restart is worth it (with a single other speaker it may be
 * their end that is broken); with both false the network itself is stalled.
 *
 * In a browser without what the channel needs it returns one that touches no sender or receiver,
 * so the browser sends and plays the voice itself and the application need not choose.
 */
export function createVoice({ openRelay, onPaths }) {
  if (!voiceSupported()) return withoutChannel();
  const context = new AudioContext({ sampleRate: 48000, latencyHint: 'interactive' });
  const worker = new Worker(new URL('./worker.js', import.meta.url), { type: 'module' });
  const playoutChannel = new MessageChannel();
  const captureChannel = new MessageChannel();
  const output = context.createGain();
  const wired = new WeakSet();
  let capture = null;
  let source = null;
  let track = null;
  let closed = false;
  let relay = null;
  let heard = 0;
  let relayOpenedAt = 0;
  let mediaUp = false;
  let everUp = false;
  let mediaHeardAt = 0;
  let suspect = false;
  let missing = false; // someone's voice stopped coming over media: ask the relay for it
  let failing = false; // and the relay proved it was the path
  let paths = '';
  let asked = false;
  let others = false;
  let waiting = [];

  const ready = context.audioWorklet.addModule(new URL('./worklet.js', import.meta.url)).then(() => {
    if (closed) return;
    const playout = new AudioWorkletNode(context, 'omnirtc-playout', { numberOfInputs: 0, outputChannelCount: [1] });
    playout.port.postMessage({ port: playoutChannel.port1 }, [playoutChannel.port1]);
    playout.connect(output).connect(context.destination);
    capture = new AudioWorkletNode(context, 'omnirtc-capture', { numberOfOutputs: 0, channelCount: 1, channelCountMode: 'explicit' });
    capture.port.postMessage({ port: captureChannel.port1 }, [captureChannel.port1]);
    worker.postMessage({ type: 'ports', capturePort: captureChannel.port2, playoutPort: playoutChannel.port2 }, [captureChannel.port2, playoutChannel.port2]);
    connectTrack();
  });

  function connectTrack() {
    source?.disconnect();
    source = null;
    if (!capture || !track) return;
    source = context.createMediaStreamSource(new MediaStream([track]));
    source.connect(capture);
  }

  // The relay is wanted while the media path cannot be trusted.
  function update() {
    const want = !mediaUp || suspect || missing;
    if (want !== asked && relay?.readyState === WebSocket.OPEN) {
      asked = want;
      relay.send(JSON.stringify({ type: 'want', relay: want }));
    }
    // My own voice goes too when my path looks dead. One speaker gone quiet is no such sign, and
    // they may only be muted: the others ask for mine if it stops reaching them.
    worker.postMessage({ type: 'relaying', on: !mediaUp || suspect || failing || others });
    const now = { media: mediaUp && !failing, relay: relay?.readyState === WebSocket.OPEN && performance.now() - heard < STALL_MS };
    const told = `${now.media} ${now.relay}`;
    // Before the media connection first comes up there is no path to call broken.
    if (everUp && told !== paths) {
      paths = told;
      onPaths?.(now);
    }
  }

  function connectRelay() {
    if (closed) return;
    const socket = openRelay();
    socket.binaryType = 'arraybuffer';
    relayOpenedAt = performance.now();
    socket.onmessage = ({ data }) => {
      // The first socket to speak wins; the one it replaces is dropped.
      if (socket !== relay) {
        relay?.close();
        relay = socket;
        asked = false;
        waiting = waiting.filter((other) => other !== socket);
      }
      heard = performance.now();
      worker.postMessage({ type: 'relayAlive' });
      if (typeof data !== 'string') {
        const bytes = new Uint8Array(data);
        const from = new TextDecoder().decode(bytes.subarray(1, 1 + bytes[0]));
        const packet = bytes.slice(1 + bytes[0]);
        worker.postMessage({ type: 'relayed', from, packet }, [packet.buffer]);
        return;
      }
      const message = JSON.parse(data);
      if (message.type === 'send_relay') others = message.on;
      else if (message.type === 'report') worker.postMessage({ type: 'report', from: message.from, report: message });
      update();
    };
    socket.onclose = () => {
      waiting = waiting.filter((other) => other !== socket);
      if (socket === relay) relay = null;
    };
    waiting.push(socket);
    if (!relay) {
      relay = socket;
      heard = 0;
    }
  }

  const timer = setInterval(() => {
    const now = performance.now();
    if (relay?.readyState === WebSocket.OPEN) relay.send('{"type":"ping"}');
    for (const socket of waiting) if (socket !== relay && socket.readyState === WebSocket.OPEN) socket.send('{"type":"ping"}');
    const stalled = relay?.readyState === WebSocket.OPEN && heard > 0 && now - heard > STALL_MS;
    if (stalled) suspect = true;
    // Do not wait for the old socket to notice it is dead: race new ones against it.
    // One already on its way gets time to open, which takes seconds on a slow link.
    const racing = waiting.some((socket) => socket !== relay);
    if ((!relay || stalled) && now - relayOpenedAt > (racing ? REPLACE_MS : stalled ? 500 : 800)) {
      for (const socket of waiting.splice(0)) if (socket !== relay) socket.close();
      connectRelay();
    }
    if (suspect && now - mediaHeardAt < 300 && now - heard < STALL_MS) suspect = false;
    update();
    tellRed();
  }, PING_MS);

  worker.onmessage = ({ data }) => {
    if (data.type === 'bitrate') {
      setBitrate(data.bitrate);
    } else if (data.type === 'relay') {
      // A repeat of the last moments may go over the limit that keeps the live voice from queuing.
      if (relay?.readyState === WebSocket.OPEN && (data.replay || relay.bufferedAmount < 4000)) relay.send(data.packet);
    } else if (data.type === 'paths') {
      ({ missing, failing } = data);
      update();
    } else if (data.type === 'report') {
      if (relay?.readyState === WebSocket.OPEN) relay.send(JSON.stringify(data));
    } else if (data.type === 'media') {
      mediaHeardAt = performance.now();
    } else if (data.type === 'stats') {
      pendingStats?.(data);
    } else if (data.type === 'error') {
      console.warn('voice:', data.message);
    }
  };
  let pendingStats = null;

  let carrier = null;
  async function setBitrate(bitrate) {
    const parameters = carrier?.getParameters();
    if (!parameters?.encodings?.length) return;
    parameters.encodings[0].maxBitrate = bitrate;
    await carrier.setParameters(parameters).catch(() => {});
  }

  // Known only once negotiated, and needed where an encoded frame does not name its codec.
  let redTypes = '';
  function tellRed() {
    const types = carrier?.getParameters().codecs?.filter((c) => /\/red$/i.test(c.mimeType)).map((c) => c.payloadType) ?? [];
    if (String(types) === redTypes) return;
    redTypes = String(types);
    worker.postMessage({ type: 'red', types });
  }

  connectRelay();

  return {
    ready,
    context,
    /** Everything being played, for level meters or recording. */
    output,
    /** The microphone (with the browser's echo cancellation already applied), or null when muted. */
    setTrack(next) {
      if (next === track) return;
      track = next;
      context.resume().catch(() => {});
      connectTrack();
    },
    /** The audio sender whose encoded frames we protect. */
    useSender(sender) {
      carrier = sender;
      setBitrate(24000);
      sender.transform = new RTCRtpScriptTransform(worker, { direction: 'send' });
    },
    /** A subscribed audio receiver and who speaks on it; call again when that changes. */
    useReceiver(receiver, mid, id) {
      worker.postMessage({ type: 'speaker', mid, id });
      if (wired.has(receiver)) return;
      wired.add(receiver);
      receiver.transform = new RTCRtpScriptTransform(worker, { direction: 'recv', mid });
    },
    /** Whether the peer connection is currently connected. */
    setMediaUp(up) {
      mediaUp = up;
      everUp ||= up;
      update();
    },
    setOutputDevice(id) {
      context.setSinkId?.(id || '').catch(() => {});
    },
    stats() {
      return new Promise((resolve) => {
        pendingStats = resolve;
        worker.postMessage({ type: 'stats' });
      });
    },
    close() {
      closed = true;
      clearInterval(timer);
      for (const socket of [relay, ...waiting]) socket?.close();
      worker.terminate();
      context.close().catch(() => {});
    },
  };
}
