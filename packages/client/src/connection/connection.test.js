import assert from 'node:assert/strict';
import test from 'node:test';
import { restartAnswer } from './sdp.js';
import { SignalSocket } from './socket.js';

const sdp = (parts) => parts.join('\r\n') + '\r\n';

test('a restart is answered with the server sections in the offered order and its first DTLS role', () => {
  const first = sdp(['v=0', 'm=audio 9 X 111', 'a=mid:a', 'a=setup:passive', 'a=recvonly', 'm=video 9 X 96', 'a=mid:v', 'a=setup:passive', 'a=simulcast:recv l;h']);
  const latest = sdp(['v=0', 'm=audio 9 X 111', 'a=mid:a', 'a=setup:actpass', 'a=recvonly', 'm=video 9 X 96', 'a=mid:v', 'a=setup:actpass', 'm=audio 9 X 111', 'a=mid:s', 'a=setup:actpass', 'a=sendonly']);
  const offer = sdp(['v=0', 'm=audio', 'a=mid:a', 'm=video', 'a=mid:v', 'm=audio', 'a=mid:s']);
  const answer = restartAnswer(first, latest, offer);
  assert.ok(answer.includes('a=simulcast:recv l;h'));
  assert.ok(answer.includes('a=mid:s\r\na=setup:passive\r\na=sendonly'));
  assert.ok(!answer.includes('actpass'));
});

test('the signalling socket retries after a loss and replaces one that stays silent when probed', async () => {
  const made = [];
  class Fake {
    constructor() {
      this.readyState = 0;
      this.sent = [];
      made.push(this);
    }
    send(text) { this.sent.push(JSON.parse(text)); }
    close() { this.readyState = 3; }
    accept() { this.readyState = 1; this.onopen(); }
  }
  let lost = 0;
  const socket = new SignalSocket({ url: () => 'ws://x', onOpen: () => {}, onMessage: () => {}, onLost: () => { lost += 1; }, WebSocket: Fake });
  socket.connect();
  made[0].accept();
  made[0].onclose();
  assert.equal(lost, 1);
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(made.length, 2);
  made[1].accept();
  socket.probe(30);
  await new Promise((resolve) => setTimeout(resolve, 900));
  assert.equal(lost, 2);
  assert.equal(made[1].readyState, 3);
  assert.ok(made.length >= 3);
  socket.stop();
});
