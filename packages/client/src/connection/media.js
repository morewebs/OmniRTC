// One WebRTC connection to an omnirtc media server: sends this page's tracks, receives
// everyone else's, and moves to a new network path without help from signalling.
//
// The server is ICE-lite and accepts a restarted ICE username from a new address, so a
// restart is applied locally: a new offer, answered with the server's unchanged description.
import { restartAnswer } from './sdp.js';

const POLL_MS = 150;
// The server sends something at least every 100 ms; this much silence means the path is dead.
const SILENT_MS = 500;
const RETRY_MS = 1200;
const RESTARTS_BEFORE_GIVING_UP = 4;
const REPORT_MS = 10_000;

const CAMERA = [
  { rid: 'l', scaleResolutionDownBy: 4, maxBitrate: 120_000, maxFramerate: 15, scalabilityMode: 'L1T2', active: true },
  { rid: 'h', scaleResolutionDownBy: 1, maxBitrate: 600_000, maxFramerate: 24, scalabilityMode: 'L1T2', active: true },
];
const SCREEN = [
  { active: false },
  { scaleResolutionDownBy: 1, maxBitrate: 1_200_000, maxFramerate: 15, scalabilityMode: 'L1T3', active: true },
];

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

export class MediaConnection {
  /**
   * @param {object} options
   * @param {RTCIceServer[]} options.iceServers
   * @param {(message: {type: 'offer'|'answer'|'subscribe'|'screen', sdp?: string, mid?: string}) => boolean} options.send
   * @param {(change: object) => void} options.onChange  `streams`, `state`, `pausedPeers`
   * @param {() => void} options.onFailed  nothing works any more: replace this connection
   * @param {() => void} [options.onSilence]  the path went quiet; a chance to check signalling
   */
  constructor({ iceServers, send, onChange, onFailed, onSilence, PeerConnection = globalThis.RTCPeerConnection, log = () => {} }) {
    Object.assign(this, { send, onChange, onFailed, onSilence, log });
    this.pc = new PeerConnection({ iceServers, bundlePolicy: 'max-bundle' });
    this.work = Promise.resolve();
    this.streams = new Map(); // peer -> MediaStream
    this.receiving = new Map(); // mid -> {peer, track, stream}
    this.manifest = new Map();
    this.firstAnswer = '';
    this.tracks = {};
    this.state = 'connecting';
    this.closed = false;
    this.heard = { bytes: 0, at: 0, quiet: 0 };
    this.restarts = 0;
    this.restartedAt = 0;
    this.video = new Map(); // mid -> {frames, at}
    this.reportedAt = Date.now();
  }

  get negotiated() {
    return !!this.firstAnswer && !this.closed;
  }

  async start(tracks) {
    const { pc } = this;
    this.audioTx = pc.addTransceiver('audio', { direction: 'sendonly' });
    const encodings = CAMERA.map((e) => ({ ...e }));
    this.videoTx = pc.addTransceiver('video', { direction: 'sendonly', sendEncodings: encodings });
    preferCodecs(this.audioTx, 'audio', ['red', 'opus']);
    preferCodecs(this.videoTx, 'video', ['vp8', 'rtx']);

    pc.ontrack = ({ track, transceiver, streams }) => {
      const { mid } = transceiver;
      const peer = this.manifest.get(mid)?.participant_id || streams?.[0]?.id;
      if (!peer || this.closed) return;
      const stream = this.streams.get(peer) || new MediaStream();
      const previous = this.receiving.get(mid);
      if (previous && previous.track !== track) previous.stream.removeTrack(previous.track);
      if (!stream.getTracks().includes(track)) stream.addTrack(track);
      this.receiving.set(mid, { peer, track, stream, receiver: transceiver.receiver });
      this.streams.set(peer, stream);
      this.publish();
    };
    pc.oniceconnectionstatechange = () => {
      if (this.closed) return;
      this.log('ice', { state: pc.iceConnectionState });
      this.onChange({ iceState: pc.iceConnectionState });
      if (pc.iceConnectionState === 'disconnected' || pc.iceConnectionState === 'failed') this.restart();
    };

    this.setTracks(tracks);
    await this.enqueue(async () => {
      await pc.setLocalDescription(await pc.createOffer());
      this.send({ type: 'offer', sdp: pc.localDescription.sdp });
    });
    this.timer = setInterval(() => this.poll().catch(() => {}), POLL_MS);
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
    return this.enqueue(async () => {
      const { pc } = this;
      if (type === 'answer') {
        if (pc.signalingState !== 'have-local-offer') return;
        await pc.setRemoteDescription({ type: 'answer', sdp });
        this.firstAnswer = sdp;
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
          if (!entry.stream.getTracks().length) this.streams.delete(entry.peer);
        }
        this.publish();
      }
      await pc.setRemoteDescription({ type: 'offer', sdp });
      await pc.setLocalDescription(await pc.createAnswer());
      this.send({ type: 'answer', sdp: pc.localDescription.sdp });
    });
  }

  publish() {
    if (!this.closed) this.onChange({ streams: Object.fromEntries(this.streams) });
  }

  /** `{audio, video, share}`; a shared screen takes the camera's place on the video sender. */
  setTracks(tracks) {
    this.tracks = tracks;
    if (!this.audioTx) return;
    const video = tracks.share || tracks.video || null;
    if (this.audioTx.sender.track !== (tracks.audio || null)) {
      this.audioTx.sender.replaceTrack(tracks.audio || null).catch(() => {});
    }
    if (this.videoTx.sender.track !== video) {
      if (tracks.share) tracks.share.contentHint = 'detail';
      this.videoTx.sender.replaceTrack(video).catch(() => {});
    }
    this.sendParameters();
    // Tell the server which kind of picture the video sender carries now.
    if (this.videoTx.mid && this.negotiated && this.sharing !== !!tracks.share) {
      const sent = this.send({ type: 'screen', mid: tracks.share ? this.videoTx.mid : '' });
      if (sent) this.sharing = !!tracks.share;
    }
  }

  /** Signalling is back: repeat what the server may have missed. */
  resync() {
    if (this.negotiated) this.send({ type: 'subscribe' });
    this.sharing = undefined;
    this.setTracks(this.tracks);
  }

  sendParameters() {
    const set = (sender, change) => {
      const parameters = sender.getParameters?.();
      if (!parameters?.encodings?.length) return;
      change(parameters);
      sender.setParameters(parameters).catch(() => {});
    };
    const wanted = this.tracks.share ? SCREEN : CAMERA;
    set(this.videoTx.sender, (p) => {
      p.degradationPreference = this.tracks.share ? 'maintain-resolution' : 'balanced';
      p.encodings.forEach((encoding, i) => {
        const { rid, ...rest } = wanted[p.encodings.length === 1 ? 1 : i] || {};
        Object.assign(encoding, rest);
      });
    });
    set(this.audioTx.sender, (p) => {
      p.encodings[0].priority = 'high';
      p.encodings[0].networkPriority = 'high';
    });
  }

  /** Gather again and check from whatever network there is now. Harmless if nothing changed. */
  restart(reason = 'state') {
    if (!this.negotiated || Date.now() - this.restartedAt < 400) return;
    this.restartedAt = Date.now();
    this.restarts += 1;
    this.log('restart', { reason });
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
    const inbound = [];
    stats.forEach((report) => {
      if (report.type === 'transport' && report.selectedCandidatePairId) pair = stats.get(report.selectedCandidatePairId);
      if (report.type === 'inbound-rtp') inbound.push(report);
    });
    this.watchPath(pair?.bytesReceived ?? 0, now);
    this.watchVideo(inbound, now);
    this.watchAudio(inbound, now);
    if (now - this.reportedAt >= REPORT_MS) this.report(pair, inbound, now);
  }

  watchPath(bytes, now) {
    const { heard } = this;
    if (bytes !== heard.bytes) {
      Object.assign(heard, { bytes, at: now, quiet: 0 });
      this.restarts = 0;
      this.setState('ok');
      return;
    }
    if (!heard.at) return;
    heard.quiet += 1;
    // Several quiet polls as well as the time, so a throttled tab does not look like silence.
    if (heard.quiet < 3 || now - heard.at < SILENT_MS) return;
    this.setState('connecting');
    if (now - this.restartedAt < RETRY_MS) return;
    this.onSilence?.();
    if (this.restarts >= RESTARTS_BEFORE_GIVING_UP) {
      this.setState('failed');
      this.restarts = 0;
      this.onFailed();
    } else {
      this.restart('silence');
    }
  }

  /** Cameras the server paused to fit the link: report them so the page can say so. */
  watchVideo(inbound, now) {
    const paused = [];
    for (const report of inbound) {
      if (report.kind !== 'video') continue;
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

  /** When voice is being patched over, wait longer for the repair to arrive. */
  watchAudio(inbound, now) {
    if (now - (this.audioCheckedAt || 0) < 2000) return;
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
    const share = (concealed - before.concealed) / Math.max(1, total - before.total);
    if (share > 0.01) this.patchedAt = now;
    const target = this.patchedAt && now - this.patchedAt < 30_000 ? 300 : null;
    if (target === this.jitterTarget) return;
    this.jitterTarget = target;
    for (const { receiver, track } of this.receiving.values()) {
      if (track.kind === 'audio' && receiver && 'jitterBufferTarget' in receiver) receiver.jitterBufferTarget = target;
    }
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
    this.pc.close();
  }
}
