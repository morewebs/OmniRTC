// Real browsers against the lab server, headless and muted. Used by the scripts beside it.
// PLAYWRIGHT_CORE: folder of an installed playwright-core. LAB_BIN: the built `lab` example, as
// the server's machine sees it. PROFILES: an empty folder for browser profiles. On Windows the
// server can run in WSL: LAB_WSL names the distribution and LAB_BIN is then a Linux path.
// Without WSL set LAB_IP to an address of this machine; browsers do not try loopback ones.
import { createRequire } from 'module';
import { spawn, execFileSync } from 'child_process';
import fs from 'fs';
import path from 'path';

const need = (name) => process.env[name] || (() => { throw new Error(`set ${name}`); })();
const playwright = createRequire(path.join(need('PLAYWRIGHT_CORE'), 'x.js'))(need('PLAYWRIGHT_CORE'));
const wsl = process.env.LAB_WSL;
const PORT = +(process.env.LAB_PORT || 9610);
const base = `http://127.0.0.1:${PORT}`;
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
/** `--name value` pairs of the command line. */
export const args = Object.fromEntries(process.argv.slice(2).join(' ').split('--').slice(1).map((a) => a.trim().split(/\s+/)));

export async function server({ client } = {}) {
  const ip = process.env.LAB_IP || (wsl ? execFileSync('wsl.exe', ['-d', wsl, '--', 'hostname', '-I']).toString().split(/\s+/)[0] : '127.0.0.1');
  const env = { LAB_IP: ip, LAB_PORT: PORT, ...(client && { LAB_CLIENT: client }) };
  const bin = need('LAB_BIN');
  // `timeout` ends a server that this script could not. The port as an argument tells ours apart.
  const p = wsl
    ? spawn('wsl.exe', ['-d', wsl, '--', 'env', ...Object.entries(env).map((e) => e.join('=')), 'timeout', '900', bin, String(PORT)])
    : spawn(bin, [], { env: { ...process.env, ...env } });
  let out = '';
  p.stdout.on('data', (d) => (out += d));
  p.stderr.on('data', (d) => (out += d));
  for (let i = 0; i < 100 && !out.includes('lab ready'); i++) await sleep(100);
  if (!out.includes('lab ready')) throw new Error(`no server: ${out}`);
  const call = async (path) => (await fetch(base + path, { method: 'POST' })).text();
  const stop = () => {
    if (wsl) try { execFileSync('wsl.exe', ['-d', wsl, '--', 'pkill', '-f', `^${bin} ${PORT}$`]); } catch { /* gone */ }
    p.kill();
  };
  // A script that fails part-way must not leave the port taken.
  process.on('exit', stop);
  return { call, stop, output: () => out };
}

let profiles = 0;
export async function browser(name = 'chrome') {
  const dir = path.join(need('PROFILES'), `${name}-${process.pid}-${profiles++}`);
  fs.mkdirSync(dir, { recursive: true });
  const options = { headless: true };
  if (name === 'chrome') {
    // The installed Chrome, or the one named.
    if (process.env.CHROME) options.executablePath = process.env.CHROME;
    else options.channel = 'chrome';
    options.args = ['--mute-audio', '--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream',
      '--autoplay-policy=no-user-gesture-required', '--disable-features=WebRtcHideLocalIpsWithMdns',
      '--disable-background-timer-throttling', '--disable-renderer-backgrounding', ...(process.env.CHROME_ARGS?.split(' ') || [])];
  }
  if (name === 'firefox') {
    options.firefoxUserPrefs = {
      'media.volume_scale': '0.0', 'media.peerconnection.ice.obfuscate_host_addresses': false, 'media.peerconnection.ice.proxy_only_if_behind_proxy': false, 'media.peerconnection.ice.proxy_only': false,
      'media.peerconnection.ice.default_address_only': false, 'media.peerconnection.ice.no_host': false, 'media.autoplay.default': 0 };
  }
  const context = await playwright[name === 'chrome' ? 'chromium' : name].launchPersistentContext(dir, options);
  const close = async () => {
    await context.close();
    fs.rmSync(dir, { recursive: true, force: true });
  };
  return { context, close };
}

export async function join(context, options) {
  const page = await context.newPage();
  page.errors = [];
  page.on('pageerror', (e) => page.errors.push(String(e)));
  page.on('console', (m) => m.type() === 'error' && page.errors.push(m.text()));
  await page.goto(base);
  await page.waitForFunction(() => window.lab?.ready, null, { timeout: 15_000 });
  await page.evaluate((o) => window.lab.start(o), options);
  return page;
}

export const stats = (page) => page.evaluate(() => window.lab.stats());
