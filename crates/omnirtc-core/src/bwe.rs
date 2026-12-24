//! How much one receiver's downlink can carry, from per-packet feedback.
//!
//! A full link shows as delay: packets wait in the queue at the bottleneck. Radio loss does
//! not. So delay lowers the estimate and loss on its own does not: a phone losing 20% on a
//! fast link must keep its video, protected, not have it starved.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const HISTORY: usize = 4_096;
const START_BPS: f64 = 800_000.0;
const MIN_BPS: f64 = 80_000.0;
const MAX_BPS: f64 = 8_000_000.0;
/// Standing queue that means we send more than the link carries.
const QUEUE_HIGH_MS: f64 = 60.0;
const QUEUE_LOW_MS: f64 = 30.0;
/// The lowest one-way delay seen in this long is the delay of an empty queue.
const BASE_WINDOW: Duration = Duration::from_secs(10);
const RATE_WINDOW_US: i64 = 600_000;
/// A queue is standing only if nothing in this long got through without waiting. Jitter delays
/// single reports by far more than that.
const QUEUE_WINDOW: Duration = Duration::from_millis(400);
/// A link is taken to reorder for this long after it last did.
const REORDERED_FOR: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
struct Sent {
    seq: u16,
    bytes: usize,
    at_us: i64,
    /// Already reported missing; it may still turn out to be only late.
    missing: bool,
}

pub struct BandwidthController {
    epoch: Instant,
    sent: Vec<Option<Sent>>,
    estimate: f64,
    /// (arrival on the receiver's clock, bytes) of recently delivered packets.
    delivered: VecDeque<(i64, usize)>,
    /// (when, sequence, lost) per reported packet.
    reports: VecDeque<(Instant, u16, bool)>,
    /// The shortest delay of each recent feedback report.
    recent: VecDeque<(Instant, f64)>,
    base: [f64; 2],
    base_turned: Instant,
    queue_ms: f64,
    last_cut: Option<Instant>,
    last_update: Option<Instant>,
    /// What the link delivered when it was last overfilled.
    ceiling: Option<f64>,
    /// When the link last delivered a packet ahead of one sent before it.
    reordered: Option<Instant>,
}

impl BandwidthController {
    pub fn new(now: Instant) -> Self {
        BandwidthController {
            epoch: now,
            sent: vec![None; HISTORY],
            estimate: START_BPS,
            delivered: VecDeque::new(),
            reports: VecDeque::new(),
            recent: VecDeque::new(),
            base: [f64::MAX; 2],
            base_turned: now,
            queue_ms: 0.0,
            last_cut: None,
            last_update: None,
            ceiling: None,
            reordered: None,
        }
    }

    fn micros(&self, at: Instant) -> i64 {
        at.saturating_duration_since(self.epoch).as_micros() as i64
    }

    /// The packets now take another route: its delay is new, the rate is kept as the best guess.
    pub fn path_changed(&mut self) {
        self.base = [f64::MAX; 2];
        self.queue_ms = 0.0;
        self.delivered.clear();
        self.reports.clear();
        self.recent.clear();
        self.sent.fill(None);
        self.ceiling = None;
        self.reordered = None;
    }

    pub fn on_sent(&mut self, seq: u16, bytes: usize, now: Instant) {
        let at_us = self.micros(now);
        self.sent[usize::from(seq) % HISTORY] = Some(Sent {
            seq,
            bytes,
            at_us,
            missing: false,
        });
    }

    /// `results` are `(sequence, arrival in µs on the receiver's clock, or lost)`.
    pub fn on_feedback(
        &mut self,
        results: impl IntoIterator<Item = (u16, Option<i64>)>,
        now: Instant,
    ) {
        if now.duration_since(self.base_turned) > BASE_WINDOW / 2 {
            self.base = [self.base[1], f64::MAX];
            self.base_turned = now;
        }
        // The fastest packet of a report waited behind the standing queue only, not behind
        // jitter, so it is the one that tells whether a queue is standing.
        let mut fastest = f64::MAX;
        let mut latest = i64::MIN;
        for (seq, arrival) in results {
            let slot = &mut self.sent[usize::from(seq) % HISTORY];
            let Some(sent) = slot.filter(|s| s.seq == seq) else {
                continue;
            };
            let Some(arrival) = arrival else {
                if !sent.missing {
                    *slot = Some(Sent {
                        missing: true,
                        ..sent
                    });
                    self.reports.push_back((now, seq, true));
                }
                continue;
            };
            *slot = None;
            // Behind one sent after it, or reported missing before it turned up.
            if arrival < latest || sent.missing {
                self.reordered = Some(now);
            }
            latest = latest.max(arrival);
            // Reordered packets are first reported missing and later as arrived: not lost.
            match self
                .reports
                .iter_mut()
                .rfind(|r| sent.missing && r.1 == seq)
            {
                Some(report) => report.2 = false,
                None => self.reports.push_back((now, seq, false)),
            }
            let delay = (arrival - sent.at_us) as f64 / 1_000.0;
            self.base[1] = self.base[1].min(delay);
            fastest = fastest.min(delay);
            self.delivered.push_back((arrival, sent.bytes));
        }
        while self
            .reports
            .front()
            .is_some_and(|(at, _, _)| now.duration_since(*at) > Duration::from_secs(3))
        {
            self.reports.pop_front();
        }
        if let Some(&(latest, _)) = self.delivered.back() {
            while self
                .delivered
                .front()
                .is_some_and(|(at, _)| latest - at > RATE_WINDOW_US)
            {
                self.delivered.pop_front();
            }
        }
        if fastest < f64::MAX {
            self.recent.push_back((now, fastest));
            // The newest report from before the window stays, so that the window is always whole:
            // after a silence one late burst is not yet a queue that stands.
            while self
                .recent
                .get(1)
                .is_some_and(|(at, _)| now.duration_since(*at) > QUEUE_WINDOW)
            {
                self.recent.pop_front();
            }
            let standing = self.recent.iter().map(|(_, d)| *d).fold(f64::MAX, f64::min);
            let queued = (standing - self.base[0].min(self.base[1])).max(0.0);
            self.queue_ms = if queued > self.queue_ms {
                0.4 * self.queue_ms + 0.6 * queued
            } else {
                queued
            };
        }
        self.update(now);
    }

    fn update(&mut self, now: Instant) {
        let elapsed = self
            .last_update
            .map_or(0.1, |then| now.duration_since(then).as_secs_f64().min(0.5));
        self.last_update = Some(now);
        let delivered = self.delivered_bps();
        let since_cut = self.last_cut.map(|at| now.duration_since(at));
        let loss = self.loss();
        let full = self.queue_ms > QUEUE_HIGH_MS || (self.queue_ms > QUEUE_LOW_MS && loss > 0.1);
        if full {
            // One cut per queue: give it time to drain before judging again.
            if since_cut.is_none_or(|since| since > Duration::from_millis(700))
                && let Some(delivered) = delivered
            {
                self.ceiling = Some(delivered);
                // At most halve at a time: while little is being sent, what arrives says little
                // about what the link could carry. A really small link is cut again shortly.
                self.estimate = (delivered * 0.85)
                    .clamp(self.estimate * 0.5, self.estimate * 0.9)
                    .max(MIN_BPS);
                self.last_cut = Some(now);
            }
            return;
        }
        if self.queue_ms > QUEUE_LOW_MS
            || since_cut.is_some_and(|since| since < Duration::from_secs(1))
        {
            return;
        }
        let per_second: f64 = match self.ceiling {
            None => 1.8,
            // Creep near the rate that overfilled the link last time. Well past it without a
            // queue, the link has evidently changed.
            Some(ceiling) if (ceiling * 0.85..ceiling * 1.3).contains(&self.estimate) => 1.04,
            Some(_) => 1.2,
        };
        // Do not believe in more than was ever tried: allow headroom over what arrives.
        let cap = delivered.map_or(self.estimate, |d| (d * 2.0 + 500_000.0).max(self.estimate));
        self.estimate = (self.estimate * per_second.powf(elapsed))
            .min(cap)
            .min(MAX_BPS);
    }

    pub fn delivered_bps(&self) -> Option<f64> {
        let (first, _) = *self.delivered.front()?;
        let (last, _) = *self.delivered.back()?;
        if self.delivered.len() < 8 {
            return None;
        }
        let bytes: usize = self.delivered.iter().map(|(_, bytes)| bytes).sum();
        Some(bytes as f64 * 8e6 / (last - first).max(200_000) as f64)
    }

    pub fn queue_ms(&self) -> f64 {
        self.queue_ms
    }

    pub fn estimate_bps(&self) -> u64 {
        self.estimate as u64
    }

    pub fn loss(&self) -> f32 {
        if self.reports.len() < 10 {
            return 0.0;
        }
        self.reports.iter().filter(|(_, _, lost)| *lost).count() as f32 / self.reports.len() as f32
    }

    /// Longest run of packets lost in a row lately.
    pub fn longest_burst(&self) -> usize {
        let (mut run, mut longest) = (0, 0);
        for (_, _, lost) in &self.reports {
            run = if *lost { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        longest
    }

    /// Packets have lately arrived out of order: a gap may only be a late one.
    pub fn reorders(&self, now: Instant) -> bool {
        self.reordered
            .is_some_and(|at| now.duration_since(at) < REORDERED_FOR)
    }

    /// The loss, if the receiver is reporting on the packets it gets.
    pub fn measured_loss(&self) -> Option<f32> {
        (!self.reports.is_empty()).then(|| self.loss())
    }

    /// The link was found too small in the last few seconds.
    pub fn congested(&self, now: Instant) -> bool {
        self.last_cut
            .is_some_and(|at| now.duration_since(at) < Duration::from_secs(5))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnirtc_sim::{Link, LinkConfig};

    /// Send `offered(estimate)` through `link` for `seconds`, with feedback every 100 ms.
    /// Returns the estimates, one per second.
    fn run(
        bwe: &mut BandwidthController,
        start: Instant,
        from_s: u64,
        seconds: u64,
        link: &mut Link,
        offered: impl Fn(f64) -> f64,
    ) -> Vec<f64> {
        let mut seq = (from_s * 1_000) as u16;
        let mut waiting: Vec<(u64, u16, Option<i64>)> = Vec::new();
        let mut next_send = from_s * 1_000_000;
        let mut out = Vec::new();
        for ms in from_s * 1_000..(from_s + seconds) * 1_000 {
            let now_us = ms * 1_000;
            while next_send <= now_us {
                seq = seq.wrapping_add(1);
                bwe.on_sent(seq, 1_100, start + Duration::from_micros(next_send));
                let arrival = link.send(next_send, 1_100);
                waiting.push((next_send, seq, arrival.map(|a| a as i64 + 5_000_000)));
                next_send += (1_100.0 * 8e6 / offered(bwe.estimate_bps() as f64)) as u64;
            }
            if ms % 100 == 0 {
                // What has arrived (or should have) comes back after the return delay.
                let cut = now_us.saturating_sub(link.config.delay_us * 2 + 60_000);
                let (due, rest): (Vec<_>, Vec<_>) =
                    waiting.drain(..).partition(|(sent, ..)| *sent <= cut);
                waiting = rest;
                let results: Vec<_> = due
                    .iter()
                    .map(|(_, seq, arrival)| (*seq, *arrival))
                    .collect();
                bwe.on_feedback(results, start + Duration::from_micros(now_us));
            }
            if ms % 1_000 == 999 {
                out.push(bwe.estimate_bps() as f64);
            }
        }
        out
    }

    #[test]
    fn jitter_is_not_a_queue() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let mut link = Link::new(
            LinkConfig {
                jitter_us: 120_000,
                ..LinkConfig::default()
            },
            5,
        );
        let series = run(&mut bwe, start, 0, 30, &mut link, |_| 300_000.0);
        assert!(series[5..].iter().all(|e| *e >= 700_000.0), "{series:?}");
    }

    #[test]
    fn a_packet_reported_missing_and_then_arrived_is_not_lost() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        for seq in 0..20 {
            bwe.on_sent(seq, 1_000, start);
        }
        let late = |seq: u16| seq.is_multiple_of(4);
        bwe.on_feedback(
            (0..20).map(|s| (s, (!late(s)).then_some(i64::from(s) * 1_000))),
            start,
        );
        assert!(bwe.loss() > 0.2);
        bwe.on_feedback(
            (0..20).filter(|&s| late(s)).map(|s| (s, Some(30_000))),
            start,
        );
        assert_eq!(bwe.loss(), 0.0);
    }

    #[test]
    fn only_a_link_seen_to_reorder_counts_as_reordering() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        for seq in 0..6 {
            bwe.on_sent(seq, 1_000, start);
        }
        // Nothing is known of the loss of a receiver that has reported nothing.
        assert_eq!(bwe.measured_loss(), None);
        // In order, with one lost: not reordering.
        bwe.on_feedback([(0, Some(10)), (1, None), (2, Some(30))], start);
        assert!(!bwe.reorders(start));
        bwe.on_feedback([(3, Some(50)), (4, Some(40))], start);
        assert!(bwe.reorders(start));
        assert!(!bwe.reorders(start + REORDERED_FOR));
    }

    #[test]
    fn random_loss_does_not_collapse_the_estimate() {
        for loss in [0.05, 0.1, 0.2, 0.3] {
            let start = Instant::now();
            let mut bwe = BandwidthController::new(start);
            let mut link = Link::new(
                LinkConfig {
                    loss,
                    jitter_us: 20_000,
                    ..LinkConfig::default()
                },
                9,
            );
            let series = run(&mut bwe, start, 0, 20, &mut link, |estimate| {
                estimate.min(1_500_000.0) * 0.9
            });
            assert!(
                series[5..].iter().all(|e| *e > 1_000_000.0),
                "loss {loss}: {series:?}"
            );
            assert!(!bwe.congested(start + Duration::from_secs(20)));
            assert!((bwe.loss() - loss as f32).abs() < 0.08, "{}", bwe.loss());
        }
    }

    #[test]
    fn finds_a_slow_link_quickly_and_stays_near_it() {
        for bits in [300_000u64, 1_000_000, 3_000_000] {
            let rate = bits as f64;
            let start = Instant::now();
            let mut bwe = BandwidthController::new(start);
            let mut link = Link::new(
                LinkConfig {
                    rate_bps: Some(bits),
                    ..LinkConfig::default()
                },
                1,
            );
            let series = run(&mut bwe, start, 0, 40, &mut link, |estimate| {
                estimate * 0.95
            });
            let tail = &series[10..];
            let mean = tail.iter().sum::<f64>() / tail.len() as f64;
            assert!(
                mean > rate * 0.7 && mean < rate * 1.15,
                "rate {rate}: mean {mean}, {series:?}"
            );
            assert!(
                tail.iter().all(|e| *e < rate * 1.35),
                "rate {rate}: {series:?}"
            );
        }
    }

    #[test]
    fn packets_held_and_released_together_are_not_a_queue() {
        // A stalled radio or a busy computer: nothing for up to two seconds, then all of it at
        // once. The link carries as much as before.
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let at = |ms: i64| start + Duration::from_millis(ms as u64);
        // (held from, released at)
        let holds: Vec<(i64, i64)> = (0..6)
            .map(|i| (5_000 + i * 5_500, 6_900 + i * 5_500))
            .collect();
        let arrives = |ms: i64| {
            holds
                .iter()
                .find(|(from, to)| (*from..*to).contains(&ms))
                .map_or(ms, |(_, to)| *to)
        };
        let mut waiting = VecDeque::new();
        for ms in 0..38_000_i64 {
            if ms % 10 == 0 {
                let seq = (ms / 10) as u16;
                bwe.on_sent(seq, 700, at(ms));
                waiting.push_back((arrives(ms + 5), seq));
            }
            // Reports every 100 ms, none while nothing arrives.
            if ms % 100 == 50 {
                let mut results = Vec::new();
                while waiting.front().is_some_and(|(arrival, _)| *arrival <= ms) {
                    let (arrival, seq) = waiting.pop_front().unwrap();
                    results.push((seq, Some(arrival * 1_000)));
                }
                // Many packets take more than one report, moments apart.
                for part in results.chunks(60) {
                    let before = bwe.estimate_bps();
                    bwe.on_feedback(part.iter().copied(), at(ms));
                    assert!(bwe.estimate_bps() >= before, "cut at {ms} ms");
                }
            }
        }
    }

    #[test]
    fn one_late_report_while_sending_little_does_not_collapse_the_estimate() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let at = |ms: u64| start + Duration::from_millis(ms);
        for seq in 0..40u16 {
            bwe.on_sent(seq, 200, at(u64::from(seq) * 20));
            // The last few wait 200 ms somewhere.
            let late = if seq >= 30 { 200_000 } else { 0 };
            bwe.on_feedback(
                [(seq, Some(i64::from(seq) * 20_000 + 30_000 + late))],
                at(u64::from(seq) * 20 + 40),
            );
        }
        assert!(bwe.estimate_bps() >= 400_000, "{}", bwe.estimate_bps());
    }

    #[test]
    fn follows_a_link_that_shrinks_and_grows_again() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let config = LinkConfig {
            rate_bps: Some(3_000_000),
            loss: 0.02,
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 1);
        run(&mut bwe, start, 0, 15, &mut link, |e| e * 0.95);
        link.config.rate_bps = Some(600_000);
        let slow = run(&mut bwe, start, 15, 15, &mut link, |e| e * 0.95);
        assert!(slow[3..].iter().all(|e| *e < 800_000.0), "{slow:?}");
        link.config.rate_bps = Some(3_000_000);
        let fast = run(&mut bwe, start, 30, 25, &mut link, |e| e * 0.95);
        assert!(*fast.last().unwrap() > 1_500_000.0, "{fast:?}");
    }
}
