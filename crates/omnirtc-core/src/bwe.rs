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
/// A train is packets that left at once: a bottleneck spreads them out, so their arrival tells
/// its rate. This often until there are enough to compare with, rarely after that, because voice
/// waits behind each, and quickly when the last one arrived much sooner than they used to.
const TRAIN_FIRST: Duration = Duration::from_millis(400);
const TRAIN_EVERY: Duration = Duration::from_millis(1_200);
const TRAIN_SOON: Duration = Duration::from_millis(100);
/// The least that makes a train, and how close together in sending they must be.
const TRAIN_PACKETS: usize = 2;
const TRAIN_SENT_US: i64 = 500;
/// How finely a receiver reports arrivals.
const ARRIVAL_US: i64 = 250;
/// This many trains in a row, each this many times what the ones before showed while the link
/// was the limit, and the link has changed. Needs this many before them to compare with.
const TRAINS_NEW: usize = 4;
const TRAINS_OLD: usize = 6;
const TRAINS_KEPT: usize = 24;
const TRAINS_FOR: Duration = Duration::from_secs(30);
const CHANGED: f64 = 3.0;
/// The link was the limit if trains showed no more than this many times the estimate.
const AT_LIMIT: f64 = 2.0;
/// What is believed of the slowest of them, and at most how many times the estimate.
const BELIEVED: f64 = 0.5;
const RAISE_MOST: f64 = 4.0;
/// A queue this soon after a raise means it was wrong: back, and wait twice as long as before.
const WRONG_WITHIN: Duration = Duration::from_secs(3);
/// Long: a link which passes short trains fast and fills when really used, as behind a shaper
/// that allows bursts, shows the same every time.
const RAISE_WAIT: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(600)];
/// A train may take this long of the link at the estimate: what voice can be made to wait.
const TRAIN_TIME: f64 = 0.08;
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

/// The packets of one train, as far as their arrivals are known.
#[derive(Clone, Copy)]
struct Train {
    sent_us: i64,
    packets: usize,
    bytes_after_first: usize,
    first_us: i64,
    last_us: i64,
    /// One was lost or overtook another: it says nothing.
    spoilt: bool,
}

impl Train {
    fn rate(&self) -> Option<f64> {
        (self.packets >= TRAIN_PACKETS && !self.spoilt).then(|| {
            let span = (self.last_us - self.first_us).max(ARRIVAL_US);
            self.bytes_after_first as f64 * 8e6 / span as f64
        })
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
    /// (when, rate) of recent trains, oldest first.
    trains: VecDeque<(Instant, f64)>,
    train_sent: Option<Instant>,
    /// The last raise that trains caused, and the estimate before it.
    raised: Option<(Instant, f64)>,
    raise_wait: Duration,
    raise_after: Option<Instant>,
    /// Raised and not yet taken by the caller.
    freed: bool,
    /// What the link delivered when it was last overfilled.
    ceiling: Option<f64>,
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
            trains: VecDeque::new(),
            train_sent: None,
            raised: None,
            raise_wait: RAISE_WAIT[0],
            raise_after: None,
            freed: false,
            ceiling: None,
            reordered: None,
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
        self.trains.clear();
        self.raised = None;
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
        let mut train: Option<Train> = None;
        for (seq, arrival) in results {
            let slot = &mut self.sent[usize::from(seq) % HISTORY];
            let Some(sent) = slot.filter(|s| s.seq == seq) else {
                continue;
            };
            if train.is_none_or(|t| (sent.at_us - t.sent_us).abs() > TRAIN_SENT_US) {
                if let Some(rate) = train.and_then(|t| t.rate()) {
                    self.trains.push_back((now, rate));
                }
                train = arrival.map(|at| Train {
                    sent_us: sent.at_us,
                    packets: 1,
                    bytes_after_first: 0,
                    first_us: at,
                    last_us: at,
                    spoilt: false,
                });
            } else if let Some(t) = &mut train {
                match arrival {
                    Some(at) if at >= t.last_us => {
                        (t.packets, t.last_us) = (t.packets + 1, at);
                        t.bytes_after_first += sent.bytes;
                    }
                    _ => t.spoilt = true,
                }
            }
            let Some(arrival) = arrival else {
                if !sent.missing {
                    (self.lost_at, self.since_lost) = (Some(now), 0);
                    *slot = Some(Sent {
                        missing: true,
                        ..sent
                    });
                    self.reports.push_back((now, seq, true));
                }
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
        self.take_train(train, now);
        self.summarize();
        self.update(now);
        self.judge_trains(now);
    }

    fn take_train(&mut self, train: Option<Train>, now: Instant) {
        if let Some(rate) = train.and_then(|t| t.rate()) {
            self.trains.push_back((now, rate));
        }
        while self.trains.len() > TRAINS_KEPT
            || self
                .trains
                .front()
                .is_some_and(|(at, _)| now.duration_since(*at) > TRAINS_FOR)
        {
            self.trains.pop_front();
        }
    }

    /// A link that was the limit, and now spreads trains out several times less, has changed:
    /// believe a cautious part of what they show, and let real video confirm it.
    fn judge_trains(&mut self, now: Instant) {
        if self.trains.len() < TRAINS_OLD + TRAINS_NEW
            || self.queue_ms > QUEUE_LOW_MS
            || self.latest_queue_ms > QUEUE_LOW_MS
            || self.loss() > 0.1
            || self.raise_after.is_some_and(|at| now < at)
        {
            return;
        }
        let split = self.trains.len() - TRAINS_NEW;
        let mut old: Vec<f64> = self.trains.iter().take(split).map(|t| t.1).collect();
        old.sort_by(f64::total_cmp);
        let before = old[old.len() / 2];
        let low = self.trains.iter().skip(split).map(|t| t.1);
        let low = low.fold(f64::MAX, f64::min);
        if before > self.estimate * AT_LIMIT
            || low < before * CHANGED
            || low < self.estimate * AT_LIMIT
        {
            return;
        }
        eprintln!("TRAIN raise est {:.0} before {before:.0} low {low:.0} t {:?}", self.estimate, now.duration_since(self.epoch));
        self.raised = Some((now, self.estimate));
        self.estimate = (low * BELIEVED)
            .min(self.estimate * RAISE_MOST)
            .min(MAX_BPS);
        (self.ceiling, self.last_cut, self.bad_at, self.queued_at) = (None, None, None, None);
        self.trains.clear();
        self.freed = true;
    }

    /// How many bytes may leave as one train now, or none if it is not worth it: the link was
    /// found too small, more is wanted than is believed in, and there is no queue.
    pub fn train_bytes(&self, want: u64, now: Instant) -> Option<usize> {
        let worth = self.queued_at.is_some()
            && want as f64 > self.estimate * 1.1
            && self.latest_queue_ms <= QUEUE_LOW_MS
            && self.queue_ms <= QUEUE_LOW_MS
            && self
                .train_sent
                .is_none_or(|at| now.duration_since(at) >= self.train_every());
        worth.then_some((self.estimate * TRAIN_TIME / 8.0) as usize)
    }

    fn train_every(&self) -> Duration {
        let Some(&(_, last)) = self.trains.back() else {
            return TRAIN_FIRST;
        };
        if self.trains.len() < TRAINS_OLD {
            return TRAIN_FIRST;
        }
        let mut rates: Vec<f64> = self.trains.iter().map(|t| t.1).collect();
        rates.sort_by(f64::total_cmp);
        match last >= rates[rates.len() / 2] * CHANGED {
            true => TRAIN_SOON,
            false => TRAIN_EVERY,
        }
    }

    pub fn train_sent(&mut self, now: Instant) {
        eprintln!("TRAIN sent est {:.0} last {:.0?} t {:?}", self.estimate, self.trains.back().map(|t| t.1), now.duration_since(self.epoch));
        self.train_sent = Some(now);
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
        if loss > 0.1 {
            self.bad_at = Some(now);
        }
        if let Some((at, before)) = self.raised {
            let soon = now.duration_since(at) < WRONG_WITHIN;
            if soon && full {
                eprintln!("TRAIN revert from {:.0} to {before:.0} queue {:.0} t {:?}", self.estimate, self.queue_ms, now.duration_since(self.epoch));
                self.raised = None;
                self.estimate = self.estimate.min(before);
                (self.queued_at, self.last_cut) = (Some(now), Some(now));
                self.raise_after = Some(now + self.raise_wait);
                self.raise_wait = (self.raise_wait * 2).min(RAISE_WAIT[1]);
                return;
            }
            if !soon {
                (self.raised, self.raise_wait) = (None, RAISE_WAIT[0]);
            }
        }
        if full {
            self.queued_at = Some(now);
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
        self.summarize();
        true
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

    /// Two packets sent at once, `spacing_us` apart on arrival, behind a queue of `queue_us`.
    fn pair(
        bwe: &mut BandwidthController,
        start: Instant,
        at_ms: u64,
        spacing_us: i64,
        queue_us: i64,
    ) {
        let seq = (at_ms / 50) as u16 * 2;
        let sent = start + Duration::from_millis(at_ms);
        bwe.on_sent(seq, 1_200, sent);
        bwe.on_sent(seq + 1, 1_200, sent);
        let arrival = at_ms as i64 * 1_000 + 40_000 + queue_us;
        let results = [(seq, Some(arrival)), (seq + 1, Some(arrival + spacing_us))];
        bwe.on_feedback(results, sent + Duration::from_millis(100));
    }

    #[test]
    fn trains_that_suddenly_arrive_close_together_raise_the_estimate_and_a_queue_takes_it_back() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        // A link that is the limit: 1,200 bytes take 30 ms each.
        for i in 0..10 {
            pair(&mut bwe, start, i * 500, 30_000, 0);
        }
        let narrow = bwe.estimate_bps();
        // Then 1 ms each.
        for i in 10..14 {
            pair(&mut bwe, start, i * 500, 1_000, 0);
        }
        let raised = bwe.estimate_bps();
        assert!(raised >= narrow * 3, "{narrow} {raised}");
        // It was wrong: a queue at once. Back, and no second try for a minute.
        for i in 0..6 {
            pair(&mut bwe, start, 6_600 + i * 100, 30_000, 250_000);
        }
        assert!(
            bwe.estimate_bps() <= narrow,
            "{} {narrow}",
            bwe.estimate_bps()
        );
        let back = bwe.estimate_bps();
        for i in 0..10 {
            pair(&mut bwe, start, 20_000 + i * 500, 30_000, 0);
        }
        for i in 0..6 {
            pair(&mut bwe, start, 25_000 + i * 500, 1_000, 0);
        }
        assert!(
            bwe.estimate_bps() < back * 3,
            "{} {back}",
            bwe.estimate_bps()
        );
    }

    #[test]
    fn trains_that_were_always_fast_raise_nothing() {
        let start = Instant::now();
        let mut bwe = BandwidthController::new(start);
        for i in 0..30 {
            pair(&mut bwe, start, i * 500, 1_000, 0);
        }
        assert!(bwe.estimate_bps() < 1_600_000, "{}", bwe.estimate_bps());
    }
}
