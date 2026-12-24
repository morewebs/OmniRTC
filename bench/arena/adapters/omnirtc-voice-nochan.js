// Speaker runs the voice channel, listener does not (a browser without it).
import { join as base } from './omnirtc.js';
export const join = (options) => base(options, { voice: { listenerWithout: true }, mic: false });
