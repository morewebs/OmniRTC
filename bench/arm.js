// node bench/arm.js <arm>: apply one arm to this checkout
const fs = require('fs');
const f = 'packages/client/src/connection/media.js';
const arm = process.argv[2];
const line = 'this.jitterTarget = now < this.fadedUntil ? FAR_COPY_MS : now < this.patchedUntil ? NEAR_COPY_MS : null;';
let s = fs.readFileSync(f, 'utf8');
if (!s.includes(line)) throw new Error('no line');
if (arm === 'off') s = s.replace(line, 'this.jitterTarget = null;');
if (arm === 'far') s = s.replace(line, 'this.jitterTarget = now < this.fadedUntil ? FAR_COPY_MS : null;');
if (arm === 'low') s = s.replace('const NEAR_COPY_MS = 80;', 'const NEAR_COPY_MS = 40;').replace('const FAR_COPY_MS = 100;', 'const FAR_COPY_MS = 60;');
fs.writeFileSync(f, s);
