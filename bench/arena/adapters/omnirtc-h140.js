// The OmniRTC client asking the browser to hold no more than 140 ms of sound, to see what its own
// hold costs and buys. An experiment, not a way to wire the client.
import { MediaConnection } from '/client/index.js';

const hold = MediaConnection.prototype.holdSound;
MediaConnection.prototype.holdSound = function capped() {
  if (this.jitterTarget !== null) this.jitterTarget = Math.min(this.jitterTarget, 140) || null;
  hold.call(this);
};

export { join } from './omnirtc.js';
