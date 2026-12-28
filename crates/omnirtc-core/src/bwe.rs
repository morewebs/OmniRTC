//! How much one receiver's downlink can carry, from per-packet feedback.
//!
//! A full link shows as delay: packets wait in the queue at the bottleneck. Radio loss does
//! not. So delay lowers the estimate and loss on its own does not: a phone losing 20% on a
//! fast link must keep its video, protected, not have it starved.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const HISTORY: usize = 4_096;
const START_BPS: f64 = 800_000.0;
/// How long a spell of loss or a queue is remembered.
const BAD_FOR: Duration = Duration::from_secs(60);
/// Without a loss for this long, and over this many packets, a lossy link is good again.
const HEALED_AFTER: Duration = Duration::from_millis(700);
const HEALED_PACKETS: usize = 30;
const MIN_BPS: f64 = 80_000.0;
/// Until the link has once been overfilled, nothing says what it carries, and at the start rate a
/// narrow one is handed seconds of video before its first reports are back: they wait behind that
/// video, and so does the voice. So no more video is on its way unreported than this and what has
/// been reported as arrived, which doubles each round trip on a link with room.
const UNPROVEN_FLIGHT: usize = 16_000;
/// A receiver that has reported nothing for this long reports nothing at all.
const REPORTS_BY_US: i64 = 3_000_000;
/// Only the start is guarded: by this long after the first packet the estimate has its own word.
const UNPROVEN_FOR_US: i64 = 10_000_000;
/// From the rate that overfilled it on, a link which loses nothing and has not been seen to carry
/// well over that rate is taken to carry more only this slowly.
/// Climbing untested, the estimate takes up a larger picture which does not fit, and on a link with
/// a deep queue all of that stands in front of the voice. A lossy one is left to climb: its queue
/// says little.
const PAST_PER_SECOND: f64 = 1.01;
const PAST_LOSS: f32 = 0.02;
/// Only on a link which carried this much when it was last full: from less, the slow range ends
/// before a large picture fits, so there is nothing to guard, and a link that has healed would
/// be found half a minute late.
const PAST_LEAST_BPS: f64 = 500_000.0;
const MAX_BPS: f64 = 8_000_000.0;
/// Packets sent no further apart than this left as one burst, and how they arrive tells what the
/// link carried just then, however little is sent over all.
const BURST_GAP_US: i64 = 5_000;
/// A token bucket lets this much of a burst through at any speed, so it says nothing; and this
/// much must follow it for the arrival to say something.
const BURST_FREE: usize = 1_600;
const BURST_LEAST: usize = 1_000;
/// This many bursts in a row, none further than this from the one before, each this many times
/// faster than the estimate, and a link which was once overfilled carries more now.
const BURSTS: u32 = 3;
const BURSTS_APART: Duration = Duration::from_secs(2);
const BURST_TIMES: f64 = 2.0;
/// Bursts alone say nothing: a token bucket passes them at any speed, and a link may deliver in
/// clumps. So a link is only stepped up if it has once carried, on average over this long, this
/// many times what overfilled it, which no bucket or clump can feign.
const WIDE_FOR_US: i64 = 4_000_000;
const WIDE_TIMES: f64 = 2.0;
/// The estimate then steps up this many times, and not beyond this share of what the bursts showed.
const STEP_TIMES: f64 = 2.0;
const STEP_SHARE: f64 = 0.85;
/// A queue this soon after a step says the link is no longer what it was: the step is taken back,
/// and what the link once carried is forgotten, so none follows until it has carried it again.
const STEP_PROOF: Duration = Duration::from_secs(3);
/// Standing queue that means we send more than the link carries.
const QUEUE_HIGH_MS: f64 = 60.0;
const QUEUE_LOW_MS: f64 = 30.0;
/// The lowest one-way delay seen in this long is the delay of an empty queue.
const BASE_WINDOW: Duration = Duration::from_secs(10);
const RATE_WINDOW_US: i64 = 600_000;
/// A rate is measured over at least this many packets: a slow link needs longer than the window
/// to deliver them, and without a rate it would never be found too small.
const RATE_PACKETS: usize = 8;
/// For this long after the link was last overfilled, little is tried beyond what it was seen to
/// carry.
const CAREFUL: Duration = Duration::from_secs(20);
/// The same at the start of a call, on a link nothing has overfilled: a narrow one is found full
/// within this. Longer, and what does not fit the little headroom is never sent, so nothing more
/// is ever seen to be carried: on a clean link a large picture waited out all of it.
const CAREFUL_UNFILLED: Duration = Duration::from_secs(3);
/// What a link once carried counts for less as time goes by: half of it after a minute or so.
const FORGET_PER_SECOND: f64 = 0.99;
/// A link that was slow for no longer than this may have had a dip only.
const DIP: Duration = Duration::from_secs(4);
/// Delivering this many times what it did while it was slow, it is back.
const BACK_TIMES: f64 = 2.0;
/// The share of what it carried before that is then sent again at once.
const BACK_TO: f64 = 0.85;
const RATE_PATIENCE_US: i64 = 3_000_000;
/// A queue is standing only if nothing in this long got through without waiting. Jitter delays
/// single reports by far more than that.
const QUEUE_WINDOW: Duration = Duration::from_millis(400);
/// A link is taken to reorder for this long after it last did.
const REORDERED_FOR: Duration = Duration::from_secs(10);
/// On such a link a packet reported missing is not counted as lost for this long: most are only
/// late, and counting them would have voice copied and resends hurried on a link losing nothing.
/// Not while a queue stands: what goes missing then has overflowed it, and waiting to hear of
/// that would cut the rate late.
const LATE_FOR: Duration = Duration::from_millis(250);

/// A queue of our own making builds up and then drains once we cut back. A delay that appears
/// all at once and then keeps its length this long, within this much, while no more is lost than
/// before, is the packets taking a longer route.
const ROUTE_AFTER: Duration = Duration::from_millis(1_500);
const ROUTE_STEADY_MS: f64 = 25.0;
/// An overfull queue drops what it cannot hold, on top of what the radio was losing already.
const ROUTE_LOSS: f32 = 0.05;

/// Packets that left together, as far as their arrivals are known.
#[derive(Clone, Copy)]
struct Burst {
    last_sent_us: i64,
    bytes: usize,
    /// When the packet that used up the bucket's share was sent and arrived.
    from: Option<(i64, i64)>,
    after: usize,
    to: (i64, i64),
    lost: bool,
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
    /// (arrival on the receiver's clock, when sent, bytes) of recently delivered packets.
    delivered: VecDeque<(i64, i64, usize)>,
    /// (when, sequence, lost) per reported packet.
    reports: VecDeque<(Instant, u16, bool)>,
    /// Loss rate and longest loss run over `reports`. Asked for every voice frame forwarded, so
    /// they are worked out once when the reports change.
    loss: f32,
    burst: usize,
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
    /// When the link last lost much, when a queue last filled it, when it last lost anything,
    /// and the packets reported since.
    bad_at: Option<Instant>,
    queued_at: Option<Instant>,
    lost_at: Option<Instant>,
    since_lost: usize,
    /// What the link delivered when it was last overfilled.
    ceiling: Option<f64>,
    /// The most the link was seen to carry since it was last overfilled.
    proven: f64,
    /// The most it carried at any time, before the last cut too, slowly forgotten.
    best: f64,
    /// Since when the link has been overfilled, and the least it delivered while it was full.
    slowed: Option<(Instant, f64)>,
    /// When the first rate was measured.
    began: Option<Instant>,
    /// The burst being received, and how many fast ones there were in a row, the last of them when.
    burst_now: Option<Burst>,
    fast: (u32, Option<Instant>),
    /// The rate the latest fast burst arrived at, while it has not been acted on.
    faster: Option<f64>,
    /// The last step bursts caused, and the estimate before it.
    stepped: Option<(Instant, f64)>,
    /// The most the link has carried over [`WIDE_FOR_US`], and the stretch being measured: its
    /// first arrival and sending, and the bytes since.
    wide: f64,
    stretch: Option<(i64, i64, usize)>,
    /// Bursts found more than the link had carried, and the caller has not yet heard.
    freed: bool,
    /// (when sent, bytes) of what no report has yet covered, their sum, and the bytes reported as
    /// arrived.
    unreported: VecDeque<(i64, usize)>,
    unreported_bytes: usize,
    arrived_bytes: usize,
    /// When the first packet was sent.
    first_sent_us: Option<i64>,
    /// When the link last delivered a packet ahead of one sent before it.
    reordered: Option<Instant>,
    /// Reports looked at, so that a test can bound the work per packet.
    #[cfg(test)]
    visited: std::sync::atomic::AtomicU64,
}

impl BandwidthController {
    pub fn new(now: Instant) -> Self {
        BandwidthController {
            epoch: now,
            sent: vec![None; HISTORY],
            estimate: START_BPS,
            delivered: VecDeque::new(),
            reports: VecDeque::new(),
            loss: 0.0,
            burst: 0,
            recent: VecDeque::new(),
            base: [f64::MAX; 2],
            base_turned: now,
            queue_ms: 0.0,
            latest_queue_ms: 0.0,
            watched: None,
            last_cut: None,
            last_update: None,
            bad_at: None,
            queued_at: None,
            lost_at: None,
            since_lost: 0,
            ceiling: None,
            proven: 0.0,
            best: 0.0,
            slowed: None,
            began: None,
            unreported: VecDeque::new(),
            unreported_bytes: 0,
            arrived_bytes: 0,
            first_sent_us: None,
            reordered: None,
            burst_now: None,
            fast: (0, None),
            faster: None,
            stepped: None,
            wide: 0.0,
            stretch: None,
            freed: false,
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
        self.summarize(self.epoch);
        self.recent.clear();
        self.sent.fill(None);
        self.unreported.clear();
        (self.unreported_bytes, self.arrived_bytes) = (0, 0);
        self.first_sent_us = None;
        self.ceiling = None;
        self.proven = 0.0;
        self.best = 0.0;
        self.slowed = None;
        self.reordered = None;
        self.burst_now = None;
        self.fast = (0, None);
        self.faster = None;
        self.stepped = None;
        self.wide = 0.0;
        self.stretch = None;
    }

    pub fn on_sent(&mut self, seq: u16, bytes: usize, now: Instant) {
        let at_us = self.micros(now);
        self.first_sent_us.get_or_insert(at_us);
        self.unreported.push_back((at_us, bytes));
        self.unreported_bytes += bytes;
        if self.unreported.len() > HISTORY
            && let Some((_, bytes)) = self.unreported.pop_front()
        {
            self.unreported_bytes -= bytes;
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
        let mut reported_to = i64::MIN;
        for (seq, arrival) in results {
            let slot = &mut self.sent[usize::from(seq) % HISTORY];
            let Some(sent) = slot.filter(|s| s.seq == seq) else {
                continue;
            };
            let Some(arrival) = arrival else {
                if !sent.missing {
                    (self.lost_at, self.since_lost) = (Some(now), 0);
                    *slot = Some(Sent {
                        missing: true,
                        ..sent
                    });
                    self.reports.push_back((now, seq, true));
                }
                self.burst_lost(sent.at_us);
                continue;
            };
            *slot = None;
            self.since_lost += 1;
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
            self.arrived_bytes = self.arrived_bytes.saturating_add(sent.bytes);
            reported_to = reported_to.max(sent.at_us);
            self.burst_arrived(sent.at_us, arrival, sent.bytes, now);
            self.carried(sent.at_us, arrival, sent.bytes);
        }
        while let Some(&(at_us, bytes)) = self.unreported.front()
            && at_us <= reported_to
        {
            self.unreported.pop_front();
            self.unreported_bytes -= bytes;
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
                // Arrival times are the receiver's word, and ones that stand still age nothing.
                self.delivered.len() > HISTORY
                    || age > RATE_PATIENCE_US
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
            } else if queued - self.latest_queue_ms > QUEUE_LOW_MS
                // A jump in one reading, though not always from an empty queue: jitter alone reads
                // as one now and then. It need not be long: with much loss a short one counts as
                // full. Soon after a cut it is rather the same queue filling again.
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
        self.summarize(now);
        self.update(now);
    }

    /// Whether video and copies of voice are to wait for reports: see [`UNPROVEN_FLIGHT`].
    pub fn unproven_full(&self, now: Instant) -> bool {
        let Some(since) = self.first_sent_us.map(|at| self.micros(now) - at) else {
            return false;
        };
        let silent = self.arrived_bytes == 0 && since > REPORTS_BY_US;
        self.ceiling.is_none()
            && since < UNPROVEN_FOR_US
            && !silent
            && self.unreported_bytes > UNPROVEN_FLIGHT.saturating_add(self.arrived_bytes)
    }

    fn carried(&mut self, sent_us: i64, arrival: i64, bytes: usize) {
        let (first, first_sent, total) = self.stretch.get_or_insert((arrival, sent_us, 0));
        *total += bytes;
        // By the sending too: what was held back and then released arrives all at once.
        let span = (arrival - *first).max(sent_us - *first_sent);
        if span >= WIDE_FOR_US {
            self.wide = self.wide.max(*total as f64 * 8e6 / span as f64);
            self.stretch = None;
        }
    }

    fn burst_lost(&mut self, sent_us: i64) {
        if let Some(burst) = &mut self.burst_now
            && sent_us - burst.last_sent_us <= BURST_GAP_US
        {
            burst.lost = true;
            burst.last_sent_us = sent_us;
        }
    }

    fn burst_arrived(&mut self, sent_us: i64, arrival: i64, bytes: usize, now: Instant) {
        if self
            .burst_now
            .is_some_and(|b| (sent_us - b.last_sent_us).abs() > BURST_GAP_US)
            && let Some(burst) = self.burst_now.take()
        {
            self.burst_ended(burst, now);
        }
        let burst = self.burst_now.get_or_insert(Burst {
            last_sent_us: sent_us,
            bytes: 0,
            from: None,
            after: 0,
            to: (sent_us, arrival),
            lost: false,
        });
        burst.last_sent_us = sent_us;
        burst.bytes += bytes;
        match burst.from {
            None if burst.bytes >= BURST_FREE => burst.from = Some((sent_us, arrival)),
            None => {}
            Some(_) => {
                burst.after += bytes;
                burst.to = (sent_us, burst.to.1.max(arrival));
            }
        }
    }

    fn burst_ended(&mut self, burst: Burst, now: Instant) {
        let Some((sent, arrived)) = burst.from else {
            return;
        };
        if burst.lost || burst.after < BURST_LEAST {
            return;
        }
        // Packets cannot arrive closer together than they were sent.
        let span = (burst.to.1 - arrived).max(burst.to.0 - sent).max(250);
        let rate = burst.after as f64 * 8e6 / span as f64;
        if rate <= BURST_TIMES * self.estimate {
            self.fast = (0, None);
            return;
        }
        let in_row = match self.fast.1 {
            Some(at) if now.duration_since(at) <= BURSTS_APART => self.fast.0 + 1,
            _ => 1,
        };
        self.fast = (in_row, Some(now));
        if in_row >= BURSTS {
            self.faster = Some(rate);
        }
    }

    /// Step up a link which was once overfilled, has carried much more, and now passes bursts
    /// much faster again.
    fn step(&mut self, now: Instant) {
        let Some(rate) = self.faster.take() else {
            return;
        };
        if self
            .ceiling
            .is_none_or(|ceiling| self.wide < WIDE_TIMES * ceiling)
            || self.queue_ms > QUEUE_LOW_MS
            || self.loss >= PAST_LOSS
            || self
                .stepped
                .is_some_and(|(at, _)| now.duration_since(at) < STEP_PROOF / 2)
        {
            return;
        }
        let to = (self.estimate * STEP_TIMES)
            .min(rate * STEP_SHARE)
            .min(MAX_BPS);
        if to <= self.estimate {
            return;
        }
        self.stepped = Some((now, self.estimate));
        self.estimate = to;
        self.ceiling = None;
        self.slowed = None;
        self.last_cut = None;
        self.fast = (0, None);
        self.freed = true;
    }

    fn summarize(&mut self, now: Instant) {
        let reordering = self.reorders(now) && self.queue_ms < QUEUE_LOW_MS;
        let (mut lost, mut run, mut longest, mut pending) = (0, 0, 0, 0);
        for (at, _, missing) in &self.reports {
            self.visit();
            if *missing && reordering && now.duration_since(*at) < LATE_FOR {
                pending += 1;
                continue;
            }
            run = if *missing { run + 1 } else { 0 };
            lost += usize::from(*missing);
            longest = longest.max(run);
        }
        self.burst = longest;
        self.loss = if self.reports.len() < 10 {
            0.0
        } else {
            lost as f32 / (self.reports.len() - pending).max(1) as f32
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
        self.best *= FORGET_PER_SECOND.powf(elapsed);
        if let Some((delivered, offered)) = rates {
            self.best = self.best.max(delivered.min(offered));
        }
        let since_cut = self.last_cut.map(|at| now.duration_since(at));
        let loss = self.loss();
        let full = self.queue_ms > QUEUE_HIGH_MS || (self.queue_ms > QUEUE_LOW_MS && loss > 0.1);
        if loss > 0.1 {
            self.bad_at = Some(now);
        }
        if self.dip_ended(rates.map(|(delivered, _)| delivered), full, now) {
            return;
        }
        if full {
            self.queued_at = Some(now);
            if let Some((at, before)) = self.stepped.take()
                && now.duration_since(at) < STEP_PROOF
            {
                self.estimate = self.estimate.min(before);
                self.ceiling = Some(before);
                (self.faster, self.freed, self.fast) = (None, false, (0, None));
                (self.wide, self.stretch) = (0.0, None);
                self.last_cut = Some(now);
                return;
            }
            // One cut per queue: give it time to drain before judging again.
            if since_cut.is_none_or(|since| since > Duration::from_millis(700))
                && let Some((delivered, _)) = rates
            {
                // The first cut ends a guess: down to what the link was seen to carry, or it stays
                // overfilled until the next cut.
                let least = match self.ceiling {
                    None => (self.estimate * 0.5).min(self.proven.max(delivered) * 0.85),
                    Some(_) => self.estimate * 0.5,
                };
                self.slowed.get_or_insert((now, delivered));
                self.ceiling = Some(delivered);
                self.proven = delivered;
                // At most halve at a time: while little is being sent, what arrives says little
                // about what the link could carry. A really small link is cut again shortly.
                // Never deeper at once: a dip of a second looks the same as a lasting shrink,
                // and a deep cut after a dip takes the video away long after the link is back.
                self.estimate = (delivered * 0.85)
                    .clamp(least, self.estimate * 0.9)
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
        self.step(now);
        if let Some((delivered, offered)) = rates {
            self.proven = self.proven.max(delivered.min(offered));
        }
        let per_second: f64 = match self.ceiling {
            None => 1.8,
            Some(ceiling)
                if ceiling >= PAST_LEAST_BPS
                    && loss < PAST_LOSS
                    && rates.is_some_and(|(delivered, _)| {
                        delivered < (ceiling * 1.1).min(self.estimate * 0.95)
                    })
                    && (ceiling..ceiling * 1.5).contains(&self.estimate) =>
            {
                PAST_PER_SECOND
            }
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
        // While careful there is less headroom: a deep queue tells of too much only a second later,
        // and all of that second then stands in front of the voice. Back to what the link carried
        // before a dip is no guess. Later there is more, or on a wide link the next large picture
        // would never fit.
        let began = *self.began.get_or_insert(now);
        let last = self.last_cut.map_or(began, |at| at.max(began));
        let careful = match self.ceiling {
            None => CAREFUL_UNFILLED,
            Some(_) => CAREFUL,
        };
        let (times, more, known) = match now.duration_since(last) < careful {
            true => (1.2, 300_000.0, self.best),
            false => (2.0, 500_000.0, 0.0),
        };
        let cap = rates.map_or(self.estimate, |(delivered, offered)| {
            let tried = if delivered > offered * 1.5 {
                offered
            } else {
                delivered
            };
            let loose = tried * 2.0 + 500_000.0;
            (tried * times + more)
                .max(known.min(loose))
                .max(self.estimate)
        });
        self.estimate = (self.estimate * per_second.powf(elapsed))
            .min(cap)
            .min(MAX_BPS);
    }

    /// What queued up while the link was slow comes through far faster once it is back, and never
    /// does on a link that stays slow. Then undo the cuts: it carries what it did before.
    fn dip_ended(&mut self, delivered: Option<f64>, full: bool, now: Instant) -> bool {
        self.slowed = self
            .slowed
            .filter(|(since, _)| now.duration_since(*since) <= DIP);
        let (Some((_, slowest)), Some(delivered)) = (&mut self.slowed, delivered) else {
            return false;
        };
        if delivered <= *slowest * BACK_TIMES {
            // Only a full link shows what it can carry.
            if full {
                *slowest = slowest.min(delivered);
            }
            return false;
        }
        self.slowed = None;
        self.estimate = self.estimate.max(self.best * BACK_TO);
        self.proven = self.proven.max(delivered.min(self.best));
        self.ceiling = None;
        self.last_cut = Some(now);
        // The queue is read as the shortest wait of the last moments, and those are over.
        let past = self.recent.len().saturating_sub(1);
        self.recent.drain(..past);
        true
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

    /// What can be sent at once without filling a queue: a little more than the link was seen to
    /// carry. The estimate runs ahead of that by far while the link has not been full yet, which
    /// is well for choosing what to try next and not for sending a second of video in one go.
    pub fn proven_bps(&self) -> u64 {
        let least = match self.ceiling {
            None => START_BPS,
            Some(_) => MIN_BPS,
        };
        (self.proven * 1.25).max(least).min(self.estimate) as u64
    }

    /// Whether what is sent now gets through without waiting.
    pub fn flowing(&self) -> bool {
        self.queue_ms <= QUEUE_LOW_MS
    }

    /// Whether a link that lately lost much has stopped losing, so that what is held back for
    /// it can be taken up at once. `want` is what the link would have to carry for everything to
    /// be sent at its best, `held` whether something is held back. A link which queued may
    /// simply be that narrow, and every try would cost it delay and pictures: it is not healed
    /// this way, but left to the slow climb.
    pub fn healed(&mut self, want: u64, held: bool, now: Instant) -> bool {
        if std::mem::take(&mut self.freed) {
            return true;
        }
        let lately = |at: Option<Instant>, span| at.is_some_and(|at| now.duration_since(at) < span);
        if !held
            || want as f64 > self.estimate * 1.1
            || !lately(self.bad_at, BAD_FOR)
            || lately(self.queued_at, BAD_FOR)
            || lately(self.lost_at, HEALED_AFTER)
            || self.since_lost < HEALED_PACKETS
            || self.queue_ms > QUEUE_LOW_MS
        {
            return false;
        }
        self.bad_at = None;
        self.ceiling = None;
        self.last_cut = None;
        self.reports.clear();
        self.summarize(self.epoch);
        true
    }

    /// What overfilled the link long ago says nothing about it now.
    pub fn forget_ceiling(&mut self) {
        self.ceiling = None;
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

    /// How many packets the loss figures are worked out over.
    pub fn sample(&self) -> usize {
        self.reports.len()
    }

    /// `None` while there is too little feedback to tell, as just after a change of path.
    pub fn measured_loss(&self) -> Option<f32> {
        (self.reports.len() >= 10).then_some(self.loss)
    }

    /// The share lost apart from the longest unbroken run, which tells of a gap in the link more
    /// than of how often it loses a packet.
    pub fn scattered_loss(&self) -> f32 {
        self.measured_loss().map_or(0.0, |loss| {
            loss - self.longest_burst() as f32 / self.reports.len() as f32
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
    fn video_waits_for_the_first_reports() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut bwe = BandwidthController::new(start);
        for seq in 0..16 {
            bwe.on_sent(seq, 1_000, at(u64::from(seq)));
        }
        assert!(!bwe.unproven_full(at(30)));
        bwe.on_sent(16, 1_000, at(30));
        assert!(bwe.unproven_full(at(31)));
        // What has arrived makes room for as much again.
        bwe.on_feedback(
            (0..10).map(|seq| (seq, Some(i64::from(seq) * 1_000))),
            at(100),
        );
        assert!(!bwe.unproven_full(at(101)));
        // Who reports nothing at all is not held back for ever.
        let mut mute = BandwidthController::new(start);
        for seq in 0..40 {
            mute.on_sent(seq, 1_000, at(u64::from(seq)));
        }
        assert!(mute.unproven_full(at(100)));
        assert!(!mute.unproven_full(at(3_100)));
    }

    #[test]
    fn what_was_never_carried_is_not_proven() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let narrow = LinkConfig {
            rate_bps: Some(1_000_000),
            ..LinkConfig::default()
        };
        // Half of a 1 Mbit/s link is used: the estimate runs ahead, what is proven does not.
        run(&mut bwe, start, 0, 4, &mut Link::new(narrow, 1), |_| {
            500_000.0
        });
        assert!(bwe.estimate_bps() > 850_000, "{}", bwe.estimate_bps());
        assert!(bwe.proven_bps() <= 850_000, "{}", bwe.proven_bps());
        // Later there is headroom for the next large picture, however much is sent already.
        let mut bwe = BandwidthController::new(start);
        let mut wide = Link::new(LinkConfig::default(), 1);
        run(&mut bwe, start, 0, 26, &mut wide, |_| 2_000_000.0);
        assert!(bwe.estimate_bps() > 3_000_000, "{}", bwe.estimate_bps());
        // A wide link that is used shows it soon.
        let mut bwe = BandwidthController::new(start);
        let mut wide = Link::new(LinkConfig::default(), 1);
        run(&mut bwe, start, 0, 6, &mut wide, |estimate| estimate * 0.9);
        assert!(bwe.proven_bps() > 2_000_000, "{}", bwe.proven_bps());
    }

    #[test]
    fn a_clean_link_has_room_for_more_soon_after_the_call_begins() {
        // A call sends what fits: here 1 Mbit/s, until there is room for 1.6 Mbit/s of pictures.
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let mut wide = Link::new(LinkConfig::default(), 1);
        let series = run(&mut bwe, start, 0, 6, &mut wide, |_| 1_000_000.0);
        assert!(series[4] > 2_000_000.0, "{series:?}");
    }

    #[test]
    fn arrival_times_that_stand_still_do_not_pile_up() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        for batch in 0..60u16 {
            let now = start + Duration::from_millis(u64::from(batch) * 100);
            let seqs = batch * 100..(batch + 1) * 100;
            for seq in seqs.clone() {
                bwe.on_sent(seq, 1_000, now);
            }
            bwe.on_feedback(seqs.map(|seq| (seq, Some(0))), now);
        }
        assert_eq!(bwe.delivered.len(), HISTORY);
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

    /// Packets of 1100 bytes every 10 ms for `seconds`, fed back every 100 ms with `delay` added
    /// to their transit and those lost that `lost` says. Returns when the link was found healed.
    fn healing(
        seconds: u16,
        lost: impl Fn(u16) -> bool,
        delay_us: impl Fn(u16) -> i64,
    ) -> Option<u16> {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        for seq in 0..seconds * 100 {
            let at = start + Duration::from_millis(u64::from(seq) * 10);
            bwe.on_sent(seq, 1_100, at);
            if seq % 10 == 9 {
                let results = (seq - 9..=seq).map(|s| {
                    let arrival = i64::from(s) * 10_000 + 20_000 + delay_us(s);
                    (s, (!lost(s)).then_some(arrival))
                });
                bwe.on_feedback(results, at);
                if bwe.healed(100_000, true, at) {
                    return Some(seq);
                }
            }
        }
        None
    }

    #[test]
    fn a_link_that_stops_losing_is_healed_within_a_second() {
        // Every fifth packet lost for three seconds.
        let healed = healing(6, |s| s < 300 && s % 5 == 0, |_| 0);
        assert!(
            healed.is_some_and(|s| (360..400).contains(&s)),
            "{healed:?}"
        );
    }

    #[test]
    fn a_link_that_queued_is_not_healed_this_way() {
        let queued = |s: u16| if (100..300).contains(&s) { 200_000 } else { 0 };
        let healed = healing(20, |s| s < 300 && s % 5 == 0, queued);
        assert_eq!(healed, None);
    }

    #[test]
    fn a_link_that_never_lost_has_nothing_to_heal() {
        assert_eq!(healing(6, |_| false, |_| 0), None);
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
    fn a_late_packet_on_a_reordering_link_is_not_counted_until_it_is_overdue() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        for seq in 0..60 {
            bwe.on_sent(seq, 1_000, start);
        }
        let at = |s: u16| Some(i64::from(s) * 1_000);
        // Two swapped: this link reorders.
        bwe.on_feedback([(1, at(1)), (0, at(0))], start);
        bwe.on_feedback(
            (2..30).map(|s| (s, (s != 10).then(|| i64::from(s) * 1_000))),
            start,
        );
        assert_eq!(bwe.loss(), 0.0);
        // It never came: by now it is lost.
        bwe.on_feedback((30..60).map(|s| (s, at(s))), start + LATE_FOR);
        assert!(bwe.loss() > 0.0);
    }

    #[test]
    fn a_packet_missing_while_a_queue_stands_is_lost_at_once() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let sent = |s: u16| start + Duration::from_millis(u64::from(s));
        for seq in 0..60 {
            bwe.on_sent(seq, 1_000, sent(seq));
        }
        let at = |s: u16, queued: i64| Some((i64::from(s) + 40 + queued) * 1_000);
        // Two swapped: this link reorders. Then everything waits 100 ms.
        bwe.on_feedback([(1, at(1, 0)), (0, at(0, 0))], start);
        for (from, ms) in [(2, 500), (20, 1_000)] {
            let now = start + Duration::from_millis(ms);
            bwe.on_feedback((from..from + 18).map(|s| (s, at(s, 100))), now);
        }
        assert!(bwe.queue_ms() >= QUEUE_LOW_MS);
        bwe.on_feedback(
            (38..60).map(|s| (s, (s != 50).then(|| (i64::from(s) + 140) * 1_000))),
            start + Duration::from_millis(1_100),
        );
        assert!(bwe.loss() > 0.0);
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
    fn a_dip_of_a_second_is_over_for_the_estimate_when_it_is_over_for_the_link() {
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
                // The queue of the dip has half a second to drain; what it carried was 2.5 Mbit/s.
                let least = match now {
                    0..10_000_000 => 0,
                    15_000_000..16_800_000 => 500_000,
                    _ => 1_800_000,
                };
                assert!(estimate > least, "seed {seed}: {estimate} at {now} us");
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
    fn a_narrow_link_that_healed_is_climbed_out_of_without_delay() {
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
            // A small picture: less than the estimate is all there is to send.
            let offered = |estimate: f64| estimate * 0.8;
            run(&mut bwe, start, 0, 10, &mut link, offered);
            link.config.rate_bps = Some(300_000);
            run(&mut bwe, start, 10, 15, &mut link, |estimate| estimate);
            link.config.rate_bps = Some(2_000_000);
            let back = run(&mut bwe, start, 25, 20, &mut link, offered);
            assert!(back.iter().any(|e| *e > 600_000.0), "{back:?}");
        }
    }

    /// A link which carries `before_bps` for ten seconds and is then filled at 300 kbit/s, then
    /// sent bursts of six packets which arrive this far apart each. Returns the controller, and
    /// the estimate before the bursts.
    fn bursts_after_a_narrow_spell(
        before_bps: u64,
        apart_us: i64,
    ) -> (BandwidthController, Instant, u64) {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let link = |rate| LinkConfig {
            rate_bps: Some(rate),
            queue_us: 500_000,
            ..LinkConfig::default()
        };
        run(
            &mut bwe,
            start,
            0,
            10,
            &mut Link::new(link(before_bps), 1),
            |e| e,
        );
        run(
            &mut bwe,
            start,
            10,
            10,
            &mut Link::new(link(300_000), 1),
            |e| e,
        );
        assert!(bwe.ceiling.is_some());
        let before = bwe.estimate_bps();
        let mut seq = 60_000u16;
        // Long after the narrow spell, so that its queue is forgotten.
        for burst in 0..5i64 {
            let now = start + Duration::from_millis(30_000 + burst as u64 * 300);
            let sent = 30_000_000 + burst * 300_000;
            let seqs: Vec<u16> = (0..6).map(|i| seq.wrapping_add(i)).collect();
            for &s in &seqs {
                bwe.on_sent(s, 1_100, now);
            }
            seq = seq.wrapping_add(6);
            bwe.on_feedback(
                seqs.iter()
                    .enumerate()
                    .map(|(i, &s)| (s, Some(sent + 5_020_000 + i as i64 * apart_us))),
                now + Duration::from_millis(50),
            );
        }
        (bwe, start, before)
    }

    #[test]
    fn bursts_that_arrive_fast_step_a_once_full_link_up() {
        let (mut bwe, start, before) = bursts_after_a_narrow_spell(1_500_000, 200);
        assert!(
            bwe.estimate_bps() > before * 3 / 2,
            "{before} {}",
            bwe.estimate_bps()
        );
        assert!(bwe.healed(0, false, start + Duration::from_secs(32)));
    }

    #[test]
    fn bursts_spread_out_by_a_narrow_link_change_nothing() {
        // 1100 bytes take 29 ms at 300 kbit/s.
        let (bwe, _, before) = bursts_after_a_narrow_spell(1_500_000, 29_000);
        assert!(
            bwe.estimate_bps() < before * 3 / 2,
            "{before} {}",
            bwe.estimate_bps()
        );
    }

    /// Six packets sent together at `ms`, arriving `apart_us` apart and `late_us` behind an empty
    /// link's time.
    fn burst(
        bwe: &mut BandwidthController,
        start: Instant,
        seq: &mut u16,
        ms: u64,
        apart_us: i64,
        late_us: i64,
    ) {
        let now = start + Duration::from_millis(ms);
        let seqs: Vec<u16> = (0..6).map(|i| seq.wrapping_add(i)).collect();
        for &s in &seqs {
            bwe.on_sent(s, 1_100, now);
        }
        *seq = seq.wrapping_add(6);
        let sent = ms as i64 * 1_000 + 5_020_000 + late_us;
        bwe.on_feedback(
            seqs.iter()
                .enumerate()
                .map(|(i, &s)| (s, Some(sent + i as i64 * apart_us))),
            now + Duration::from_millis(50),
        );
    }

    #[test]
    fn a_step_that_queues_is_taken_back_and_not_tried_again_for_long() {
        // The link lets the bursts through at once and is narrow all the same.
        let (mut bwe, start, before) = bursts_after_a_narrow_spell(1_500_000, 200);
        let stepped = bwe.estimate_bps();
        assert!(stepped > before * 3 / 2, "{before} {stepped}");
        assert!(bwe.healed(0, false, start + Duration::from_secs(32)));
        let mut seq = 61_000;
        // What was sent at the larger rate queues.
        for i in 0..8 {
            burst(&mut bwe, start, &mut seq, 31_400 + i * 100, 200, 300_000);
        }
        // Where it was when the step was taken: it had crept on a little while the bursts came in.
        assert!(
            bwe.estimate_bps() <= before * 21 / 20,
            "{before} {}",
            bwe.estimate_bps()
        );
        let after = bwe.estimate_bps();
        // The queue has gone and the bursts are as fast as before: no second step yet.
        for i in 0..10 {
            burst(&mut bwe, start, &mut seq, 40_000 + i * 300, 200, 0);
        }
        assert!(
            bwe.estimate_bps() < after * 2,
            "{after} {}",
            bwe.estimate_bps()
        );
        assert!(!bwe.healed(0, false, start + Duration::from_secs(44)));
    }

    /// Sends frames of six packets at the estimate for a minute, over a link which delivers each
    /// packet when `deliver` says, or drops it. No step may be taken.
    fn no_step_over(mut deliver: impl FnMut(i64) -> Option<i64>) {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        let (mut seq, mut next) = (0u16, 0i64);
        let mut flying = Vec::new();
        for ms in 0..60_000i64 {
            let now = start + Duration::from_millis(ms as u64);
            if next <= ms * 1_000 {
                for _ in 0..6 {
                    seq = seq.wrapping_add(1);
                    bwe.on_sent(seq, 1_100, now);
                    flying.push((seq, ms * 1_000, deliver(ms * 1_000)));
                }
                next = ms * 1_000 + (6.0 * 1_100.0 * 8e6 / bwe.estimate_bps() as f64) as i64;
            }
            if ms % 100 == 0 {
                let back: Vec<_> = flying
                    .extract_if(.., |(_, sent, at)| {
                        at.unwrap_or(*sent + 100_000) <= ms * 1_000
                    })
                    .map(|(seq, _, at)| (seq, at.map(|at| at + 5_000_000)))
                    .collect();
                bwe.on_feedback(back, now);
                assert!(!bwe.healed(0, false, now), "stepped at {ms} ms");
            }
        }
        assert!(bwe.ceiling.is_some(), "the link was never filled");
    }

    #[test]
    fn a_token_bucket_that_passes_bursts_at_once_is_not_stepped_up() {
        // 300 kbit/s, 32 000 bytes through at once after a quiet moment, 300 ms of queue.
        let (mut tokens, mut at) = (32_000.0, 0.0f64);
        no_step_over(move |sent| {
            let sent = sent as f64;
            // `at` is when the latest packet left the shaper; `tokens` what was left then.
            let ready = sent.max(at);
            tokens = f64::min(32_000.0, tokens + (ready - at) * 0.0375);
            let leaves = ready + f64::max(0.0, 1_100.0 - tokens) / 0.0375;
            if leaves - sent > 300_000.0 {
                at = ready;
                return None;
            }
            tokens = f64::max(0.0, tokens - 1_100.0);
            at = leaves;
            Some(leaves as i64 + 20_000)
        });
    }

    #[test]
    fn a_narrow_link_that_delivers_in_clumps_is_not_stepped_up() {
        // 300 kbit/s, and what has crossed is handed on only every 250 ms.
        let (mut free, mut nth) = (0i64, 0i64);
        no_step_over(move |sent| {
            let leaves = sent.max(free) + 1_100 * 8_000 / 300;
            if leaves - sent > 500_000 {
                return None;
            }
            free = leaves;
            nth += 1;
            Some((leaves / 250_000 + 1) * 250_000 + nth % 100 * 50)
        });
    }

    #[test]
    fn a_link_that_never_carried_much_is_not_stepped_up() {
        let (bwe, _, before) = bursts_after_a_narrow_spell(300_000, 200);
        assert!(
            bwe.estimate_bps() < before * 3 / 2,
            "{before} {}",
            bwe.estimate_bps()
        );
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
            (50, 5, 0.15, 2_000_000.0),
            (50, 15, 0.15, 150_000.0),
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
