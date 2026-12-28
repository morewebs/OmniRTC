// What to do about a path that has gone quiet. Pure, so that it can be tested against a clock.
//
// Silence alone cannot tell a dead path from a late one. A restart can: its checks are answered
// at once on a path that is dead, and along with everything else on one that was only late. So
// the first restart is quick and cheap, and the second waits until no hold would explain it.

const SILENT_MS = 250;
// A path that spoke again after we gave it up was only late, and so may the next silence be.
export const PATIENT_SILENT_MS = 2500;
// Between restarts after silence: none; the first, which outlasts anything merely held; the
// rest, which decide how soon a network that returns is noticed.
const GAPS_MS = [1200, 2500, 1500];
const RESTARTS_BEFORE_GIVING_UP = 4;
// Replacing the connection needs signalling, so it is no use until signalling has gone on
// answering while media did not. One late message is not that: signalling pings every 4 s.
const ANSWERING_FOR_MS = 3000;
// Signalling silent as well for this long: stop waiting for it.
const BLIND_MS = 60_000;

/**
 * @param {object} path  all times in ms
 * @param {number} path.polls  polls in a row without anything new
 * @param {number} path.quiet  since anything arrived
 * @param {boolean} path.patient  holds are to be expected
 * @param {number} path.restarts  since anything arrived
 * @param {number} path.sinceRestart
 * @param {?number} path.answering  from the first to the last answer signalling gave during this
 *   silence, or -1; null where nothing can tell, and then failed restarts are reason enough
 * @returns {'ok'|'wait'|'restart'|'give-up'}  `ok`: not quiet enough to mean anything
 */
export function quietPath({ polls, quiet, patient, restarts, sinceRestart, answering }) {
  const enough = patient ? PATIENT_SILENT_MS : SILENT_MS;
  // Several quiet polls as well as the time, so a throttled tab does not look like silence.
  if (polls < 2 || quiet < enough) return 'ok';
  const gap = GAPS_MS[Math.min(restarts, GAPS_MS.length - 1)];
  if (sinceRestart < (patient ? Math.max(gap, PATIENT_SILENT_MS) : gap)) return 'wait';
  const enoughSaid = answering === null || answering >= ANSWERING_FOR_MS || quiet >= BLIND_MS;
  if (restarts >= RESTARTS_BEFORE_GIVING_UP && enoughSaid) return 'give-up';
  return 'restart';
}
