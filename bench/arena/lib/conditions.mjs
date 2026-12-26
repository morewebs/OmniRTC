// The network conditions. Every link has 20 ms one-way delay (40 ms round trip) and 300 ms of
// queue at its rate; a condition changes the tested direction of the tested party only,
// except where it says "both".
const base = { delayMs: 20, loss: 0, rate: 0 };

export const CONDITIONS = {
  clean: {},
  loss5: { loss: 5 },
  loss10: { loss: 10 },
  loss20: { loss: 20 },
  loss30: { loss: 30 },
  // Fades: on average 2 s good and 200 ms in which 90% is lost; the same schedule for everyone.
  burst: { fades: { goodMs: 2000, badMs: 200, loss: 90 } },
  '1mbit': { rate: 1_000_000 },
  '300kbit': { rate: 300_000 },
  rtt40: { delayMs: 20, only: 'down' },
  rtt80: { delayMs: 40, only: 'down' },
  rtt120: { delayMs: 60, only: 'down' },
  rtt200: { delayMs: 100, only: 'down' },
  '80kbit': { rate: 80_000 },
  '300kbit-loss10': { rate: 300_000, loss: 10 },
  // 100 ms each way (both directions), 5% loss on the tested one.
  'rtt200-loss5': { delayMs: 100, loss: 5 },
  // Nothing passes in either direction from second 10 to second 15 of the measured 40.
  outage5: { outage: { atMs: 10_000, forMs: 5000 }, measureMs: 40_000 },
  // The tested party's network address changes at second 10 of the measured 30.
  newaddress: { newAddressAtMs: 10_000 },
  // 20 to 80 ms one way, normally spread around 50: packets overtake each other.
  jitter: { delayMs: 50, jitterMs: 30 },
  // No UDP passes the tested party's router, in either direction.
  noudp: { udpBlocked: true },
  // 2 Mbit/s, 300 kbit/s from second 10 to second 25, 2 Mbit/s again, of the measured 45.
  step: { rate: 2_000_000, steps: [[10_000, 300_000], [25_000, 2_000_000]], measureMs: 45_000 },
  // The tested party's link is bad in both directions at once.
  'duplex-loss10-1mbit': { loss: 10, rate: 1_000_000, both: true },
  // Recorded speech in place of the tone, scored with ViSQOL.
  'speech-clean': { speech: true },
  'speech-loss20': { speech: true, loss: 20 },
  'speech-burst': { speech: true, fades: { goodMs: 2000, badMs: 200, loss: 90 } },
  'speech-80kbit': { speech: true, rate: 80_000 },
  // Rooms. Three people talk at once and the listener is measured; or six listen to one
  // speaker, one of them measured, for the server's cost per listener.
  'room-3talkers': { talkers: 3, only: 'down' },
  'room-3talkers-loss10': { talkers: 3, loss: 10, only: 'down' },
  'room-6listeners': { listeners: 6, only: 'down' },
  // Round trips: the delay is one way, of both directions of the tested party.
  ...Object.fromEntries([10, 20, 30].flatMap((loss) => [40, 80, 120, 200].map((rtt) => [`loss${loss}-rtt${rtt}`, { loss, delayMs: rtt / 2, only: 'down' }]))),
  'burst-rtt80': { delayMs: 40, only: 'down', fades: { goodMs: 2000, badMs: 200, loss: 90 } },
  // Control for the measuring itself, not part of a round: the link is cut before joining.
  cut: { loss: 100 },
};

export const condition = (name) => {
  if (!CONDITIONS[name]) throw new Error(`no condition ${name}`);
  return { ...base, measureMs: 30_000, ...CONDITIONS[name] };
};

export const NOT_IN_A_ROUND = ['cut'];
