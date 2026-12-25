//! What each published layer costs right now, and who is speaking.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Half a second of the video clock. Counting media time and not arrival time keeps a burst of
/// late packets from looking like a more expensive layer.
const WINDOW: u32 = 45_000;
/// Two seconds for a screen. It changes in single large frames, a page scrolled or a slide turned,
/// which may take that long to send. Measured over less, one such frame passes for a rate the link
/// cannot carry and the screen is paused for it.
const SCREEN_WINDOW: u32 = 180_000;
const CLOCK: f64 = 90_000.0;
/// A layer silent for this long while another of the same camera goes on is no longer sent.
const GONE: Duration = Duration::from_millis(700);
/// The same for a screen's light quality. At its low bit rate one large change is all it sends for
/// seconds. Taken for gone, it sends the listener to the sharp quality and back, with a whole
/// keyframe each time.
const LIGHT_GONE: Duration = Duration::from_secs(4);
/// A screen that stands still sends nothing, and is still there.
const STILL: Duration = Duration::from_secs(60);
/// The same for a camera's larger layers. An encoder short of bandwidth leaves these out first,
/// and a listener on one sees nothing until the smaller one has had a keyframe asked for and
/// sent, which has to happen within what passes for a freeze.
const SHARP_GONE: Duration = Duration::from_millis(250);

pub fn knob(name: &str, or: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or)
}

/// Bit rate of one simulcast layer, split by temporal layer.
#[derive(Debug)]
pub struct LayerMeter {
    screen: bool,
    began: Instant,
    /// RTP timestamp at which the current window began.
    since: Option<u32>,
    bytes: [u64; 4],
    rate: [u64; 4],
    last: Instant,
    /// Timestamp of the last keyframe left out of the count.
    keyframe: Option<u32>,
    keyframe_bytes: u64,
}

impl LayerMeter {
    pub fn new(screen: bool, now: Instant) -> Self {
        LayerMeter {
            screen,
            began: now,
            since: None,
            bytes: [0; 4],
            rate: [0; 4],
            last: now,
            keyframe: None,
            keyframe_bytes: 0,
        }
    }

    /// `keyframe` marks the first packet of one that is to be left out: a still screen's
    /// keyframe is many times what follows it, and counted as a rate it gets the screen paused
    /// for the very picture the listener asked for.
    pub fn add(&mut self, tid: u8, bytes: usize, timestamp: u32, keyframe: bool, now: Instant) {
        self.roll(timestamp);
        if keyframe && self.keyframe != Some(timestamp) {
            self.keyframe = Some(timestamp);
            self.keyframe_bytes = 0;
        }
        if self.keyframe == Some(timestamp) {
            self.keyframe_bytes += bytes as u64;
        } else {
            self.bytes[usize::from(tid.min(3))] += bytes as u64;
        }
        self.last = now;
    }

    fn roll(&mut self, timestamp: u32) {
        let since = *self.since.get_or_insert(timestamp);
        let elapsed = timestamp.wrapping_sub(since);
        // Resent or reordered: belongs to a moment already counted.
        let window = if self.screen { SCREEN_WINDOW } else { WINDOW };
        if !(window..=u32::MAX / 2).contains(&elapsed) {
            return;
        }
        for (rate, bytes) in self.rate.iter_mut().zip(&mut self.bytes) {
            let fresh = (*bytes as f64 * 8.0 * CLOCK / f64::from(elapsed)) as u64;
            // Rise at once, fall gently: a still screen must not look free.
            *rate = fresh.max((*rate * 3 + fresh) / 4);
            *bytes = 0;
        }
        self.since = Some(timestamp);
    }

    pub fn last(&self) -> Instant {
        self.last
    }

    /// Whether this layer keeps up with the most recent packet of its source.
    /// `sharp` marks a layer above the smallest one sent.
    pub fn flows(&self, newest: Instant, sharp: bool) -> bool {
        let gone = match (self.screen, sharp) {
            (true, false) => LIGHT_GONE,
            (false, true) => SHARP_GONE,
            _ => GONE,
        };
        newest.saturating_duration_since(self.last) < gone
    }

    pub fn alive(&self, now: Instant) -> bool {
        let gone = match self.screen {
            true => STILL,
            false => Duration::from_secs(3),
        };
        now.saturating_duration_since(self.last) < gone
    }

    /// Whether it was watched for long enough to know what it costs.
    pub fn measured(&self, now: Instant) -> bool {
        !self.screen || now.saturating_duration_since(self.began) >= Duration::from_millis(knob("MEASURE", 2_000))
    }

    /// What starting on this layer takes: the size of its last keyframe, in bits. Only for a
    /// screen, whose keyframes are told apart.
    pub fn keyframe_bits(&self) -> u64 {
        self.keyframe_bytes * 8
    }

    /// Temporal layers seen, each with the cost of receiving up to it.
    pub fn costs(&self, now: Instant) -> Vec<(u8, u64)> {
        let mut total = 0;
        let mut out = Vec::new();
        // The longer a screen stands still, the less it costs.
        let quiet = now.saturating_duration_since(self.last).as_secs_f64();
        let share = match self.screen {
            true => (f64::from(SCREEN_WINDOW) / CLOCK / quiet.max(0.001)).min(1.0),
            false => 1.0,
        };
        for (tid, (rate, bytes)) in self.rate.iter().zip(&self.bytes).enumerate() {
            // What a screen sent since counts at once: a page scrolled may be all there is.
            let rate = &match self.screen {
                true => {
                    let fresh = *bytes as f64 * 8.0 * CLOCK / f64::from(SCREEN_WINDOW);
                    ((*rate as f64).max(fresh) * share) as u64
                }
                false => *rate,
            };
            if *rate > 0 || (tid == 0 && out.is_empty()) {
                total += rate;
                out.push((tid as u8, total.max(30_000)));
            }
        }
        out
    }
}

/// A peer and how loud it is, from 0 (silent) to 1.
#[derive(Debug, Clone, PartialEq)]
pub struct Speaker {
    pub peer: String,
    pub level: f32,
}

#[derive(Default)]
pub struct Speakers {
    /// peer -> (level in -dBov, when last heard speaking)
    levels: HashMap<String, (u8, Instant)>,
}

impl Speakers {
    /// Record an RFC 6464 audio level (`0..=127`, 0 loudest).
    pub fn observe(&mut self, peer: &str, dbov: u8, voice: bool, now: Instant) {
        if voice && dbov < 65 {
            match self.levels.get_mut(peer) {
                Some(entry) => *entry = (dbov, now),
                None => {
                    self.levels.insert(peer.to_string(), (dbov, now));
                }
            }
        }
    }

    /// Loudest first.
    pub fn current(&self, now: Instant) -> Vec<Speaker> {
        let mut active: Vec<_> = self
            .levels
            .iter()
            .filter(|(_, (_, last))| {
                now.saturating_duration_since(*last) < Duration::from_millis(600)
            })
            .map(|(peer, (dbov, _))| Speaker {
                peer: peer.clone(),
                level: 1.0 - f32::from(*dbov) / 65.0,
            })
            .collect();
        active.sort_by(|a, b| b.level.total_cmp(&a.level));
        active
    }

    pub fn remove(&mut self, peer: &str) {
        self.levels.remove(peer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_large_change_of_a_screen_is_not_a_high_rate() {
        let start = Instant::now();
        let mut meter = LayerMeter::new(true, start);
        let mut now = start;
        // A page scrolled every two seconds, 28,000 bytes, and five small frames a second.
        for frame in 0..150u32 {
            now = start + Duration::from_millis(u64::from(frame) * 200);
            let bytes = if frame % 10 == 5 { 28_000 } else { 500 };
            meter.add(0, bytes, frame * 18_000, false, now);
            let cost = meter.costs(now)[0].1;
            assert!(cost < 200_000, "frame {frame}: {cost}");
        }
        assert!(meter.costs(now)[0].1 > 100_000);
        // It stands still, costing less and less, and is still there.
        let later = now + Duration::from_secs(20);
        assert!(meter.alive(later));
        assert_eq!(meter.costs(later)[0].1, 30_000);
    }

    #[test]
    fn the_light_quality_of_a_screen_may_pause_for_breath() {
        let start = Instant::now();
        let screen = LayerMeter::new(true, start);
        let camera = LayerMeter::new(false, start);
        let later = start + Duration::from_secs(2);
        assert!(screen.flows(later, false));
        assert!(!screen.flows(later, true));
        assert!(!camera.flows(later, false));
    }

    #[test]
    fn packets_held_and_released_together_cost_what_they_did() {
        let start = Instant::now();
        let mut meter = LayerMeter::new(false, start);
        let mut highest = 0;
        // 20 frames a second of 1,250 bytes: 200 kbit/s. Held from 3 s to 5 s.
        for frame in 0..200u64 {
            let sent = frame * 50;
            let arrives = if (3_000..5_000).contains(&sent) {
                5_000
            } else {
                sent
            };
            meter.add(
                0,
                1_250,
                frame as u32 * 4_500,
                false,
                start + Duration::from_millis(arrives),
            );
            if sent > 1_000 {
                highest = highest.max(meter.costs(start)[0].1);
            }
        }
        assert!((180_000..260_000).contains(&highest), "{highest}");
    }

    #[test]
    fn a_keyframe_is_not_taken_for_the_running_cost() {
        let start = Instant::now();
        let mut meter = LayerMeter::new(false, start);
        // Three frames a second of 3,000 bytes: 72 kbit/s. Every third second a keyframe of
        // 30,000 bytes, in several packets.
        for frame in 0..30u32 {
            let now = start + Duration::from_millis(u64::from(frame) * 333);
            let timestamp = frame * 30_000;
            if frame % 9 == 0 {
                for packet in 0..10 {
                    meter.add(0, 3_000, timestamp, packet == 0, now);
                }
            } else {
                meter.add(0, 3_000, timestamp, false, now);
            }
            assert!(
                meter.costs(start)[0].1 < 100_000,
                "frame {frame}: {:?}",
                meter.costs(start)
            );
        }
        assert!(meter.costs(start)[0].1 > 40_000, "{:?}", meter.costs(start));
    }
}
