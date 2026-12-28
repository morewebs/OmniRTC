import test from 'node:test';
import assert from 'node:assert/strict';
import { MediaWatch, Recent } from '../src/voice/failover.js';
import { PROFILES } from './link.js';
import { run, SCENARIOS, score } from './failover.js';

const SEEDS = [1, 2, 3];

test('a media path that dies costs a moment of sound while the relay works', () => {
  // Over every phase of the timers: one chosen moment of death flatters the number.
  for (const name of ['listener-path-dies', 'speaker-path-dies']) {
    // Without the watch nothing asks for the relay.
    assert.ok(score({ ...SCENARIOS[name], watch: false }, 1).gap_ms > 15_000, name);
    const result = score(SCENARIOS[name], SEEDS.length);
    assert.ok(result.gap_ms <= 260 && result.lost_ms === 0, `${name}: ${JSON.stringify(result)}`);
    assert.ok(result.gap_ms < score({ ...SCENARIOS[name], replay: false }, SEEDS.length).gap_ms, name);
  }
});

test('healthy networks send nothing twice', () => {
  for (const seed of SEEDS) {
    for (const name of ['clean', 'jitter', 'loss2', 'loss5', '1mbit', '80kbit']) {
      assert.equal(run({ access: PROFILES[name].link }, seed).relayed_pct, 0, `${name} ${seed}`);
    }
    // A muted speaker is asked for over the relay and has nothing to put there. Alone, they are
    // still wanted there when they resume, so about one round trip of it is sent twice.
    const mute = run(SCENARIOS['mute-5s'], seed);
    assert.ok(mute.relayed_pct <= 2 && mute.gap_ms === 0, JSON.stringify(mute));
  }
});

test('a speaker who stops is given up on, a broken path is not', () => {
  const talk = (watch, from, to, path) => {
    for (let now = from; now < to; now += 20) {
      watch.heard('a', path, now);
      watch.relayAlive(now);
    }
  };
  // Someone stopping is only told from a dead path by someone else still arriving.
  const muted = new MediaWatch();
  assert.equal(drive(muted, 0, 1000, { a: 'media', b: 'media' }), false);
  assert.equal(drive(muted, 1000, 1400, { b: 'media' }), true);
  assert.equal(drive(muted, 1400, 3000, { b: 'media' }), false);
  assert.equal(muted.failing(3000), false);

  const broken = new MediaWatch();
  talk(broken, 0, 1000, 'media');
  assert.equal(broken.wanted(1200), true);
  talk(broken, 1200, 4000, 'relay');
  assert.equal(broken.wanted(4000), true);
  assert.equal(broken.failing(4000), true);
  // Media is back: the relay is kept until it has held for a second.
  talk(broken, 4000, 4500, 'media');
  assert.equal(broken.wanted(4500), true);
  talk(broken, 4500, 5200, 'media');
  assert.equal(broken.wanted(5200), false);
  assert.equal(broken.failing(5200), false);
});

test('only the last moments are repeated', () => {
  const recent = new Recent();
  for (let now = 0; now <= 1000; now += 20) recent.add(now, now);
  assert.equal(recent.since(1000)[0], 700);
  assert.equal(recent.since(1000).length, 16);
  assert.deepEqual(recent.since(5000), []);
});

// Drives a watch over [from, to): each speaker's frames on the path given for them, a pong or a
// frame from the relay throughout, and the watch asked every 40 ms. Returns what it last wanted.
function drive(watch, from, to, paths = {}) {
  let wanted;
  for (let now = from; now < to; now += 20) {
    for (const [id, path] of Object.entries(paths)) watch.heard(id, path, now);
    watch.relayAlive(now);
    if (now % 40 === 0) wanted = watch.wanted(now);
  }
  return wanted;
}

test('a path that dies while the speaker is muted still costs only a moment', () => {
  for (const seed of SEEDS) {
    for (const name of ['listener-path-dies-muted', 'speaker-path-dies-muted']) {
      const result = run(SCENARIOS[name], seed);
      assert.ok(result.lost_ms <= 400, `${name} ${seed}: ${JSON.stringify(result)}`);
    }
  }
});

test('a relay that is slow to bring the voice is waited for while media brings nobody', () => {
  const watch = new MediaWatch();
  drive(watch, 0, 1000, { a: 'media' });
  assert.equal(drive(watch, 1000, 6000), true);
  assert.equal(drive(watch, 6000, 8000, { a: 'relay' }), true);
  assert.equal(watch.failing(8000), true);
});

test('one speaker missing while others arrive is not my media path failing', () => {
  const watch = new MediaWatch();
  drive(watch, 0, 1000, { a: 'media', b: 'media' });
  assert.equal(drive(watch, 1000, 3000, { a: 'media', b: 'relay' }), true);
  assert.equal(watch.failing(3000), false);
});

test('the relay beating media by a moment after a mute proves nothing', () => {
  const watch = new MediaWatch();
  drive(watch, 0, 1000, { a: 'media' });
  drive(watch, 1000, 5000);
  drive(watch, 5000, 5080, { a: 'relay' });
  assert.equal(watch.failing(5079), false);
  assert.equal(drive(watch, 5080, 5200, { a: 'media' }), false);
});
