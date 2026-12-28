//! Outgoing RTP numbering for one forwarded stream: the publisher's numbers plus an offset, so
//! loss stays visible, a late retransmission lands in its own slot, and packets we leave out on
//! purpose leave no hole.

use std::collections::VecDeque;

/// Numbers start here: well clear of zero, so the SRTP rollover counter starts at 0.
const FIRST: u64 = 1_000;
/// Offset changes remembered for late packets.
const SEGMENTS: usize = 64;

#[derive(Debug, Default, Clone)]
pub struct Numbering {
    /// (first input number, offset) in input order.
    segments: VecDeque<(u64, i64)>,
    highest_in: u64,
    highest_out: Option<u64>,
}

impl Numbering {
    /// Continue directly after the last number sent, starting with `input` (new source or resume).
    pub fn resync(&mut self, input: u64) {
        let next = self.highest_out.map_or(FIRST, |out| out + 1);
        self.segments.clear();
        self.segments.push_back((input, next as i64 - input as i64));
        self.highest_in = input.saturating_sub(1);
    }

    /// The outgoing number, or `None` for a packet older than the last restart.
    pub fn map(&mut self, input: u64) -> Option<u64> {
        let (_, offset) = *self
            .segments
            .iter()
            .rev()
            .find(|(from, _)| *from <= input)?;
        let out = (input as i64 + offset) as u64;
        self.highest_in = self.highest_in.max(input);
        self.highest_out = Some(self.highest_out.map_or(out, |high| high.max(out)));
        Some(out)
    }

    /// Keep the next `count` outgoing numbers for packets of our own, after everything mapped so
    /// far. Returns the first.
    pub fn reserve(&mut self, count: u64) -> Option<u64> {
        let &(_, offset) = self.segments.back()?;
        let first = self.highest_out? + 1;
        self.highest_out = Some(first + count - 1);
        self.segments
            .push_back((self.highest_in + 1, offset + count as i64));
        if self.segments.len() > SEGMENTS {
            self.segments.pop_front();
        }
        Some(first)
    }

    /// Leave `input` out and close the gap. `false` if a slot was already kept for it (it is
    /// late), in which case it has to be sent or the receiver waits for it forever.
    pub fn skip(&mut self, input: u64) -> bool {
        let Some(&(_, offset)) = self.segments.back() else {
            return true;
        };
        if input <= self.highest_in {
            return false;
        }
        self.highest_in = input;
        self.segments.push_back((input + 1, offset - 1));
        if self.segments.len() > SEGMENTS {
            self.segments.pop_front();
        }
        true
    }
}

/// Extend a wrapping counter of `bits` bits next to the previous extended value.
pub fn extend(previous: Option<u64>, value: u64, bits: u32) -> u64 {
    let span = 1u64 << bits;
    let Some(previous) = previous else {
        return span + value;
    };
    let mut delta = (value as i64 - (previous % span) as i64).rem_euclid(span as i64);
    if delta >= span as i64 / 2 {
        delta -= span as i64;
    }
    (previous as i64 + delta).max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loss_and_late_retransmission_keep_their_slots() {
        let mut n = Numbering::default();
        n.resync(70_000);
        assert_eq!(n.map(70_000), Some(FIRST));
        assert_eq!(n.map(70_002), Some(FIRST + 2));
        assert_eq!(n.map(70_001), Some(FIRST + 1));
        assert_eq!(n.map(69_999), None);
    }

    #[test]
    fn deliberate_drops_close_the_gap_and_restarts_continue() {
        let mut n = Numbering::default();
        n.resync(10);
        assert_eq!(n.map(10), Some(FIRST));
        assert!(n.skip(11));
        assert_eq!(n.map(12), Some(FIRST + 1));
        // 13 is lost upstream, 14 is dropped by us: 13 still has its slot.
        assert!(n.skip(14));
        assert_eq!(n.map(15), Some(FIRST + 3));
        assert!(!n.skip(13));
        assert_eq!(n.map(13), Some(FIRST + 2));
        n.resync(900_000);
        assert_eq!(n.map(900_000), Some(FIRST + 4));
    }

    #[test]
    fn reserved_numbers_are_skipped_and_late_packets_keep_their_slots() {
        let mut n = Numbering::default();
        n.resync(10);
        n.map(10);
        n.map(12);
        assert_eq!(n.reserve(2), Some(FIRST + 3));
        assert_eq!(n.map(13), Some(FIRST + 5));
        assert_eq!(n.map(11), Some(FIRST + 1));
        assert!(n.skip(14));
        assert_eq!(n.map(15), Some(FIRST + 6));
    }

    #[test]
    fn wrapping_counters_extend() {
        let a = extend(None, 32_767, 15);
        assert_eq!(extend(Some(a), 0, 15), a + 1);
        assert_eq!(extend(Some(a + 1), 32_767, 15), a);
    }
}
