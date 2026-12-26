// The network conditions. Every link has 20 ms one-way delay (40 ms round trip) and 300 ms of
// queue at its rate; a condition changes the tested direction of the tested party only,
// except where it says "both".
const base = { delayMs: 20, loss: 0, rate: 0 };

export const CONDITIONS = {
  clean: {},
  // A shaper which lets this many bytes through at once after a quiet moment, as mobile and DSL
  // links do.
  '300kbit-burst15': { rate: 300_000, burst: 15_000 },
  '300kbit-burst32': { rate: 300_000, burst: 32_000 },
  '1mbit-burst64': { rate: 1_000_000, burst: 64_000 },
  loss5: { loss: 5 },
  loss10: { loss: 10 },
  loss20: { loss: 20 },
  loss30: { loss: 30 },
  // Fades: on average 2 s good and 200 ms in which 90% is lost; the same schedule for everyone.
  burst: { fades: { goodMs: 2000, badMs: 200, loss: 90 } },
  '1mbit': { rate: 1_000_000 },
  '1mbit-loss10': { rate: 1_000_000, loss: 10 },
  '300kbit': { rate: 300_000 },
  '80kbit': { rate: 80_000 },
  '500kbit': { rate: 500_000 },
  '500kbit-loss10': { rate: 500_000, loss: 10 },
  '700kbit': { rate: 700_000 },
  '300kbit-loss10': { rate: 300_000, loss: 10 },
  // 100 ms each way (both directions), 5% loss on the tested one.
  'rtt200-loss5': { delayMs: 100, loss: 5 },
  // Nothing passes in either direction from second 10 to second 15 of the measured 40.
  outage5: { outage: { atMs: 10_000, forMs: 5000 }, measureMs: 40_000 },
  // The tested party's network address changes at second 10 of the measured 30.
  newaddress: { newAddressAtMs: 10_000 },
  // Healing: good, then bad for `forMs`, then completely good again; what is measured is how soon
  // everything is back (lib/healing.mjs). Not part of a round.
  'heal-loss20': { heal: { loss: 20, forMs: 15_000 } },
  'heal-300kbit': { heal: { rate: 300_000, forMs: 15_000 } },
  'heal-80kbit': { heal: { rate: 80_000, forMs: 15_000 } },
  'heal-1mbit': { heal: { rate: 1_000_000, forMs: 15_000 } },
  'heal-1mbit-loss10': { heal: { rate: 1_000_000, loss: 10, forMs: 15_000 } },
  // Both directions of the tested party pass nothing.
  'heal-outage5': { heal: { loss: 100, both: true, forMs: 5000 } },
  // Five dips of 1 s to 150 kbit/s, 2 s apart; healing is the end of the last one.
  'heal-dips': { heal: { rate: 150_000, forMs: 13_000, dip: { forMs: 1000, everyMs: 3000 } } },
  // The control: nothing happens, so everything must read as back at once.
  'heal-none': { heal: { forMs: 5000 } },
  // Control for the measuring itself, not part of a round: the link is cut before joining.
  cut: { loss: 100 },
};

export const condition = (name) => {
  if (!CONDITIONS[name]) throw new Error(`no condition ${name}`);
  return { ...base, measureMs: 30_000, ...CONDITIONS[name] };
};

export const NOT_IN_A_ROUND = ['cut', ...Object.keys(CONDITIONS).filter((c) => c.startsWith('heal-'))];
