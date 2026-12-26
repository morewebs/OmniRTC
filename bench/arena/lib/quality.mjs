// How close a shown picture is to what was sent, and how much of the screen's text can be read.

/** RGBA pixels to luma. */
export function luma(rgba) {
  const out = new Uint8Array(rgba.length / 4);
  for (let i = 0; i < out.length; i++) out[i] = (77 * rgba[4 * i] + 150 * rgba[4 * i + 1] + 29 * rgba[4 * i + 2]) >> 8;
  return out;
}

/** Mean SSIM over 8x8 blocks (Wang et al. 2004, flat window), rows from `top` down. */
export function ssim(a, b, width, height, top = 0) {
  const c1 = (0.01 * 255) ** 2;
  const c2 = (0.03 * 255) ** 2;
  let sum = 0;
  let blocks = 0;
  for (let y = top; y + 8 <= height; y += 8) {
    for (let x = 0; x + 8 <= width; x += 8) {
      let ma = 0;
      let mb = 0;
      let aa = 0;
      let bb = 0;
      let ab = 0;
      for (let j = 0; j < 8; j++) {
        for (let i = (y + j) * width + x, end = i + 8; i < end; i++) {
          const p = a[i];
          const q = b[i];
          ma += p;
          mb += q;
          aa += p * p;
          bb += q * q;
          ab += p * q;
        }
      }
      ma /= 64;
      mb /= 64;
      const va = aa / 64 - ma * ma;
      const vb = bb / 64 - mb * mb;
      const cov = ab / 64 - ma * mb;
      sum += ((2 * ma * mb + c1) * (2 * cov + c2)) / ((ma * ma + mb * mb + c1) * (va + vb + c2));
      blocks++;
    }
  }
  return blocks ? sum / blocks : 0;
}

export function psnr(a, b, width, height, top = 0) {
  let sum = 0;
  for (let i = top * width; i < width * height; i++) sum += (a[i] - b[i]) ** 2;
  const mse = sum / (width * (height - top));
  return mse ? Math.min(60, 10 * Math.log10(255 ** 2 / mse)) : 60;
}

/**
 * Share of the sent characters an OCR reader got back, line by line in order: the longest common
 * subsequence of the two texts, spaces aside, over the length of the sent one.
 */
export function textRead(sent, read) {
  const a = sent.join('').replace(/\s+/g, '');
  const b = read.replace(/\s+/g, '').slice(0, 2 * a.length);
  let row = new Uint16Array(b.length + 1);
  for (let i = 1; i <= a.length; i++) {
    let diagonal = 0;
    for (let j = 1; j <= b.length; j++) {
      const above = row[j];
      row[j] = a[i - 1] === b[j - 1] ? diagonal + 1 : Math.max(above, row[j - 1]);
      diagonal = above;
    }
  }
  return (100 * row[b.length]) / a.length;
}
