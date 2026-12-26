// One WebRTC connection to an omnirtc media server: sends this page's tracks, receives
// everyone else's, and moves to a new network path without help from signalling.
//
// The server is ICE-lite and accepts a restarted ICE username from a new address, so a
// restart is applied locally: a new offer, answered with the server's unchanged description.
import { PATIENT_SILENT_MS, quietPath } from './recovery.js';
import { firstCodec, restartAnswer } from './sdp.js';
import { UplinkGate } from './uplink.js';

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

// How long sound is held back for repairs, by what this link has just needed. Lost voice comes
// back as copies beside later packets: after scattered loss the last few frames (80 ms), after a
// fade one from 240 ms back as well. Resends are not used for voice, so the round trip does not
// come into it.
// The hold after a fade is shorter than that copy is far, and is most of the delay then: the
// browser holds what it is asked to and no less. In real browsers with 200 ms fades, 100 ms was
// about 37 ms quicker than 140 ms and speech scored the same (ViSQOL), for up to 0.9% more of it
// lost. 80 ms was quicker still, but left longer silences on a lossy uplink.
const NEAR_COPY_MS = 80;
const FAR_COPY_MS = 100;
// How long each is kept after the last sign that it is needed.
const COPY_HOLD_MS = 10_000;
// A fade, seen in either of two ways. This many of the packets of 200 ms (about ten) are lost,
// which scattered loss of 30% does about once in two minutes; one fewer counts while already
// waiting, so that fades that go on are not let go of.
const FADE_LOST = 8;
const FADE_LOST_AGAIN = 7;
// Or none arrive for two polls, and then they do again: late ones, or a fade on the talker's side.
const FADE_POLLS = 2;
// Longer than this is an outage, which no delay carries sound over.
const OUTAGE_MS = 1000;
const OUTAGE_LOST = 50;
// The first packets of a stream come unevenly.
const FIRST_PACKETS_MS = 2000;

// The small quality is about this many lines high whatever the camera gives (see `cameraLadder`):
// much smaller and a face is a smudge, and it is what a weak link is shown.
const SMALL_LINES = 180;
// An AV1 camera that takes this long to encode a frame of its large quality, two windows running,
// goes on in VP8, which costs about a third as much on a slow processor: there AV1 halves the
// frame rate. A frame at 30 fps has 33 ms.
const ENCODE_TOO_SLOW_MS = 18;
const ENCODE_WINDOW_MS = 4000;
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

/** CAMERA for this camera: the scale that makes the small one, whichever way the phone is held. */
function cameraLadder(track) {
  const { width, height } = track?.getSettings?.() || {};
  const lines = Math.min(width, height);
  if (!(lines > 0)) return CAMERA;
  return [{ ...CAMERA[0], scaleResolutionDownBy: Math.max(1, lines / SMALL_LINES) }, CAMERA[1]];
}

// After an uplink heals, Chrome's estimate of it grows by a few percent a second. But Chrome
// probes at once, up to twice the estimate and further while that passes, whenever the most it
// may send goes up. So while video is held back and nothing is wrong with the uplink, that limit
// is raised by a hair, soon at first and then more rarely.
//
// A probe costs a narrow uplink: it queues for a quarter of a second, and the voice with it. So it
// is for an uplink that has carried more on this network, and not for ever: one that never did, or
// has not healed for about a minute, is tried once a minute. Every 8 s on an uplink that was
// 300 kbit/s all along, probes added 115 ms to the voice and froze the screen in one call of four.
const NUDGE_BPS = 1000;
const NUDGE_STEPS = 20;
const NUDGE_WAIT_MS = 3000;
const NUDGE_WAIT_MAX_MS = 8000;
const NUDGE_TRIES = 8;
const NUDGE_RARELY_MS = 60_000;
const NUDGE_CARRIED = 2; // it has carried this many times the estimate, for a while
const NUDGE_CARRIED_MS = 2000;
const NUDGE_RTT_MS = 30; // this much over the best round trip, and something waits on the way
const NUDGE_LOSS = 0.02;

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
  /** Set once this device has been too slow to encode AV1, for as long as the page lives. */
  static cannotSendAv1 = false;

  /** Set once this device's decoder has failed to keep up with AV1, for as long as the page lives. */
  static cannotPlayAv1 = false;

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
    this.voices = new Map(); // ssrc -> what had arrived of it at the last poll that brought any
    this.jitterTarget = null;
    this.fadedUntil = 0;
    this.patchedUntil = 0;
    this.layered = true; // the browser takes scalability modes
    this.encoding = null; // {at, frames, time, slow} of the large camera quality
    this.cameraFirst = false; // the uplink has room for the camera before the screen
    this.lightScreen = true; // the screen's slow quality is sent beside the sharp one
    this.screenAv1 = false; // the server has us send the screen in AV1
    this.decoding = new Map(); // mid -> {at, received, decoded, time, bad} of an AV1 screen
    this.screenSeen = null; // since when the sharp one has been still, or there has been room
    this.bothWait = BOTH_WAIT_MS;
    this.bothSince = 0; // when both were last taken back
    this.nudged = { steps: 0, at: 0, wait: NUDGE_WAIT_MS, from: 0, rtt: Infinity, tries: 0, since: 0 };
    this.carried = { most: 0, least: Infinity, at: 0 }; // the uplink's estimate, as it held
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
    preferCodecs(this.videoTx, 'video', this.layered ? screenCodecs() : ['vp8', 'rtx']);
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
      this.holdSound();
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
    this.timer = setInterval(() => this.poll().catch(() => {}), POLL_MS);
  }

  /** Without the means for it, or with workers barred by the page, the voice goes as it is. */
  protectUplink() {
    if (!globalThis.RTCRtpScriptTransform) return;
    try {
      this.redWorker = new Worker(new URL('../voice/red-worker.js', import.meta.url), { type: 'module' });
      this.audioTx.sender.transform = new RTCRtpScriptTransform(this.redWorker, {});
    } catch (error) {
      this.redWorker?.terminate();
      this.redWorker = null;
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
      const vp8 = MediaConnection.cannotSendAv1 && globalThis.RTCRtpSender?.getCapabilities?.('video')?.codecs.find((c) => /\/vp8$/i.test(c.mimeType));
      if (vp8) p.encodings.forEach((encoding) => { encoding.codec = vp8; });
      this.raise(p.encodings, this.uplink.camera && !!this.tracks.video);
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
      this.raise(p.encodings, this.uplink.screen && !(this.uplink.camera && this.tracks.video));
      // Above the cameras. On the first encoding only: it counts for the whole sender, and
      // Chrome refuses every parameter if a later one carries its own.
      p.encodings[0].priority = 'medium';
    });
    set(this.audioTx.sender, (p) => {
      p.encodings[0].priority = 'high';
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
    if (rtt > nudged.rtt + NUDGE_RTT_MS || sent?.fractionLost > NUDGE_LOSS || now < nudged.at) return;
    // The last one found more: soon again. It did not: later.
    const found = nudged.from && estimate > nudged.from * 1.2;
    if (found) nudged.tries = 0;
    const hopeful = found || (carried.most >= estimate * NUDGE_CARRIED && nudged.tries < NUDGE_TRIES);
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
    // While joining there is nothing to restart, and nothing to save up for later.
    if (!this.negotiated) return;
    // Events come in pairs ('online', then 'change'): one restart answers both.
    if (this.restartedForMove && Date.now() - this.restartedAt < RESTART_APART_MS) return;
    // Kept if a restart has only just gone out: that one may have been made before the new
    // network was there to gather on.
    this.movedReason = reason;
    this.uplink.reset();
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
      if (report.type === 'remote-inbound-rtp' && report.kind === 'audio') sent = report;
      if (report.type === 'outbound-rtp') outbound.push(report);
    });
    // All pairs together: after a restart the server may send on a pair before it is selected.
    this.watchPath(received ?? overPairs, now, pairs);
    this.watchVideo(inbound, now);
    this.watchAudio(inbound, now);
    const sending = { camera: !!this.videoTx?.sender.track, screen: !!this.shareTx?.sender.track };
    if (this.uplink.update(pair?.availableOutgoingBitrate, now, sending)) {
      this.log('uplink', { camera: this.uplink.camera, screen: this.uplink.screen });
      this.sendParameters();
    }
    if (this.redWorker && sent) this.watchUplink(sent, this.roomForVoice(pair, sending));
    this.keepOneQuality();
    this.watchShare(outbound, pair, now);
    this.watchEncoding(stats, outbound, now);
    this.weighCamera(pair?.availableOutgoingBitrate);
    this.watchDecoding(stats, inbound, now);
    this.nudge(pair, sent, now, sending);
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

  /** Send the camera in VP8 once encoding it in AV1 is too much for this device. */
  watchEncoding(stats, outbound, now) {
    if (MediaConnection.cannotSendAv1) return;
    const large = outbound.find((r) => r.mid === this.videoTx?.mid && r.rid !== 'l');
    if (!large || !/av1/i.test(stats.get(large.codecId)?.mimeType || '')) {
      this.encoding = null;
      return;
    }
    const { framesEncoded: frames = 0, totalEncodeTime: time = 0 } = large;
    const seen = this.encoding;
    if (seen && now - seen.at < ENCODE_WINDOW_MS) return;
    const encoded = seen ? frames - seen.frames : 0;
    const slow = encoded > 0 && (1000 * (time - seen.time)) / encoded > ENCODE_TOO_SLOW_MS ? seen.slow + 1 : 0;
    this.encoding = { at: now, frames, time, slow };
    if (slow < 2) return;
    MediaConnection.cannotSendAv1 = true;
    this.log('av1-too-slow-to-send', {});
    this.sendParameters();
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
      if (report.kind !== 'video') continue;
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

  /** Hold sound back as long as its repairs need on this link, and no longer. */
  watchAudio(inbound, now) {
    this.watchFades(inbound, now);
    if (now - (this.audioCheckedAt || 0) >= 2000) {
      this.audioCheckedAt = now;
      let concealed = 0;
      let total = 0;
      for (const report of inbound) {
        if (report.kind !== 'audio') continue;
        concealed += (report.concealedSamples || 0) - (report.silentConcealedSamples || 0);
        total += report.totalSamplesReceived || 0;
      }
      const before = this.audio || { concealed, total };
      this.audio = { concealed, total };
      if ((concealed - before.concealed) / Math.max(1, total - before.total) > 0.01) this.patchedUntil = now + COPY_HOLD_MS;
    }
    this.jitterTarget = now < this.fadedUntil ? FAR_COPY_MS : now < this.patchedUntil ? NEAR_COPY_MS : null;
    this.holdSound();
  }

  /** Watched at every poll: a fade is over within a few of them. */
  watchFades(inbound, now) {
    for (const report of inbound) {
      if (report.kind !== 'audio') continue;
      const received = report.packetsReceived || 0;
      const lost = report.packetsLost || 0;
      const concealed = (report.concealedSamples || 0) - (report.silentConcealedSamples || 0);
      let seen = this.voices.get(report.ssrc);
      if (!seen) {
        seen = { received, lost, gone: 0, empty: 0, first: null, at: now, concealed };
        this.voices.set(report.ssrc, seen);
      }
      // Nothing came: what was lost and concealed meanwhile is judged when something does.
      if (received === seen.received) {
        seen.empty += 1;
        continue;
      }
      seen.first ??= now;
      const gone = lost - seen.lost;
      const missed = gone + seen.gone;
      const quiet = now - seen.at;
      const settled = now - seen.first >= FIRST_PACKETS_MS;
      const waiting = now < this.fadedUntil;
      // Concealment tells a gap in the voice from a sender that pauses on purpose.
      const stalled = seen.empty >= FADE_POLLS && (waiting || concealed > seen.concealed);
      const lostRun = missed >= (waiting ? FADE_LOST_AGAIN : FADE_LOST) && missed <= OUTAGE_LOST;
      if (settled && quiet <= OUTAGE_MS && (stalled || lostRun)) this.fadedUntil = now + COPY_HOLD_MS;
      Object.assign(seen, { received, lost, gone, empty: 0, at: now, concealed });
    }
  }

  holdSound() {
    for (const { receiver, track } of this.receiving.values()) {
      if (track.kind !== 'audio' || !receiver || !('jitterBufferTarget' in receiver)) continue;
      if (receiver.jitterBufferTarget !== this.jitterTarget) receiver.jitterBufferTarget = this.jitterTarget;
    }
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
