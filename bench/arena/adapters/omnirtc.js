// OmniRTC's own client, wired the way its API asks an application to: the media connection and
// the reconnecting signalling socket. `voice` also adds its second voice channel.
import { MediaConnection, SignalSocket } from '/client/index.js';

export async function join({ role, server, tracks, hearTrack, hearNode, watch }, { voice = null, mic = false } = {}) {
  let mine = role === 'speaker' ? { audio: tracks.audio, video: tracks.video, share: tracks.screen } : { audio: null, video: null, share: null };
  const url = `ws://${server.ip}:${server.port}`;
  let connection = null;
  const heard = new Set();
  let channel = null;
  if (voice?.listenerWithout && role === 'listener') voice = null;
  if (mic && role === 'listener') {
    const ctx = new AudioContext({ sampleRate: 48000 });
    const out = ctx.createMediaStreamDestination();
    const osc = ctx.createOscillator();
    osc.connect(out);
    osc.start();
    await ctx.resume();
    mine = { ...mine, audio: out.stream.getAudioTracks()[0] };
  }
  if (voice) {
    const { createVoice } = await import('/client/voice/index.js');
    channel = createVoice({ openRelay: () => new WebSocket(`${url}/relay?id=${role}`) });
    await channel.ready;
    if (role === 'listener') hearNode(channel.context, channel.output);
    channel.setTrack(mine.audio);
  }

  function changed(change) {
    if (channel && change.iceState) channel.setMediaUp(change.iceState === 'connected' || change.iceState === 'completed');
    for (const stream of [...Object.values(change.streams || {}), ...Object.values(change.screens || {})]) {
      for (const track of stream.getTracks()) {
        if (role !== 'listener') continue;
        if (track.kind === 'video') watch(track);
        else if (!heard.has(track)) {
          heard.add(track);
          hearTrack(track, channel?.context);
        }
      }
    }
    if (channel && change.streams) {
      for (const [mid, entry] of connection.receiving) {
        if (entry.track.kind === 'audio') channel.useReceiver(entry.receiver, mid, entry.peer);
      }
    }
  }

  function fresh() {
    connection?.close();
    connection = new MediaConnection({
      iceServers: [],
      PeerConnection: voice?.PeerConnection || window.RTCPeerConnection,
      send: (message) => socket.send(message),
      onChange: changed,
      onFailed: fresh,
      onSilence: () => socket.probe(),
    });
    connection.start(mine);
    if (channel && role === 'speaker') channel.useSender(connection.audioTx.sender);
  }

  const socket = new SignalSocket({
    url: () => `${url}/ws?id=${role}`,
    onOpen: () => socket.send({ type: 'hello', ufrag: connection?.id }),
    onMessage: (message) => {
      if (message.type === 'joined') fresh();
      else if (message.type === 'resumed') connection.resync();
      else if (message.type === 'answer' || message.type === 'offer') {
        connection?.signal(voice?.sdp ? { ...message, sdp: voice.sdp(message.sdp) } : message);
      }
      if (message.type === 'joined' || message.type === 'resumed') socket.settled();
    },
    onLost: () => {},
  });
  const moved = () => {
    connection?.moved('network');
    socket.probe();
  };
  window.addEventListener('online', moved);
  navigator.connection?.addEventListener('change', moved);
  socket.connect();
  let voiceStats = null;
  if (channel) setInterval(() => channel.stats().then((s) => { voiceStats = { counts: s.counts, level: s.level, speakers: s.speakers }; }), 1000);
  return { notes: () => voiceStats };
}
