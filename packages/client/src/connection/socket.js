// A signalling WebSocket that stays connected: quick first retry, then backing off with
// jitter, silence treated as loss, and no waiting when the network or the tab comes back.

const PING_MS = 4000;
const SILENT_MS = 12_000;

export class SignalSocket {
  /**
   * @param {object} options
   * @param {() => string} options.url
   * @param {(socket: WebSocket) => (void|Promise<void>)} options.onOpen
   * @param {(message: object) => void} options.onMessage
   * @param {() => void} options.onLost  called once per lost connection, before retrying
   */
  constructor({ url, onOpen, onMessage, onLost, WebSocket = globalThis.WebSocket, ping = () => ({ type: 'ping', ts: Date.now() }) }) {
    Object.assign(this, { url, onOpen, onMessage, onLost, WebSocket, ping });
    this.socket = null;
    this.attempt = 0;
    this.stopped = false;
    this.heardAt = 0;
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
    if (this.stopped || this.socket) return;
    clearTimeout(this.retry);
    const socket = new this.WebSocket(this.url());
    this.socket = socket;
    this.heardAt = Date.now();
    socket.onopen = () => {
      if (this.socket !== socket) return;
      this.pinger = setInterval(() => this.check(), PING_MS);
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
      this.heardAt = Date.now();
      this.onMessage(message);
    };
    socket.onclose = () => this.lost(socket);
    socket.onerror = () => { /* onclose follows */ };
  }

  /** The server accepted us: the next loss starts again from the quickest retry. */
  settled() {
    this.attempt = 0;
  }

  lost(socket) {
    if (this.socket !== socket) return;
    this.socket = null;
    clearInterval(this.pinger);
    clearTimeout(this.probing);
    if (this.stopped) return;
    this.onLost();
    const delay = this.attempt ? Math.min(8000, 500 * 2 ** (this.attempt - 1)) * (0.7 + Math.random() * 0.6) : 100;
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
    if (Date.now() - this.heardAt > SILENT_MS) this.drop();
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
    if (!this.open || this.probing) return;
    const asked = Date.now();
    this.send(this.ping());
    this.probing = setTimeout(() => {
      this.probing = null;
      if (this.heardAt < asked) this.drop();
    }, patienceMs);
  }

  stop() {
    this.stopped = true;
    clearInterval(this.pinger);
    clearTimeout(this.retry);
    clearTimeout(this.probing);
    this.socket?.close();
    this.socket = null;
  }
}
