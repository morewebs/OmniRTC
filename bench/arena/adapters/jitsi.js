import { peek } from '/lib/peek.js';
// lib-jitsi-meet, the library the Jitsi Meet application is built on, with the configuration the
// installer wrote for that application. Peer to peer is off, or two participants would not use
// the server at all. What the listener asks to receive is what the application asks for when a
// screen share is on stage: the screen at full size, the camera at the size it is shown.
const load = (src) => new Promise((resolve, reject) => {
  const script = Object.assign(document.createElement('script'), { src, onload: resolve, onerror: reject });
  document.head.append(script);
});
await load('/vendor/jitsi-config.js');
await load('/vendor/lib-jitsi-meet.min.js');
const JitsiMeetJS = window.JitsiMeetJS;

export async function join({ role, id = role, tracks, hearTrack, watch }) {
  const config = window.config;
  JitsiMeetJS.init(config);
  JitsiMeetJS.setLogLevel(JitsiMeetJS.logLevels.ERROR);
  // As the web application does: tell the library what the browser says about the network.
  const online = () => JitsiMeetJS.setNetworkInfo({ isOnline: navigator.onLine });
  window.addEventListener('online', online);
  window.addEventListener('offline', online);
  const connection = new JitsiMeetJS.JitsiConnection(null, null, { ...config, serviceUrl: 'wss://meet.arena/xmpp-websocket?room=arena' });
  await new Promise((resolve, reject) => {
    connection.addEventListener(JitsiMeetJS.events.connection.CONNECTION_ESTABLISHED, resolve);
    connection.addEventListener(JitsiMeetJS.events.connection.CONNECTION_FAILED, reject);
    connection.connect({ name: id });
  });
  const conference = connection.initJitsiConference('arena', { ...config, p2p: { enabled: false } });
  const events = JitsiMeetJS.events.conference;
  const wanted = {};
  conference.on(events.TRACK_ADDED, (track) => {
    if (track.isLocal() || role !== 'listener') return;
    if (track.getType() === 'audio') {
      hearTrack(track.getTrack());
      return;
    }
    const element = Object.assign(document.createElement('video'), { muted: true, autoplay: true, playsInline: true });
    const screen = track.getVideoType() === 'desktop';
    if (screen) Object.assign(element.style, { width: '1280px', height: '720px' });
    document.body.append(element);
    track.attach(element);
    wanted[track.getSourceName()] = { maxHeight: screen ? 2160 : 360 };
    conference.setReceiverConstraints({ lastN: -1, constraints: { ...wanted }, defaultConstraints: { maxHeight: 360 }, onStageSources: screen ? [track.getSourceName()] : [] });
    watch(track.getTrack(), element);
  });
  await new Promise((resolve) => {
    conference.on(events.CONFERENCE_JOINED, resolve);
    conference.join();
  });
  if (role === 'speaker') {
    const infos = [
      tracks.audio && { track: tracks.audio, mediaType: 'audio' },
      tracks.video && { track: tracks.video, mediaType: 'video', videoType: 'camera' },
      tracks.screen && { track: tracks.screen, mediaType: 'video', videoType: 'desktop', sourceType: 'screen' },
    ].filter(Boolean).map((t) => ({ ...t, stream: new MediaStream([t.track]) }));
    for (const local of JitsiMeetJS.createLocalTracksFromMediaStreams(infos)) await conference.addTrack(local);
  }
  conference.setSenderVideoConstraint(720);
  return { notes: async () => ({ participants: conference.getParticipantCount(), config: window.config.videoQuality, streams: await peek() }) };
}
