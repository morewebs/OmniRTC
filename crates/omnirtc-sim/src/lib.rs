//! A repeatable bad network: bandwidth, delay, jitter, random and bursty loss, reordering and
//! path changes.
//!
//! Time is microseconds on the simulation's own clock, passed in by the caller. The same seed
//! and the same calls always give the same result.
//!
//! [`Link`] is one direction of a network path and only decides when (or whether) a packet
//! arrives. [`Pipe`] is a link that also carries the packets, handing them out in arrival order.
//!
//! ```
//! use omnirtc_sim::{LinkConfig, Pipe};
//!
//! let config = LinkConfig { loss: 0.1, jitter_us: 20_000, ..LinkConfig::default() };
//! let mut pipe = Pipe::new(config, 7);
//! for n in 0..100u32 {
//!     pipe.send(u64::from(n) * 20_000, 120, n);
//! }
//! let arrived: Vec<(u64, u32)> = pipe.deliver(10_000_000);
//! assert!(arrived.len() > 75 && arrived.len() < 100);
//! ```

pub mod profiles;

use std::collections::BTreeMap;

/// Small seeded random generator (xorshift).
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    /// Uniform in `0.0..1.0`.
    pub fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    /// An exponentially distributed wait, at least 1.
    fn wait(&mut self, mean_us: u64) -> u64 {
        (-(1.0 - self.unit()).ln() * mean_us as f64) as u64 + 1
    }
}

/// How one direction of a path behaves. All fields may be changed while it runs.
#[derive(Debug, Clone)]
pub struct LinkConfig {
    /// Bandwidth; `None` is unlimited.
    pub rate_bps: Option<u64>,
    /// With a rate, a token bucket: after a quiet spell this many bytes pass at once, as
    /// through a shaper that allows bursts. Zero spreads every packet at the rate.
    pub bucket_bytes: u64,
    /// Longest wait in the bandwidth queue; a packet that would wait longer is dropped.
    pub queue_us: u64,
    pub delay_us: u64,
    /// Extra delay, uniform in `0..=jitter_us`. Jitter above the packet spacing reorders.
    pub jitter_us: u64,
    /// Chance that a packet is lost on its own, `0.0..=1.0`.
    pub loss: f64,
    /// Chance per packet that an outage starts, and how long an outage lasts.
    pub burst_chance: f64,
    pub burst_us: u64,
    pub fades: Option<Fades>,
    pub stalls: Option<Stalls>,
}

/// Gilbert-Elliott loss in time: the link alternates between a good state (losing `loss` of
/// [`LinkConfig`]) and a fade. Both last an exponentially distributed time, so fades do not
/// depend on how much is being sent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fades {
    /// Mean time between fades and mean length of one.
    pub good_us: u64,
    pub bad_us: u64,
    /// Chance that a packet sent during a fade is lost.
    pub loss: f64,
}

/// Now and then nothing moves, then everything that was held arrives together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stalls {
    /// Mean time from the end of one stall to the start of the next.
    pub every_us: u64,
    /// Length of a stall, uniform in `min_us..=max_us`.
    pub min_us: u64,
    pub max_us: u64,
}

impl Default for LinkConfig {
    fn default() -> Self {
        LinkConfig {
            rate_bps: None,
            bucket_bytes: 0,
            queue_us: 300_000,
            delay_us: 40_000,
            jitter_us: 0,
            loss: 0.0,
            burst_chance: 0.0,
            burst_us: 0,
            fades: None,
            stalls: None,
        }
    }
}

/// One direction of a network path.
#[derive(Debug, Clone)]
pub struct Link {
    pub config: LinkConfig,
    /// While true nothing gets through, as on a path that has just been left behind.
    pub down: bool,
    rng: Rng,
    /// Draws the times of fades and stalls, apart from the per-packet draws so that the same
    /// seed gives the same times whatever is sent.
    clock: Rng,
    busy_until: u64,
    burst_until: u64,
    /// Whether the link is fading, and until when the state lasts.
    fade: (bool, u64),
    /// The stall now or next: `(from, to)`.
    stall: (u64, u64),
}

impl Link {
    pub fn new(config: LinkConfig, seed: u64) -> Self {
        Link {
            config,
            down: false,
            rng: Rng::new(seed),
            clock: Rng::new(seed ^ 0x5DEE_CE66D),
            busy_until: 0,
            burst_until: 0,
            fade: (true, 0),
            stall: (0, 0),
        }
    }

    /// Arrival time of a packet of `bytes` sent at `now_us`, or `None` if it never arrives.
    pub fn send(&mut self, now_us: u64, bytes: usize) -> Option<u64> {
        if self.down {
            return None;
        }
        let mut leaves = now_us;
        if let Some(rate) = self.config.rate_bps {
            // What the bucket saved up while nothing was sent.
            let saved = self.config.bucket_bytes * 8_000_000 / rate.max(1);
            let start = self.busy_until.max(now_us.saturating_sub(saved));
            if start.saturating_sub(now_us) > self.config.queue_us {
                return None;
            }
            self.busy_until = start + bytes as u64 * 8_000_000 / rate.max(1);
            leaves = self.busy_until.max(now_us);
        }
        if self.config.burst_chance > 0.0 && self.rng.unit() < self.config.burst_chance {
            self.burst_until = now_us + self.config.burst_us;
        }
        if now_us < self.burst_until || self.rng.unit() < self.config.loss {
            return None;
        }
        if let Some(fades) = self.config.fades {
            while now_us >= self.fade.1 {
                let bad = !self.fade.0;
                let mean = if bad { fades.bad_us } else { fades.good_us };
                self.fade = (bad, self.fade.1 + self.clock.wait(mean));
            }
            if self.fade.0 && self.rng.unit() < fades.loss {
                return None;
            }
        }
        if let Some(stalls) = self.config.stalls {
            while leaves >= self.stall.1 {
                let from = self.stall.1 + self.clock.wait(stalls.every_us);
                let span = (stalls.max_us - stalls.min_us) as f64;
                let length = stalls.min_us + (self.clock.unit() * span) as u64;
                self.stall = (from, from + length);
            }
            if leaves >= self.stall.0 {
                leaves = self.stall.1;
            }
        }
        let jitter = (self.rng.unit() * self.config.jitter_us as f64) as u64;
        Some(leaves + self.config.delay_us + jitter)
    }
}

/// A [`Link`] that carries values of type `T`.
#[derive(Debug, Clone)]
pub struct Pipe<T> {
    pub link: Link,
    in_flight: BTreeMap<(u64, u64), T>,
    sent: u64,
}

impl<T> Pipe<T> {
    pub fn new(config: LinkConfig, seed: u64) -> Self {
        Pipe {
            link: Link::new(config, seed),
            in_flight: BTreeMap::new(),
            sent: 0,
        }
    }

    pub fn send(&mut self, now_us: u64, bytes: usize, item: T) {
        if let Some(arrival) = self.link.send(now_us, bytes) {
            self.sent += 1;
            self.in_flight.insert((arrival, self.sent), item);
        }
    }

    /// Everything that has arrived by `now_us`, as `(arrival time, item)` in arrival order.
    pub fn deliver(&mut self, now_us: u64) -> Vec<(u64, T)> {
        let later = self.in_flight.split_off(&(now_us + 1, 0));
        std::mem::replace(&mut self.in_flight, later)
            .into_iter()
            .map(|((arrival, _), item)| (arrival, item))
            .collect()
    }

    /// When the next packet arrives.
    pub fn next_arrival(&self) -> Option<u64> {
        self.in_flight.keys().next().map(|(arrival, _)| *arrival)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_rate_and_drops_when_the_queue_is_full() {
        let config = LinkConfig {
            rate_bps: Some(800_000),
            delay_us: 0,
            queue_us: 100_000,
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 1);
        let arrivals: Vec<u64> = (0..100).filter_map(|_| link.send(0, 1_000)).collect();
        // 10 ms each; the queue holds a little over 100 ms of them.
        assert_eq!(arrivals.len(), 11);
        assert_eq!(arrivals[10], 110_000);
    }

    #[test]
    fn loses_what_it_is_told_to_and_repeats_exactly() {
        let config = LinkConfig {
            loss: 0.2,
            burst_chance: 0.01,
            burst_us: 100_000,
            jitter_us: 50_000,
            ..LinkConfig::default()
        };
        let run = |seed| {
            let mut pipe = Pipe::new(config.clone(), seed);
            for n in 0..2_000u64 {
                pipe.send(n * 20_000, 100, n);
            }
            pipe.deliver(u64::MAX - 1)
        };
        let first = run(4);
        assert_eq!(first, run(4));
        assert!(
            first.len() < 1_600 && first.len() > 1_300,
            "{}",
            first.len()
        );
        assert!(
            first.windows(2).any(|w| w[0].1 > w[1].1),
            "nothing was reordered"
        );
    }

    #[test]
    fn fades_lose_their_share_in_runs_whatever_the_packet_rate() {
        let config = LinkConfig {
            fades: Some(Fades {
                good_us: 1_800_000,
                bad_us: 200_000,
                loss: 1.0,
            }),
            ..LinkConfig::default()
        };
        for seed in [1, 2, 3] {
            // Which of 1,000 s of 20 ms slots got through, and of 5 ms slots.
            let run = |spacing: u64| {
                let mut link = Link::new(config.clone(), seed);
                (0..1_000_000_000 / spacing)
                    .map(|n| link.send(n * spacing, 100).is_some())
                    .collect::<Vec<_>>()
            };
            let (slow, fast) = (run(20_000), run(5_000));
            let lost = |s: &[bool]| s.iter().filter(|ok| !**ok).count() as f64 / s.len() as f64;
            assert!((lost(&slow) - 0.1).abs() < 0.02, "{}", lost(&slow));
            assert!((lost(&slow) - lost(&fast)).abs() < 0.005);
            let fades = slow.windows(2).filter(|w| w[0] && !w[1]).count();
            let mean_ms = lost(&slow) * 1_000_000.0 / fades as f64;
            assert!((160.0..260.0).contains(&mean_ms), "{mean_ms} ms");
        }
    }

    #[test]
    fn stalls_hold_packets_and_release_them_together_without_losing_any() {
        let config = LinkConfig {
            delay_us: 0,
            stalls: Some(Stalls {
                every_us: 3_000_000,
                min_us: 800_000,
                max_us: 2_500_000,
            }),
            ..LinkConfig::default()
        };
        for seed in [1, 2, 3] {
            let mut link = Link::new(config.clone(), seed);
            let arrivals: Vec<u64> = (0..5_000u64)
                .map(|n| link.send(n * 20_000, 100).unwrap())
                .collect();
            let mut releases = BTreeMap::new();
            for (n, &at) in arrivals.iter().enumerate() {
                if at > n as u64 * 20_000 {
                    releases.entry(at).or_insert_with(Vec::new).push(n as u64);
                }
            }
            assert!(releases.len() > 10, "{}", releases.len());
            for (at, held) in releases {
                let waited = at - held[0] * 20_000;
                assert!(waited <= 2_500_000 && waited > 780_000, "{waited}");
                assert_eq!(held.len() as u64, waited.div_ceil(20_000));
            }
            assert!(arrivals.windows(2).all(|w| w[0] <= w[1]));
        }
    }

    #[test]
    fn a_downed_path_passes_nothing() {
        let mut link = Link::new(LinkConfig::default(), 1);
        link.down = true;
        assert_eq!(link.send(0, 10), None);
    }

    #[test]
    fn a_token_bucket_passes_a_burst_at_once_and_then_keeps_to_the_rate() {
        let config = LinkConfig {
            rate_bps: Some(800_000),
            bucket_bytes: 5_000,
            delay_us: 0,
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 1);
        let arrivals: Vec<u64> = (0..7).filter_map(|_| link.send(1_000_000, 1_000)).collect();
        assert_eq!(arrivals[..5], [1_000_000; 5]);
        assert_eq!(arrivals[5..], [1_010_000, 1_020_000]);
    }
}
