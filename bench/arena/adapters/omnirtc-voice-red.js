// The voice channel added the obvious way, leaving the codecs alone. Not part of a normal round:
// it shows that the channel then protects nothing.
import { join as base } from './omnirtc.js';

export const join = (options) => base(options, { voice: {} });
