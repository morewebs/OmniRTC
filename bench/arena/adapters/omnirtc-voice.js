// The OmniRTC client with its voice channel (packages/client/src/voice). The channel protects
// plain Opus frames and does nothing to redundant audio (RED), which the media client asks for
// and the server puts first in every offer. For a client like that this takes RED out of both,
// which its application would have to do: see the README.
import { join as base } from './omnirtc.js';

class OpusOnly extends window.RTCPeerConnection {
  addTransceiver(...args) {
    const transceiver = super.addTransceiver(...args);
    if (args[0] === 'audio') {
      const prefer = transceiver.setCodecPreferences.bind(transceiver);
      transceiver.setCodecPreferences = (codecs) => prefer(codecs.filter((c) => !c.mimeType.toLowerCase().endsWith('/red')));
    }
    return transceiver;
  }
}

/** The description without the server's redundant audio (payload type 63). */
const withoutRed = (sdp) => sdp
  .replace(/^a=(rtpmap|fmtp):63 .*\r\n/gm, '')
  .replace(/^m=audio .*$/gm, (line) => line.replace(/ 63\b/, ''));

// A client that has voice/red.js puts its packets inside RED itself and is wired as it comes;
// one without it needs RED taken out. Found by looking, so that swapping the engine is enough.
const carriesRed = (await fetch('/client/voice/red.js')).ok;
export const join = (options) => base(options, { voice: carriesRed ? {} : { PeerConnection: OpusOnly, sdp: withoutRed } });
