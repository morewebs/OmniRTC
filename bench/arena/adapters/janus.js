// Janus's own JavaScript library, used as its videoroom demo uses it: one publisher handle,
// one subscriber handle for every feed, Unified Plan multistream. Simulcast is the demo's
// option, switched on as the other contestants have it. The demo has no recovery; this adds the
// documented ICE restart and session reclaim, as the arena does for mediasoup: a keepalive every
// 2 s, and after 6 s of silence from the server the session is claimed on a new socket (a socket
// whose address has gone can say nothing, not even that it closed, for a long time). A claimed
// session, and the browser saying its network changed, restart ICE on both connections: Janus
// keeps sending to the old address while ICE still reads "connected".
const Janus = window.Janus;
const ROOM = 1234;

export async function join({ role, id = role, server, tracks, hearTrack, watch }) {
  await new Promise((resolve) => Janus.init({ debug: false, callback: resolve }));
  // The library does not say when the server last spoke; its socket maker is there to be replaced.
  let heard = Date.now();
  const open = Janus.newWebSocket;
  Janus.newWebSocket = (...args) => {
    const socket = open(...args);
    heard = Date.now();
    socket.addEventListener('message', () => { heard = Date.now(); });
    return socket;
  };
  let publisher;
  let subscriber;
  let subscribing = false;
  const feeds = new Set();
  const seen = new Set();
  const state = {};
  let pending = [];

  const restarts = new Set();
  const restartWhileBroken = async (name, restart) => {
    if (restarts.has(name)) return;
    restarts.add(name);
    while (['disconnected', 'failed'].includes(state[name])) {
      restart();
      await new Promise((r) => setTimeout(r, 2000));
    }
    restarts.delete(name);
  };

  const offer = (iceRestart) => publisher.createOffer({
    iceRestart,
    tracks: iceRestart ? undefined : [
      tracks.audio && { type: 'audio', capture: tracks.audio, recv: false },
      tracks.video && { type: 'video', capture: tracks.video, recv: false, simulcast: true, dontStop: true },
      tracks.screen && { type: 'screen', capture: tracks.screen, recv: false, dontStop: true },
    ].filter(Boolean),
    success: (jsep) => publisher.send({ message: { request: 'configure', audio: true, video: true }, jsep }),
    error: (e) => console.error(`janus offer: ${e.message || e}`),
  });

  const subscribe = () => {
    if (!pending.length || subscribing) return;
    const streams = pending;
    pending = [];
    if (subscriber) {
      subscriber.send({ message: { request: 'subscribe', streams } });
      return;
    }
    subscribing = true;
    janus.attach({
      plugin: 'janus.plugin.videoroom',
      success: (handle) => {
        subscriber = handle;
        subscribing = false;
        handle.send({ message: { request: 'join', ptype: 'subscriber', room: ROOM, streams } });
        subscribe();
      },
      iceState: (s) => {
        state.subscriber = s;
        if (s === 'disconnected' || s === 'failed') restartWhileBroken('subscriber', () => subscriber.send({ message: { request: 'configure', restart: true } }));
      },
      onmessage: (message, jsep) => {
        if (!jsep) return;
        subscriber.createAnswer({
          jsep,
          tracks: [],
          success: (answer) => subscriber.send({ message: { request: 'start', room: ROOM }, jsep: answer }),
          error: (e) => console.error(`janus answer: ${e.message || e}`),
        });
      },
      onremotetrack: (track, mid, on) => {
        if (!on || role !== 'listener' || seen.has(track)) return;
        seen.add(track);
        if (track.kind === 'video') watch(track);
        else hearTrack(track);
      },
    });
  };

  const add = (publishers) => {
    for (const p of publishers || []) {
      if (feeds.has(p.id)) continue;
      feeds.add(p.id);
      pending.push({ feed: p.id });
    }
    subscribe();
  };

  let janus;
  await new Promise((resolve, reject) => {
    janus = new Janus({
      server: `ws://${server.ip}:${server.port}`,
      iceServers: [],
      keepAlivePeriod: 2000,
      success: resolve,
      error: (e) => {
        reject(new Error(e));
        const retry = () => janus.reconnect({ success: () => {}, error: () => setTimeout(retry, 500) });
        setTimeout(retry, 500);
      },
    });
  });
  const restartBoth = () => {
    if (role === 'speaker') offer(true);
    subscriber?.send({ message: { request: 'configure', restart: true } });
  };
  const reclaim = () => {
    heard = Date.now();
    janus.reconnect({ success: restartBoth, error: () => {} });
  };
  setInterval(() => { if (Date.now() - heard > 6000) reclaim(); }, 1000);
  window.addEventListener('online', reclaim);
  navigator.connection?.addEventListener('change', reclaim);
  janus.attach({
    plugin: 'janus.plugin.videoroom',
    success: (handle) => {
      publisher = handle;
      handle.send({ message: { request: 'join', room: ROOM, ptype: 'publisher', display: id } });
    },
    iceState: (s) => {
      state.publisher = s;
      if (s === 'disconnected' || s === 'failed') restartWhileBroken('publisher', () => offer(true));
    },
    onmessage: (message, jsep) => {
      if (message.videoroom === 'joined' && role === 'speaker') offer(false);
      add(message.publishers);
      if (jsep) publisher.handleRemoteJsep({ jsep });
    },
  });
  return { notes: () => ({ ...state, feeds: feeds.size }) };
}
