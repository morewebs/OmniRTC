// A signalling WebSocket that stays connected: quick first retry, then backing off with
// jitter, silence treated as loss, and no waiting when the network or the tab comes back.

const PING_MS = 4000;
const SILENT_MS = 12_000;
// The first reply may carry the whole state, so it gets longer.
const FIRST_SILENT_MS = 25_000;
// A dead network gives no error by itself while a socket is opening.
const OPEN_WITHIN_MS = 8_000;
// A lost first packet of a connection is sent again by the browser after a second, then two, then
// four: on a lossy link that alone was a join of 7 s. So the first attempts are given up sooner and
// made anew, which sends at once. The waits grow, for a link whose round trip is simply long.
const OPEN_PATIENCE_MS = [600, 600, 800, 1200, 2500];
// The messages that set up a call are a few packets each. When one is lost and nothing follows it,
// TCP learns of that only from a timer it doubles each time: seconds on a lossy link. A small
// message after it shows the gap at once, and its answer does the same for the way back. So for
// the first seconds of a connection a ping goes this often: a few kilobytes in all.
const EARLY_PING_MS = 300;
const EARLY_MS = 5000;
// The longest wait between attempts, before jitter: how late a returned network can be noticed.
const RETRY_AT_MOST_MS = 4_000;

export class SignalSocket {
  /**
   * @param {object} options
   * @param {() => string} options.url
   * @param {() => (void|Promise<void>)} [options.prepare]  work to finish before opening, such as
   *   renewing a login; without a promise the socket opens at once
   * @param {(socket: WebSocket) => (void|Promise<void>)} options.onOpen
   * @param {(message: object) => void} options.onMessage
   * @param {() => void} options.onLost  called once per lost connection, before retrying
   */
  constructor({ url, prepare, onOpen, onMessage, onLost, WebSocket = globalThis.WebSocket, ping = () => ({ type: 'ping', ts: Date.now() }), openPatienceMs = OPEN_PATIENCE_MS }) {
    Object.assign(this, { url, prepare, onOpen, onMessage, onLost, WebSocket, ping, openPatienceMs });
    this.givenUp = 0; // attempts in a row that were made anew for being slow
    this.socket = null;
    this.attempt = 0;
    this.stopped = false;
    this.heardAt = 0;
    /** When the server was last heard from; unlike `heardAt`, never moved by an attempt. */
    this.receivedAt = 0;
  }

  get open() {
    return this.socket?.readyState === 1;
  }

  send(message) {
    if (!this.open) return false;
    this.socket.send(JSON.stringify(message));
    return true;
  }

  connect() {
    if (this.stopped || this.socket || this.preparing) return;
    clearTimeout(this.retry);
    const work = this.prepare?.();
    if (!work) {
      this.openSocket();
      return;
    }
    this.preparing = true;
    work.catch(() => {}).then(() => {
      this.preparing = false;
      if (!this.stopped) this.openSocket();
    });
  }

  openSocket() {
    const socket = new this.WebSocket(this.url());
    this.socket = socket;
    this.heardAt = Date.now();
    this.isSettled = false;
    this.opening = setTimeout(() => {
      if (this.socket !== socket || socket.readyState === 1) return;
      if (this.givenUp >= this.openPatienceMs.length) return this.drop();
      // Not a lost connection, only a slow attempt at one: the next takes its place at once. The
      // browser opens one socket at a time to a server, so the old one is closed first.
      this.givenUp += 1;
      this.socket = null;
      socket.close();
      this.openSocket();
    }, this.openPatienceMs[this.givenUp] ?? OPEN_WITHIN_MS);
    socket.onopen = () => {
      if (this.socket !== socket) return;
      clearTimeout(this.opening);
      this.givenUp = 0;
      this.heardAt = this.receivedAt = Date.now();
      this.pinger = setInterval(() => this.check(), PING_MS);
      let early = EARLY_MS / EARLY_PING_MS;
      this.earlyPinger = setInterval(() => {
        if (early-- <= 0) clearInterval(this.earlyPinger);
        else this.send(this.ping());
      }, EARLY_PING_MS);
      this.onOpen(socket);
    };
    socket.onmessage = (event) => {
      if (this.socket !== socket) return;
      let message;
      try {
        message = JSON.parse(event.data);
      } catch {
        return;
      }
      this.heardAt = this.receivedAt = Date.now();
      this.onMessage(message);
    };
    socket.onclose = () => this.lost(socket);
    socket.onerror = () => { /* onclose follows */ };
  }

  /** The server accepted us: the next loss starts again from the quickest retry. */
  settled() {
    this.isSettled = true;
    this.attempt = 0;
  }

  lost(socket) {
    if (this.socket !== socket) return;
    this.socket = null;
    clearInterval(this.pinger);
    clearInterval(this.earlyPinger);
    clearTimeout(this.opening);
    clearTimeout(this.probing);
    this.probing = null;
    if (this.stopped) return;
    this.onLost();
    const delay = this.attempt ? Math.min(RETRY_AT_MOST_MS, 500 * 2 ** (this.attempt - 1)) * (0.7 + Math.random() * 0.6) : 100;
    this.attempt += 1;
    this.retry = setTimeout(() => this.connect(), delay);
  }

  drop() {
    const { socket } = this;
    if (!socket) return;
    socket.close();
    this.lost(socket);
  }

  check() {
    if (!this.open) return;
    if (Date.now() - this.heardAt > (this.isSettled ? SILENT_MS : FIRST_SILENT_MS)) this.drop();
    else this.send(this.ping());
  }

  /** Something suggests the network changed: a socket that does not answer soon is replaced. */
  probe(patienceMs = 1500) {
    if (this.stopped) return;
    if (!this.socket) {
      this.attempt = 0;
      this.connect();
      return;
    }
    // An attempt under way is left alone: probes repeat for as long as media is silent, and
    // cutting it short would end every handshake slower than the gap between them.
    if (!this.open || this.probing) return;
    const asked = Date.now();
    this.send(this.ping());
    this.probing = setTimeout(() => {
      this.probing = null;
      if (this.heardAt <= asked) this.drop();
    }, patienceMs);
  }

  stop() {
    this.stopped = true;
    clearInterval(this.pinger);
    clearInterval(this.earlyPinger);
    clearTimeout(this.retry);
    clearTimeout(this.opening);
    clearTimeout(this.probing);
    this.socket?.close();
    this.socket = null;
  }
}
