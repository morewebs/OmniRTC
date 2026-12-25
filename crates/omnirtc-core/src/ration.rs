//! What one listener gets of the voices when its link cannot carry all of them as they are.
//! In order: the open microphones nobody speaks into are left out, then frames are sent two and
//! three to a packet, then only the loudest speakers are forwarded. Nothing is transcoded.

use std::time::{Duration, Instant};

/// IP, UDP, RTP with its extensions and the SRTP tag, in bits per second at 50 packets a second.
pub const HEADERS_BPS: u64 = 70 * 8 * 50;
const FIRST_HOLD: Duration = Duration::from_secs(4);
const MAX_HOLD: Duration = Duration::from_secs(60);
/// Tightening again this soon after relaxing means it did not fit.
const FAILED_WITHIN: Duration = Duration::from_secs(8);
const LAST: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// Everyone's packets go on, silent ones too.
    pub everyone: bool,
    /// Frames to a packet.
    pub frames: usize,
    /// At most this many speakers.
    pub speakers: usize,
    /// What that takes on the link, without copies.
    pub cost_bps: u64,
}

impl Default for Plan {
    fn default() -> Self {
        Plan {
            everyone: true,
            frames: 1,
            speakers: usize::MAX,
            cost_bps: 0,
        }
    }
}

#[derive(Debug)]
pub struct Ration {
    step: u8,
    hold: Duration,
    changed: Option<Instant>,
    relaxed: Option<Instant>,
}

impl Default for Ration {
    fn default() -> Self {
        Ration {
            step: 0,
            hold: FIRST_HOLD,
            changed: None,
            relaxed: None,
        }
    }
}

fn plan(step: u8, room: u64, sending: usize, talking: usize, voice_bps: u64) -> Plan {
    let frames = usize::from(step.max(1));
    let one = HEADERS_BPS / frames as u64 + voice_bps;
    let speakers = if step == LAST {
        (room / one).max(1) as usize
    } else {
        usize::MAX
    };
    let streams = match step {
        0 => sending,
        _ => talking.max(1).min(speakers),
    };
    Plan {
        everyone: step == 0,
        frames,
        speakers,
        cost_bps: one * streams as u64,
    }
}

impl Ration {
    /// The link has been proven good: the next rounds go back to what fits, without waiting.
    pub fn release(&mut self) {
        (self.hold, self.changed, self.relaxed) = (Duration::ZERO, None, None);
    }

    /// `room` is what voice may take of the link, `sending` how many microphones are open,
    /// `talking` how many of them are being spoken into, `voice_bps` the sound of one. On a
    /// `lossy` link packets are made longer to leave room for repeating each once.
    pub fn update(
        &mut self,
        room: u64,
        sending: usize,
        talking: usize,
        voice_bps: u64,
        lossy: bool,
        now: Instant,
    ) -> Plan {
        let at = |step, room| plan(step, room, sending, talking, voice_bps);
        let fits = |sound| {
            (0..=LAST).find(|&step| {
                plan(step, room, sending, talking, sound).cost_bps <= room
                    && (step < LAST || sound == voice_bps)
            })
        };
        // Copies are given up before speakers are.
        let needed = lossy
            .then(|| fits(voice_bps * 2))
            .flatten()
            .or_else(|| fits(voice_bps))
            .unwrap_or(LAST);
        // What the step below has to hold before going back to it.
        let held = voice_bps * if lossy { 2 } else { 1 };
        if needed > self.step {
            let failed = self
                .relaxed
                .is_some_and(|then| now.duration_since(then) < FAILED_WITHIN);
            self.hold = if failed {
                (self.hold * 2).min(MAX_HOLD)
            } else {
                FIRST_HOLD
            };
            self.step = needed;
            self.changed = Some(now);
        } else if needed < self.step
            && self
                .changed
                .is_none_or(|then| now.duration_since(then) >= self.hold)
            // One step at a time, and only with some to spare.
            && plan(self.step - 1, room, sending, talking, held).cost_bps <= room - room / 10
        {
            self.step -= 1;
            self.changed = Some(now);
            self.relaxed = Some(now);
        }
        at(self.step, room)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOICE: u64 = 24_000;

    #[test]
    fn gives_up_silence_then_headers_then_speakers() {
        let now = Instant::now();
        let got = |room, sending, talking| {
            Ration::default().update(room, sending, talking, VOICE, false, now)
        };
        assert!(got(720_000, 5, 2).everyone);
        let class = got(720_000, 20, 2);
        assert_eq!((class.everyone, class.frames), (false, 1));
        assert_eq!(got(80_000, 2, 2).frames, 2);
        assert_eq!(got(70_000, 2, 2).frames, 3);
        let crowd = got(72_000, 6, 5);
        assert_eq!((crowd.frames, crowd.speakers), (3, 2));
        assert_eq!(got(10_000, 2, 2).speakers, 1);
        // Loss: longer packets so that a copy fits, but nobody is left out for one.
        let lossy = |talking| Ration::default().update(72_000, talking, talking, VOICE, true, now);
        assert_eq!(lossy(1).frames, 2);
        assert_eq!((lossy(2).frames, lossy(2).speakers), (3, 2));
    }

    #[test]
    fn relaxes_slowly_and_more_slowly_after_it_did_not_fit() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut ration = Ration::default();
        let mut frames = |room, s| ration.update(room, 2, 2, VOICE, false, at(s)).frames;
        assert_eq!(frames(70_000, 0), 3);
        assert_eq!(frames(500_000, 3), 3);
        // One step at a time.
        assert_eq!(frames(500_000, 4), 2);
        assert_eq!(frames(500_000, 8), 1);
        assert_eq!(frames(70_000, 9), 3);
        assert_eq!(frames(500_000, 16), 3);
        assert_eq!(frames(500_000, 17), 2);
    }
}
