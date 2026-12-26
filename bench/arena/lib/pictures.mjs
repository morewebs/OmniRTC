// The two sent pictures, as functions of their frame counter only: the sender draws them, and the
// receiver draws the same frame again to see how close what it decoded came.
import { BLOCKS, CODE_W, encodeBits } from './signal.mjs';

export const CAMERA_FPS = 30;
export const SCREEN_FPS = 5;
/** Size on the listener's display, and the rows at the top that hold the code. */
export const SHOWN = { camera: { width: 640, height: 360, code: 40 }, screen: { width: 1280, height: 720, code: 80 } };

function drawCode(g, counter, screen, width, height) {
  const block = width / BLOCKS;
  encodeBits(counter, screen).forEach((bit, i) => {
    g.fillStyle = bit ? '#fff' : '#000';
    g.fillRect(i * block, 0, block + 1, height);
  });
}

/** A face-sized shape that moves over a textured, slowly shifting room. */
export function cameraPainter() {
  const noise = new OffscreenCanvas(704, 424);
  const n = noise.getContext('2d');
  let seed = 7;
  const rnd = () => (seed = (seed * 48271) % 2147483647) / 2147483647;
  for (let y = 0; y < 424; y += 8) {
    for (let x = 0; x < 704; x += 8) {
      const v = 70 + Math.floor(rnd() * 50) + Math.floor(y / 8);
      n.fillStyle = `rgb(${v},${v - 10},${v - 25})`;
      n.fillRect(x, y, 8, 8);
    }
  }
  return (g, counter) => {
    const t = counter / CAMERA_FPS;
    g.drawImage(noise, -32 + 24 * Math.sin(t * 0.7), -32 + 16 * Math.sin(t * 1.1));
    const x = 320 + 130 * Math.sin(t * 1.3);
    const y = 210 + 40 * Math.sin(t * 2.1);
    g.fillStyle = '#d9a27c';
    g.beginPath();
    g.ellipse(x, y, 75, 95, 0.15 * Math.sin(t * 2), 0, 7);
    g.fill();
    g.fillStyle = '#222';
    g.fillRect(x - 38, y - 30, 18, 10);
    g.fillRect(x + 20, y - 30, 18, 10);
    g.fillStyle = '#7a2f2f';
    g.beginPath();
    g.ellipse(x, y + 35, 26, 4 + 12 * Math.abs(Math.sin(t * 9)), 0, 0, 7);
    g.fill();
    drawCode(g, counter, false, CODE_W, 40);
  };
}

/** The lines of the screen at this frame: a page that scrolls a line every two seconds. */
export function screenLines(counter) {
  const top = Math.floor(counter / (2 * SCREEN_FPS));
  return Array.from({ length: 20 }, (_, i) => `${top + i}  the quick brown fox jumps over the lazy dog 0123456789 (${(top + i) * 7919})`);
}

export function screenPainter() {
  return (g, counter) => {
    g.fillStyle = '#f4f4f4';
    g.fillRect(0, 0, 1280, 720);
    g.fillStyle = '#222';
    g.font = '22px monospace';
    screenLines(counter).forEach((line, i) => g.fillText(line, 30, 120 + i * 30));
    drawCode(g, counter, true, CODE_W * 2, 80);
  };
}
