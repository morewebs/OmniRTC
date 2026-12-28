// One WebRTC connection to an omnirtc media server: sends this page's tracks, receives
// everyone else's, and moves to a new network path without help from signalling.
//
// The server is ICE-lite and accepts a restarted ICE username from a new address, so a
// restart is applied locally: a new offer, answered with the server's unchanged description.
import { PATIENT_SILENT_MS, quietPath } from './recovery.js';
import { firstCodec, restartAnswer } from './sdp.js';
import { LeanVoice, SendQueue, UplinkGate } from './uplink.js';

// The server sends something at least every 100 ms, which is what makes silence mean anything.
const POLL_MS = 100;
// A path that speaks again after we gave it up was only late: a stalled radio, or a computer too
// busy to read its packets. Restarting makes both worse, so for this long afterwards it takes
// much more silence to try again.
const PATIENT_FOR_MS = 60_000;
// No two restarts closer together than this.
const RESTART_APART_MS = 400;
// Joining is uneven: the handshake and the first tracks leave gaps of their own.
const SETTLE_MS = 3000;
const REPORT_MS = 10_000;

// The small quality is about this many lines high whatever the camera gives (see `cameraLadder`):
// much smaller and a face is a smudge, and it is what a weak link is shown.
const SMALL_LINES = 180;
// Above this estimate the camera goes before the shared screen, whose text needs less than its share
// and would otherwise leave the large camera quality unsent on a 1 Mbit/s uplink. Below the lower
// one the browser's own division is better: the camera first only makes it arrive late there.
const CAMERA_FIRST_BPS = 600_000;
const CAMERA_LAST_BPS = 450_000;
const CAMERA = [
  { rid: 'l', scaleResolutionDownBy: 2, maxBitrate: 120_000, maxFramerate: 30, scalabilityMode: 'L1T3', active: true },
  { rid: 'h', scaleResolutionDownBy: 1, maxBitrate: 700_000, maxFramerate: 30, scalabilityMode: 'L1T2', active: true },
];
// Two qualities at full size, so text stays sharp on a weak link: a slow one gives up motion,
// not pixels. The server picks per listener.
// A browser that keeps only one sends `h`, which is what was sent before there were two.
// Chrome sends the second only with more than 1 Mbit/s of uplink: see `watchShare`.
const SCREEN = [
  { rid: 'l', scaleResolutionDownBy: 1, maxBitrate: 100_000, maxFramerate: 3, scalabilityMode: 'L1T1', active: true },
  { rid: 'h', scaleResolutionDownBy: 1, maxBitrate: 1_200_000, maxFramerate: 15, scalabilityMode: 'L1T3', active: true },
];

// AV1 sends a page of text in so much less that one sharp quality fits a link that fits voice:
// the slow one is left off. The server names AV1 first for the screen while everyone can play it.
const SCREEN_AV1 = { maxBitrate: 100_000, maxFramerate: 15, scalabilityMode: 'L1T1' };
// A decoder that says it can and cannot: this long with frames arriving and hardly any coming out,
// or each taking this long, twice over.
const DECODE_WINDOW_MS = 4000;
const DECODE_TOO_SLOW_S = 0.25;

// Below that `h` stops and viewers get two pictures a second over a link that carries fifteen,
// so `h` goes alone. Both come back once there has been room for them for a while, a longer
// while each time it did not last.
const SHARE_WINDOW_MS = 6000;
const BOTH_NEED_BPS = 1_200_000;
// Narrower than this the slow one alone is all there is room for, and the first picture of the
// other would only fill the queue.
const SHARP_NEEDS_BPS = 400_000;
const BOTH_WAIT_MS = 8000;
const BOTH_WAIT_MAX_MS = 120_000;

// A browser remembers a queue for half a minute and holds voice that much later. When it holds
// this long and nothing has needed it for a while, the server is told, and makes it forget.
const HELD_LONG_MS = 200;
const HELD_WINDOW_MS = 500;
const HELD_CALM_MS = 3000;
const HELD_SAY_MS = 1000;
// Packets this unevenly spaced, in seconds, or this much made-up sound at a poll: still needed.
const HELD_JITTER_S = 0.03;
const HELD_CONCEALED = 480;

/** CAMERA for this camera: the scale that makes the small one, whichever way the phone is held. */
function cameraLadder(track) {
  const { width, height } = track?.getSettings?.() || {};
  const lines = Math.min(width, height);
  if (!(lines > 0)) return CAMERA;
  return [{ ...CAMERA[0], scaleResolutionDownBy: Math.max(1, lines / SMALL_LINES) }, CAMERA[1]];
}

// What each voice frame is held to on an uplink that cannot carry the voice: see `LeanVoice`.
const LEAN_VOICE_BPS = 24_000;

// What a camera is held to while a queue of its own making is in the sender: see `SendQueue`.
const QUEUED_CAMERA_BPS = 40_000;

// After an uplink heals, Chrome's estimate of it grows by a few percent a second. But Chrome
// probes at once, up to twice the estimate and further while that passes, whenever the most it
// may send goes up. So while video is held back and nothing is wrong with the uplink, that limit
// is raised by a hair, soon at first and then more rarely.
//
// A probe costs a narrow uplink: it queues for a quarter of a second, and the voice with it. So it
// is for an uplink that has carried more on this network, and not for ever: one that never did, or
// has not healed for about a minute, is tried once a minute.
const NUDGE_BPS = 1000;
const NUDGE_STEPS = 20;
const NUDGE_WAIT_MS = 3000;
const NUDGE_WAIT_MAX_MS = 8000;
const NUDGE_TRIES = 8;
const NUDGE_RARELY_MS = 60_000;
// An estimate under Chrome's first guess, early in a call or on an uplink that has carried much
// more, with nothing waiting or lost: more likely a stall taken for a narrow uplink than one. It
// is probed again soon, not ever more rarely, for as many tries as there are.
// A report on what is sent that is older than this says nothing of the link now.
const FRESH_MS = 2000;
const NUDGE_FALLEN_BPS = 250_000;
const NUDGE_FALLEN_WAIT_MS = 1500;
const NUDGE_QUICK_MS = 15_000; // this long after video is taken back
const NUDGE_CARRIED = 2; // it has carried this many times the estimate, for a while
const NUDGE_CARRIED_MS = 2000;
const NUDGE_RTT_MS = 30; // this much over the best round trip, and something waits on the way
const NUDGE_LOSS = 0.02;
// An uplink whose estimate has held this much has shown itself wide, and a queue stands on it
// only if not one round trip in this long was short: see `UplinkGate`.
const WIDE_BPS = 600_000;
const STANDING_MS = 5000;

/** The browser's encodings given our settings by rid; a single one is the large one. */
function tune(encodings, wanted, layered) {
  encodings.forEach((encoding, i) => {
    const { rid, scalabilityMode, ...rest } = wanted[encodings.length === 1 ? 1 : i] || {};
    Object.assign(encoding, rest, layered && scalabilityMode && { scalabilityMode });
  });
}

function preferCodecs(transceiver, kind, order) {
  const codecs = globalThis.RTCRtpSender?.getCapabilities?.(kind)?.codecs;
  if (!codecs || !transceiver.setCodecPreferences) return;
  const rank = (codec) => {
    const at = order.indexOf(codec.mimeType.toLowerCase().split('/')[1]);
    return at < 0 ? order.length : at;
  };
  const wanted = codecs.filter((c) => kind === 'audio' || rank(c) < order.length);
  try {
    transceiver.setCodecPreferences([...wanted].sort((a, b) => rank(a) - rank(b)));
  } catch { /* the browser keeps its own order */ }
}

/**
 * AV1 is sent only from Chromium, where it was measured. Firefox and Safari send VP8, as does a
 * browser without an AV1 encoder.
 */
export function screenCodecs(brands = globalThis.navigator?.userAgentData?.brands) {
  const chromium = brands?.find(({ brand }) => brand === 'Chromium');
  return Number(chromium?.version) >= 134 ? ['av1', 'vp8', 'rtx'] : ['vp8', 'rtx'];
}

export class MediaConnection {
  /** Set once this device's decoder has failed to keep up with AV1, for as long as the page lives. */
  static cannotPlayAv1 = false;

  /** Whether the server may be told how long voice is held: measured in Chromium only. */
  static get canForget() {
    return !!globalThis.navigator?.userAgentData?.brands?.some((b) => b.brand === 'Chromium');
  }

  /**
   * @param {object} options
   * @param {RTCIceServer[]} options.iceServers
   * @param {(message: {type: 'offer'|'answer'|'subscribe'|'screen', sdp?: string, mid?: string}) => boolean} options.send
   * @param {(change: object) => void} options.onChange  `streams` and `screens` (peer -> MediaStream),
   *   `state`, `iceState`, `pausedPeers`
   * @param {() => void} options.onFailed  nothing works any more: replace this connection
   * @param {() => void} [options.onSilence]  the path went quiet, or came back after a long
   *   silence; a chance to check signalling
   * @param {() => number} [options.signalHeardAt]  when signalling last received anything
   *   (`SignalSocket.receivedAt`). With it a dead connection is replaced only once signalling
   *   answers, or after a minute, so that an outage does not throw it away; without it, as soon
   *   as restarts have failed
   * @param {boolean} [options.redundancy]  while the uplink loses packets, repeat more earlier
   *   voice frames, and fewer again where that adds to the loss or queues. On by default; nothing
   *   is added on a healthy link, and a browser without encoded transforms sends as before. It
   *   takes the audio sender's transform. On a link with next to no room to spare the try can
   *   leave a queue behind.
   */
  constructor({ iceServers, send, onChange, onFailed, onSilence, signalHeardAt, redundancy = true, PeerConnection = globalThis.RTCPeerConnection, log = () => {} }) {
    Object.assign(this, { send, onChange, onFailed, onSilence, signalHeardAt, redundancy, log });
    this.signalledAt = 0; // the last offer, answer or resync
    this.answeredAt = 0; // when signalling first answered during the present silence
    this.movedReason = null; // a network change not yet acted on
    this.restartedForMove = false;
    this.pc = new PeerConnection({ iceServers, bundlePolicy: 'max-bundle' });
    this.work = Promise.resolve();
    this.streams = new Map(); // peer -> voice and camera
    this.screens = new Map(); // peer -> shared screen
    this.receiving = new Map(); // mid -> {peer, track, stream, streams, receiver}
    this.held = new Map(); // mid -> how long its voice was held
    this.heldSaidAt = 0;
    this.manifest = new Map();
    this.firstAnswer = '';
    this.tracks = {};
    this.state = 'connecting';
    this.closed = false;
    this.heard = { bytes: 0, at: 0, quiet: 0 };
    this.restarts = 0;
    this.restartedAt = 0;
    this.patientUntil = 0;
    this.givenUp = null; // pair -> bytes it had received when we last gave up on the path
    this.video = new Map(); // mid -> {frames, at}
    this.uplink = new UplinkGate();
    this.queue = new SendQueue();
    this.lean = new LeanVoice();
    this.layered = true; // the browser takes scalability modes
    this.cameraFirst = false; // the uplink has room for the camera before the screen
    this.lightScreen = true; // the screen's slow quality is sent beside the sharp one
    this.screenAv1 = false; // the server has us send the screen in AV1
    this.decoding = new Map(); // mid -> {at, received, decoded, time, bad} of an AV1 screen
    this.screenSeen = null; // since when the sharp one has been still, or there has been room
    this.bothWait = BOTH_WAIT_MS;
    this.bothSince = 0; // when both were last taken back
    this.nudged = { steps: 0, at: 0, wait: NUDGE_WAIT_MS, from: 0, rtt: Infinity, tries: 0, since: 0, quick: 0 };
    this.carried = { most: 0, least: Infinity, at: 0 }; // the uplink's estimate, as it held
    this.roundTrips = []; // the latest, with when each was read
    this.reportedAt = Date.now();
  }

  get negotiated() {
    return !!this.firstAnswer && !this.closed;
  }

  /** Names this connection to the server for its whole life: the ICE username it began with. */
  get id() {
    return this.negotiated ? this.firstUfrag : undefined;
  }

  async start(tracks) {
    const { pc } = this;
    this.audioTx = pc.addTransceiver('audio', { direction: 'sendonly' });
    // Some WebKit builds refuse a whole sender that names a scalability mode. Temporal layers are
    // a refinement; the call is not.
    const video = (wanted) => {
      const add = () => pc.addTransceiver('video', {
        direction: 'sendonly',
        sendEncodings: wanted.map(({ scalabilityMode, ...e }) => (this.layered ? { ...e, scalabilityMode } : e)),
      });
      try {
        return add();
      } catch {
        this.layered = false;
        return add();
      }
    };
    this.videoTx = video(CAMERA);
    this.shareTx = video(SCREEN);
    preferCodecs(this.shareTx, 'video', this.layered ? screenCodecs() : ['vp8', 'rtx']);
    preferCodecs(this.audioTx, 'audio', ['red', 'opus']);
    preferCodecs(this.videoTx, 'video', ['vp8', 'rtx']);
    if (this.redundancy) this.protectUplink();

    pc.ontrack = ({ track, transceiver, streams }) => {
      const { mid } = transceiver;
      const entry = this.manifest.get(mid);
      const peer = entry?.participant_id || streams?.[0]?.id;
      if (!peer || this.closed) return;
      const kept = entry?.kind === 'screen_share' ? this.screens : this.streams;
      const stream = kept.get(peer) || new MediaStream();
      const previous = this.receiving.get(mid);
      if (previous && previous.track !== track) previous.stream.removeTrack(previous.track);
      if (!stream.getTracks().includes(track)) stream.addTrack(track);
      this.receiving.set(mid, { peer, track, stream, streams: kept, receiver: transceiver.receiver });
      kept.set(peer, stream);
      this.publish();
    };
    pc.oniceconnectionstatechange = () => {
      if (this.closed) return;
      this.log('ice', { state: pc.iceConnectionState });
      this.onChange({ iceState: pc.iceConnectionState });
      // Unanswered checks alone are no reason: while anything arrives the path is only slow.
      const quiet = Date.now() - this.heard.at > PATIENT_SILENT_MS;
      // Not on top of a restart that is still being tried.
      if (Date.now() - this.restartedAt < PATIENT_SILENT_MS) return;
      if (pc.iceConnectionState === 'failed' || (pc.iceConnectionState === 'disconnected' && quiet)) this.restart();
    };

    this.setTracks(tracks);
    await this.enqueue(async () => {
      await pc.setLocalDescription(await pc.createOffer());
      // Which of the two video senders carries the screen; the server needs it before the offer.
      this.send({ type: 'screen', mid: this.shareTx.mid });
      this.firstUfrag = /^a=ice-ufrag:(\S+)/m.exec(pc.localDescription.sdp)?.[1];
      this.send({ type: 'offer', sdp: pc.localDescription.sdp });
    });
    // close() may have come meanwhile, and found no timer to stop.
    if (this.closed) return;
    this.timer = setInterval(() => this.poll().catch(() => {}), POLL_MS);
  }

  /** Without the means for it, or with workers barred by the page, the voice goes as it is. */
  protectUplink() {
    if (!globalThis.RTCRtpScriptTransform) return;
    const drop = (error) => {
      if (!this.redWorker || this.closed) return;
      if (this.audioTx.sender.transform) this.audioTx.sender.transform = null;
      this.redWorker.terminate();
      this.redWorker = null;
      this.log('no-uplink-protection', { error });
    };
    try {
      this.redWorker = new Worker(new URL('../voice/red-worker.js', import.meta.url), { type: 'module' });
      // Frames given to a transform that nothing reads are never sent, and a worker that fails to
      // load says so late: attach only once it says it runs, and take it off if it fails.
      this.redWorker.onmessage = () => {
        if (!this.redWorker || this.closed) return;
        // Too late for Firefox: put on a sender that already sends, a transform costs 3 s of
        // silence there. Chromium, where it was measured, takes it without a gap.
        const chromium = globalThis.navigator?.userAgentData?.brands?.some(({ brand }) => brand === 'Chromium');
        if (this.pc.connectionState === 'connected' && !chromium) return drop('late');
        try {
          this.audioTx.sender.transform = new RTCRtpScriptTransform(this.redWorker, {});
          this.redWorker.postMessage({ lean: this.lean.on });
        } catch (error) {
          drop(error?.name);
        }
      };
      this.redWorker.onerror = (event) => {
        event.preventDefault?.(); // said here, once
        drop(event.message || 'load');
      };
    } catch (error) {
      this.log('no-uplink-protection', { error: error?.name });
    }
  }

  enqueue(task) {
    this.work = this.work.then(() => (this.closed ? undefined : task())).catch((error) => {
      if (this.closed) return;
      this.log('negotiation-failed', { error: error?.name });
      this.onFailed();
    });
    return this.work;
  }

  /** `tracks` lists what each published sender slot belongs to: [{participant_id, mid}]. */
  signal({ type, sdp, tracks }) {
    this.signalledAt = Date.now();
    return this.enqueue(async () => {
      const { pc } = this;
      if (type === 'answer') {
        if (pc.signalingState !== 'have-local-offer') return;
        await pc.setRemoteDescription({ type: 'answer', sdp });
        this.firstAnswer = sdp;
        this.screenAv1 = firstCodec(sdp, this.shareTx?.mid) === 'av1';
        this.sendParameters();
        this.send({ type: 'subscribe' });
        return;
      }
      if (tracks) {
        this.manifest = new Map(tracks.map((track) => [track.mid, track]));
        for (const [mid, entry] of this.receiving) {
          if (this.manifest.get(mid)?.participant_id === entry.peer) continue;
          entry.stream.removeTrack(entry.track);
          this.receiving.delete(mid);
          if (!entry.stream.getTracks().length) entry.streams.delete(entry.peer);
        }
        this.publish();
      }
      await pc.setRemoteDescription({ type: 'offer', sdp });
      await pc.setLocalDescription(await pc.createAnswer());
      this.send({ type: 'answer', sdp: this.sayWhatCannotBePlayed(this.sayHowVoiceIsPlayed(pc.localDescription.sdp)) });
      const av1 = firstCodec(sdp, this.shareTx?.mid) === 'av1';
      if (this.shareTx && av1 !== this.screenAv1) {
        this.screenAv1 = av1;
        this.log('screen-codec', { av1 });
        this.sendParameters();
      }
    });
  }

  /**
   * The server adds copies to a voice channel packet only for listeners that run without the
   * channel, and one that never speaks can only say so. The channel is seen by its transform on
   * the receiver, which the application sets while the track is announced.
   */
  sayHowVoiceIsPlayed(sdp) {
    const plain = [...this.receiving.values()].some(({ track, receiver }) => track.kind === 'audio' && !receiver.transform);
    return plain ? `${sdp}a=x-omnirtc-plain-voice\r\n` : sdp;
  }

  sayWhatCannotBePlayed(sdp) {
    return MediaConnection.cannotPlayAv1 ? `${sdp}a=x-omnirtc-no-av1\r\n` : sdp;
  }

  publish() {
    if (!this.closed) this.onChange({ streams: Object.fromEntries(this.streams), screens: Object.fromEntries(this.screens) });
  }

  /** `{audio, video, share}`. */
  setTracks(tracks) {
    this.tracks = tracks;
    if (!this.audioTx) return;
    // 'text' where the browser knows it; an unknown hint is ignored and 'detail' stands.
    if (tracks.share) {
      tracks.share.contentHint = 'detail';
      tracks.share.contentHint = 'text';
    }
    for (const [transceiver, track] of [[this.audioTx, tracks.audio], [this.videoTx, tracks.video], [this.shareTx, tracks.share]]) {
      if (transceiver.sender.track !== (track || null)) transceiver.sender.replaceTrack(track || null).catch(() => {});
    }
    this.sendParameters();
  }

  /** Signalling is back: repeat what the server may have missed. */
  resync() {
    this.signalledAt = Date.now();
    if (this.negotiated) this.send({ type: 'subscribe' });
    this.setTracks(this.tracks);
  }

  sendParameters() {
    if (!this.videoTx) return;
    const set = (sender, change) => {
      const parameters = sender.getParameters?.();
      if (!parameters?.encodings?.length) return;
      change(parameters);
      sender.setParameters(parameters).catch(() => {});
    };
    set(this.videoTx.sender, (p) => {
      p.degradationPreference = 'balanced';
      tune(p.encodings, cameraLadder(this.tracks.video), this.layered);
      p.encodings[0].priority = this.cameraFirst ? 'high' : 'low';
      p.encodings.forEach((encoding) => { encoding.active = this.uplink.camera; });
      this.raise(p.encodings, this.uplink.camera && !!this.tracks.video && !this.queue.capped);
      // A queue of its own making holds the camera to its small layer, and that to little.
      if (this.queue.capped) {
        p.encodings[0].maxBitrate = Math.min(p.encodings[0].maxBitrate, QUEUED_CAMERA_BPS);
        if (p.encodings.length > 1) p.encodings[1].active = false;
      }
    });
    set(this.shareTx.sender, (p) => {
      // Text has to stay readable: give up frame rate before resolution.
      p.degradationPreference = 'maintain-resolution';
      tune(p.encodings, SCREEN, this.layered);
      p.encodings.forEach((encoding) => { encoding.active = this.uplink.screen; });
      if (this.screenAv1) {
        const { scalabilityMode, ...av1 } = SCREEN_AV1;
        Object.assign(p.encodings.at(-1), av1, this.layered && { scalabilityMode });
      }
      if (p.encodings.length > 1) p.encodings[0].active = this.uplink.screen && this.lightScreen && !this.screenAv1;
      // After the AV1 settings, which carry a limit of their own.
      this.raise(p.encodings, this.uplink.screen && !(this.uplink.camera && this.tracks.video && !this.queue.capped));
      // Above the cameras. On the first encoding only: it counts for the whole sender, and
      // Chrome refuses every parameter if a later one carries its own.
      p.encodings[0].priority = 'medium';
    });
    set(this.audioTx.sender, (p) => {
      p.encodings[0].priority = 'high';
      if (this.lean.on) Object.assign(p.encodings[0], { maxBitrate: LEAN_VOICE_BPS, adaptivePtime: true });
      else {
        delete p.encodings[0].maxBitrate;
        if (p.encodings[0].adaptivePtime) p.encodings[0].adaptivePtime = false;
      }
    });
  }

  /** The raised limit of `nudge`, on the top encoding of the one sender that carries it. */
  raise(encodings, here) {
    const top = encodings.at(-1);
    if (here && top.maxBitrate) top.maxBitrate += this.nudged.steps * NUDGE_BPS;
  }

  /** Have Chrome probe an uplink that may carry more than it believes: see `NUDGE_BPS`. */
  nudge(pair, sent, now, sending) {
    const estimate = pair?.availableOutgoingBitrate;
    if (!estimate) return;
    const { nudged } = this;
    const rtt = (pair.currentRoundTripTime || 0) * 1000;
    nudged.rtt = Math.min(nudged.rtt, rtt);
    nudged.since ||= now;
    const { carried } = this;
    carried.least = Math.min(carried.least, estimate);
    if (!carried.at || now - carried.at >= NUDGE_CARRIED_MS) {
      if (carried.at) carried.most = Math.max(carried.most, carried.least);
      Object.assign(carried, { least: estimate, at: now });
    }
    const most = (encodings) => encodings.reduce((total, e) => total + e.maxBitrate, 0);
    // All there is to send, what the uplink gate has stopped included: that is held back too.
    // The screen at its own limit, which in AV1 is small and soon reached.
    const screen = this.screenAv1 ? [SCREEN_AV1] : this.lightScreen ? SCREEN : SCREEN.slice(1);
    const want = (sending.camera ? most(CAMERA) : 0) + (sending.screen ? most(screen) : 0);
    if (estimate >= want) {
      Object.assign(nudged, { wait: NUDGE_WAIT_MS, tries: 0 });
      return;
    }
    const fallen = estimate < NUDGE_FALLEN_BPS && now < nudged.quick;
    // What was tried while the uplink was still short does not put off the next try.
    const due = fallen ? Math.min(nudged.at, nudged.since + NUDGE_FALLEN_WAIT_MS) : nudged.at;
    if (rtt > nudged.rtt + NUDGE_RTT_MS || sent?.fractionLost > NUDGE_LOSS || now < due) return;
    // The last one found more: soon again. It did not: later.
    const found = nudged.from && estimate > nudged.from * 1.2;
    if (found) nudged.tries = 0;
    const hopeful = found || ((fallen || carried.most >= estimate * NUDGE_CARRIED) && nudged.tries < NUDGE_TRIES);
    if (!hopeful && now - nudged.since < NUDGE_RARELY_MS) return;
    if (nudged.from) nudged.wait = found ? NUDGE_WAIT_MS : Math.min(nudged.wait * 2, NUDGE_WAIT_MAX_MS);
    Object.assign(nudged, { at: now + nudged.wait, since: now, from: estimate, tries: nudged.tries + 1, steps: (nudged.steps % NUDGE_STEPS) + 1 });
    this.sendParameters();
  }

  /** The device says it is on another network: what was learned about the old one is void. */
  moved(reason) {
    this.patientUntil = 0;
    this.givenUp = null;
    this.bothWait = BOTH_WAIT_MS;
    this.bothSince = 0;
    Object.assign(this.nudged, { rtt: Infinity, tries: 0 });
    this.carried = { most: 0, least: Infinity, at: 0 };
    this.roundTrips = [];
    // While joining there is nothing to restart, and nothing to save up for later.
    if (!this.negotiated) return;
    // Events come in pairs ('online', then 'change'): one restart answers both.
    if (this.restartedForMove && Date.now() - this.restartedAt < RESTART_APART_MS) return;
    // Kept if a restart has only just gone out: that one may have been made before the new
    // network was there to gather on.
    this.movedReason = reason;
    this.uplink.reset();
    this.lean.reset();
    this.redWorker?.postMessage({ lean: false });
    this.sendParameters();
    this.restart(reason);
  }

  /** Gather again and check from whatever network there is now. */
  restart(reason = 'state') {
    if (!this.negotiated || Date.now() - this.restartedAt < RESTART_APART_MS) return;
    this.restartedAt = Date.now();
    this.restartedForMove = this.movedReason !== null;
    this.movedReason = null;
    // One made for a new network says nothing about holds, and may itself have been too early:
    // it is retried as soon as a first one would be.
    this.restarts = this.restartedForMove ? 0 : this.restarts + 1;
    this.log('restart', { reason });
    this.redWorker?.postMessage({ reset: true });
    this.enqueue(async () => {
      const { pc } = this;
      if (pc.signalingState !== 'stable') return;
      const latest = pc.currentRemoteDescription.sdp;
      await pc.setLocalDescription(await pc.createOffer({ iceRestart: true }));
      await pc.setRemoteDescription({ type: 'answer', sdp: restartAnswer(this.firstAnswer, latest, pc.localDescription.sdp) });
    });
  }

  async poll() {
    if (!this.negotiated) return;
    const stats = await this.pc.getStats();
    if (this.closed) return;
    const now = Date.now();
    let pair = null;
    let received = null;
    let overPairs = 0;
    const pairs = new Map();
    const inbound = [];
    let lost = 0; // the worst the server has lately said of what we send
    let sent = null; // the server's receiver report on our voice
    const outbound = [];
    stats.forEach((report) => {
      if (report.type === 'transport') {
        if (report.selectedCandidatePairId) pair = stats.get(report.selectedCandidatePairId);
        received = report.bytesReceived ?? received;
      }
      if (report.type === 'candidate-pair') {
        overPairs += report.bytesReceived || 0;
        pairs.set(report.id, report.bytesReceived || 0);
        // Firefox has no transport report; it marks the pair in use instead.
        if (report.selected) pair = report;
      }
      if (report.type === 'inbound-rtp') inbound.push(report);
      // Voice is reported on every few seconds only: what an older report says has passed.
      if (report.type === 'remote-inbound-rtp' && !(now - report.timestamp > FRESH_MS)) lost = Math.max(lost, report.fractionLost || 0);
      if (report.type === 'remote-inbound-rtp' && report.kind === 'audio') sent = report;
      if (report.type === 'outbound-rtp') outbound.push(report);
    });
    // All pairs together: after a restart the server may send on a pair before it is selected.
    this.watchPath(received ?? overPairs, now, pairs);
    this.watchVideo(inbound, now);
    if (MediaConnection.canForget) this.watchHeld(inbound, now);
    const sending = { camera: !!this.videoTx?.sender.track, screen: !!this.shareTx?.sender.track };
    const rtt = (pair?.currentRoundTripTime || 0) * 1000;
    const calm = rtt <= this.nudged.rtt + NUDGE_RTT_MS;
    this.roundTrips = [...this.roundTrips.filter(([at]) => now - at < STANDING_MS), [now, rtt]];
    const standing = this.roundTrips.every(([, each]) => each > this.nudged.rtt + NUDGE_RTT_MS);
    const wide = this.carried.most >= WIDE_BPS && !standing && !(lost > NUDGE_LOSS);
    const hadCamera = this.uplink.camera;
    if (this.uplink.update(pair?.availableOutgoingBitrate, now, sending, this.queue.capped, calm, wide)) {
      // Video taken back is measured anew: what was tried before it stopped does not put it off.
      if (this.uplink.camera && !hadCamera) Object.assign(this.nudged, { at: now + NUDGE_FALLEN_WAIT_MS, since: now, from: 0, tries: 0, wait: NUDGE_WAIT_MS, quick: now + NUDGE_QUICK_MS });
      this.log('uplink', { camera: this.uplink.camera, screen: this.uplink.screen });
      this.sendParameters();
    }
    if (this.lean.update(pair?.availableOutgoingBitrate, pair?.currentRoundTripTime, now)) {
      // The camera goes at once, not after the gate's own wait.
      if (this.lean.on && this.uplink.camera && sending.camera) this.uplink.to(1, now, false);
      this.log('lean-voice', { on: this.lean.on });
      this.redWorker?.postMessage({ lean: this.lean.on });
      this.sendParameters();
    }
    if (this.redWorker && sent) this.watchUplink(sent, this.roomForVoice(pair, sending));
    if (this.queue.update(outbound, now, lost)) {
      this.log('send-queue', { capped: this.queue.capped });
      this.sendParameters();
    }
    this.keepOneQuality();
    this.watchShare(outbound, pair, now);
    this.weighCamera(pair?.availableOutgoingBitrate);
    this.watchDecoding(stats, inbound, now);
    this.nudge(pair, { fractionLost: lost }, now, sending);
    if (now - this.reportedAt >= REPORT_MS) this.report(pair, inbound, now);
  }

  watchPath(bytes, now, pairs = new Map()) {
    const { heard } = this;
    if (this.movedReason) this.restart(this.movedReason);
    if (this.givenUp && [...this.givenUp].some(([id, had]) => pairs.get(id) > had)) {
      this.givenUp = null;
      this.patientUntil = now + PATIENT_FOR_MS;
      this.log('false-alarm', {});
    }
    if (bytes !== heard.bytes) {
      heard.first ||= now;
      // Signalling may have given up during a silence this long; media is here, so it can be too.
      if (this.restarts > 1) this.onSilence?.();
      Object.assign(heard, { bytes, at: now, quiet: 0 });
      this.restarts = 0;
      this.answeredAt = 0;
      this.setState('ok');
      return;
    }
    if (!heard.at) return;
    heard.quiet += 1;
    // What was already on its way when media stopped is no answer.
    const signalled = Math.max(this.signalledAt, this.signalHeardAt?.() || 0);
    if (!this.answeredAt && signalled > heard.at + 1000) this.answeredAt = now;
    const next = quietPath({
      polls: heard.quiet,
      quiet: now - heard.at,
      patient: now < this.patientUntil || now - heard.first < SETTLE_MS,
      restarts: this.restarts,
      sinceRestart: now - this.restartedAt,
      answering: !this.signalHeardAt ? null : this.answeredAt ? signalled - this.answeredAt : -1,
    });
    if (next === 'ok') return;
    this.setState('connecting');
    if (next === 'wait') return;
    this.onSilence?.();
    if (next === 'give-up') {
      this.setState('failed');
      this.restarts = 0;
      this.onFailed();
    } else {
      this.givenUp = pairs;
      this.restart('silence');
    }
  }

  /** How long each voice is held, said to the server while that is long for a calm link. */
  watchHeld(inbound, now) {
    let long = '';
    for (const report of inbound) {
      if (report.kind !== 'audio' || report.mid === undefined) continue;
      const delay = report.jitterBufferDelay || 0;
      const count = report.jitterBufferEmittedCount || 0;
      const concealed = (report.concealedSamples || 0) - (report.silentConcealedSamples || 0);
      let seen = this.held.get(report.mid);
      if (!seen) {
        seen = { delay, count, at: now, concealed, roughAt: now, ms: 0 };
        this.held.set(report.mid, seen);
        continue;
      }
      if (report.jitter > HELD_JITTER_S || concealed - seen.concealed > HELD_CONCEALED) seen.roughAt = now;
      seen.concealed = concealed;
      if (now - seen.at >= HELD_WINDOW_MS) {
        // A voice that played nothing meanwhile holds nothing to speak of.
        const ms = count > seen.count ? Math.round((1000 * (delay - seen.delay)) / (count - seen.count)) : 0;
        Object.assign(seen, { delay, count, at: now, ms });
      }
      if (seen.ms >= HELD_LONG_MS && now - seen.roughAt >= HELD_CALM_MS) long += `a=x-omnirtc-held:${report.mid} ${seen.ms}\r\n`;
    }
    // One message for all voices: a host counts the messages of each person, and cuts off who sends
    // too many. It is an answer to nothing, which every application already carries to the server.
    if (long && now - this.heldSaidAt >= HELD_SAY_MS && this.send({ type: 'answer', sdp: long })) this.heldSaidAt = now;
  }

  /** Cameras the server paused to fit the link: report them so the page can say so. */
  watchVideo(inbound, now) {
    const paused = [];
    for (const report of inbound) {
      // A still screen sends nothing, which is not a paused camera.
      if (report.kind !== 'video' || this.manifest.get(report.mid)?.kind === 'screen_share') continue;
      const seen = this.video.get(report.mid);
      if (!seen || seen.frames !== report.framesDecoded) this.video.set(report.mid, { frames: report.framesDecoded, at: now });
      else if (now - seen.at > 2000 && seen.frames > 0) {
        const peer = this.receiving.get(report.mid)?.peer;
        if (peer) paused.push(peer);
      }
    }
    const key = paused.sort().join();
    if (key !== this.pausedKey) {
      this.pausedKey = key;
      this.onChange({ pausedPeers: paused });
    }
  }

  /** Put the camera before the screen while the uplink has room for that. */
  weighCamera(estimate) {
    if (!(estimate > 0)) return;
    const first = estimate >= (this.cameraFirst ? CAMERA_LAST_BPS : CAMERA_FIRST_BPS);
    if (first === this.cameraFirst) return;
    this.cameraFirst = first;
    this.sendParameters();
  }

  /** Give up the slow screen quality while it is all that leaves; take it back with room. */
  watchShare(outbound, pair, now) {
    if (!this.tracks.share || !pair || this.screenAv1) return;
    const frames = (rid) => outbound.find((r) => r.mid === this.shareTx?.mid && r.rid === rid)?.framesEncoded || 0;
    const seen = this.screenSeen;
    if (this.lightScreen) {
      const sharp = frames('h');
      const slow = frames('l');
      // A screen that does not change quietens both alike; the sharp one falling behind the slow
      // one is the browser's doing. It may still send a lone picture now and then.
      if (!seen) this.screenSeen = { sharp, slow, at: now };
      else if (now - seen.at >= SHARE_WINDOW_MS) {
        const narrow = pair.availableOutgoingBitrate < SHARP_NEEDS_BPS;
        if (!narrow && slow - seen.slow >= 4 && sharp - seen.sharp < (slow - seen.slow) / 2) this.setLightScreen(false, now);
        else this.screenSeen = { sharp, slow, at: now };
      }
      return;
    }
    // Firefox says nothing of its uplink, so once it has given the slow one up it stays so.
    const cameras = this.tracks.video ? CAMERA.reduce((total, e) => total + e.maxBitrate, 0) : 0;
    if (!(pair.availableOutgoingBitrate >= BOTH_NEED_BPS + cameras)) this.screenSeen = null;
    else if (!seen) this.screenSeen = { at: now };
    else if (now - seen.at >= this.bothWait) this.setLightScreen(true, now);
  }

  /**
   * Chrome takes the parameters set right after the first answer and goes on as before, the slow
   * quality still running beside the AV1 one: say it again until it holds.
   */
  keepOneQuality() {
    if (!this.screenAv1) return;
    const encodings = this.shareTx?.sender.getParameters?.().encodings;
    if (encodings?.length > 1 && encodings[0].active) this.sendParameters();
  }

  /** Ask for another codec if the AV1 screen arrives and does not come out of the decoder. */
  watchDecoding(stats, inbound, now) {
    if (MediaConnection.cannotPlayAv1) return;
    for (const report of inbound) {
      const { mid, framesReceived = 0, framesDecoded = 0, totalDecodeTime = 0 } = report;
      if (report.kind !== 'video' || this.manifest.get(mid)?.kind !== 'screen_share') continue;
      const seen = this.decoding.get(mid);
      const av1 = /av1/i.test(stats.get(report.codecId)?.mimeType || '');
      if (!av1 || !seen) {
        this.decoding.set(mid, { at: now, framesReceived, framesDecoded, totalDecodeTime, bad: 0 });
        continue;
      }
      if (now - seen.at < DECODE_WINDOW_MS) continue;
      const received = framesReceived - seen.framesReceived;
      const decoded = framesDecoded - seen.framesDecoded;
      const slow = decoded > 0 && (totalDecodeTime - seen.totalDecodeTime) / decoded > DECODE_TOO_SLOW_S;
      // A still screen sends next to nothing, which says nothing either way.
      const bad = received >= 8 && (decoded < received / 4 || slow) ? seen.bad + 1 : 0;
      this.decoding.set(mid, { at: now, framesReceived, framesDecoded, totalDecodeTime, bad });
      if (bad < 2) continue;
      MediaConnection.cannotPlayAv1 = true;
      this.log('av1-given-up', { received, decoded });
      // The server answers with a description, and our answer to it says so.
      this.send({ type: 'subscribe' });
      return;
    }
  }

  setLightScreen(on, now) {
    this.lightScreen = on;
    this.screenSeen = null;
    if (on) this.bothSince = now;
    else {
      // Taking both back did not last: the next try is further off. Otherwise it is soon.
      const failed = this.bothSince && now - this.bothSince < BOTH_WAIT_MAX_MS;
      this.bothWait = failed ? Math.min(this.bothWait * 2, BOTH_WAIT_MAX_MS) : BOTH_WAIT_MS;
    }
    this.log('share', { light: on });
    this.sendParameters();
  }

  /** The uplink, in bit/s, while video leaves too; with voice alone the browser cannot tell it. */
  roomForVoice(pair, sending) {
    const video = (sending.camera && this.uplink.camera) || (sending.screen && this.uplink.screen);
    return (video && pair?.availableOutgoingBitrate) || Infinity;
  }

  /** Tell the redundancy worker how our voice arrives, once per receiver report. */
  watchUplink({ timestamp, fractionLost = 0, roundTripTime = 0 }, room) {
    if (timestamp === this.uplinkAt) return;
    this.uplinkAt = timestamp;
    const codecs = this.audioTx.sender.getParameters().codecs || [];
    this.redWorker.postMessage({
      loss: fractionLost,
      room,
      rtt: roundTripTime,
      redTypes: codecs.filter((c) => /\/red$/i.test(c.mimeType)).map((c) => c.payloadType),
    });
  }

  report(pair, inbound, now) {
    const sum = (key) => inbound.reduce((total, r) => total + (r[key] || 0), 0);
    const totals = { bytes: sum('bytesReceived'), lost: sum('packetsLost'), packets: sum('packetsReceived'), sent: pair?.bytesSent || 0 };
    const before = this.totals || { bytes: 0, lost: 0, packets: 0, sent: 0 };
    const seconds = (now - this.reportedAt) / 1000;
    this.totals = totals;
    this.reportedAt = now;
    const lost = totals.lost - before.lost;
    this.log('quality', {
      inKbps: Math.round(((totals.bytes - before.bytes) * 8) / seconds / 1000),
      outKbps: Math.round(((totals.sent - before.sent) * 8) / seconds / 1000),
      lossPercent: Math.round((100 * lost) / Math.max(1, lost + totals.packets - before.packets)),
      rttMs: Math.round((pair?.currentRoundTripTime || 0) * 1000),
    });
  }

  setState(state) {
    if (state === this.state || this.closed) return;
    this.state = state;
    this.onChange({ state });
  }

  close() {
    this.closed = true;
    clearInterval(this.timer);
    this.redWorker?.terminate();
    this.pc.close();
  }
}
