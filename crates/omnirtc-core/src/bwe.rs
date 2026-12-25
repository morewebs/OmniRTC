//! How much one receiver's downlink can carry, from per-packet feedback.
//!
//! A full link shows as delay: packets wait in the queue at the bottleneck. Radio loss does
//! not. So delay lowers the estimate and loss on its own does not: a phone losing 20% on a
//! fast link must keep its video, protected, not have it starved.
//!
//! A link that was bad and is good again is not crept back up: the room is proven with a short
//! burst of extra packets ([`BandwidthController::probe`]), and what it carried is taken at once.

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
/// A rate is measured over at least this many packets: a slow link needs longer than the window
/// to deliver them, and without a rate it would never be found too small.
const RATE_PACKETS: usize = 8;
const RATE_PATIENCE_US: i64 = 3_000_000;
/// A queue is standing only if nothing in this long got through without waiting. Jitter delays
/// single reports by far more than that.
const QUEUE_WINDOW: Duration = Duration::from_millis(400);
/// A link is taken to reorder for this long after it last did.
const REORDERED_FOR: Duration = Duration::from_secs(10);

/// A queue of our own making builds up and then drains once we cut back. A delay that appears
/// all at once and then keeps its length this long, within this much, while no more is lost than
/// before, is the packets taking a longer route.
const ROUTE_AFTER: Duration = Duration::from_millis(1_500);
const ROUTE_STEADY_MS: f64 = 25.0;
/// An overfull queue drops what it cannot hold, on top of what the radio was losing already.
const ROUTE_LOSS: f32 = 0.05;

/// Loss or a queue within this long means there may be something to win back.
const BAD_FOR: Duration = Duration::from_secs(60);
/// The link has to have been free of loss and queue for this long before a burst is tried.
const CLEAN_FOR: Duration = Duration::from_millis(300);
/// Where the estimate already covers everything wanted, no burst is needed: this long without a
/// loss, over at least this many packets, is proof enough. At 15% loss that is luck once in a
/// hundred.
const PROVEN_AFTER: Duration = Duration::from_millis(700);
const PROVEN_PACKETS: usize = 30;
/// A burst lasts at least this long and holds at least this many packets.
const BURST_FOR: Duration = Duration::from_millis(30);
pub const PROBE_PACKET: usize = 1_100;
/// This many lost in a row do not happen by chance: at 30% loss, one time in four thousand.
const GAP_RUN: usize = 7;
/// Below this estimate the packets of a burst are small, so that its queue stays short.
const SMALL_BELOW: f64 = 600_000.0;
const SMALL_PACKET: usize = 200;
/// A burst is at least this many, enough to see whether they arrive as far apart as they left,
/// and at most this many.
const BURST_PACKETS: [usize; 2] = [5, 10];
/// After this many bursts in a row that showed nothing, the link is taken to be simply narrow.
const PATIENCE: u32 = 16;
/// How many times what is believed in one burst tries.
const PROBE_FACTOR: f64 = 2.5;
/// Without an answer for this long a burst has failed.
const ANSWER_WITHIN: Duration = Duration::from_millis(800);
/// After a burst that failed, or a proof that turned out wrong, the next one waits, twice as
/// long each time.
/// Never longer than the second value, and on a narrow link long enough that the bursts stay a
/// fourteenth of what it carries, up to the third. Past `PATIENCE`, four times as long.
const RETRY: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1_500),
    Duration::from_secs(5),
];
/// A queue this soon after a proof casts doubt on it, though only one within `WRONG_WITHIN` undoes
/// it.
const DOUBT_WITHIN: Duration = Duration::from_secs(10);
/// After a proof that turned out wrong nothing is tried for this long, twice as long for each
/// further one, up to the second value: a link that comes and goes is not believed. Forgotten
/// after the third value without one.
const DOUBTED: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(32),
    Duration::from_secs(60),
];
/// A cut this soon after a proof means the proof was wrong.
const WRONG_WITHIN: Duration = Duration::from_secs(3);

/// Extra packets on their way to show what the link carries.
struct Burst {
    /// What the link is to show it carries, media and burst together.
    rate: f64,
    /// Bytes of extra packets per second.
    extra: f64,
    packets: usize,
    /// It tries everything that is wanted.
    all: bool,
    /// Bytes of each.
    size: usize,
    started: Instant,
    ends: Instant,
    /// Bytes of extra packets handed out.
    handed: usize,
    /// Everything sent while it ran: what was sent, what was reported, what of that was lost.
    sent: usize,
    reported: usize,
    lost: usize,
    /// (first, last) of when sent and when arrived, and the bytes after the first arrival.
    span: Option<((i64, i64), (i64, i64))>,
    bytes: usize,
}

fn probe_packet(estimate: f64) -> usize {
    if estimate < SMALL_BELOW {
        SMALL_PACKET
    } else {
        PROBE_PACKET
    }
}

#[derive(Default)]
struct Proof {
    bad_at: Option<Instant>,
    lost_at: Option<Instant>,
    /// Packets reported since the last loss.
    since_lost: usize,
    burst: Option<Burst>,
    not_before: Option<Instant>,
    wait: Option<Duration>,
    /// Bursts in a row that showed nothing.
    failures: u32,
    /// When the link was last proven, and the estimate before that.
    proven: Option<(Instant, f64)>,
    /// How long the last wrong proof was doubted for, and when that was.
    doubted: Option<(Instant, Duration)>,
    /// Proven and not yet taken by the caller.
    news: bool,
}

impl Proof {
    /// A proof that the link then did not bear out.
    fn doubt(&mut self, now: Instant, estimate: f64) {
        let long = match self.doubted {
            Some((at, long)) if now.duration_since(at) < DOUBTED[2] => (long * 2).min(DOUBTED[1]),
            _ => DOUBTED[0],
        };
        self.doubted = Some((now, long));
        self.wrong(now, estimate);
        self.not_before = Some(now + long);
    }

    fn wrong(&mut self, now: Instant, estimate: f64) {
        let bytes = BURST_PACKETS[0] * probe_packet(estimate);
        let share = Duration::from_secs_f64(bytes as f64 * 8.0 / (estimate * 0.07));
        let mut longest = share.clamp(RETRY[1], RETRY[2]);
        self.failures += 1;
        if self.failures > PATIENCE {
            longest *= 4;
        }
        let wait = self.wait.map_or(RETRY[0], |w| (w * 2).min(longest));
        self.wait = Some(wait);
        self.not_before = Some(now + wait);
        self.burst = None;
        self.news = false;
    }
}

/// A delay that appeared all at once: how much it has varied, and the estimate and loss it found.
#[derive(Clone, Copy)]
struct Watched {
    since: Instant,
    low: f64,
    high: f64,
    before: f64,
    loss: f32,
}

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
    last_sent: Option<Instant>,
    /// (arrival on the receiver's clock, when sent, bytes) of recently delivered packets.
    delivered: VecDeque<(i64, i64, usize)>,
    /// (when, sequence, lost) per reported packet.
    reports: VecDeque<(Instant, u16, bool)>,
    /// Loss rate and longest loss run over `reports`. Asked for every voice frame forwarded, so
    /// they are worked out once when the reports change.
    loss: f32,
    burst: usize,
    /// Packets lost to gaps in the link rather than one by one.
    gapped: usize,
    /// The shortest delay of each recent feedback report.
    recent: VecDeque<(Instant, f64)>,
    base: [f64; 2],
    base_turned: Instant,
    queue_ms: f64,
    /// The latest reading of the queue, before smoothing.
    latest_queue_ms: f64,
    watched: Option<Watched>,
    last_cut: Option<Instant>,
    last_update: Option<Instant>,
    /// What the link delivered when it was last overfilled.
    ceiling: Option<f64>,
    /// When the link last delivered a packet ahead of one sent before it.
    reordered: Option<Instant>,
    proof: Proof,
    /// Reports looked at, so that a test can bound the work per packet.
    #[cfg(test)]
    visited: std::sync::atomic::AtomicU64,
}

impl BandwidthController {
    pub fn new(now: Instant) -> Self {
        BandwidthController {
            epoch: now,
            sent: vec![None; HISTORY],
            last_sent: None,
            estimate: START_BPS,
            delivered: VecDeque::new(),
            reports: VecDeque::new(),
            loss: 0.0,
            burst: 0,
            gapped: 0,
            recent: VecDeque::new(),
            base: [f64::MAX; 2],
            base_turned: now,
            queue_ms: 0.0,
            latest_queue_ms: 0.0,
            watched: None,
            last_cut: None,
            last_update: None,
            ceiling: None,
            reordered: None,
            proof: Proof::default(),
            #[cfg(test)]
            visited: Default::default(),
        }
    }

    fn visit(&self) {
        #[cfg(test)]
        self.visited
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn micros(&self, at: Instant) -> i64 {
        at.saturating_duration_since(self.epoch).as_micros() as i64
    }

    /// The packets now take another route: its delay is new, the rate is kept as the best guess.
    pub fn path_changed(&mut self) {
        self.base = [f64::MAX; 2];
        self.queue_ms = 0.0;
        self.latest_queue_ms = 0.0;
        self.watched = None;
        self.delivered.clear();
        self.reports.clear();
        self.summarize();
        self.recent.clear();
        self.sent.fill(None);
        self.ceiling = None;
        self.reordered = None;
        self.proof = Proof::default();
    }

    pub fn on_sent(&mut self, seq: u16, bytes: usize, now: Instant) {
        self.last_sent = Some(now);
        let at_us = self.micros(now);
        if let Some(burst) = &mut self.proof.burst
            && now <= burst.ends
        {
            burst.sent += 1;
        }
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
            let in_burst = self.proof.burst.as_ref().is_some_and(|b| {
                (self.micros(b.started)..=self.micros(b.ends)).contains(&sent.at_us)
            });
            let Some(arrival) = arrival else {
                if !sent.missing {
                    (self.proof.lost_at, self.proof.since_lost) = (Some(now), 0);
                    if in_burst && let Some(burst) = &mut self.proof.burst {
                        (burst.reported, burst.lost) = (burst.reported + 1, burst.lost + 1);
                    }
                    let missing = Some(Sent {
                        missing: true,
                        ..sent
                    });
                    self.sent[usize::from(seq) % HISTORY] = missing;
                    self.reports.push_back((now, seq, true));
                }
                continue;
            };
            self.sent[usize::from(seq) % HISTORY] = None;
            self.proof.since_lost += 1;
            if in_burst && let Some(burst) = &mut self.proof.burst {
                burst.reported += 1;
                let here = (sent.at_us, arrival);
                let (first, last) = burst.span.get_or_insert((here, here));
                if arrival > first.1 {
                    burst.bytes += sent.bytes;
                }
                (first.0, first.1) = (first.0.min(here.0), first.1.min(here.1));
                (last.0, last.1) = (last.0.max(here.0), last.1.max(here.1));
            }
            // Behind one sent after it, or reported missing before it turned up.
            if arrival < latest || sent.missing {
                self.reordered = Some(now);
            }
            latest = latest.max(arrival);
            // Reordered packets are first reported missing and later as arrived: not lost.
            let earlier = sent.missing.then(|| {
                self.reports.iter_mut().rfind(|r| {
                    #[cfg(test)]
                    self.visited
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    r.1 == seq
                })
            });
            match earlier.flatten() {
                Some(report) => report.2 = false,
                None => self.reports.push_back((now, seq, false)),
            }
            let delay = (arrival - sent.at_us) as f64 / 1_000.0;
            self.base[1] = self.base[1].min(delay);
            fastest = fastest.min(delay);
            self.delivered.push_back((arrival, sent.at_us, sent.bytes));
        }
        while self
            .reports
            .front()
            .is_some_and(|(at, _, _)| now.duration_since(*at) > Duration::from_secs(3))
        {
            self.reports.pop_front();
        }
        if let Some(&(latest, ..)) = self.delivered.back() {
            while self.delivered.front().is_some_and(|(at, ..)| {
                let age = latest - at;
                age > RATE_PATIENCE_US
                    || (age > RATE_WINDOW_US && self.delivered.len() > RATE_PACKETS)
            }) {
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
            if queued <= QUEUE_LOW_MS {
                self.watched = None;
            } else if queued > QUEUE_HIGH_MS
                && queued - self.latest_queue_ms > QUEUE_LOW_MS
                // In one reading, though not always from an empty queue: jitter alone reads as
                // one now and then. Soon after a cut it is rather the same queue filling again.
                && self
                    .last_cut
                    .is_none_or(|at| now.duration_since(at) > Duration::from_secs(3))
            {
                self.watched = Some(Watched {
                    since: now,
                    low: queued,
                    high: queued,
                    before: self.estimate,
                    // A delay is only noticed a window late, so what it cost itself by then
                    // is not part of what was lost before it.
                    loss: self.loss_until(now - 2 * QUEUE_WINDOW),
                });
            }
            self.latest_queue_ms = queued;
        }
        self.summarize();
        self.judge(fastest, now);
        self.update(now);
    }

    fn summarize(&mut self) {
        let (mut lost, mut run, mut longest) = (0, 0, 0);
        for (_, _, missing) in &self.reports {
            self.visit();
            run = if *missing { run + 1 } else { 0 };
            lost += usize::from(*missing);
            longest = longest.max(run);
        }
        self.burst = longest;
        // The longest run, and every other too long to be chance: an outage that let a packet
        // through is two such runs, not scattered loss.
        let (mut run, mut long) = (0, 0);
        for missing in self.reports.iter().map(|r| r.2).chain([false]) {
            if missing {
                run += 1;
                continue;
            }
            if run >= GAP_RUN {
                long += run;
            }
            run = 0;
        }
        self.gapped = if longest < GAP_RUN { longest } else { long };
        self.loss = if self.reports.len() < 10 {
            0.0
        } else {
            lost as f32 / self.reports.len() as f32
        };
    }

    fn update(&mut self, now: Instant) {
        let elapsed = self
            .last_update
            .map_or(0.1, |then| now.duration_since(then).as_secs_f64().min(0.5));
        self.last_update = Some(now);
        if self.route_grew(now) {
            return;
        }
        let rates = self.rates();
        let since_cut = self.last_cut.map(|at| now.duration_since(at));
        let loss = self.loss();
        let full = self.queue_ms > QUEUE_HIGH_MS || (self.queue_ms > QUEUE_LOW_MS && loss > 0.1);
        if full || loss > 0.1 {
            self.proof.bad_at = Some(now);
        }
        if full {
            // A queue right after a proof: back to where it was before, at once.
            if let Some((at, before)) = self.proof.proven
                && now.duration_since(at) < DOUBT_WITHIN
            {
                if now.duration_since(at) < WRONG_WITHIN {
                    self.estimate = self.estimate.min(before);
                }
                self.proof.proven = None;
                self.proof.doubt(now, self.estimate);
            }
            // One cut per queue: give it time to drain before judging again.
            if since_cut.is_none_or(|since| since > Duration::from_millis(700))
                && let Some((delivered, _)) = rates
            {
                self.ceiling = Some(delivered);
                // At most halve at a time: while little is being sent, what arrives says little
                // about what the link could carry. A really small link is cut again shortly.
                // Never deeper at once: a dip of a second looks the same as a lasting shrink,
                // and a deep cut after a dip takes the video away long after the link is back.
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
            // Go gently near the rate that overfilled the link last time. Well past it without a
            // queue, the link has evidently changed.
            Some(ceiling) if (ceiling * 0.85..ceiling * 1.3).contains(&self.estimate) => 1.04,
            // Far past it, with the link really carrying that much, the old rate says nothing.
            Some(ceiling)
                if self.estimate > ceiling * 1.5
                    && rates.is_some_and(|(_, offered)| offered > self.estimate * 0.8) =>
            {
                1.8
            }
            Some(_) => 1.2,
        };
        // Do not believe in more than was ever tried: allow headroom over what arrives. Packets
        // held back and released together arrive much faster than they were sent, which says
        // nothing about the link: then what was offered is what was tried.
        let cap = rates.map_or(self.estimate, |(delivered, offered)| {
            let tried = if delivered > offered * 1.5 {
                offered
            } else {
                delivered
            };
            (tried * 2.0 + 500_000.0).max(self.estimate)
        });
        self.estimate = (self.estimate * per_second.powf(elapsed))
            .min(cap)
            .min(MAX_BPS);
    }

    /// Take a delay that no cut shortens as the new base, and undo the cuts it caused.
    fn route_grew(&mut self, now: Instant) -> bool {
        let (queue, loss) = (self.latest_queue_ms, self.loss());
        let Some(watched) = &mut self.watched else {
            return false;
        };
        watched.low = watched.low.min(queue);
        watched.high = watched.high.max(queue);
        // It grew further or began to drain: a queue after all.
        if watched.high - watched.low > ROUTE_STEADY_MS {
            self.watched = None;
            return false;
        }
        if now.duration_since(watched.since) < ROUTE_AFTER || loss > watched.loss + ROUTE_LOSS {
            return false;
        }
        self.estimate = self.estimate.max(watched.before);
        self.base = [self.base[0].min(self.base[1]) + queue; 2];
        (self.queue_ms, self.latest_queue_ms) = (0.0, 0.0);
        self.watched = None;
        self.ceiling = None;
        self.last_cut = None;
        true
    }

    /// Called often by whoever sends. `want` is what the link would have to carry for everything
    /// to be sent at its best, `held` whether something is held back for what the link did
    /// before. Returns how many bytes of extra packets to send now: none unless the link was
    /// lately bad, is clean again and there is something to win.
    pub fn probe(&mut self, want: u64, held: bool, now: Instant) -> usize {
        let answered = self
            .last_update
            .is_some_and(|at| now.duration_since(at) < CLEAN_FOR);
        if let Some(burst) = &mut self.proof.burst {
            if now.duration_since(burst.started) > ANSWER_WITHIN {
                self.failed(now);
                return 0;
            }
            // Evenly, the first at once and none after the end.
            let until = now.duration_since(burst.started).as_secs_f64();
            let due = ((burst.extra * until) as usize / burst.size + 1).min(burst.packets);
            let packets = due.saturating_sub(burst.handed / burst.size);
            burst.handed += packets * burst.size;
            return packets * burst.size;
        }
        // With nothing on its way there is no answer to wait for and no queue left, however the
        // last one read: only extra packets can then tell what the link carries.
        let quiet = self
            .last_sent
            .is_none_or(|at| now.duration_since(at) >= CLEAN_FOR);
        let proof = &self.proof;
        let short = want as f64 > self.estimate * 1.1;
        let lately = |at: Option<Instant>, span| at.is_some_and(|at| now.duration_since(at) < span);
        if !(short || held)
            || !(answered || quiet)
            || !lately(proof.bad_at, BAD_FOR)
            || lately(proof.lost_at, CLEAN_FOR)
            || proof.not_before.is_some_and(|at| now < at)
            || (!quiet && (self.latest_queue_ms > QUEUE_LOW_MS || self.queue_ms > QUEUE_LOW_MS))
        {
            return 0;
        }
        if !short {
            if !lately(proof.lost_at, PROVEN_AFTER) && proof.since_lost >= PROVEN_PACKETS {
                self.proven(self.estimate, now);
            }
            return 0;
        }
        // A link which did not get better takes this with a short queue, gone again as soon as
        // it is seen.
        let rate = (self.estimate * PROBE_FACTOR).min(want as f64);
        let offered = self.rates().map_or(0.0, |(_, offered)| offered);
        let extra = (rate - offered).max(rate * 0.3) / 8.0;
        let size = probe_packet(self.estimate);
        let packets = ((extra * BURST_FOR.as_secs_f64()) as usize / size)
            .clamp(BURST_PACKETS[0], BURST_PACKETS[1]);
        let span = Duration::from_secs_f64((packets * size) as f64 / extra);
        self.proof.burst = Some(Burst {
            rate,
            extra,
            packets,
            all: rate >= want as f64,
            size,
            started: now,
            ends: now + span,
            handed: 0,
            sent: 0,
            reported: 0,
            lost: 0,
            span: None,
            bytes: 0,
        });
        0
    }

    /// A burst showed nothing. Straight after one that did, the link has just been measured:
    /// climb on from there gently, as near the rate that last filled it.
    fn failed(&mut self, now: Instant) {
        if self
            .proof
            .proven
            .is_some_and(|(at, _)| now.duration_since(at) < WRONG_WITHIN)
        {
            self.ceiling = Some(self.estimate);
        }
        self.proof.wrong(now, self.estimate);
    }

    /// How large the packets are that `probe` asks for.
    pub fn probe_packet(&self) -> usize {
        self.proof
            .burst
            .as_ref()
            .map_or(PROBE_PACKET, |burst| burst.size)
    }

    /// Whether the link has been proven good since the last call: what was remembered against
    /// it is to be forgotten.
    pub fn take_proof(&mut self) -> bool {
        std::mem::take(&mut self.proof.news)
    }

    /// What one report says of the burst on its way. `fastest` is its least delay.
    fn judge(&mut self, fastest: f64, now: Instant) {
        let base = self.base[0].min(self.base[1]);
        let Some(burst) = &self.proof.burst else {
            return;
        };
        // A queue while it runs: no need to wait for the rest.
        if (fastest < f64::MAX && fastest - base > QUEUE_HIGH_MS) || burst.lost > 2 {
            return self.failed(now);
        }
        if now < burst.ends || burst.reported < burst.sent {
            return;
        }
        let Some((first, last)) = burst.span else {
            return self.failed(now);
        };
        let (sent, arrived) = ((last.0 - first.0).max(1), (last.1 - first.1).max(1));
        // Held up on the way, they arrive further apart than they left.
        if burst.lost * 20 > burst.reported
            || burst.reported < BURST_PACKETS[0]
            || arrived as f64 > sent as f64 * 1.25 + 5_000.0
        {
            return self.failed(now);
        }
        // Believed: what was asked of it, or as much of that as really went through.
        let carried = burst.bytes as f64 * 8e6 / arrived.max(sent) as f64;
        let shown = burst.rate.min(carried * 1.1).min(MAX_BPS);
        // A link that is hardly better than believed is not worth another burst at once.
        if shown < (self.estimate * 1.3).min(burst.rate * 0.9) {
            return self.failed(now);
        }
        let all = burst.all && shown >= burst.rate * 0.9;
        (self.proof.burst, self.proof.wait) = (None, None);
        self.proof.failures = 0;
        self.proven(shown, now);
        self.proof.news = all;
    }

    fn proven(&mut self, shown: f64, now: Instant) {
        let before = self.estimate;
        self.estimate = self.estimate.max(shown);
        self.ceiling = None;
        self.last_cut = None;
        self.reports.clear();
        self.summarize();
        // The first of a chain of proofs is what a wrong one goes back to.
        let before = match self.proof.proven {
            Some((at, first)) if now.duration_since(at) < WRONG_WITHIN => first,
            _ => before,
        };
        self.proof.proven = Some((now, before));
        self.proof.news = true;
        self.proof.since_lost = 0;
    }

    pub fn delivered_bps(&self) -> Option<f64> {
        self.rates().map(|(delivered, _)| delivered)
    }

    /// What the link delivered lately, and what had been offered to it: the same packets over
    /// the time they took to arrive and to be sent.
    fn rates(&self) -> Option<(f64, f64)> {
        if self.delivered.len() < RATE_PACKETS {
            return None;
        }
        let (first, ..) = *self.delivered.front()?;
        let (last, ..) = *self.delivered.back()?;
        let sent = self.delivered.iter().map(|(_, sent, _)| *sent);
        let send_span = sent.clone().max()? - sent.min()?;
        let bytes: usize = self.delivered.iter().map(|(.., bytes)| bytes).sum();
        let bits = bytes as f64 * 8e6;
        let offered = bits / send_span.max(200_000) as f64;
        Some((bits / (last - first).max(200_000) as f64, offered))
    }

    pub fn queue_ms(&self) -> f64 {
        self.queue_ms
    }

    pub fn estimate_bps(&self) -> u64 {
        self.estimate as u64
    }

    pub fn loss(&self) -> f32 {
        self.loss
    }

    /// `None` while there is too little feedback to tell, as just after a change of path.
    pub fn measured_loss(&self) -> Option<f32> {
        (self.reports.len() >= 10).then_some(self.loss)
    }

    /// The share lost apart from gaps: the longest unbroken run and any other long one, which
    /// tell of the link going away more than of how often it loses a packet.
    pub fn scattered_loss(&self) -> f32 {
        self.measured_loss().map_or(0.0, |loss| {
            loss - self.gapped as f32 / self.reports.len() as f32
        })
    }

    /// The share lost among the recent reports made up to `then`.
    fn loss_until(&self, then: Instant) -> f32 {
        let reports = self.reports.iter().take_while(|(at, ..)| *at <= then);
        let (count, lost) = reports.fold((0, 0), |(n, l), r| (n + 1, l + usize::from(r.2)));
        if count < 10 {
            return 0.0;
        }
        lost as f32 / count as f32
    }

    /// Longest run of packets lost in a row lately.
    pub fn longest_burst(&self) -> usize {
        self.burst
    }

    /// Packets have lately arrived out of order: a gap may only be a late one.
    pub fn reorders(&self, now: Instant) -> bool {
        self.reordered
            .is_some_and(|at| now.duration_since(at) < REORDERED_FOR)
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
    fn work_per_packet_does_not_grow_with_the_history() {
        use std::sync::atomic::Ordering::Relaxed;
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        // Three seconds of a busy downlink: 200 packets a second, reported ten times a second,
        // the last report with a run of three lost.
        for batch in 0..30u16 {
            let now = start + Duration::from_millis(u64::from(batch) * 100);
            let seqs = batch * 20..(batch + 1) * 20;
            for seq in seqs.clone() {
                bwe.on_sent(seq, 1_000, now);
            }
            if batch < 29 {
                bwe.on_feedback(seqs.map(|seq| (seq, Some(i64::from(seq) * 5_000))), now);
            }
        }
        let now = start + Duration::from_millis(2_900);
        bwe.visited.store(0, Relaxed);
        let lost = |seq| (583..586).contains(&seq);
        bwe.on_feedback(
            (580..600).map(|seq| (seq, (!lost(seq)).then_some(i64::from(seq) * 5_000))),
            now,
        );
        let report = bwe.visited.load(Relaxed);
        println!("reports looked at for one feedback of 20 packets: {report}");
        assert!(report <= 2 * 600, "{report}");

        // A class of 30 asks this for every voice frame it forwards to this listener, so the
        // answer must not come from reading the history: it stays with the history taken away.
        let asked = (bwe.loss(), bwe.longest_burst());
        assert_eq!(asked, (3.0 / 600.0, 3));
        bwe.reports.clear();
        assert_eq!((bwe.loss(), bwe.longest_burst()), asked);
    }

    /// Like `run`, a millisecond at a time with the bursts asked for by someone who wants
    /// `want`: the estimate every 100 ms and the longest queue a packet met.
    fn probed(
        bwe: &mut BandwidthController,
        link: &mut Link,
        want: u64,
        seconds: u64,
        change: impl Fn(u64, &mut Link),
    ) -> (Vec<f64>, u64, usize) {
        let start = bwe.epoch;
        let mut seq = 0u16;
        let mut waiting: Vec<(u64, u16, Option<u64>)> = Vec::new();
        let (mut out, mut worst, mut extra) = (Vec::new(), 0, 0);
        let mut next_send = 0;
        for ms in 0..seconds * 1_000 {
            let now_us = ms * 1_000;
            let now = start + Duration::from_micros(now_us);
            change(ms, link);
            let bytes = bwe.probe(want, false, now);
            let size = bwe.probe_packet();
            extra += bytes;
            let mut due: Vec<usize> = vec![size; bytes / size];
            // The media: a small picture and no more than is believed in.
            if next_send <= now_us {
                due.push(1_100);
                let rate = bwe.estimate_bps().min(1_000_000) as f64 * 0.8;
                next_send = now_us + (1_100.0 * 8e6 / rate) as u64;
            }
            for size in due {
                seq = seq.wrapping_add(1);
                bwe.on_sent(seq, size, now);
                let arrival = link.send(now_us, size);
                // Past the start, where the first guess at the link fills it by itself.
                if let Some(at) = arrival
                    && now_us >= 10_000_000
                {
                    worst = worst.max(at - now_us - link.config.delay_us);
                }
                waiting.push((now_us, seq, arrival));
            }
            if ms % 50 == 0 {
                let back = link.config.delay_us;
                let results: Vec<_> = waiting
                    .iter()
                    .filter(|(sent, _, arrival)| arrival.unwrap_or(*sent + 100_000) + back <= now_us)
                    .map(|(_, seq, arrival)| (*seq, arrival.map(|a| a as i64 + 5_000_000)))
                    .collect();
                waiting.retain(|(sent, _, arrival)| arrival.unwrap_or(*sent + 100_000) + back > now_us);
                bwe.on_feedback(results, now);
            }
            if ms % 100 == 99 {
                out.push(bwe.estimate_bps() as f64);
            }
        }
        (out, worst, extra)
    }

    fn narrow(rate: u64) -> LinkConfig {
        LinkConfig {
            rate_bps: Some(rate),
            ..LinkConfig::default()
        }
    }

    #[test]
    fn a_healed_link_is_proven_and_taken_within_a_second() {
        for rate in [80_000, 300_000, 1_000_000] {
            let mut bwe = BandwidthController::new(Instant::now());
            let mut link = Link::new(narrow(rate), 3);
            let (series, ..) = probed(&mut bwe, &mut link, 2_000_000, 25, |ms, link| {
                if ms == 15_000 {
                    link.config = LinkConfig::default();
                }
            });
            // A tenth of a second a step. The narrower the link was, the rarer it is tried.
            let within = if rate < 150_000 { 55 } else { 25 };
            assert!(series[150 + within] >= 1_800_000.0, "{rate}: {:?}", &series[145..]);
        }
    }

    #[test]
    fn a_link_still_narrow_is_not_believed_in_and_the_bursts_grow_rare() {
        let mut bwe = BandwidthController::new(Instant::now());
        let mut link = Link::new(narrow(300_000), 3);
        let (series, worst, extra) = probed(&mut bwe, &mut link, 2_000_000, 60, |_, _| {});
        assert!(series[100..].iter().all(|e| *e < 500_000.0), "{series:?}");
        // The queue of a burst: a fraction of a second, over a link that queues 300 ms.
        assert!(worst <= 300_000, "{worst}");
        // Under a tenth of what the link carries in the minute.
        assert!(extra < 225_000, "{extra}");
    }

    #[test]
    fn a_link_that_comes_and_goes_is_believed_ever_more_rarely() {
        let mut bwe = BandwidthController::new(Instant::now());
        let mut link = Link::new(narrow(300_000), 3);
        // Two seconds narrow, three good, for a minute.
        let (series, ..) = probed(&mut bwe, &mut link, 2_000_000, 60, |ms, link| {
            if ms % 5_000 == 0 {
                link.config = narrow(300_000);
            } else if ms % 5_000 == 2_000 {
                link.config = LinkConfig::default();
            }
        });
        let jumps = |series: &[f64]| series.windows(2).filter(|w| w[1] > w[0] * 1.5).count();
        assert!(jumps(&series[300..]) <= 2, "{series:?}");
    }

    #[test]
    fn a_probe_is_sent_when_nothing_else_is_being_sent() {
        let mut bwe = BandwidthController::new(Instant::now());
        let mut link = Link::new(narrow(80_000), 3);
        probed(&mut bwe, &mut link, 80_000, 15, |_, _| {});
        // Everything paused: no packets, so no feedback either.
        let start = bwe.epoch + Duration::from_secs(40);
        let bytes: usize = (0..500)
            .map(|ms| bwe.probe(2_000_000, true, start + Duration::from_millis(ms)))
            .sum();
        assert!(bytes > 0);
    }

    #[test]
    fn a_link_that_was_never_bad_is_sent_nothing_extra() {
        let mut bwe = BandwidthController::new(Instant::now());
        let mut link = Link::new(LinkConfig::default(), 3);
        let (.., extra) = probed(&mut bwe, &mut link, 8_000_000, 30, |_, _| {});
        assert_eq!(extra, 0);
    }

    #[test]
    fn an_outage_that_let_one_packet_through_is_not_scattered_loss() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        for seq in 0..140u16 {
            bwe.on_sent(seq, 1_100, start);
        }
        let arrived = |seq: u16| !(40..100).contains(&seq) || seq == 70;
        let results = (0..140).map(|seq| (seq, arrived(seq).then_some(i64::from(seq) * 1_000)));
        bwe.on_feedback(results, start + Duration::from_millis(100));
        assert!(bwe.loss() > 0.4);
        assert!(bwe.scattered_loss() < 0.05, "{}", bwe.scattered_loss());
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
    fn a_link_too_slow_to_deliver_a_window_full_is_still_found() {
        // Full-size packets on 100 kbit/s: fewer arrive in one rate window than make a rate.
        for seed in [1, 2, 3] {
            let start = Instant::now();
            let mut bwe = BandwidthController::new(start);
            let config = LinkConfig {
                rate_bps: Some(100_000),
                queue_us: 500_000,
                ..LinkConfig::default()
            };
            let series = run(&mut bwe, start, 0, 30, &mut Link::new(config, seed), |e| {
                e * 0.95
            });
            assert!(series[10..].iter().all(|e| *e < 150_000.0), "{series:?}");
        }
    }

    #[test]
    fn a_dip_of_a_second_does_not_take_the_estimate_below_what_is_sent() {
        // Unlike `run`, a report only tells of what has arrived by then, as a real one does.
        for seed in [1, 2, 3] {
            let start = Instant::now();
            let mut bwe = BandwidthController::new(start);
            let config = LinkConfig {
                rate_bps: Some(4_000_000),
                queue_us: 500_000,
                jitter_us: 5_000,
                ..LinkConfig::default()
            };
            let mut link = Link::new(config, seed);
            let (mut seq, mut next_send) = (0u16, 0);
            let mut flying: VecDeque<(u16, Option<u64>)> = VecDeque::new();
            for now in (0..25_000_000u64).step_by(1_000) {
                let at = start + Duration::from_micros(now);
                let dip = (15_000_000..16_000_000).contains(&now);
                link.config.rate_bps = Some(if dip { 250_000 } else { 4_000_000 });
                while next_send <= now {
                    seq += 1;
                    bwe.on_sent(seq, 1_100, at);
                    flying.push_back((seq, link.send(now, 1_100)));
                    // The call fills the link at first, then needs 1 Mbit/s.
                    let rate = if now < 10_000_000 {
                        (bwe.estimate_bps() as f64 * 0.95).min(2_500_000.0)
                    } else {
                        1_000_000.0
                    };
                    next_send += (1_100.0 * 8e6 / rate) as u64;
                }
                if now % 100_000 == 0 {
                    // The link keeps order: all before the last one back have had their turn.
                    let back = |a: &Option<u64>| a.is_some_and(|a| a + 40_000 <= now);
                    if let Some(last) = flying.iter().rposition(|(_, a)| back(a)) {
                        let results: Vec<_> = flying
                            .drain(..=last)
                            .map(|(seq, a)| (seq, a.map(|a| a as i64)))
                            .collect();
                        bwe.on_feedback(results, at);
                    }
                }
                let estimate = bwe.estimate_bps();
                assert!(
                    now < 10_000_000 || estimate > 1_000_000,
                    "seed {seed}: {estimate} at {now} us"
                );
            }
        }
    }

    #[test]
    fn packets_released_together_do_not_prove_a_faster_link() {
        // 560 kbit/s, held for up to 2 s at a time: the release arrives in one instant.
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut waiting = VecDeque::new();
        for ms in 0..30_000_u64 {
            if ms % 10 == 0 {
                let seq = (ms / 10) as u16;
                bwe.on_sent(seq, 700, at(ms));
                let arrival = if (1_000..2_900).contains(&(ms % 5_000)) {
                    ms - ms % 5_000 + 2_900
                } else {
                    ms + 5
                };
                waiting.push_back((arrival, seq));
            }
            if ms % 100 == 50 {
                let mut results = Vec::new();
                while waiting.front().is_some_and(|(arrival, _)| *arrival <= ms) {
                    let (arrival, seq) = waiting.pop_front().unwrap();
                    results.push((seq, Some(arrival as i64 * 1_000)));
                }
                bwe.on_feedback(results, at(ms));
                // Twice what arrives at the usual pace, and some headroom.
                assert!(
                    bwe.estimate_bps() < 1_800_000,
                    "{} at {ms} ms",
                    bwe.estimate_bps()
                );
            }
        }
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

    #[test]
    fn a_route_that_becomes_longer_is_not_a_queue() {
        // 150 ms more on the way, with much and with little being sent.
        for (seed, sending) in [(1, 2_000_000.0_f64), (2, 150_000.0), (3, 30_000.0)] {
            let start = Instant::now();
            let mut bwe = BandwidthController::new(start);
            let config = LinkConfig {
                jitter_us: 5_000,
                ..LinkConfig::default()
            };
            let mut link = Link::new(config, seed);
            let offered = |estimate: f64| sending.min(estimate);
            let before = run(&mut bwe, start, 0, 10, &mut link, offered);
            link.config.delay_us += 150_000;
            let after = run(&mut bwe, start, 10, 10, &mut link, offered);
            let had = before[9];
            assert!(after[3..].iter().all(|e| *e >= had), "{had} {after:?}");
        }
    }

    #[test]
    fn climbs_back_from_a_slow_spell_when_the_link_is_used() {
        for seed in [1, 2, 3] {
            let start = Instant::now();
            let mut bwe = BandwidthController::new(start);
            let config = LinkConfig {
                rate_bps: Some(2_000_000),
                queue_us: 500_000,
                jitter_us: 5_000,
                ..LinkConfig::default()
            };
            let mut link = Link::new(config, seed);
            let offered = |estimate: f64| estimate * 0.95;
            run(&mut bwe, start, 0, 10, &mut link, offered);
            link.config.rate_bps = Some(300_000);
            run(&mut bwe, start, 10, 15, &mut link, offered);
            link.config.rate_bps = Some(2_000_000);
            let back = run(&mut bwe, start, 25, 30, &mut link, offered);
            let reached = back.iter().position(|e| *e > 1_500_000.0);
            assert!(reached.is_some_and(|s| s <= 12), "{reached:?} {back:?}");
        }
    }

    #[test]
    fn a_link_that_shrinks_to_a_crawl_is_not_a_longer_route() {
        // The queue appears all at once and soon stands full, with little lost, because what is
        // sent has come down to about what the link carries.
        for seed in [1, 2, 3] {
            let start = Instant::now();
            let mut bwe = BandwidthController::new(start);
            let config = LinkConfig {
                queue_us: 500_000,
                jitter_us: 5_000,
                ..LinkConfig::default()
            };
            let mut link = Link::new(config, seed);
            let offered = |estimate: f64| estimate;
            run(&mut bwe, start, 0, 10, &mut link, offered);
            link.config.rate_bps = Some(81_000);
            let slow = run(&mut bwe, start, 10, 30, &mut link, offered);
            assert!(slow[5..].iter().all(|e| *e < 150_000.0), "{slow:?}");
        }
    }

    /// One sender using the estimate up to `sending`, with reports that tell only of what had
    /// arrived by then, as real ones do.
    struct Call {
        bwe: BandwidthController,
        link: Link,
        start: Instant,
        now: u64,
        next_send: u64,
        seq: u16,
        flying: VecDeque<(u16, Option<u64>)>,
    }

    impl Call {
        fn new(config: LinkConfig, seed: u64) -> Self {
            let start = Instant::now();
            Call {
                bwe: BandwidthController::new(start),
                link: Link::new(config, seed),
                start,
                now: 0,
                next_send: 0,
                seq: 0,
                flying: VecDeque::new(),
            }
        }

        /// The estimates, one per 100 ms. `share` of the estimate is sent.
        fn run(&mut self, seconds: u64, sending: f64, share: f64) -> Vec<f64> {
            let mut out = Vec::new();
            for _ in 0..seconds * 1_000 {
                let at = self.start + Duration::from_micros(self.now);
                while self.next_send <= self.now {
                    self.seq = self.seq.wrapping_add(1);
                    self.bwe.on_sent(self.seq, 1_100, at);
                    self.flying
                        .push_back((self.seq, self.link.send(self.now, 1_100)));
                    let rate = (self.bwe.estimate_bps() as f64 * share).min(sending);
                    self.next_send += (1_100.0 * 8e6 / rate) as u64;
                }
                if self.now.is_multiple_of(100_000) {
                    let (back, now) = (self.link.config.delay_us, self.now);
                    let got = |a: &Option<u64>| a.is_some_and(|a| a + back <= now);
                    if let Some(last) = self.flying.iter().rposition(|(_, a)| got(a)) {
                        let results: Vec<_> = self
                            .flying
                            .drain(..=last)
                            .map(|(seq, a)| (seq, a.map(|a| a as i64)))
                            .collect();
                        self.bwe.on_feedback(results, at);
                    }
                    out.push(self.bwe.estimate_bps() as f64);
                }
                self.now += 1_000;
            }
            out
        }
    }

    #[test]
    fn a_longer_route_is_found_on_a_lossy_or_jittery_link() {
        // (more delay in ms, jitter in ms, loss, sent)
        for (more, jitter, loss, sending) in [
            (150, 5, 0.1, 2_000_000.0),
            (150, 5, 0.15, 2_000_000.0),
            (300, 15, 0.15, 2_000_000.0),
            (80, 40, 0.0, 150_000.0),
            (150, 40, 0.03, 150_000.0),
        ] {
            for seed in 1..=5 {
                let config = LinkConfig {
                    jitter_us: jitter * 1_000,
                    loss,
                    ..LinkConfig::default()
                };
                let mut call = Call::new(config, seed);
                let had = *call.run(10, sending, 1.0).last().unwrap();
                call.link.config.delay_us += more * 1_000;
                let after = *call.run(9, sending, 1.0).last().unwrap();
                assert!(
                    after >= had * 0.9,
                    "{more} ms, jitter {jitter}, loss {loss}, seed {seed}: {had} then {after}"
                );
            }
        }
    }

    #[test]
    fn a_shallow_queue_that_overflows_is_not_a_longer_route() {
        // It stands as flat as a longer route does; only the added loss tells them apart.
        for seed in 1..=5 {
            let config = LinkConfig {
                queue_us: 80_000,
                jitter_us: 5_000,
                loss: 0.07,
                ..LinkConfig::default()
            };
            let mut call = Call::new(config, seed);
            call.run(10, 1e9, 1.0);
            call.link.config.rate_bps = Some(300_000);
            let slow = call.run(30, 1e9, 1.1);
            assert!(slow[50..].iter().all(|e| *e < 450_000.0), "{slow:?}");
        }
    }

    #[test]
    fn a_full_queue_that_fills_again_is_not_a_longer_route() {
        // On a crawling link the cuts make a full queue drain and fill again, each time a jump.
        for seed in 1..=5 {
            let config = LinkConfig {
                queue_us: 500_000,
                ..LinkConfig::default()
            };
            let mut call = Call::new(config, seed);
            call.run(10, 2_000_000.0, 1.0);
            call.link.config.rate_bps = Some(81_000);
            let slow = call.run(30, 2_000_000.0, 1.0);
            assert!(slow[50..].iter().all(|e| *e < 150_000.0), "{slow:?}");
        }
    }
}
