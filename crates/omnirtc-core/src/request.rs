//! When to ask a publisher to send lost video again. Its uplink also carries its voice, so a
//! request is made only once a gap is older than the link's reordering, once a round trip, while
//! the answer can still be played, and within a share of what is received; what a picture cannot
//! do without goes first.
//!
//! A request here is for everything missing on a stream at once: that is what the transport
//! underneath sends when it is let ask.
//!
//! It also says when the upload loses so much that resends cannot keep a large picture whole.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

const BUCKET: Duration = Duration::from_millis(100);
/// The window is this many buckets: two seconds, as for the repair sent to listeners.
const BUCKETS: usize = 20;

/// Video asked for again, of video received. Everything, keyframes included, stays in `total`.
struct Caps {
    video: f64,
    total: f64,
}

const NORMAL: Caps = Caps {
    video: 0.40,
    total: 0.50,
};
/// For links losing a quarter to half of everything.
const EMERGENCY: Caps = Caps {
    video: 1.50,
    total: 1.50,
};
/// Allowed in the window on top of the share, so that a burst can be repaired at low bitrates.
const FLOOR_BYTES: usize = 16_000;
/// Video older than this is past waiting for.
const PLAYABLE: Duration = Duration::from_millis(2_500);
/// Answers timed, to tell the round trip of a peer that only publishes.
const SAMPLES: usize = 16;
const SOONEST: Duration = Duration::from_millis(30);
/// Assumed until the round trip has been measured.
const ROUND_TRIP: Duration = Duration::from_millis(100);
/// How long a gap is left to fill by itself: more once the link has been seen to reorder.
const HOLD: (Duration, Duration) = (Duration::from_millis(10), Duration::from_millis(150));
/// A link is taken to reorder like this for this long after it last did.
const REORDERED_FOR: Duration = Duration::from_secs(10);
/// The transport asks at most this often per connection.
const APART: Duration = Duration::from_millis(35);
/// The transport gives a packet up after this many requests, or once this many newer ones are in.
const ASKS: u8 = 5;
/// Between requests for a packet that two have not brought. Every request names all that is
/// missing and counts against each, so while a large frame keeps losing packets a request a round
/// trip uses them all in a fraction of a second, and a sender does not send a packet again while
/// its last resend still waits to leave. Spread out, they last as long as the packet is playable.
const AGAIN: Duration = Duration::from_millis(200);
const REACH: u64 = 100;
/// The longest what follows a gap is worth keeping back for it: two frames.
const WAIT_MOST: Duration = Duration::from_millis(60);
/// For a packet or its resend to be a little later than the last ones were.
const WAIT_SPARE: Duration = Duration::from_millis(5);

/// Loss on the way up from which only a camera's smallest layer is worth forwarding, the loss it
/// has to fall to before the others are again, and the least time between changes.
const HEAVY: (f64, f64) = (0.15, 0.08);
const HEAVY_FOR: Duration = Duration::from_secs(5);
/// Too few packets to say anything about loss.
const ENOUGH: usize = 40;
/// Buckets left out of the loss, those missing most: what one short cut took is counted all at
/// once when the link returns, and says nothing about how it loses otherwise.
const CUT: usize = 2;
/// Only one cut in this long is asked for outside the share. A link too narrow for a shared screen
/// drops each of its pictures in one lump, and asked for in full every time they fill it.
const CUT_APART: Duration = Duration::from_secs(10);
/// What is lost this soon after it belongs to the same cut.
const CUT_LASTS: Duration = Duration::from_millis(500);

/// What is missing, most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Keyframe,
    Base,
    /// Layers nothing depends on.
    Upper,
}

/// What the request needs to know of a video packet that arrived.
#[derive(Debug, Clone, Copy)]
pub struct Arrived {
    /// Simulcast layer, 0 being the smallest.
    pub rank: u8,
    /// Extended sequence number.
    pub seq: u64,
    pub timestamp: u32,
    pub frame_start: bool,
    pub keyframe: bool,
    /// Temporal layer.
    pub tid: u8,
    pub bytes: usize,
}

#[derive(Debug, Clone, Copy)]
struct Missing {
    since: Instant,
    /// The bucket turn that counted it as a gap.
    counted: u64,
    /// First and newest request.
    asked: Option<(Instant, Instant)>,
    asks: u8,
    priority: Priority,
}

#[derive(Debug)]
struct Stream {
    rank: u8,
    highest: u64,
    /// Timestamp and temporal layer of the newest packet.
    newest: (u32, u8),
    keyframe: Option<u32>,
    bytes: usize,
    missing: BTreeMap<u64, Missing>,
    asked: Option<Instant>,
}

#[derive(Debug, Default, Clone, Copy)]
struct Bucket {
    /// Bytes received and asked for.
    received: usize,
    asked: usize,
    /// Packets that came and that did not come in their turn.
    packets: usize,
    gaps: usize,
}

#[derive(Debug, Default)]
pub struct Requests {
    streams: HashMap<u32, Stream>,
    /// From a first request to what it asked for arriving.
    answers: VecDeque<Duration>,
    /// The longest a packet was late of its own accord, and when.
    late: Option<(Duration, Instant)>,
    last: Option<Instant>,
    buckets: [Bucket; BUCKETS],
    /// Streams on which a packet a picture needs was given up since last asked.
    lost: Vec<u32>,
    /// Whether the upload loses heavily, and since when.
    heavy: Option<(bool, Instant)>,
    /// When a cut was last asked for outside the share.
    cut: Option<Instant>,
    turned: Option<Instant>,
    at: usize,
    /// Buckets passed, to find the one a gap was counted in.
    turns: u64,
    emergency: bool,
}

impl Requests {
    pub fn set_emergency(&mut self, on: bool) {
        self.emergency = on;
    }

    /// The round trip: the longer of what was measured elsewhere and what the answers to requests
    /// show, as these also wait in the queue the video itself makes. A quarter from the shortest, as a lost request makes an answer look slow and a late packet look quick.
    fn round_trip(&self, measured: Option<Duration>) -> Duration {
        let own = || {
            let mut sorted: Vec<Duration> = self.answers.iter().copied().collect();
            sorted.sort_unstable();
            sorted.get(sorted.len() / 4).copied()
        };
        measured
            .max(own())
            .unwrap_or(ROUND_TRIP)
            .clamp(SOONEST, Duration::from_secs(1))
    }

    pub fn received(&mut self, stream: u32, packet: Arrived, now: Instant) {
        self.turn(now);
        let round_trip = self.round_trip(None);
        self.buckets[self.at].received += packet.bytes;
        self.buckets[self.at].packets += 1;
        let new = !self.streams.contains_key(&stream);
        let s = self.streams.entry(stream).or_insert_with(|| Stream {
            rank: packet.rank,
            highest: packet.seq,
            newest: (packet.timestamp, packet.tid),
            keyframe: None,
            bytes: packet.bytes,
            missing: BTreeMap::new(),
            asked: None,
        });
        s.bytes = (s.bytes * 15 + packet.bytes) / 16;
        if packet.keyframe {
            s.keyframe = Some(packet.timestamp);
        }
        if let Some(gap) = s.missing.remove(&packet.seq) {
            let answered = gap
                .asked
                .map(|(first, _)| now.saturating_duration_since(first));
            // Quicker than any round trip here is a packet that was on its way anyway.
            if let Some(answered) = answered.filter(|after| *after > SOONEST) {
                self.answers.push_back(answered);
                if self.answers.len() > SAMPLES {
                    self.answers.pop_front();
                }
            }
            // Sooner than a resend could have come: it was only late.
            if answered.is_none_or(|after| after < round_trip / 2) {
                // Taken back where it was counted: from the current bucket, one that has
                // nothing to subtract from yet would leave jitter looking like loss.
                let ago = (self.turns - gap.counted) as usize;
                if ago < BUCKETS {
                    let counted = &mut self.buckets[(self.at + BUCKETS - ago) % BUCKETS];
                    counted.gaps = counted.gaps.saturating_sub(1);
                }
                let late = now.saturating_duration_since(gap.since);
                if self
                    .late
                    .is_none_or(|(most, at)| late >= most || now - at > REORDERED_FOR)
                {
                    self.late = Some((late, now));
                }
            }
        }
        if packet.seq <= s.highest || new {
            return;
        }
        // A gap inside one frame is of that frame's kind; between frames it could be any.
        let (timestamp, tid) = s.newest;
        let priority = if s.keyframe == Some(packet.timestamp) && !packet.frame_start {
            Priority::Keyframe
        } else if timestamp == packet.timestamp && tid > 0 {
            Priority::Upper
        } else {
            Priority::Base
        };
        self.buckets[self.at].gaps += (packet.seq - s.highest - 1).min(REACH) as usize;
        for seq in (s.highest + 1).max(packet.seq.saturating_sub(REACH))..packet.seq {
            s.missing.insert(
                seq,
                Missing {
                    since: now,
                    counted: self.turns,
                    asked: None,
                    asks: 0,
                    priority,
                },
            );
        }
        s.highest = packet.seq;
        s.newest = (packet.timestamp, packet.tid);
        s.missing = s.missing.split_off(&s.highest.saturating_sub(REACH));
    }

    /// The stream was replaced by another and will send no more.
    pub fn forget(&mut self, stream: u32) {
        self.streams.remove(&stream);
    }

    /// How long a gap may still fill by itself: as long as packets were lately late of their own
    /// accord. A resend is not waited for: it takes a round trip, and what follows it would stand
    /// that much later in the listener's picture for nothing gained.
    pub fn worth_waiting(&self, now: Instant) -> Duration {
        self.late
            .filter(|(_, at)| now.saturating_duration_since(*at) < REORDERED_FOR)
            .map_or(Duration::ZERO, |(late, _)| {
                (late + WAIT_SPARE).min(WAIT_MOST)
            })
    }

    /// The streams to ask for now. `wanted` says whether anyone would be shown the stream.
    pub fn due(
        &mut self,
        wanted: impl Fn(u32) -> bool,
        round_trip: Option<Duration>,
        now: Instant,
    ) -> Vec<u32> {
        if self.last.is_some_and(|at| now - at < APART) {
            return Vec::new();
        }
        self.turn(now);
        let round_trip = self.round_trip(round_trip);
        let hold = self
            .late
            .filter(|(_, at)| now.saturating_duration_since(*at) < REORDERED_FOR)
            .map_or(HOLD.0, |(late, _)| {
                (late + HOLD.0 / 2).clamp(HOLD.0, HOLD.1)
            });
        let mut due: Vec<(Priority, u8, u32, usize)> = self
            .streams
            .iter_mut()
            .filter_map(|(&id, s)| {
                let mut lost = false;
                let apart = match s.missing.values().any(|m| m.asks >= 2) {
                    true => round_trip.max(AGAIN),
                    false => round_trip,
                };
                s.missing.retain(|_, m| {
                    // The answer to the last request may still be on its way.
                    let unanswered = m.asks >= ASKS
                        && m.asked
                            .is_some_and(|(_, at)| now.saturating_duration_since(at) >= apart * 2);
                    lost |= unanswered && m.priority != Priority::Upper;
                    !unanswered && now.saturating_duration_since(m.since) < PLAYABLE
                });
                if lost && wanted(id) {
                    self.lost.push(id);
                }
                if !wanted(id) || s.asked.is_some_and(|at| now - at < apart) {
                    return None;
                }
                let age = |m: &Missing| now.saturating_duration_since(m.since);
                let useful = |m: &&Missing| age(m) + round_trip / 2 < PLAYABLE;
                let priority = s
                    .missing
                    .values()
                    .filter(|m| m.asks < ASKS)
                    .filter(useful)
                    .filter(|m| age(m) >= hold)
                    .map(|m| m.priority)
                    .min()?;
                // A gap just opened may be a late packet: let it settle, unless others have
                // waited long for it.
                let unasked = || s.missing.values().filter(|m| m.asked.is_none()).map(age);
                if unasked().any(|age| age < hold) && unasked().all(|age| age < hold * 2) {
                    return None;
                }
                Some((priority, s.rank, id, s.missing.len() * s.bytes))
            })
            .collect();
        due.sort_unstable();
        // The share is for a link that keeps losing. What one cut took from an otherwise clean
        // one comes as a single large lump, which would not fit, and so neither would anything
        // lost while it waited: it is asked for outside the share.
        let since = self.cut.map(|at| now.saturating_duration_since(at));
        let cut = self.buckets.iter().filter(|b| b.gaps > 0).count() <= CUT
            && since.is_none_or(|since| !(CUT_LASTS..CUT_APART).contains(&since));
        if cut && !due.is_empty() && since.is_none_or(|since| since >= CUT_APART) {
            self.cut = Some(now);
        }
        due.retain(|&(priority, _, _, bytes)| cut || self.spend(priority, bytes));
        for &(_, _, id, _) in &due {
            let Some(s) = self.streams.get_mut(&id) else {
                continue;
            };
            s.asked = Some(now);
            for gap in s.missing.values_mut() {
                gap.asked = Some((gap.asked.map_or(now, |(first, _)| first), now));
                gap.asks += 1;
            }
            self.last = Some(now);
        }
        due.into_iter().map(|(_, _, id, _)| id).collect()
    }

    /// Streams that will not be made whole by asking again: the transport has given up on a
    /// packet of theirs, and only a keyframe gets the picture going before the listener, after
    /// seconds of nothing, asks for one.
    pub fn take_lost(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.lost)
    }

    /// Whether so much is lost on the way up that a large picture cannot be kept whole.
    pub fn heavy_loss(&mut self, now: Instant) -> bool {
        self.turn(now);
        let mut buckets = self.buckets;
        buckets.sort_unstable_by_key(|b| b.gaps);
        let (packets, gaps) = buckets[..BUCKETS - CUT]
            .iter()
            .fold((0, 0), |a, b| (a.0 + b.packets, a.1 + b.gaps));
        let loss = gaps as f64 / (packets + gaps).max(1) as f64;
        let (heavy, since) = self.heavy.map_or((false, None), |(h, at)| (h, Some(at)));
        let change = if heavy {
            loss < HEAVY.1
        } else {
            loss > HEAVY.0
        };
        let settled = since.is_none_or(|at| now.saturating_duration_since(at) >= HEAVY_FOR);
        if change && packets >= ENOUGH && settled {
            self.heavy = Some((!heavy, now));
            return !heavy;
        }
        heavy
    }

    fn spend(&mut self, priority: Priority, bytes: usize) -> bool {
        let caps = if self.emergency { EMERGENCY } else { NORMAL };
        let (received, asked) = self
            .buckets
            .iter()
            .fold((0, 0), |a, b| (a.0 + b.received, a.1 + b.asked));
        let share = match priority {
            Priority::Keyframe => caps.total,
            Priority::Base => caps.video,
            // Part of it stays free for what the picture depends on.
            Priority::Upper => caps.video * 0.8,
        };
        let limit = (received as f64 * share) as usize + FLOOR_BYTES;
        let fits = asked + bytes <= limit;
        if fits {
            self.buckets[self.at].asked += bytes;
        }
        fits
    }

    fn turn(&mut self, now: Instant) {
        let turned = *self.turned.get_or_insert(now);
        let passed =
            (now.saturating_duration_since(turned).as_nanos() / BUCKET.as_nanos()) as usize;
        for _ in 0..passed.min(BUCKETS) {
            self.at = (self.at + 1) % BUCKETS;
            self.buckets[self.at] = Bucket::default();
        }
        self.turns += passed as u64;
        if passed > 0 {
            self.turned = Some(turned + BUCKET * passed as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RTT: Option<Duration> = Some(Duration::from_millis(200));

    fn packet(seq: u64) -> Arrived {
        Arrived {
            rank: 0,
            seq,
            timestamp: seq as u32,
            frame_start: true,
            keyframe: false,
            tid: 0,
            bytes: 1_000,
        }
    }

    /// Times, in ms, at which stream 1 is asked for between `from` and `to`.
    fn asked(requests: &mut Requests, start: Instant, from: u64, to: u64) -> Vec<u64> {
        (from..to)
            .step_by(5)
            .filter(|ms| {
                let now = start + Duration::from_millis(*ms);
                !requests.due(|_| true, RTT, now).is_empty()
            })
            .collect()
    }

    fn receive(requests: &mut Requests, start: Instant, ms: u64, seq: u64) {
        requests.received(1, packet(seq), start + Duration::from_millis(ms));
    }

    #[test]
    fn a_gap_is_waited_at_only_on_a_link_that_reorders_and_no_longer_than_it_does() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut requests = Requests::default();
        let packet = |seq| Arrived {
            rank: 0,
            seq,
            timestamp: 0,
            frame_start: true,
            keyframe: false,
            tid: 0,
            bytes: 1_000,
        };
        requests.received(1, packet(1), start);
        requests.received(1, packet(3), start);
        assert_eq!(requests.worth_waiting(start), Duration::ZERO);
        requests.received(1, packet(2), after(20));
        assert_eq!(requests.worth_waiting(after(20)), Duration::from_millis(25));
        assert_eq!(requests.worth_waiting(after(60_000)), Duration::ZERO);
    }

    #[test]
    fn a_loss_is_asked_for_once_a_round_trip_and_not_for_ever() {
        let start = Instant::now();
        let mut requests = Requests::default();
        receive(&mut requests, start, 0, 0);
        receive(&mut requests, start, 0, 2);
        let times = asked(&mut requests, start, 0, 4_000);
        assert_eq!(times, [10, 210, 410, 610, 810]);
    }

    #[test]
    fn on_a_short_round_trip_the_later_requests_for_a_packet_are_spread_out() {
        let start = Instant::now();
        let mut requests = Requests::default();
        receive(&mut requests, start, 0, 0);
        receive(&mut requests, start, 0, 2);
        let short = Some(Duration::from_millis(40));
        let times: Vec<u64> = (0..4_000)
            .step_by(5)
            .filter(|ms| {
                let now = start + Duration::from_millis(*ms);
                !requests.due(|_| true, short, now).is_empty()
            })
            .collect();
        assert_eq!(times, [10, 50, 250, 450, 650]);
    }

    #[test]
    fn pictures_that_are_each_lost_in_one_lump_are_not_all_asked_for_in_full() {
        let start = Instant::now();
        let mut requests = Requests::default();
        let (mut seq, mut lumps) = (0, 0);
        // A picture of 40 packets a second, of which the queue drops 30; nothing sent again
        // gets through either.
        for second in 0..10 {
            for n in 0..10 {
                receive(&mut requests, start, second * 1_000 + n, seq);
                seq += 1;
            }
            seq += 30;
            receive(&mut requests, start, second * 1_000 + 20, seq);
            seq += 1;
            lumps += asked(
                &mut requests,
                start,
                second * 1_000 + 25,
                second * 1_000 + 990,
            )
            .len();
        }
        // 30 kB each time; 11 kB a second arrive. The first is free, the others share the cap.
        assert!((1..=8).contains(&lumps), "{lumps}");
    }

    #[test]
    fn a_packet_that_no_request_brought_is_reported_lost_once() {
        let start = Instant::now();
        let mut requests = Requests::default();
        receive(&mut requests, start, 0, 0);
        receive(&mut requests, start, 0, 2);
        // Asked five times, the last at 810 ms, whose answer has two round trips to come.
        asked(&mut requests, start, 0, 1_200);
        assert!(requests.take_lost().is_empty());
        asked(&mut requests, start, 1_200, 1_300);
        assert_eq!(requests.take_lost(), [1]);
        asked(&mut requests, start, 1_300, 4_000);
        assert!(requests.take_lost().is_empty());
    }

    #[test]
    fn a_link_that_reorders_is_not_asked_once_it_is_known() {
        let start = Instant::now();
        let mut requests = Requests::default();
        let mut times = Vec::new();
        // Every tenth packet comes 40 ms late.
        for n in 0..200u64 {
            let ms = n * 10;
            if n % 10 != 5 {
                receive(&mut requests, start, ms, n);
            }
            if n % 10 == 9 {
                receive(&mut requests, start, ms, n - 4);
            }
            times.extend(asked(&mut requests, start, ms, ms + 10));
        }
        assert!(times.iter().all(|ms| *ms < 200), "{times:?}");
        // A packet that does not come is still asked for, only a little later.
        receive(&mut requests, start, 2_000, 201);
        assert_eq!(asked(&mut requests, start, 2_000, 2_100), [2_035]);
    }

    #[test]
    fn a_long_round_trip_is_learned_from_the_answers() {
        let start = Instant::now();
        let mut requests = Requests::default();
        let mut times = Vec::new();
        let mut answers = Vec::new();
        for n in 0..300u64 {
            let ms = n * 10;
            // Every twentieth is lost; what is asked for arrives 400 ms later.
            if n % 20 != 10 {
                requests.received(1, packet(n), start + Duration::from_millis(ms));
            }
            answers.retain(|&(at, seq): &(u64, u64)| {
                if at <= ms {
                    requests.received(1, packet(seq), start + Duration::from_millis(ms));
                }
                at > ms
            });
            let now = start + Duration::from_millis(ms);
            if !requests.due(|_| true, None, now).is_empty() {
                times.push(ms);
                for &seq in requests.streams[&1].missing.keys() {
                    if !answers.iter().any(|a| a.1 == seq) {
                        answers.push((ms + 400, seq));
                    }
                }
            }
        }
        // At first every 100 ms; once answers are in, once in about 400 ms.
        let late: Vec<u64> = times
            .windows(2)
            .filter(|w| w[0] > 1_500)
            .map(|w| w[1] - w[0])
            .collect();
        assert!(late.iter().all(|gap| *gap >= 400), "{late:?}");
    }

    #[test]
    fn heavy_loss_is_told_from_light_and_does_not_flap() {
        let start = Instant::now();
        let mut requests = Requests::default();
        let mut changes = Vec::new();
        let mut heavy = false;
        // Every tenth lost for 4 s, then every fourth for 4 s, then none.
        for n in 0..2_000u64 {
            let ms = n * 10;
            let every = match ms {
                0..4_000 => 10,
                4_000..8_000 => 4,
                _ => u64::MAX,
            };
            let now = start + Duration::from_millis(ms);
            if n % every != 1 {
                requests.received(1, packet(n), now);
            }
            if requests.heavy_loss(now) != heavy {
                heavy = !heavy;
                changes.push(ms);
            }
        }
        let [on, off] = changes[..] else {
            panic!("{changes:?}")
        };
        assert!((4_000..6_000).contains(&on), "{on}");
        assert!((on + 5_000..11_000).contains(&off), "{off}");
    }

    #[test]
    fn nothing_that_nobody_is_shown_or_could_play() {
        let start = Instant::now();
        let mut requests = Requests::default();
        receive(&mut requests, start, 0, 0);
        receive(&mut requests, start, 0, 2);
        let now = start + Duration::from_millis(20);
        assert!(requests.due(|_| false, RTT, now).is_empty());
        assert!(asked(&mut requests, start, 2_400, 3_000).is_empty());
    }

    /// Bytes asked for as a percent of bytes received, when every other packet is lost and the
    /// resends never come.
    fn granted(emergency: bool) -> f64 {
        let start = Instant::now();
        let mut requests = Requests::default();
        requests.set_emergency(emergency);
        let (mut received, mut wanted) = (0, 0);
        for n in 0..2_000u64 {
            let ms = n * 5;
            receive(&mut requests, start, ms, n * 2);
            received += 1_000;
            if !asked(&mut requests, start, ms, ms + 5).is_empty() {
                wanted += requests.streams[&1].missing.len() * requests.streams[&1].bytes;
            }
        }
        100.0 * wanted as f64 / received as f64
    }

    #[test]
    fn requests_stay_within_their_share_of_what_is_received() {
        let (normal, emergency) = (granted(false), granted(true));
        assert!((30.0..45.0).contains(&normal), "{normal}");
        assert!(emergency > normal * 2.0 && emergency < 160.0, "{emergency}");
    }

    #[test]
    fn what_the_picture_needs_goes_first_when_there_is_not_room_for_all() {
        let start = Instant::now();
        let mut requests = Requests::default();
        // A link that keeps losing: a third stream missed a packet in each of three tenths.
        for n in 0..4 {
            let now = start + Duration::from_millis(n * 100);
            requests.received(3, packet(n * 2), now);
        }
        // Three packets of 10 kB missing on each of a high layer and the smallest one.
        let now = start + Duration::from_millis(400);
        for (id, rank) in [(1, 2), (2, 0)] {
            for seq in [0, 4] {
                let large = Arrived {
                    rank,
                    seq,
                    bytes: 10_000,
                    ..packet(seq)
                };
                requests.received(id, large, now);
            }
        }
        // 44 kB received: 18 kB of share and 16 kB of floor, room for one of the two.
        let wanted = |id| id != 3;
        let due = requests.due(wanted, RTT, now + Duration::from_millis(20));
        assert_eq!(due, [2]);
    }

    #[test]
    fn what_an_outage_took_is_asked_for_and_does_not_silence_what_is_lost_after_it() {
        let start = Instant::now();
        let mut requests = Requests::default();
        let mut times = Vec::new();
        // 160 kbit/s: a packet every 50 ms. 1.6 s lost at 4 s, and one more at 5.8 s.
        for n in 0..160u64 {
            let ms = n * 50;
            if !((80..112).contains(&n) || n == 116) {
                receive(&mut requests, start, ms, n);
            }
            times.extend(asked(&mut requests, start, ms, ms + 50));
        }
        assert!(
            times.iter().any(|ms| (5_600..5_700).contains(ms)),
            "{times:?}"
        );
        assert!(
            times.iter().any(|ms| (5_850..6_200).contains(ms)),
            "{times:?}"
        );
    }

    #[test]
    fn a_link_that_only_jitters_is_not_heavy_loss() {
        let start = Instant::now();
        let mut requests = Requests::default();
        // A packet every 10 ms, each up to 150 ms late, none lost.
        let mut arrivals: Vec<(u64, u64)> = (0..2_000u64)
            .map(|n| (n * 10 + n * 7_919 % 151, n))
            .collect();
        arrivals.sort_unstable();
        for (ms, n) in arrivals {
            let now = start + Duration::from_millis(ms);
            requests.received(1, packet(n), now);
            assert!(!requests.heavy_loss(now), "at {ms} ms");
        }
    }

    #[test]
    fn one_short_cut_is_not_heavy_loss() {
        let start = Instant::now();
        let mut requests = Requests::default();
        // 100 packets a second, nothing lost but 400 ms of them.
        for n in 0..2_000u64 {
            let now = start + Duration::from_millis(n * 10);
            if !(1_000..1_040).contains(&n) {
                requests.received(1, packet(n), now);
            }
            assert!(!requests.heavy_loss(now), "at {} ms", n * 10);
        }
    }
}
