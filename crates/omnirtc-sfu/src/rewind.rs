//! A browser remembers a queue for half a minute after it has gone, and holds the voice that much
//! later. A change of codec on the stream makes its jitter buffer forget: one packet of comfort
//! noise, after which the next Opus packet counts as a change. That also empties the buffer, so what
//! the listener has not played yet is sent again, under new numbers and its old times, and the
//! browser plays it a little fast until the delay is gone.
//!
//! The listener says how long it holds the voice (`a=x-omnirtc-held:<mid> <ms>` as an answer); only
//! the server knows whether the link still needs it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Comfort noise's payload type, the number browsers use for it themselves.
pub(crate) const CN_PT: u8 = 13;
/// How a listener reports the delay it holds: a line of this for each voice.
pub(crate) const HELD: &str = "a=x-omnirtc-held:";
/// No more than this is believed. Far past what is kept to send again, so nothing is due at it.
const HELD_MOST: u32 = 10_000;

/// The voices a report names, each with the ms it is held. A line that does not say both is left out.
pub(crate) fn held(report: &str) -> impl Iterator<Item = (&str, u32)> {
    report.lines().filter_map(|line| {
        let mut said = line.strip_prefix(HELD)?.split_whitespace();
        let (mid, ms) = (said.next()?, said.next()?.parse::<u32>().ok()?);
        Some((mid, ms.min(HELD_MOST)))
    })
}

/// Less held than this is not worth a change.
const WORTH_MS: u32 = 200;
/// Voice arriving this much later than its quickest: the link still needs a buffer.
const LATE_MS: f64 = 60.0;
/// A queue that stands still makes nothing later than what came just before, so voice is also
/// late when it is this much later than the quickest of the last half minute or more.
const STANDING_MS: f64 = 150.0;
const STANDING_TURN: Duration = Duration::from_secs(30);
/// How long nothing may have been late, queued or lost.
const CALM: Duration = Duration::from_secs(3);
/// Runs of loss from a talker that come again within `RECURS` will come again: the voice behind
/// them needs its buffer, and only a calm longer than what usually parts them says otherwise.
const CALM_BETWEEN_RUNS: Duration = Duration::from_secs(10);
const RECURS: Duration = Duration::from_secs(20);
/// A report older than this says nothing about now.
const FRESH: Duration = Duration::from_millis(1500);
/// The least time between two changes, and the most it grows to while they do not last.
const APART: Duration = Duration::from_secs(60);
const APART_MAX: Duration = Duration::from_secs(320);
/// The delay is gone by this long after a change: held again between then and `TOO_SOON`, the
/// change was wrong or did not last.
const DRAINED: Duration = Duration::from_secs(5);
const TOO_SOON: Duration = Duration::from_secs(120);
/// Sound kept to send again: more than a browser is likely to hold.
const KEPT: usize = 50;
/// Quieter than this, in -dBov, is a pause.
const QUIET: u8 = 60;

/// Frames of 20 ms are what is kept; their time in RTP ticks.
const TICKS_PER_MS: u32 = 48;

/// How late a talker's voice arrives, beside the quickest of the last one or two seconds, which is
/// the measure a browser's jitter buffer takes.
#[derive(Default)]
pub(crate) struct Lateness {
    /// The first packet: its arrival and timestamp.
    origin: Option<(Instant, u32)>,
    /// The quickest of this second and of the one before, in ms.
    quickest: [f64; 2],
    turned: Option<Instant>,
    /// The quickest of this half minute and of the one before, in ms.
    standing: [f64; 2],
    standing_turned: Option<Instant>,
    late_at: Option<Instant>,
    highest: Option<u64>,
    /// When a run of packets was last missing, and when one last followed another.
    run_at: Option<Instant>,
    recurred_at: Option<Instant>,
}

impl Lateness {
    pub fn arrived(&mut self, number: u64, timestamp: u32, now: Instant) {
        // One packet missing is chance; two or more together are a run.
        let run = self.highest.is_some_and(|highest| number > highest + 2);
        self.highest = self.highest.max(Some(number));
        if run {
            if let Some(since) = self.run_at.map(|at| now.duration_since(at)) {
                // Closer than this is the same trouble still going on.
                if since >= Duration::from_secs(1) && since < RECURS {
                    self.recurred_at = Some(now);
                }
            }
            self.run_at = Some(now);
            self.late_at = Some(now);
        }
        let (at, first) = *self.origin.get_or_insert((now, timestamp));
        let sent_ms = f64::from(timestamp.wrapping_sub(first) as i32) / f64::from(TICKS_PER_MS);
        let offset = now.duration_since(at).as_secs_f64() * 1000.0 - sent_ms;
        match self.turned {
            Some(turned) if now.duration_since(turned) < Duration::from_secs(1) => {
                self.quickest[0] = self.quickest[0].min(offset);
            }
            turned => {
                // After a silence of seconds the second before says nothing.
                let before = match turned {
                    Some(turned) if now.duration_since(turned) < Duration::from_secs(2) => {
                        self.quickest[0]
                    }
                    _ => offset,
                };
                self.quickest = [offset, before];
                self.turned = Some(now);
            }
        }
        match self.standing_turned {
            Some(turned) if now.duration_since(turned) < STANDING_TURN => {
                self.standing[0] = self.standing[0].min(offset);
            }
            turned => {
                let before = turned.map_or(offset, |_| self.standing[0]);
                self.standing = [offset, before];
                self.standing_turned = Some(now);
            }
        }
        if offset - self.quickest[0].min(self.quickest[1]) > LATE_MS
            || offset - self.standing[0].min(self.standing[1]) > STANDING_MS
        {
            self.late_at = Some(now);
        }
    }
}

impl Lateness {
    /// Nothing has been late or missing for long enough to take the buffer away.
    fn calm(&self, now: Instant) -> bool {
        let recurring = self
            .recurred_at
            .is_some_and(|at| now.duration_since(at) < RECURS);
        let wait = if recurring { CALM_BETWEEN_RUNS } else { CALM };
        self.late_at.is_none_or(|at| now.duration_since(at) >= wait)
    }
}

struct Kept {
    timestamp: u32,
    quiet: bool,
    data: Vec<u8>,
}

/// One voice on its way to one listener.
#[derive(Default)]
pub(crate) struct Rewind {
    /// What the listener last said it holds, in ms, and when.
    held: Option<(u32, Instant)>,
    kept: VecDeque<Kept>,
    queued_at: Option<Instant>,
    done_at: Option<Instant>,
    /// Zero for `APART`.
    apart: Duration,
    judged: bool,
}

impl Rewind {
    pub fn report(&mut self, ms: u32, now: Instant) {
        self.held = Some((ms, now));
        let Some(since) = self.done_at.map(|at| now.duration_since(at)) else {
            return;
        };
        if since > TOO_SOON {
            // It lasted; one that did not keeps its mark until the next change.
            if !self.judged {
                self.apart = Duration::ZERO;
            }
        } else if since > DRAINED && ms >= WORTH_MS && !self.judged {
            self.judged = true;
            self.apart = (self.apart.max(APART) * 2).min(APART_MAX);
        }
    }

    /// The listener holds enough that a change may be coming, so what it is sent is worth keeping.
    pub fn watching(&self, now: Instant) -> bool {
        self.held
            .is_some_and(|(ms, at)| ms >= WORTH_MS && now.duration_since(at) < CALM)
    }

    /// The listener's link holds a queue or loses packets.
    pub fn queued(&mut self, now: Instant) {
        self.queued_at = Some(now);
    }

    /// A frame sent: its timestamp as the listener got it, and how loud it was in -dBov.
    pub fn sent(&mut self, timestamp: u32, level: Option<u8>, data: &[u8], now: Instant) {
        if !self.watching(now) {
            self.kept.clear();
            return;
        }
        if self.kept.len() == KEPT {
            self.kept.pop_front();
        }
        self.kept.push_back(Kept {
            timestamp,
            quiet: level.is_some_and(|level| level >= QUIET),
            data: data.to_vec(),
        });
    }

    /// If now is the time for a change, before the frame of `timestamp` goes: the frames to send
    /// again after the comfort noise, oldest first. None of them if what is held is all a pause.
    pub fn due(
        &mut self,
        timestamp: u32,
        talker: &Lateness,
        now: Instant,
    ) -> Option<Vec<(u32, Vec<u8>)>> {
        let (held, at) = self.held?;
        let calm = |since: Option<Instant>| since.is_none_or(|at| now.duration_since(at) >= CALM);
        if held < WORTH_MS
            || now.duration_since(at) >= FRESH
            || !talker.calm(now)
            || !calm(self.queued_at)
            || self
                .done_at
                .is_some_and(|at| now.duration_since(at) < self.apart.max(APART))
        {
            return None;
        }
        // A little less than is held: playing something twice is heard sooner than a gap this short.
        let reach = (held - 20) * TICKS_PER_MS;
        let behind = |kept: &Kept| timestamp.wrapping_sub(kept.timestamp);
        // Not until all of it is here to send.
        if behind(self.kept.front()?) < reach {
            return None;
        }
        let again: Vec<&Kept> = self.kept.iter().filter(|k| behind(k) <= reach).collect();
        let again = match again.iter().all(|k| k.quiet) {
            true => Vec::new(),
            false => again
                .iter()
                .map(|k| (k.timestamp, k.data.clone()))
                .collect(),
        };
        self.done_at = Some(now);
        self.judged = false;
        self.held = None;
        self.kept.clear();
        Some(again)
    }
}

/// Name comfort noise in every audio section that has Opus.
pub(crate) fn add_cn(sdp: &str) -> String {
    let mut lines: Vec<String> = sdp.lines().map(str::to_string).collect();
    let mut start = 0;
    while start < lines.len() {
        let mut end = (start + 1..lines.len())
            .find(|&i| lines[i].starts_with("m="))
            .unwrap_or(lines.len());
        let number = CN_PT.to_string();
        if lines[start].starts_with("m=audio")
            && lines[start..end].iter().any(|l| l.contains(" opus/"))
            && !lines[start].split(' ').skip(3).any(|field| field == number)
        {
            lines[start] = format!("{} {number}", lines[start]);
            lines.insert(end, format!("a=rtpmap:{number} CN/8000"));
            end += 1;
        }
        start = end;
    }
    lines.iter().map(|line| format!("{line}\r\n")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELD_MS: u32 = 400;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    /// Frames of 20 ms from `from` to `to` ms, with the listener reporting each second.
    fn speak(rewind: &mut Rewind, start: Instant, from: u64, to: u64, level: u8) {
        for ms in (from..to).step_by(20) {
            if ms % 1000 == 0 {
                rewind.report(HELD_MS, at(start, ms));
            }
            rewind.sent(ms as u32 * TICKS_PER_MS, Some(level), &[1], at(start, ms));
        }
    }

    fn due(rewind: &mut Rewind, talker: &Lateness, start: Instant, ms: u64) -> Option<usize> {
        rewind
            .due(ms as u32 * TICKS_PER_MS, talker, at(start, ms))
            .map(|again| again.len())
    }

    #[test]
    fn a_held_voice_is_sent_again_once_the_link_is_calm() {
        let (start, talker) = (Instant::now(), Lateness::default());
        let mut rewind = Rewind::default();
        rewind.queued(at(start, 0));
        speak(&mut rewind, start, 0, 2000, 20);
        assert_eq!(
            due(&mut rewind, &talker, start, 2000),
            None,
            "queued lately"
        );
        speak(&mut rewind, start, 2000, 4000, 20);
        // All that is held but one frame's worth.
        assert_eq!(due(&mut rewind, &talker, start, 4000), Some(19));
        speak(&mut rewind, start, 4000, 8000, 20);
        assert_eq!(due(&mut rewind, &talker, start, 8000), None, "too soon");
    }

    #[test]
    fn a_change_that_did_not_last_makes_the_next_wait_longer() {
        let (start, talker) = (Instant::now(), Lateness::default());
        let mut rewind = Rewind::default();
        speak(&mut rewind, start, 0, 2000, 20);
        assert!(due(&mut rewind, &talker, start, 2000).is_some());
        // Held again seven seconds later: the next one waits two minutes.
        speak(&mut rewind, start, 9000, 121_000, 20);
        assert_eq!(due(&mut rewind, &talker, start, 121_000), None);
        speak(&mut rewind, start, 121_000, 123_000, 20);
        assert!(due(&mut rewind, &talker, start, 123_000).is_some());
    }

    #[test]
    fn a_pause_is_not_sent_again() {
        let (start, talker) = (Instant::now(), Lateness::default());
        let mut rewind = Rewind::default();
        speak(&mut rewind, start, 0, 2000, 127);
        assert_eq!(due(&mut rewind, &talker, start, 2000), Some(0));
    }

    #[test]
    fn a_late_talker_is_waited_for() {
        let start = Instant::now();
        let mut talker = Lateness::default();
        for i in 0..200u64 {
            // Every fiftieth packet comes 100 ms late.
            let late = if i % 50 == 49 { 100 } else { 0 };
            talker.arrived(i, i as u32 * 960, at(start, i * 20 + late));
        }
        let mut rewind = Rewind::default();
        speak(&mut rewind, start, 2000, 4000, 20);
        assert_eq!(due(&mut rewind, &talker, start, 4000), None);
        speak(&mut rewind, start, 4000, 8000, 20);
        assert!(due(&mut rewind, &talker, start, 8000).is_some());
    }

    #[test]
    fn a_queue_that_stands_still_is_waited_for() {
        let start = Instant::now();
        let mut talker = Lateness::default();
        // 400 ms late from 2 s to 8 s, every packet alike.
        for i in 0..600u64 {
            let late = if (100..400).contains(&i) { 400 } else { 0 };
            talker.arrived(i, i as u32 * 960, at(start, i * 20 + late));
            if i == 390 {
                let mut rewind = Rewind::default();
                speak(&mut rewind, start, 4000, 8000, 20);
                assert_eq!(due(&mut rewind, &talker, start, 8000), None);
            }
        }
        let mut rewind = Rewind::default();
        speak(&mut rewind, start, 8000, 12_000, 20);
        assert!(due(&mut rewind, &talker, start, 12_000).is_some());
    }

    #[test]
    fn runs_of_loss_that_recur_are_waited_out_longer() {
        let start = Instant::now();
        let mut talker = Lateness::default();
        // A run of ten packets lost at 2 s and another at 6 s.
        for i in (0..800u64).filter(|i| !(100..110).contains(i) && !(300..310).contains(i)) {
            talker.arrived(i, i as u32 * 960, at(start, i * 20));
        }
        let mut rewind = Rewind::default();
        speak(&mut rewind, start, 8000, 12_000, 20);
        assert_eq!(due(&mut rewind, &talker, start, 12_000), None);
        speak(&mut rewind, start, 12_000, 17_000, 20);
        assert!(due(&mut rewind, &talker, start, 17_000).is_some());
    }

    #[test]
    fn a_report_is_read_line_by_line_and_nonsense_left_out() {
        let report = "a=x-omnirtc-held:a 400\r\n\
            a=x-omnirtc-held:b soon\r\n\
            a=x-omnirtc-held: 300\r\n\
            a=x-omnirtc-held:c\r\n\
            a=x-omnirtc-held:d -5\r\n\
            a=x-omnirtc-held:e 99999999999\r\n\
            v=0\r\n\
            a=x-omnirtc-held:f 4294967295\r\n";
        assert_eq!(
            held(report).collect::<Vec<_>>(),
            [("a", 400), ("f", HELD_MOST)]
        );
        // Even the most that is believed is out of reach of what is kept.
        let (start, talker) = (Instant::now(), Lateness::default());
        let mut rewind = Rewind::default();
        rewind.report(HELD_MOST, start);
        for i in 0..100u64 {
            rewind.sent(i as u32 * 960, Some(20), &[0], at(start, i * 20));
        }
        assert_eq!(rewind.due(100 * 960, &talker, at(start, 2000)), None);
    }

    #[test]
    fn comfort_noise_is_named_beside_opus_only() {
        let sdp = "v=0\r\nm=audio 9 X 111\r\na=rtpmap:111 opus/48000/2\r\nm=video 9 X 96\r\na=rtpmap:96 VP8/90000\r\n";
        assert_eq!(
            add_cn(sdp),
            "v=0\r\nm=audio 9 X 111 13\r\na=rtpmap:111 opus/48000/2\r\na=rtpmap:13 CN/8000\r\nm=video 9 X 96\r\na=rtpmap:96 VP8/90000\r\n"
        );
    }
}
