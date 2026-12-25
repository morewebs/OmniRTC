// The answer a server gives to an ICE restart when its own side does not change: its
// descriptions, as they stand, with the DTLS role it took the first time.

const sections = (sdp) => sdp.split(/\r\n(?=m=)/);
const midOf = (section) => /^a=mid:(.*)$/m.exec(section)?.[1]?.trim();

export const setupOf = (sdp) => /^a=setup:(active|passive)/m.exec(sdp)?.[1] || 'passive';

/**
 * `first` is the server's first answer (it describes what the server receives, including
 * simulcast), `latest` its most recent description, `offer` the restart offer being answered.
 */
export function restartAnswer(first, latest, offer) {
  const [session, ...media] = sections(latest.replace(/\r\n$/, ''));
  const firstByMid = new Map(sections(first.replace(/\r\n$/, '')).slice(1).map((s) => [midOf(s), s]));
  const byMid = new Map(media.map((s) => [midOf(s), s]));
  const ordered = sections(offer.replace(/\r\n$/, '')).slice(1).map((s) => firstByMid.get(midOf(s)) || byMid.get(midOf(s)));
  const role = `a=setup:${setupOf(first)}`;
  return [session, ...ordered].join('\r\n').replace(/^a=setup:.*$/gm, role) + '\r\n';
}
