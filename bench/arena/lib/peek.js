// What Chrome says about each video stream of this page, for comparing how servers are fed.
const pcs = [];
const native = window.RTCPeerConnection;
window.RTCPeerConnection = class extends native {
  constructor(...args) {
    super(...args);
    pcs.push(this);
  }
};
const pick = (from, keys) => Object.fromEntries(keys.filter((k) => from[k] !== undefined).map((k) => [k, from[k]]));
export async function peek() {
  const out = [];
  for (const pc of pcs) {
    if (pc.connectionState === 'closed') continue;
    for (const s of pc.getSenders()) {
      if (s.track?.kind !== 'video') continue;
      const p = s.getParameters();
      out.push({ sender: s.track.label.slice(0, 20), hint: s.track.contentHint, preference: p.degradationPreference, encodings: p.encodings, codecs: p.codecs.map((c) => `${c.mimeType} ${c.sdpFmtpLine || ''}`) });
    }
    const stats = await pc.getStats();
    stats.forEach((r) => {
      if (r.kind !== 'video' || !['outbound-rtp', 'inbound-rtp'].includes(r.type)) return;
      out.push({ type: r.type, codec: stats.get(r.codecId)?.mimeType, ...pick(r, ['mid', 'rid', 'scalabilityMode', 'frameWidth', 'frameHeight', 'framesEncoded', 'keyFramesEncoded', 'framesDecoded', 'keyFramesDecoded', 'framesReceived', 'framesDropped', 'freezeCount', 'packetsSent', 'bytesSent', 'retransmittedPacketsSent', 'retransmittedBytesSent', 'packetsReceived', 'packetsLost', 'bytesReceived', 'retransmittedPacketsReceived', 'fecPacketsReceived', 'nackCount', 'pliCount', 'firCount', 'targetBitrate', 'encoderImplementation', 'decoderImplementation', 'totalDecodeTime']) });
    });
    const sdp = pc.remoteDescription?.sdp || '';
    out.push({ remote: pc.remoteDescription?.type, video: sdp.split(/^(?=m=)/m).filter((m) => m.startsWith('m=video')).slice(0, 3).map((m) => m.split('\r\n').filter((l) => /^(m=|a=(rtpmap|fmtp|rtcp-fb|extmap|send|recv))/.test(l)).join('; ')) });
  }
  return out;
}
