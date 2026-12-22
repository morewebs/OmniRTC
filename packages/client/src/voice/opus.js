/** Milliseconds of sound in a single-frame Opus packet, from its TOC byte (RFC 6716 3.1). */
export function opusFrameMs(toc) {
  const config = toc >> 3;
  if (config < 12) return [10, 20, 40, 60][config % 4];
  if (config < 16) return [10, 20][config % 2];
  return [2.5, 5, 10, 20][config % 4];
}
