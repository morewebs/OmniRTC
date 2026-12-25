// The answer a server gives to an ICE restart when its own side does not change: its
// descriptions, as they stand, with the DTLS role it took the first time.

const sections = (sdp) => sdp.split(/\r\n(?=m=)/);
const midOf = (section) => /^a=mid:(.*)$/m.exec(section)?.[1]?.trim();

export const setupOf = (sdp) => /^a=setup:(active|passive)/m.exec(sdp)?.[1] || 'passive';

const CODEC_LINE = /^a=(rtpmap|fmtp|rtcp-fb):/;

/** The server may have changed which codec a shared screen is sent in since its first answer. */
function withCodecsOf(section, latest) {
  if (!section.startsWith('m=video')) return section;
  const [, ...rest] = section.split('\r\n');
  const lines = latest.split('\r\n');
  return [lines[0], ...rest.filter((line) => !CODEC_LINE.test(line)), ...lines.filter((line) => CODEC_LINE.test(line))].join('\r\n');
}

/** The name of the first codec of the section of `mid`, in lower case: the one its sender uses. */
export function firstCodec(sdp, mid) {
  const section = sections(sdp).find((s) => s.startsWith('m=') && midOf(s) === mid);
  const pt = section?.split('\r\n')[0].split(' ')[3];
  return pt && new RegExp(`^a=rtpmap:${pt} ([^/\r\n]+)`, 'm').exec(section)?.[1].toLowerCase();
}

/**
 * `first` is the server's first answer (it describes what the server receives, including
 * simulcast), `latest` its most recent description, `offer` the restart offer being answered.
 */
export function restartAnswer(first, latest, offer) {
  const [session, ...media] = sections(latest.replace(/\r\n$/, ''));
  const firstByMid = new Map(sections(first.replace(/\r\n$/, '')).slice(1).map((s) => [midOf(s), s]));
  const byMid = new Map(media.map((s) => [midOf(s), s]));
  const ordered = sections(offer.replace(/\r\n$/, '')).slice(1).map((s) => {
    const before = firstByMid.get(midOf(s));
    const now = byMid.get(midOf(s));
    return before && now ? withCodecsOf(before, now) : before || now;
  });
  const role = `a=setup:${setupOf(first)}`;
  return [session, ...ordered].join('\r\n').replace(/^a=setup:.*$/gm, role) + '\r\n';
}
