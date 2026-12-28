// The media path and the relay are two ways for the same voice. This notices, per speaker and
// within a fraction of a second, that the media path stopped bringing theirs, so that the relay
// can be asked for it without waiting for ICE to notice. No clocks or sockets of its own.

// Longer than jitter and any likely run of losses between two 20 ms frames.
export const QUIET_MS = 120;
// The relay answers but has nothing of theirs to add, while media brings others: they stopped talking.
const MUTED_MS = 1500;
// After the relay was needed, media must deliver this long before the relay is let go.
const STEADY_MS = 1000;
// Frames only the relay brought, over QUIET_MS or longer, before that counts as proof: the last
// packet before a mute can be lost on a good path too, and after it the relay can simply be first.
const PROOF_FRAMES = 3;
// The same for a speaker the relay was proven to be needed for.
const GONE_MS = 10_000;
// How much just-sent voice is repeated over the relay when it is first wanted: about as far
// behind as a jitter buffer still plays.
const RECENT_MS = 300;

export class MediaWatch {
  constructor() {
    this.speakers = new Map(); // id -> state
    this.relayAt = -Infinity;
  }

  /** Anything at all from the relay, pongs included: its silence about a speaker means something. */
  relayAlive(now) {
    this.relayAt = now;
  }

  /** `frames` of this speaker's voice that neither path had brought before arrived on `path`. */
  heard(id, path, now, frames = 1) {
    let s = this.speakers.get(id);
    if (path === 'media') {
      if (!s) this.speakers.set(id, (s = { media: now, back: now, asked: null, relayed: 0, since: 0, only: 0, proven: false }));
      if (now - s.media > QUIET_MS) s.back = now;
      s.media = now;
      if (!s.proven) s.only = 0;
    } else if (s && s.asked !== null && now - s.media > QUIET_MS && frames) {
      if (!s.only) s.since = now;
      s.only += frames;
      s.relayed = now;
      s.proven ||= s.only >= PROOF_FRAMES && now - s.since >= QUIET_MS;
    }
  }

  /**
   * Whether the media path still brings this speaker. While it does, what the relay adds is a
   * repair to the jitter buffer and no measure of how late the voice runs.
   */
  live(id, now) {
    const s = this.speakers.get(id);
    return !!s && now - s.media < STEADY_MS;
  }

  /**
   * Proof that the media path, and not a speaker, went quiet: it brings nobody, and the relay has
   * what it lacks. With one other speaker, the broken end may still be theirs.
   */
  failing(now) {
    const all = [...this.speakers.values()];
    return all.every((s) => now - s.media > QUIET_MS) && all.some((s) => s.asked !== null && s.proven);
  }

  /** Whether to ask the relay for other people's voice. */
  wanted(now) {
    let wanted = false;
    // A mute and a dead path sound the same. Only voice arriving over media tells them apart, and
    // while none does, asking for a silent speaker costs no voice bytes: they send none.
    const carries = [...this.speakers.values()].some((s) => now - s.media <= QUIET_MS);
    for (const [id, s] of this.speakers) {
      const quiet = now - s.media > QUIET_MS;
      if (s.asked === null) {
        if (!quiet) continue;
        Object.assign(s, { asked: now, only: 0, proven: false, relayed: now });
      } else if (!quiet) {
        if (!s.proven || now - s.back >= STEADY_MS) {
          s.asked = null;
          continue;
        }
      } else if (carries && now - this.relayAt < 500 && now - s.relayed > (s.proven ? GONE_MS : MUTED_MS)) {
        // Not expected again until media brings them.
        this.speakers.delete(id);
        continue;
      }
      wanted = true;
    }
    return wanted;
  }
}

/** The voice just sent, kept so the relay can start with what the media path may have lost. */
export class Recent {
  constructor() {
    this.kept = []; // [at, packet]
  }

  add(packet, now) {
    this.kept.push([now, packet]);
    while (now - this.kept[0][0] > RECENT_MS) this.kept.shift();
  }

  since(now) {
    return this.kept.filter(([at]) => now - at <= RECENT_MS).map(([, packet]) => packet);
  }
}
