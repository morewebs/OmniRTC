//! The server's side of rationing voice (see [`omnirtc_core::ration`]): what each microphone
//! sends, which speakers a starved listener takes, and the frames waiting to share a packet.

use crate::rewind::Lateness;
use std::time::{Duration, Instant};

use omnirtc_core::opus;
use omnirtc_core::ration::{Plan, Ration};
use omnirtc_core::red::{self, Frame, History};
use str0m::rtp::ExtensionValues;

use crate::forward::Forward;
use crate::room::MAX_PAYLOAD;

/// A microphone silent this long takes no room.
const SENDING: Duration = Duration::from_secs(1);
/// Loss met with a queue this long is taken for overflow, not for a radio fading.
const OVERFLOW_QUEUE_MS: f64 = 30.0;
/// How long the estimator's loss figure looks back.
const LOSS_WINDOW: Duration = Duration::from_secs(3);
const RUNS_REMEMBERED: Duration = Duration::from_secs(30);
/// What a voice is taken to cost until somebody has been heard talking.
const VOICE_BPS: u64 = 24_000;

/// Which earlier frames to repeat for a listener, `fit` being how many copies of every voice the
/// link has room for: those of [`red::copies_for`], but where not all of them go, a run of loss
/// takes the neighbouring copy with it, so the one farthest back comes first.
fn copies(loss: f32, burst: usize, congested: bool, emergency: bool, fit: usize) -> Vec<u64> {
    // In an emergency the number of copies is what counts, on a link that looks full too.
    if emergency && loss > 0.15 {
        let all = red::copies_for(loss, burst, congested, true);
        return all.iter().copied().take(fit).collect();
    }
    let bursty = burst >= 4 && loss > 0.02;
    let full = red::copies_for(loss, burst, false, false);
    let order: &[u64] = match bursty {
        true => &[12, 1, 2, 3],
        false => full,
    };
    // A full link gets one at most: its drops are partly its own queue, which copies deepen, and
    // without a run that means none until the loss is more than a stray packet.
    let most = match congested {
        true if bursty => 1,
        true => usize::from(loss > 0.05),
        false => full.len(),
    };
    order.iter().copied().take(fit.min(most)).collect()
}

/// Past this share of packets lost here and there, voice leaves three times (see [`Listening::thrice`]),
/// and it goes on doing so until the share is under the second.
const THRICE_LOSS: f32 = 0.15;
const ONCE_LOSS: f32 = 0.12;
/// Those packets are left out of what tells the loss, their reports speaking of any of the three.
/// Where fewer other packets than this were reported of late, one voice packet in five leaves once.
const LOSS_SAMPLE: usize = 60;
/// How long the loss has to last: the few reports a call begins with read high by chance, while
/// the estimate still says nothing of the link.
const THRICE_AFTER: Duration = Duration::from_secs(2);
/// A link estimated below this is left as it is.
const THRICE_BPS: u64 = 500_000;

/// Whether the voice packet numbered `written` leaves only once after all, to tell what the link
/// loses: see [`LOSS_SAMPLE`].
pub(crate) fn probes(written: u64, sample: usize) -> bool {
    sample < LOSS_SAMPLE && written.is_multiple_of(5)
}

/// Under light loss the copies of one voice may take this part of a link, and one copy always may.
/// More of them on a narrow link leave no room for the pictures, and repair next to nothing that
/// one does not.
const COPIES_SHARE: u64 = 8;

/// One published microphone.
#[derive(Default)]
pub(crate) struct Microphone {
    pub history: History,
    /// The sound it sends, without headers or copies.
    pub bps: f64,
    pub heard: Option<Instant>,
    /// Its packets say how loud they are. Without that it always counts as speaking.
    pub levelled: bool,
    /// The client's voice channel: its packets are all forwarded, and none of them share. They
    /// are not single frames, and the client takes a voice that is held back for a broken media
    /// path and fetches it over the relay, which would bring it a second time.
    pub channel: bool,
    /// How late its packets arrive (see `rewind`).
    pub timing: Lateness,
}

impl Microphone {
    pub fn measure(&mut self, frame: &[u8], now: Instant) {
        let ticks = opus::single_ticks(frame).unwrap_or(960);
        let bps = frame.len() as f64 * 8.0 * 48_000.0 / f64::from(ticks);
        self.channel = red::carries_repair(frame);
        self.bps += (bps - self.bps) * if self.heard.is_none() { 1.0 } else { 0.05 };
        self.heard = Some(now);
    }

    pub fn sending(&self, now: Instant) -> bool {
        self.heard
            .is_some_and(|at| now.saturating_duration_since(at) < SENDING)
    }
}

/// How one listener is being served.
pub(crate) struct Listening {
    ration: Ration,
    pub plan: Plan,
    /// The sound of one voice, as last heard from somebody talking. A muted microphone sends
    /// next to nothing and says nothing about what talk costs.
    voice_bps: u64,
    /// Copies of earlier frames that still fit beside what the plan takes.
    pub copies: usize,
    /// Copies of one voice that are a small part of the link.
    small: usize,
    /// When a queue last stood or the link was full.
    queued: Option<Instant>,
    /// When the link last lost a run of packets.
    ran: Option<Instant>,
    /// Since when the link has lost much here and there.
    heavy: Option<Instant>,
    /// The speakers being forwarded while only speakers are.
    chosen: Vec<String>,
}

impl Default for Listening {
    fn default() -> Self {
        Listening {
            ration: Ration::default(),
            plan: Plan::default(),
            voice_bps: VOICE_BPS,
            copies: usize::MAX,
            small: usize::MAX,
            ran: None,
            queued: None,
            heavy: None,
            chosen: Vec::new(),
        }
    }
}

impl Listening {
    /// A queue stood or the link was full in the last few seconds: what drops is overflow.
    pub fn full(&self, now: Instant) -> bool {
        self.queued
            .is_some_and(|at| now.saturating_duration_since(at) < LOSS_WINDOW)
    }

    /// Whether each voice packet to this listener leaves three times at once, byte for byte. A copy
    /// in a later packet repairs no sooner than that packet, and the browser holds all sound back
    /// for as long as its repairs come late; sending at once repairs without waiting, and the far
    /// copy and the one before are then all that later packets need to carry ([`Self::fewer`]).
    /// Only for heavy loss scattered over a link with room: a run of loss takes all three, and a
    /// full link drops more for it.
    pub fn thrice(&mut self, scattered: f32, link_bps: u64, now: Instant) -> bool {
        if self.full(now) || link_bps < THRICE_BPS || scattered < ONCE_LOSS {
            self.heavy = None;
        } else if scattered > THRICE_LOSS {
            self.heavy.get_or_insert(now);
        }
        self.copies > 1
            && self
                .heavy
                .is_some_and(|at| now.saturating_duration_since(at) >= THRICE_AFTER)
    }

    /// The copies a packet that leaves three times still carries: the two before, the second for
    /// when two packets in a row are lost whole, and the far one, which a run of loss leaves.
    pub fn fewer(copies: &mut Vec<u64>) {
        copies.retain(|&back| matches!(back, 1 | 2 | 12));
    }

    /// What the link carries, for [`Listening::repeats`].
    pub fn link(&mut self, link_bps: u64) {
        let copies = link_bps / COPIES_SHARE / self.voice_bps.max(1);
        self.small = usize::try_from(copies).map_or(usize::MAX, |copies| copies.max(1));
    }

    /// The link has been proven good: see [`Ration::release`].
    pub fn release(&mut self) {
        self.ration.release();
    }

    /// `room` is what voice may take of this listener's link, `sending` how many microphones
    /// are open and `spoken` the sound of each that is being spoken into.
    pub fn update(&mut self, room: u64, sending: usize, spoken: &[u64], lossy: bool, now: Instant) {
        let talking = spoken.len();
        if let Some(mean) = spoken.iter().sum::<u64>().checked_div(talking as u64) {
            self.voice_bps = mean;
        }
        let bps = self.voice_bps;
        self.plan = self.ration.update(room, sending, talking, bps, lossy, now);
        let streams = match self.plan.everyone {
            true => sending,
            false => talking.min(self.plan.speakers),
        };
        self.copies = room
            .saturating_sub(self.plan.cost_bps)
            .checked_div(streams as u64 * bps)
            .map_or(usize::MAX, |copies| copies as usize);
    }

    /// Which earlier frames go with each frame of a voice.
    pub fn repeats(
        &mut self,
        mut loss: f32,
        mut burst: usize,
        congested: bool,
        emergency: bool,
        queue_ms: f64,
        now: Instant,
    ) -> Vec<u64> {
        // Runs of loss come with quiet seconds in between, and the next one is not announced:
        // a link that had one stays protected for a while.
        // Not on a full link or behind a queue: what drops then is overflow, not the radio.
        if queue_ms > OVERFLOW_QUEUE_MS || congested {
            self.queued = Some(now);
        }
        if burst >= 4 && loss > 0.02 && !self.full(now) {
            self.ran = Some(now);
        }
        if self
            .ran
            .is_some_and(|at| now.saturating_duration_since(at) < RUNS_REMEMBERED)
        {
            (loss, burst) = (loss.max(0.03), burst.max(4));
        }
        // Under heavy loss speech comes first, whatever the link: one copy leaves too much lost.
        let fit = match loss > THRICE_LOSS {
            true => self.copies,
            false => self.copies.min(self.small),
        };
        copies(loss, burst, congested, emergency, fit)
    }

    /// Whether `publisher` is forwarded, `talking` being everyone else now speaking, loudest
    /// first. A speaker keeps the place until falling silent, so that voices are not cut off.
    pub fn takes(&mut self, publisher: &str, talking: &[&str]) -> bool {
        self.chosen.retain(|c| talking.contains(&c.as_str()));
        for name in talking {
            if self.chosen.len() >= self.plan.speakers {
                break;
            }
            if !self.chosen.iter().any(|c| c == name) {
                self.chosen.push(name.to_string());
            }
        }
        self.chosen.truncate(self.plan.speakers);
        self.chosen.iter().any(|c| c == publisher)
    }
}

/// One packet to send, numbered as the publisher numbers it.
pub(crate) struct Packed {
    pub frame: Frame,
    pub marker: bool,
    pub ext: ExtensionValues,
    pub received_at: Instant,
    /// The numbers of the other frames inside.
    others: Vec<u64>,
}

impl Packed {
    /// Give this packet its place in the listener's numbering; the other frames take none.
    pub fn number(&self, forward: &mut Forward, now: Instant) -> (u64, u32) {
        let numbered = forward.audio(self.frame.seq, self.frame.timestamp, now);
        for &seq in &self.others {
            forward.drop_audio(seq);
        }
        numbered
    }
}

struct Waiting {
    frame: Frame,
    marker: bool,
    ext: ExtensionValues,
    received_at: Instant,
    since: Instant,
}

/// Whether `frame` was spoken no later than the one at `timestamp`.
fn before(frame: &Frame, timestamp: u32) -> bool {
    timestamp.wrapping_sub(frame.timestamp) < u32::MAX / 2
}

/// The frames as one packet.
fn packed(waiting: &[Waiting]) -> Option<Packed> {
    let mut rest = waiting.iter();
    let first = rest.next()?;
    let data = match waiting.len() {
        1 => first.frame.data.clone(),
        _ => {
            let parts: Vec<&[u8]> = waiting.iter().map(|w| &w.frame.data[..]).collect();
            opus::join(&parts)?
        }
    };
    Some(Packed {
        frame: Frame {
            data,
            ..first.frame.clone()
        },
        marker: first.marker,
        ext: first.ext.clone(),
        received_at: first.received_at,
        others: rest.map(|w| w.frame.seq).collect(),
    })
}

/// Frames of one speaker waiting to leave for one listener in one packet.
#[derive(Default)]
pub(crate) struct Bundle {
    waiting: Vec<Waiting>,
    newest: Option<u32>,
    /// The packet sent before, for repeating on a lossy link.
    last: Option<Frame>,
}

impl Bundle {
    /// Take one single-frame packet. Returns the packets that are now ready.
    #[allow(clippy::too_many_arguments)]
    pub fn push(
        &mut self,
        frames: usize,
        frame: &Frame,
        marker: bool,
        ext: ExtensionValues,
        received_at: Instant,
        now: Instant,
    ) -> Vec<Packed> {
        let mut ready = Vec::new();
        let waiting = Waiting {
            frame: frame.clone(),
            marker,
            ext,
            received_at,
            since: now,
        };
        // Overtaken on the way, or recovered late: it has missed its packet, so it goes alone.
        if self.newest.is_some_and(|newest| before(frame, newest)) {
            ready.extend(packed(&[waiting]));
            return ready;
        }
        let ticks = opus::frame_ticks(frame.data.first().copied().unwrap_or(0));
        let follows = self.waiting.last().is_some_and(|w| {
            w.frame.timestamp.wrapping_add(ticks) == frame.timestamp
                && w.frame.data.first() == frame.data.first()
        });
        // Joined, they must still be small enough to send (each adds at most 2 bytes of length).
        let held: usize = self.waiting.iter().map(|w| w.frame.data.len() + 2).sum();
        if !follows || held + frame.data.len() + 2 > MAX_PAYLOAD {
            ready.extend(self.flush());
        }
        self.newest = Some(frame.timestamp);
        self.waiting.push(waiting);
        if self.waiting.len() as u32 * ticks >= frames as u32 * 960 {
            ready.extend(self.flush());
        }
        ready
    }

    /// Whether frames have waited longer than the packet was going to take to fill.
    pub fn overdue(&self, frames: usize, now: Instant) -> bool {
        let limit = Duration::from_millis(20 * frames as u64 + 10);
        self.waiting
            .first()
            .is_some_and(|w| now.saturating_duration_since(w.since) >= limit)
    }

    /// Whatever is waiting, as one packet.
    pub fn flush(&mut self) -> Option<Packed> {
        packed(&std::mem::take(&mut self.waiting))
    }

    /// What repeating the packet before would add.
    pub fn last_len(&self) -> Option<usize> {
        self.last.as_ref().map(|last| last.data.len())
    }

    /// The payload of `frame`, sent as number `seq`, with the packet before it repeated.
    pub fn repeat(&mut self, opus_pt: u8, seq: u64, frame: &Frame, copy: bool) -> Option<Vec<u8>> {
        // A late frame has no earlier one to take along.
        if self
            .last
            .as_ref()
            .is_some_and(|last| before(frame, last.timestamp))
        {
            return None;
        }
        let now = Frame {
            seq,
            ..frame.clone()
        };
        let before = self.last.replace(now.clone()).filter(|_| copy)?;
        let mut history = History::default();
        history.insert(Frame {
            seq: seq.checked_sub(1)?,
            ..before
        });
        Some(red::build(opus_pt, &now, &history, &[1]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrow_link_gets_one_copy_and_a_wide_one_all_of_them() {
        let now = Instant::now();
        let mut listening = Listening::default();
        let repeats = |listening: &mut Listening, loss| {
            listening.repeats(loss, 1, false, false, 0.0, now).len()
        };
        listening.link(300_000);
        assert_eq!(repeats(&mut listening, 0.1), 1);
        listening.link(2_000_000);
        assert_eq!(repeats(&mut listening, 0.1), 3);
        listening.link(300_000);
        assert_eq!(repeats(&mut listening, 0.3), 4);
    }

    #[test]
    fn only_lasting_heavy_scattered_loss_on_a_link_with_room_sends_voice_three_times() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut radio = Listening::default();
        assert!(!radio.thrice(0.2, 800_000, at(0)));
        assert!(radio.thrice(0.2, 800_000, at(2_000)));
        // A dip does not end it, light loss does, and it takes as long to start again.
        assert!(radio.thrice(0.13, 800_000, at(2_100)));
        assert!(!radio.thrice(0.1, 800_000, at(2_200)));
        assert!(!radio.thrice(0.2, 800_000, at(2_300)));
        let mut light = Listening::default();
        let mut narrow = Listening::default();
        let mut full = Listening::default();
        full.repeats(0.2, 1, false, false, 450.0, at(0));
        for ms in [0, 2_500] {
            assert!(!light.thrice(0.14, 800_000, at(ms)));
            assert!(!narrow.thrice(0.3, 300_000, at(ms)));
            assert!(!full.thrice(0.3, 800_000, at(ms)));
        }
    }

    #[test]
    fn a_packet_sent_three_times_carries_the_near_and_far_copies_and_few_go_once() {
        let mut copies = vec![12, 1, 2, 3];
        Listening::fewer(&mut copies);
        assert_eq!(copies, [12, 1, 2]);
        // With video reported of, every voice packet goes three times; alone, one in five once.
        assert!(!probes(5, 200));
        assert!(probes(5, 10));
        assert!(!probes(6, 10));
    }

    #[test]
    fn frames_that_share_a_packet_never_outgrow_what_can_be_sent() {
        let now = Instant::now();
        let mut bundle = Bundle::default();
        let mut sent = Vec::new();
        for seq in 0..12 {
            // 20 ms of fullband Opus in one frame.
            let mut data = vec![0; 1_200];
            data[0] = 0xF8;
            let frame = Frame {
                seq,
                timestamp: seq as u32 * 960,
                data,
            };
            sent.extend(bundle.push(6, &frame, false, ExtensionValues::default(), now, now));
        }
        sent.extend(bundle.flush());
        assert!(sent.len() > 1);
        assert!(sent.iter().all(|p| p.frame.data.len() <= MAX_PAYLOAD));
    }

    #[test]
    fn a_frame_that_was_overtaken_is_sent_alone() {
        let now = Instant::now();
        let mut bundle = Bundle::default();
        let mut push = |n: u64| {
            // 20 ms of fullband sound, one frame to the packet.
            let frame = Frame {
                seq: n,
                timestamp: n as u32 * 960,
                data: vec![0x78, n as u8],
            };
            let ext = ExtensionValues::default();
            let sent = bundle.push(2, &frame, false, ext, now, now);
            sent.iter().map(|p| p.frame.seq).collect::<Vec<_>>()
        };
        assert_eq!(push(1), []);
        // 2 is late: 1 cannot share with 3.
        assert_eq!(push(3), [1]);
        assert_eq!(push(2), [2]);
        assert_eq!(push(4), [3]);
    }

    #[test]
    fn a_place_passes_on_only_when_its_speaker_falls_silent() {
        let mut listening = Listening::default();
        listening.plan.speakers = 2;
        assert!(listening.takes("a", &["a", "b", "c"]));
        assert!(listening.takes("b", &["a", "b", "c"]));
        // Louder than both, but nobody is cut off for it.
        assert!(!listening.takes("c", &["c", "a", "b"]));
        // The first one stops: the place is taken at once.
        assert!(listening.takes("c", &["c", "b"]));
        assert!(!listening.takes("a", &["a", "c", "b"]));
    }

    #[test]
    fn where_not_every_copy_goes_a_run_of_loss_is_met_from_far_back() {
        // With room for all of them, the usual ones.
        assert_eq!(
            copies(0.1, 1, false, false, 9),
            red::copies_for(0.1, 1, false, false)
        );
        assert_eq!(copies(0.05, 8, false, false, 9).len(), 4);
        // Runs take the neighbour along, so the far copy comes first.
        assert_eq!(copies(0.05, 8, false, false, 1), [12]);
        assert_eq!(copies(0.05, 8, false, false, 0), []);
        // A full link: one at most, and none for a stray packet.
        assert_eq!(copies(0.3, 1, true, false, 9), [1]);
        assert_eq!(copies(0.3, 8, true, false, 9), [12]);
        assert_eq!(copies(0.03, 1, true, false, 9), []);
        // An emergency sends them on a link that looks full too, as many as fit.
        assert_eq!(copies(0.5, 1, true, true, 9).len(), 6);
        assert_eq!(copies(0.5, 1, true, true, 2), [1, 2]);
    }

    #[test]
    fn a_link_that_lost_a_run_stays_protected_but_not_one_that_only_overflowed() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let repeats = |listening: &mut Listening, loss, burst, queue_ms, s| {
            listening.repeats(loss, burst, false, false, queue_ms, at(s))
        };
        let mut radio = Listening::default();
        assert_eq!(repeats(&mut radio, 0.0, 0, 0.0, 0), []);
        assert!(repeats(&mut radio, 0.1, 8, 0.0, 1).contains(&12));
        // The quiet seconds between two fades.
        assert!(repeats(&mut radio, 0.0, 0, 0.0, 20).contains(&12));
        assert_eq!(repeats(&mut radio, 0.0, 0, 0.0, 40), []);
        let mut full = Listening::default();
        repeats(&mut full, 0.1, 8, 450.0, 1);
        // The queue has drained, the loss is still in the estimator's figure.
        repeats(&mut full, 0.1, 8, 0.0, 2);
        assert_eq!(repeats(&mut full, 0.0, 0, 0.0, 20), []);
    }
}
