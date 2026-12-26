// LiveKit's official client, with the options its documentation recommends for a call
// (adaptiveStream and dynacast); everything else is the library's default.
const { Room, RoomEvent, Track } = window.LivekitClient;

export async function join({ role, server, tracks, hearTrack, watch }) {
  const room = new Room({ adaptiveStream: true, dynacast: true });
  room.on(RoomEvent.TrackSubscribed, (track) => {
    if (role !== 'listener') return;
    const element = track.attach();
    // adaptiveStream asks for the layer that fits the element: show the screen at its own size,
    // as the other contestants receive it, and not as a thumbnail.
    if (track.source === Track.Source.ScreenShare) Object.assign(element.style, { width: '1280px', height: '720px' });
    if (track.kind === 'video') watch(track.mediaStreamTrack, element);
    else hearTrack(track.mediaStreamTrack);
  });
  await room.connect(`ws://${server.ip}:${server.port}`, server.tokens[role]);
  if (role === 'speaker') {
    const local = room.localParticipant;
    await Promise.all([
      [tracks.audio, Track.Source.Microphone],
      [tracks.video, Track.Source.Camera],
      [tracks.screen, Track.Source.ScreenShare],
    ].filter(([track]) => track).map(([track, source]) => local.publishTrack(track, { source })));
  }
  return { notes: () => ({ state: room.state }) };
}
