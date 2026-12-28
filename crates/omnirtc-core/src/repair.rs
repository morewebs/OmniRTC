//! How much may be spent on repair for one receiver: resends, redundant copies and parity all
//! draw on the same budget, as a share of the media over the last two seconds, inside what the link
//! carries. Voice is served from its own allowance first; video gets what is left, what a
//! picture cannot do without before the rest.

use std::collections::HashMap;
use std::time::{Duration, Instant};

const BUCKET: Duration = Duration::from_millis(100);
/// The window is this many buckets: two seconds, so that a fade can be made good.
const BUCKETS: usize = 20;

/// What one mode allows, as shares of the media sent in the window.
struct Caps {
    /// Voice repair, of voice. Voice is small, and what must not be lost.
    voice: f64,
    /// Video resends, of video.
    video: f64,
    /// Parity, of video. It has a share of its own: it goes out before anything is lost, and
    /// only where the link has room, so it must not use up what resends and keyframes need.
    parity: f64,
    /// Everything together, of all media. Keyframes may reach up to here.
    total: f64,
}

/// Resending a share `p/(1-p)` of the video makes good a loss of `p`: 40% covers about 28%.
const NORMAL: Caps = Caps {
    // Four copies and their headers.
    voice: 4.5,
    video: 0.40,
    // One packet for every one of the base layer, which is most of the video.
    parity: 0.80,
    total: 0.50,
};
/// For links losing a quarter to half of everything, where every second request is for a
/// resend that was itself lost. Still bounded.
const EMERGENCY: Caps = Caps {
    // Six copies.
    voice: 7.0,
    video: 1.50,
    parity: 1.50,
    total: 1.50,
};
/// Allowed in the window on top of the share (64 kbit/s), so that a short burst or a keyframe
/// can be repaired when little is being sent. On top, because at low bitrates a share of the
/// media alone leaves the picture frozen far longer.
const FLOOR_BYTES: usize = 16_000;
/// Video may be resent up to this much in the window (512 kbit/s) however little video is sent.
/// A share of a small stream is too little to make its losses good: an AV1 screen of 100 kbit/s on
/// a link losing a third of everything was left with holes, and asked for keyframe after keyframe.
/// Only what is asked for is resent, so a clean link pays nothing, and it stays inside the link.
/// In real browsers at 30 % loss this took a VP8 camera from 40 % frozen to 1 %, and the screen
/// from 32 % to 1 %, with less sent in all: keyframes cost more than resends. Half did half.
const SMALL_STREAM_BYTES: usize = 128_000;
/// In an emergency a packet may be on its way more than once, but not twice in this long.
const AT_ONCE: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Sending again what was asked for.
    Resend,
    /// A redundant copy sent unasked.
    Copy,
    /// Parity or other protection sent unasked.
    Parity,
}

/// What is being protected, most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Voice,
    /// A keyframe: nothing after it decodes without it.
    Keyframe,
    /// A change to the shared screen. A still one changes by a hundred bytes at a time, and the
    /// picture stands from the first that is missing until a keyframe has crossed.
    Screen,
    /// The base temporal layer, which later frames depend on.
    Base,
    /// Layers nothing depends on: losing them costs smoothness, not the picture.
    Upper,
}

/// Running totals, for operators.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub resent_bytes: u64,
    pub copy_bytes: u64,
    pub parity_bytes: u64,
    /// Repair that was wanted and refused because the budget or the link was full.
    pub capped_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct Bucket {
    voice: usize,
    video: usize,
    voice_repair: usize,
    video_repair: usize,
    /// The part of it that went to changes of the shared screen.
    screen_repair: usize,
    parity: usize,
}

#[derive(Debug, Default)]
pub struct RepairBudget {
    buckets: [Bucket; BUCKETS],
    /// When the current bucket began, and which it is.
    turned: Option<Instant>,
    at: usize,
    emergency: bool,
    /// What the link carries; `None` is not known.
    link_bps: Option<u64>,
    totals: Totals,
}

impl RepairBudget {
    pub fn set_emergency(&mut self, on: bool) {
        self.emergency = on;
    }

    pub fn emergency(&self) -> bool {
        self.emergency
    }

    /// The receiver's bandwidth estimate, which repair and media together stay inside.
    pub fn set_link(&mut self, estimate_bps: u64) {
        self.link_bps = Some(estimate_bps);
    }

    /// Media sent for the first time.
    pub fn media(&mut self, voice: bool, bytes: usize, now: Instant) {
        self.turn(now);
        let bucket = &mut self.buckets[self.at];
        if voice {
            bucket.voice += bytes;
        } else {
            bucket.video += bytes;
        }
    }

    /// May `bytes` be spent? Yes also records them as spent.
    pub fn ask(
        &mut self,
        purpose: Purpose,
        priority: Priority,
        bytes: usize,
        now: Instant,
    ) -> bool {
        self.turn(now);
        let sum = self.sum();
        let caps = if self.emergency { EMERGENCY } else { NORMAL };
        let all = sum.voice_repair + sum.video_repair + bytes;
        let share = |of: usize, share: f64| (of as f64 * share) as usize;
        let within = if purpose == Purpose::Parity {
            sum.parity + bytes <= share(sum.video, caps.parity) + FLOOR_BYTES
        } else if priority == Priority::Voice {
            sum.voice_repair + bytes <= share(sum.voice, caps.voice) + FLOOR_BYTES / 8
        } else {
            let total = share(sum.voice + sum.video, caps.total);
            let video = share(sum.video, caps.video).min(total);
            let limit = match priority {
                Priority::Keyframe => Some(total),
                Priority::Screen | Priority::Base => Some(video),
                // Part of it stays free for what the picture depends on.
                _ => Some(video * 4 / 5),
            };
            // What a small stream may have regardless, part of it again kept from the upper layers.
            let least = match priority {
                Priority::Upper => SMALL_STREAM_BYTES * 4 / 5,
                _ => SMALL_STREAM_BYTES,
            };
            // Not where voice has already taken more than all of repair's share.
            let all_least = match sum.voice_repair > total + FLOOR_BYTES {
                true => 0,
                false => least,
            };
            limit.is_some_and(|limit| {
                all <= (total + FLOOR_BYTES).max(all_least)
                    && sum.video_repair + bytes <= (limit + FLOOR_BYTES).max(least)
            })
        };
        // Repair goes in what the media leaves of the estimate, and may always have a fifth of
        // it: a link filled by media still needs its losses made good, but no flood of them.
        // Video leaves part of that free, so that voice copies find room when they come, and
        // what video's repair has taken never counts against the fifth for voice.
        let fits = self.link_bps.is_none_or(|bps| {
            let window = BUCKET.as_millis() as u64 * BUCKETS as u64;
            let link = bps * window / 8_000;
            let room = link.saturating_sub((sum.voice + sum.video) as u64);
            let kept = if priority == Priority::Voice {
                0
            } else {
                (sum.voice as u64 / 2)
                    .min(link / 10)
                    .saturating_sub(sum.voice_repair as u64)
            };
            let own = priority == Priority::Voice && purpose != Purpose::Parity;
            (all + sum.parity) as u64 + kept <= room.max(link / 5)
                || (own && (sum.voice_repair + bytes) as u64 <= link / 5)
        });
        // A link that has just narrowed is full of what was sent before, and camera resends take the
        // fifth that repair may still have. A twentieth is the shared screen's own.
        let own = priority == Priority::Screen
            && purpose == Purpose::Resend
            && self.link_bps.is_some_and(|bps| {
                let window = BUCKET.as_millis() as u64 * BUCKETS as u64;
                (sum.screen_repair + bytes) as u64 <= bps * window / 8_000 / 20
            });
        if !(within && fits || own) {
            self.totals.capped_bytes += bytes as u64;
            return false;
        }
        let bucket = &mut self.buckets[self.at];
        if purpose == Purpose::Parity {
            bucket.parity += bytes;
        } else if priority == Priority::Voice {
            bucket.voice_repair += bytes;
        } else {
            bucket.video_repair += bytes;
            if priority == Priority::Screen {
                bucket.screen_repair += bytes;
            }
        }
        let total = match purpose {
            Purpose::Resend => &mut self.totals.resent_bytes,
            Purpose::Copy => &mut self.totals.copy_bytes,
            Purpose::Parity => &mut self.totals.parity_bytes,
        };
        *total += bytes as u64;
        true
    }

    /// The last refusal was of something refused before: what is wanted counts once, however
    /// often it is asked for.
    pub fn refused_again(&mut self, bytes: usize) {
        self.totals.capped_bytes -= bytes as u64;
    }

    pub fn totals(&self) -> Totals {
        self.totals
    }

    /// Repair as a percent of media over the last two seconds.
    pub fn percent(&mut self, now: Instant) -> f32 {
        self.turn(now);
        let sum = self.sum();
        let media = (sum.voice + sum.video).max(1);
        100.0 * (sum.voice_repair + sum.video_repair + sum.parity) as f32 / media as f32
    }

    fn turn(&mut self, now: Instant) {
        let turned = *self.turned.get_or_insert(now);
        let passed =
            (now.saturating_duration_since(turned).as_nanos() / BUCKET.as_nanos()) as usize;
        for _ in 0..passed.min(BUCKETS) {
            self.at = (self.at + 1) % BUCKETS;
            self.buckets[self.at] = Bucket::default();
        }
        if passed > 0 {
            self.turned = Some(turned + BUCKET * passed as u32);
        }
    }

    fn sum(&self) -> Bucket {
        self.buckets.iter().fold(Bucket::default(), |a, b| Bucket {
            voice: a.voice + b.voice,
            video: a.video + b.video,
            voice_repair: a.voice_repair + b.voice_repair,
            video_repair: a.video_repair + b.video_repair,
            screen_repair: a.screen_repair + b.screen_repair,
            parity: a.parity + b.parity,
        })
    }
}

/// Packets remembered per stream, as many as the resend cache holds.
const REMEMBERED: usize = 1_024;
/// Transport-wide numbers whose arrival is remembered.
const NUMBERS: usize = 4_096;
/// Video older than this is past waiting for: a receiver stuck for about this long asks for a
/// keyframe instead.
const PLAYABLE: Duration = Duration::from_millis(2_500);
/// Assumed until the round trip has been measured.
const ROUND_TRIP: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy)]
struct Sent {
    seq: u16,
    priority: Priority,
    born: Instant,
    /// Transport-wide number of the original and of the newest resend.
    numbers: [Option<u16>; 2],
    resent: Option<Instant>,
    asked: bool,
    refused: bool,
}

/// What to do about a resend that was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Send,
    /// The receiver has since reported it: it was only late.
    Arrived,
    /// Sent again less than a round trip ago; that one may still be on its way.
    TooSoon,
    /// First request on a link that reorders: it may only be late.
    Wait,
    /// Could no longer be played.
    Late,
    /// The budget or the link is full.
    Capped,
    /// Not remembered.
    Unknown,
}

/// Decides which of the resends a receiver asks for are worth sending.
#[derive(Debug, Default)]
pub struct Resends {
    streams: HashMap<u32, Vec<Option<Sent>>>,
    arrived: Vec<Option<u16>>,
}

impl Resends {
    /// A packet of `stream` was handed to be sent; `born` is when it reached us.
    pub fn sent(&mut self, stream: u32, seq: u16, priority: Priority, born: Instant) {
        let log = self
            .streams
            .entry(stream)
            .or_insert_with(|| vec![None; REMEMBERED]);
        log[usize::from(seq) % REMEMBERED] = Some(Sent {
            seq,
            priority,
            born,
            numbers: [None; 2],
            resent: None,
            asked: false,
            refused: false,
        });
    }

    /// `stream` is gone, and with it what was remembered of it.
    pub fn forget(&mut self, stream: u32) {
        self.streams.remove(&stream);
    }

    /// The transport-wide number it went out under.
    pub fn numbered(&mut self, stream: u32, seq: u16, number: u16) {
        if let Some(sent) = self.find(stream, seq) {
            sent.numbers[0] = Some(number);
        }
    }

    /// The receiver reported the packet with this transport-wide number.
    pub fn arrived(&mut self, number: u16) {
        self.arrived.resize(NUMBERS, None);
        self.arrived[usize::from(number) % NUMBERS] = Some(number);
    }

    /// May the packet be sent again, as `bytes` under `number`?
    ///
    /// On a `reordering` link, one that delivers out of order and has not been losing, a gap is
    /// more likely a late packet than a lost one, so only the second request for it is
    /// answered; by then the receiver's report of the late one has usually come in. In an
    /// emergency, a listener that is `losing` much has every request answered; the others are
    /// served as usual, so that turning it on for everyone wastes nothing on them.
    #[allow(clippy::too_many_arguments)]
    pub fn request(
        &mut self,
        stream: u32,
        seq: u16,
        number: Option<u16>,
        bytes: usize,
        round_trip: Option<Duration>,
        reordering: bool,
        losing: bool,
        budget: &mut RepairBudget,
        now: Instant,
    ) -> Verdict {
        let round_trip = round_trip
            .unwrap_or(ROUND_TRIP)
            .clamp(Duration::from_millis(20), Duration::from_secs(1));
        let Some(sent) = self.find(stream, seq).copied() else {
            return Verdict::Unknown;
        };
        let reported = |n: u16| {
            self.arrived
                .get(usize::from(n) % NUMBERS)
                .is_some_and(|a| *a == Some(n))
        };
        if sent.numbers.into_iter().flatten().any(reported) {
            return Verdict::Arrived;
        }
        // A receiver asking again a round trip later did not get the last one. In an emergency
        // a second copy is sent after the first at once, as cover against losing that one.
        let eager = budget.emergency() && losing;
        let apart = if eager { AT_ONCE } else { round_trip * 9 / 10 };
        if sent
            .resent
            .is_some_and(|at| now.saturating_duration_since(at) < apart)
        {
            return Verdict::TooSoon;
        }
        if now.saturating_duration_since(sent.born) + round_trip / 2 > PLAYABLE {
            return Verdict::Late;
        }
        if reordering && !eager && !sent.asked {
            if let Some(sent) = self.find(stream, seq) {
                sent.asked = true;
            }
            return Verdict::Wait;
        }
        if !budget.ask(Purpose::Resend, sent.priority, bytes, now) {
            if sent.refused {
                budget.refused_again(bytes);
            }
            if let Some(sent) = self.find(stream, seq) {
                sent.refused = true;
            }
            return Verdict::Capped;
        }
        if let Some(sent) = self.find(stream, seq) {
            sent.resent = Some(now);
            sent.numbers[1] = number;
        }
        Verdict::Send
    }

    fn find(&mut self, stream: u32, seq: u16) -> Option<&mut Sent> {
        self.streams
            .get_mut(&stream)?
            .get_mut(usize::from(seq) % REMEMBERED)?
            .as_mut()
            .filter(|sent| sent.seq == seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ask for far more than is allowed for 10 s of steady media; the percent granted.
    fn granted(emergency: bool, priority: Priority, voice: usize, video: usize) -> f64 {
        let start = Instant::now();
        let mut budget = RepairBudget::default();
        budget.set_emergency(emergency);
        let (mut media, mut spent) = (0, 0);
        for ms in (0..10_000).step_by(10) {
            let now = start + Duration::from_millis(ms);
            budget.media(true, voice, now);
            budget.media(false, video, now);
            media += voice + video;
            for _ in 0..20 {
                if budget.ask(Purpose::Resend, priority, 200, now) {
                    spent += 200;
                }
            }
        }
        100.0 * spent as f64 / media as f64
    }

    #[test]
    fn repair_stays_at_its_share_and_emergency_raises_it() {
        // 1.6 Mbit/s of video: the floor is a small part of the share.
        for (priority, normal, emergency) in [
            (Priority::Keyframe, 50.0, 150.0),
            (Priority::Base, 40.0, 150.0),
            (Priority::Upper, 32.0, 120.0),
        ] {
            for (on, share) in [(false, normal), (true, emergency)] {
                let got = granted(on, priority, 0, 2_000);
                assert!(
                    (share - 2.0..share + 6.0).contains(&got),
                    "{priority:?} {got}"
                );
            }
        }
        let got = granted(false, Priority::Voice, 60, 0);
        assert!((440.0..490.0).contains(&got), "{got}");
    }

    #[test]
    fn video_gets_what_voice_left_of_the_total() {
        let start = Instant::now();
        let mut budget = RepairBudget::default();
        budget.media(true, 20_000, start);
        budget.media(false, 40_000, start);
        // Voice takes more than the total share of all media.
        assert!(budget.ask(Purpose::Copy, Priority::Voice, 60_000, start));
        assert!(!budget.ask(Purpose::Resend, Priority::Keyframe, 100, start));
        assert_eq!(budget.totals().copy_bytes, 60_000);
        assert_eq!(budget.totals().capped_bytes, 100);
    }

    /// 100 kbit/s of video on a link losing a third: every second packet sent is wanted again.
    #[test]
    fn a_small_stream_is_repaired_past_its_share() {
        let got = granted(false, Priority::Base, 0, 125);
        assert!((440.0..600.0).contains(&got), "{got}");
    }

    #[test]
    fn the_floor_repairs_a_burst_when_little_is_sent_and_refills() {
        let start = Instant::now();
        let mut budget = RepairBudget::default();
        budget.media(false, 500, start);
        let burst = (0..200)
            .filter(|_| budget.ask(Purpose::Resend, Priority::Base, 1_100, start))
            .count();
        assert_eq!(burst, 116);
        let later = start + Duration::from_millis(2_050);
        assert!(budget.ask(Purpose::Resend, Priority::Base, 1_100, later));
    }

    #[test]
    fn video_resends_cannot_use_up_what_voice_may_have() {
        let start = Instant::now();
        let mut budget = RepairBudget::default();
        // 2.4 Mbit/s, 600 kB in the window: video fills most of it and loses half.
        budget.set_link(2_400_000);
        budget.media(true, 20_000, start);
        budget.media(false, 400_000, start);
        while budget.ask(Purpose::Resend, Priority::Base, 1_000, start) {}
        let copies = (0..200)
            .filter(|_| budget.ask(Purpose::Copy, Priority::Voice, 1_000, start))
            .count();
        // All four copies and a half of 20 kB, and the 2 kB on top.
        assert_eq!(copies, 92);
    }

    #[test]
    fn a_change_of_the_screen_is_made_good_on_a_link_that_has_just_narrowed() {
        let now = Instant::now();
        let mut budget = RepairBudget::default();
        budget.media(false, 600_000, now);
        budget.set_link(300_000);
        while budget.ask(Purpose::Resend, Priority::Base, 1_000, now) {}
        let changes = (0..100)
            .filter(|_| budget.ask(Purpose::Resend, Priority::Screen, 125, now))
            .count();
        // A twentieth of the 75 kB that the link carries in the window.
        assert_eq!(changes, 30);
        assert!(!budget.ask(Purpose::Resend, Priority::Base, 125, now));
    }

    #[test]
    fn a_resend_goes_once_a_round_trip_and_only_while_it_can_be_played() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let rtt = Some(Duration::from_millis(200));
        let mut budget = RepairBudget::default();
        let mut resends = Resends::default();
        for seq in 0..3 {
            resends.sent(7, seq, Priority::Base, start);
            resends.numbered(7, seq, seq);
        }
        let mut ask = |resends: &mut Resends, seq, number, ms| {
            budget.media(false, 1_000, at(ms));
            resends.request(
                7,
                seq,
                Some(number),
                1_000,
                rtt,
                false,
                false,
                &mut budget,
                at(ms),
            )
        };
        assert_eq!(ask(&mut resends, 0, 10, 150), Verdict::Send);
        assert_eq!(ask(&mut resends, 0, 11, 200), Verdict::TooSoon);
        assert_eq!(ask(&mut resends, 0, 12, 340), Verdict::Send);
        // The second resend arrived, and so did the original of packet 1.
        resends.arrived(12);
        resends.arrived(1);
        assert_eq!(ask(&mut resends, 0, 13, 600), Verdict::Arrived);
        assert_eq!(ask(&mut resends, 1, 14, 600), Verdict::Arrived);
        assert_eq!(ask(&mut resends, 2, 15, 2_450), Verdict::Late);
        assert_eq!(ask(&mut resends, 9, 16, 2_450), Verdict::Unknown);
    }

    #[test]
    fn a_stream_that_is_gone_leaves_nothing_behind() {
        let mut resends = Resends::default();
        resends.sent(7, 0, Priority::Base, Instant::now());
        resends.sent(8, 0, Priority::Base, Instant::now());
        resends.forget(7);
        assert_eq!(resends.streams.keys().collect::<Vec<_>>(), [&8]);
    }

    #[test]
    fn a_link_that_only_reorders_is_asked_twice_before_a_resend() {
        let now = Instant::now();
        let mut budget = RepairBudget::default();
        let mut resends = Resends::default();
        for seq in 0..2 {
            resends.sent(7, seq, Priority::Base, now);
            resends.numbered(7, seq, seq);
        }
        let mut ask = |resends: &mut Resends, seq| {
            resends.request(7, seq, None, 1_000, None, true, false, &mut budget, now)
        };
        assert_eq!(ask(&mut resends, 0), Verdict::Wait);
        assert_eq!(ask(&mut resends, 1), Verdict::Wait);
        // Packet 0 was only late; packet 1 is really gone.
        resends.arrived(0);
        assert_eq!(ask(&mut resends, 0), Verdict::Arrived);
        assert_eq!(ask(&mut resends, 1), Verdict::Send);
    }

    #[test]
    fn nothing_that_does_not_fit_the_link() {
        let start = Instant::now();
        let mut budget = RepairBudget::default();
        budget.set_link(80_000);
        // Two seconds of this link are 20 000 bytes: media has filled all but 5 000.
        budget.media(false, 15_000, start);
        assert!(budget.ask(Purpose::Resend, Priority::Keyframe, 5_000, start));
        assert!(!budget.ask(Purpose::Resend, Priority::Keyframe, 1_000, start));
        // Filled altogether, a fifth is still for repair.
        budget.media(false, 10_000, start);
        assert!(!budget.ask(Purpose::Resend, Priority::Keyframe, 500, start));
        let mut budget = RepairBudget::default();
        budget.set_link(80_000);
        budget.media(false, 30_000, start);
        assert!(budget.ask(Purpose::Resend, Priority::Keyframe, 3_500, start));
        assert!(budget.ask(Purpose::Resend, Priority::Keyframe, 500, start));
        assert!(!budget.ask(Purpose::Resend, Priority::Keyframe, 500, start));
    }

    #[test]
    fn voice_is_served_first_on_a_link_the_video_fills() {
        let now = Instant::now();
        let mut budget = RepairBudget::default();
        budget.set_link(300_000);
        budget.media(true, 8_000, now);
        budget.media(false, 60_000, now);
        // Video resends come first in time and take what repair the link has.
        while budget.ask(Purpose::Resend, Priority::Base, 1_000, now) {}
        assert!(budget.ask(Purpose::Copy, Priority::Voice, 160, now));
        // Nor does it when the media alone has filled the link.
        budget.media(false, 20_000, now);
        assert!(budget.ask(Purpose::Copy, Priority::Voice, 160, now));
    }

    #[test]
    fn an_emergency_answers_every_request_and_counts_a_refusal_once() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let rtt = Some(Duration::from_millis(300));
        let mut budget = RepairBudget::default();
        budget.set_emergency(true);
        budget.media(false, 10_000, start);
        let mut resends = Resends::default();
        resends.sent(7, 0, Priority::Base, start);
        // In an emergency a listener losing much is not made to ask twice, reordering or not.
        let ask = |resends: &mut Resends, budget: &mut RepairBudget, losing, ms| {
            let reordering = budget.emergency();
            resends.request(7, 0, None, 1_000, rtt, reordering, losing, budget, at(ms))
        };
        assert_eq!(ask(&mut resends, &mut budget, true, 300), Verdict::Send);
        assert_eq!(ask(&mut resends, &mut budget, true, 310), Verdict::TooSoon);
        assert_eq!(ask(&mut resends, &mut budget, true, 400), Verdict::Send);
        // One that is not losing is served as ever.
        assert_eq!(ask(&mut resends, &mut budget, false, 500), Verdict::TooSoon);
        budget.set_emergency(false);
        budget.set_link(0);
        assert_eq!(ask(&mut resends, &mut budget, false, 700), Verdict::Capped);
        assert_eq!(ask(&mut resends, &mut budget, false, 800), Verdict::Capped);
        assert_eq!(budget.totals().capped_bytes, 1_000);
    }
}
