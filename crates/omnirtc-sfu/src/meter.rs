//! What each published layer costs right now, and who is speaking.

use std::collections::HashMap;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_millis(500);

/// Bit rate of one simulcast layer, split by temporal layer.
#[derive(Debug)]
pub struct LayerMeter {
    since: Instant,
    bytes: [u64; 4],
    rate: [u64; 4],
    last: Instant,
}

impl LayerMeter {
    pub fn new(now: Instant) -> Self {
        LayerMeter { since: now, bytes: [0; 4], rate: [0; 4], last: now }
    }

    pub fn add(&mut self, tid: u8, bytes: usize, now: Instant) {
        self.roll(now);
        self.bytes[usize::from(tid.min(3))] += bytes as u64;
        self.last = now;
    }

    fn roll(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed < WINDOW {
            return;
        }
        for (rate, bytes) in self.rate.iter_mut().zip(&mut self.bytes) {
            let fresh = (*bytes as f64 * 8.0 / elapsed.as_secs_f64()) as u64;
            // Rise at once, fall gently: a still screen must not look free.
            *rate = fresh.max((*rate * 3 + fresh) / 4);
            *bytes = 0;
        }
        self.since = now;
    }

    pub fn alive(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last) < Duration::from_secs(3)
    }

    /// Temporal layers seen, each with the cost of receiving up to it.
    pub fn costs(&self) -> Vec<(u8, u64)> {
        let mut total = 0;
        let mut out = Vec::new();
        for (tid, rate) in self.rate.iter().enumerate() {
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
            .filter(|(_, (_, last))| now.saturating_duration_since(*last) < Duration::from_millis(600))
            .map(|(peer, (dbov, _))| Speaker { peer: peer.clone(), level: 1.0 - f32::from(*dbov) / 65.0 })
            .collect();
        active.sort_by(|a, b| b.level.total_cmp(&a.level));
        active
    }

    pub fn remove(&mut self, peer: &str) {
        self.levels.remove(peer);
    }
}
