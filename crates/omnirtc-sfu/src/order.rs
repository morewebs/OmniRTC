//! A publisher's camera packets put back in order before they are forwarded. A browser gives up on
//! a frame that comes after a later one was shown, so what was overtaken or resent on the way here
//! is waited for while it can still come: the listener's link then carries it in its place.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// A jump further than this is not a gap worth waiting on.
const FAR: u64 = 100;

pub(crate) struct Order<T> {
    next: Option<u64>,
    /// By number: when it came, and nothing for a number that carries nothing to forward.
    held: BTreeMap<u64, (Instant, Option<T>)>,
}

impl<T> Default for Order<T> {
    fn default() -> Self {
        Order {
            next: None,
            held: BTreeMap::new(),
        }
    }
}

impl<T> Order<T> {
    /// Take packet `seq`; what may go on now is added to `ready`.
    pub fn push(&mut self, seq: u64, item: T, now: Instant, ready: &mut Vec<T>) {
        let next = *self.next.get_or_insert(seq);
        // Too late to be put in its place: on it goes.
        if seq < next {
            ready.push(item);
            return;
        }
        if seq - next > FAR {
            ready.extend(
                std::mem::take(&mut self.held)
                    .into_values()
                    .filter_map(|v| v.1),
            );
            self.next = Some(seq);
        }
        self.held.insert(seq, (now, Some(item)));
        self.drain(ready);
    }

    /// Number `seq` arrived with nothing in it to forward: it is no gap to wait at.
    pub fn skip(&mut self, seq: u64, now: Instant) {
        if self
            .next
            .is_some_and(|next| (next..=next + FAR).contains(&seq))
        {
            self.held.insert(seq, (now, None));
        }
    }

    /// Give up on gaps that what follows them has waited at for `wait`.
    pub fn expire(&mut self, now: Instant, wait: Duration, ready: &mut Vec<T>) {
        self.drain(ready);
        while self
            .held
            .values()
            .any(|(at, _)| now.saturating_duration_since(*at) >= wait)
        {
            self.next = self.held.keys().next().copied();
            self.drain(ready);
        }
    }

    fn drain(&mut self, ready: &mut Vec<T>) {
        while let Some(next) = self.next
            && let Some((_, item)) = self.held.remove(&next)
        {
            ready.extend(item);
            self.next = Some(next + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_millis(40);

    #[test]
    fn what_is_overtaken_goes_on_in_its_place_and_a_hole_is_not_waited_for_long() {
        let start = Instant::now();
        let mut order = Order::default();
        let mut ready = Vec::new();
        for seq in [1, 3, 4, 2, 6] {
            order.push(seq, seq, start, &mut ready);
        }
        assert_eq!(ready, [1, 2, 3, 4]);
        order.expire(start + WAIT / 2, WAIT, &mut ready);
        assert_eq!(ready, [1, 2, 3, 4]);
        order.expire(start + WAIT, WAIT, &mut ready);
        assert_eq!(ready, [1, 2, 3, 4, 6]);
        // It comes after all: passed on at once.
        order.push(5, 5, start + WAIT, &mut ready);
        order.push(7, 7, start + WAIT, &mut ready);
        assert_eq!(ready, [1, 2, 3, 4, 6, 5, 7]);
        // A far jump waits for nothing.
        order.push(1_000, 1_000, start + WAIT, &mut ready);
        assert_eq!(ready.last(), Some(&1_000));
    }

    #[test]
    fn a_number_with_nothing_to_forward_is_not_waited_for() {
        let start = Instant::now();
        let mut order = Order::default();
        let mut ready = Vec::new();
        order.push(1, 1, start, &mut ready);
        order.skip(2, start);
        order.push(3, 3, start, &mut ready);
        assert_eq!(ready, [1, 3]);
        // Also when it comes after what follows it.
        order.push(5, 5, start, &mut ready);
        order.skip(4, start);
        order.expire(start, WAIT, &mut ready);
        assert_eq!(ready, [1, 3, 5]);
    }
}
