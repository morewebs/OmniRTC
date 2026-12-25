//! Release video to one receiver at a steady rate instead of in frame-sized bursts that
//! overflow the queue at the bottom of a slow link. Screen share goes before cameras, except
//! for the rate kept for the cameras: a screen's keyframe can take seconds of a slow link.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How much may leave at once after a quiet moment.
const BURST: Duration = Duration::from_millis(10);

struct Queued<T> {
    at: Instant,
    bytes: usize,
    item: T,
}

pub struct Pacer<T> {
    /// Index 0 is sent first.
    queues: [VecDeque<Queued<T>>; 2],
    budget: f64,
    /// Bytes the second class may still send ahead of the first.
    kept: f64,
    refilled: Option<Instant>,
}

impl<T> Default for Pacer<T> {
    fn default() -> Self {
        Pacer {
            queues: [VecDeque::new(), VecDeque::new()],
            budget: 0.0,
            kept: 0.0,
            refilled: None,
        }
    }
}

impl<T> Pacer<T> {
    pub fn push(&mut self, class: usize, bytes: usize, item: T, now: Instant) {
        self.queues[class.min(1)].push_back(Queued {
            at: now,
            bytes,
            item,
        });
    }

    /// Ahead of what already waits: parity belongs right behind the packets it covers. It counts
    /// as waiting as long as what it goes in front of, or it would hide how far behind that is.
    pub fn push_front(&mut self, class: usize, bytes: usize, item: T, now: Instant) {
        let queue = &mut self.queues[class.min(1)];
        let at = queue.front().map_or(now, |next| next.at);
        queue.push_front(Queued { at, bytes, item });
    }

    pub fn is_empty(&self) -> bool {
        self.queues.iter().all(VecDeque::is_empty)
    }

    /// What may leave now at `rate_bps`, of which `keep_bps` is kept for the second class.
    pub fn drain(&mut self, rate_bps: u64, keep_bps: u64, now: Instant) -> Vec<T> {
        let per_second = rate_bps as f64 / 8.0;
        let elapsed = self
            .refilled
            .map_or(BURST, |then| now.saturating_duration_since(then));
        self.refilled = Some(now);
        let cap = per_second * BURST.as_secs_f64() + 1_500.0;
        self.budget = (self.budget + per_second * elapsed.as_secs_f64()).min(cap);
        let keep = keep_bps.min(rate_bps) as f64 / 8.0;
        let cap = keep * BURST.as_secs_f64() + 1_500.0;
        self.kept = (self.kept + keep * elapsed.as_secs_f64()).min(cap);
        let mut out = Vec::new();
        while self.budget > 0.0 {
            let [first, second] = &mut self.queues;
            let ahead = keep_bps > 0 && self.kept > 0.0 && !second.is_empty();
            let queue = if ahead || first.is_empty() {
                second
            } else {
                first
            };
            let Some(next) = queue.pop_front() else { break };
            self.budget -= next.bytes as f64;
            if ahead {
                self.kept -= next.bytes as f64;
            }
            out.push(next.item);
        }
        out
    }

    /// Up to `most` packets and `bytes` of one class at once, whatever the budget, if at least
    /// `least` of them wait: how far apart they arrive tells what the link carries. The debt is
    /// paid off by the drains after it.
    pub fn train(&mut self, least: usize, most: usize, bytes: usize) -> Vec<T> {
        let mut out = Vec::new();
        let Some(queue) = self.queues.iter_mut().find(|q| q.len() >= least) else {
            return out;
        };
        let mut total = 0;
        while out.len() < most && queue.front().is_some_and(|q| total + q.bytes <= bytes) {
            let Some(next) = queue.pop_front() else { break };
            total += next.bytes;
            out.push(next.item);
        }
        self.budget -= total as f64;
        out
    }

    /// How long the oldest queued packet of a class has waited.
    pub fn waiting(&self, class: usize, now: Instant) -> Duration {
        self.queues[class]
            .front()
            .map_or(Duration::ZERO, |q| now.saturating_duration_since(q.at))
    }

    /// Bytes of a class that wait for their turn.
    pub fn queued(&self, class: usize) -> usize {
        self.queues[class].iter().map(|q| q.bytes).sum()
    }

    /// Throw away what of a class is no longer to be sent.
    pub fn retain(&mut self, class: usize, mut keep: impl FnMut(&T) -> bool) {
        self.queues[class].retain(|q| keep(&q.item));
    }

    /// Throw away a class that fell too far behind, returning what was dropped.
    pub fn clear(&mut self, class: usize) -> Vec<T> {
        self.queues[class].drain(..).map(|q| q.item).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spreads_a_burst_at_the_given_rate_and_sends_share_first() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        for i in 0..50 {
            pacer.push(1, 1_000, i, start);
        }
        pacer.push(0, 1_000, 99, start);
        let mut sent = pacer.drain(800_000, 0, start);
        assert_eq!(sent[0], 99);
        assert!(sent.len() <= 3, "{}", sent.len());
        for ms in (5..=200).step_by(5) {
            sent.extend(pacer.drain(800_000, 0, start + Duration::from_millis(ms)));
        }
        // 100 kB/s for 200 ms.
        assert!((19..=24).contains(&sent.len()), "{}", sent.len());
        assert!(pacer.waiting(1, start + Duration::from_millis(200)) >= Duration::from_millis(200));
        assert_eq!(pacer.clear(1).len(), 51 - sent.len());
        assert!(pacer.is_empty());
    }

    #[test]
    fn the_rate_kept_for_cameras_goes_past_a_large_share_frame() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        // A keyframe of the screen: two seconds of the link. A camera frame every 100 ms.
        for i in 0..50 {
            pacer.push(0, 1_000, i, start);
        }
        let mut sent = Vec::new();
        for ms in (0..1_000).step_by(5) {
            let now = start + Duration::from_millis(ms);
            if ms % 100 == 0 {
                pacer.push(1, 1_000, 100 + ms, now);
            }
            sent.extend(pacer.drain(200_000, 80_000, now));
            assert!(
                pacer.waiting(1, now) < Duration::from_millis(200),
                "{ms}: {:?}",
                pacer.waiting(1, now)
            );
        }
        // The share still has the rest: 25 kB/s for a second, less the camera's ten.
        let share = sent.iter().filter(|&&i| i < 100).count();
        assert!((12..=18).contains(&share), "{share}");
    }

    #[test]
    fn what_is_put_in_front_does_not_hide_how_far_behind_the_queue_is() {
        let start = Instant::now();
        let later = start + Duration::from_millis(900);
        let mut pacer = Pacer::default();
        pacer.push(1, 1_000, 1, start);
        pacer.push_front(1, 1_000, 2, later);
        assert_eq!(pacer.waiting(1, later), Duration::from_millis(900));
    }

    #[test]
    fn a_train_leaves_at_once_only_when_enough_waits_and_is_paid_for_after() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        pacer.push(1, 1_200, 0, start);
        assert!(pacer.train(2, 5, 6_000).is_empty());
        for i in 1..10 {
            pacer.push(1, 1_200, i, start);
        }
        assert_eq!(pacer.train(2, 5, 6_000), [0, 1, 2, 3, 4]);
        assert!(pacer.drain(300_000, 0, start).is_empty());
    }
}
