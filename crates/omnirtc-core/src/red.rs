//! Redundant audio payloads (RFC 2198): each packet can carry copies of earlier Opus frames, so a lost
//! packet is rebuilt from a later one without asking again.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;

/// Frames remembered per publisher: enough to reach back over a 240 ms gap.
const HISTORY: usize = 32;
const MAX_BLOCK: usize = 1023;
/// Copies accepted in one packet. Every one may be forwarded to every listener, so a sender
/// must not be able to choose the number.
const MAX_COPIES: usize = 6;
/// Copies are left out rather than let a payload outgrow what a path carries in one packet.
const MAX_PAYLOAD: usize = 1_150;
const MAX_TS_OFFSET: u32 = 16_383;
/// Timestamp step of a 20 ms Opus frame, used to number the copies in a received payload.
const FRAME_TICKS: u32 = 960;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub seq: u64,
    pub timestamp: u32,
    pub data: Vec<u8>,
}

/// The primary frame and the earlier ones carried with it, oldest first.
pub fn parse(payload: &[u8], seq: u64, timestamp: u32) -> Option<Vec<Frame>> {
    let mut headers = Vec::new();
    let mut at = 0;
    loop {
        let first = *payload.get(at)?;
        if first & 0x80 == 0 {
            at += 1;
            break;
        }
        let rest = payload.get(at + 1..at + 4)?;
        let offset = (u32::from(rest[0]) << 6) | (u32::from(rest[1]) >> 2);
        let len = (usize::from(rest[1] & 0x03) << 8) | usize::from(rest[2]);
        headers.push((offset, len));
        if headers.len() > MAX_COPIES {
            return None;
        }
        at += 4;
    }
    let count = headers.len() as u64;
    let mut frames = Vec::with_capacity(headers.len() + 1);
    for (index, (offset, len)) in headers.into_iter().enumerate() {
        let data = payload.get(at..at + len)?.to_vec();
        at += len;
        if data.is_empty() {
            continue;
        }
        frames.push(Frame {
            // Copies are usually the frames just before; a distant one shows in its timestamp.
            seq: seq.saturating_sub((count - index as u64).max(u64::from(offset / FRAME_TICKS))),
            timestamp: timestamp.wrapping_sub(offset),
            data,
        });
    }
    frames.push(Frame {
        seq,
        timestamp,
        data: payload.get(at..)?.to_vec(),
    });
    Some(frames)
}

/// Where the sound lies in a packet of the browser voice channel: Opus padding (RFC 6716 3.2.5)
/// that opens with its magic byte and repairs earlier frames. `None` for any other frame.
fn channel_sound(data: &[u8]) -> Option<Range<usize>> {
    // The channel writes one frame with padding; other counts would not survive the rewrite.
    let [toc, 0x41, rest @ ..] = data else {
        return None;
    };
    if toc & 3 != 3 {
        return None;
    }
    // The padding length: every 255 stands for 254 and another byte of length.
    let long = rest.iter().take_while(|byte| **byte == 255).count();
    let padding = long * 254 + usize::from(rest.get(long).copied().unwrap_or(0));
    let sound = 2 + long + 1;
    let end = data.len().checked_sub(padding)?;
    (end >= sound && data.get(end) == Some(&0xF7)).then_some(sound..end)
}

/// Whether a frame is a packet of the browser voice channel, which repairs earlier frames itself.
pub fn carries_repair(data: &[u8]) -> bool {
    channel_sound(data).is_some()
}

/// The size of [`bare`], without building it.
pub fn bare_len(data: &[u8]) -> usize {
    channel_sound(data).map_or(data.len(), |sound| 1 + sound.len())
}

/// A frame as a copy carries it. A packet of the voice channel leaves its repairs behind, the copy
/// being for listeners who do not run the channel and only need the sound.
pub fn bare(data: &[u8]) -> Cow<'_, [u8]> {
    match channel_sound(data) {
        // One frame again, so the configuration byte says so.
        Some(sound) => Cow::Owned([&[data[0] & !3], &data[sound]].concat()),
        None => Cow::Borrowed(data),
    }
}

/// `primary` plus the copies of the frames `back` numbers before it, taken from `history`.
pub fn build(primary_pt: u8, primary: &Frame, history: &History, back: &[u64]) -> Vec<u8> {
    let mut copies: Vec<&Frame> = history.copies(primary, back).collect();
    copies.sort_by_key(|frame| frame.seq);
    let mut out = Vec::with_capacity(
        1 + primary.data.len() + copies.iter().map(|f| f.data.len() + 4).sum::<usize>(),
    );
    let copies: Vec<(&Frame, Cow<[u8]>)> = copies.iter().map(|f| (*f, bare(&f.data))).collect();
    for (frame, data) in &copies {
        let offset = primary.timestamp.wrapping_sub(frame.timestamp);
        let len = data.len();
        out.push(0x80 | primary_pt);
        out.push((offset >> 6) as u8);
        out.push(((offset << 2) as u8) | (len >> 8) as u8);
        out.push(len as u8);
    }
    out.push(primary_pt);
    for (_, data) in &copies {
        out.extend_from_slice(data);
    }
    out.extend_from_slice(&primary.data);
    out
}

#[derive(Debug, Default)]
pub struct History {
    frames: VecDeque<Frame>,
}

impl History {
    /// Of the frames `back` numbers before `primary`, those that are held and that one packet
    /// can carry along with it, in the order asked for.
    pub fn copies<'a>(
        &'a self,
        primary: &'a Frame,
        back: &'a [u64],
    ) -> impl Iterator<Item = &'a Frame> {
        let mut size = 1 + primary.data.len();
        back.iter()
            .filter_map(move |distance| self.get(primary.seq.checked_sub(*distance)?))
            .filter(move |frame| {
                let offset = primary.timestamp.wrapping_sub(frame.timestamp);
                let len = bare_len(&frame.data);
                let carried = offset <= MAX_TS_OFFSET
                    && offset > 0
                    && len > 0
                    && len <= MAX_BLOCK
                    // A primary that carries repairs is large: copies must not split it.
                    && size + 4 + len <= MAX_PAYLOAD;
                if carried {
                    size += 4 + len;
                }
                carried
            })
    }

    pub fn get(&self, seq: u64) -> Option<&Frame> {
        self.frames.iter().rev().find(|frame| frame.seq == seq)
    }

    /// Store a frame; `false` if it was already here or is too old to matter.
    pub fn insert(&mut self, frame: Frame) -> bool {
        let newest = self.frames.iter().map(|f| f.seq).max().unwrap_or(0);
        let repeated = self
            .frames
            .iter()
            .any(|f| f.seq == frame.seq || f.timestamp == frame.timestamp);
        if repeated || frame.seq + (HISTORY as u64) <= newest {
            return false;
        }
        self.frames.push_back(frame);
        if self.frames.len() > HISTORY {
            self.frames.pop_front();
        }
        true
    }
}

/// Which earlier frames to repeat for one listener. Loss is met with copies; a link that is
/// short of room gets fewer, because copies would only make that worse. In an emergency a
/// listener losing more than a quarter gets six: with independent loss only their number
/// counts, and two of them reach far enough back to outlast a fade.
pub fn copies_for(loss: f32, burst: usize, congested: bool, emergency: bool) -> &'static [u64] {
    // Heavy random loss reads as a full link too; a voice is small next to the pictures that
    // give way for it, and the room there is limits the copies all the same.
    if emergency && loss > 0.15 && loss <= 0.4 {
        return &[1, 2, 3, 12];
    }
    if emergency && loss > 0.4 {
        return &[1, 2, 3, 4, 8, 12];
    }
    if congested {
        return if loss > 0.05 { &[1] } else { &[] };
    }
    // Long runs of loss take the neighbouring copies with them; a distant copy survives.
    match (loss, burst >= 4) {
        (l, true) if l > 0.02 => &[1, 2, 3, 12],
        (l, _) if l > 0.15 => &[1, 2, 3, 4],
        (l, _) if l > 0.06 => &[1, 2, 3],
        (l, _) if l > 0.02 => &[1, 2],
        (l, _) if l > 0.005 => &[1],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnirtc_sim::{Link, LinkConfig};

    fn frame(seq: u64) -> Frame {
        Frame {
            seq,
            timestamp: (seq * 960) as u32,
            data: vec![seq as u8; 80],
        }
    }

    #[test]
    fn round_trips() {
        let mut history = History::default();
        for seq in 100..113 {
            history.insert(frame(seq));
        }
        let payload = build(111, &frame(113), &history, &[1, 2]);
        let frames = parse(&payload, 113, 113 * 960).unwrap();
        assert_eq!(frames, vec![frame(111), frame(112), frame(113)]);
        assert_eq!(
            parse(&build(111, &frame(113), &history, &[]), 113, 0)
                .unwrap()
                .len(),
            1
        );
    }

    /// The client's `redundancy` option builds the same bytes (packages/client, voice.test.js).
    #[test]
    fn the_client_writes_the_same_bytes() {
        let small = |seq| Frame {
            data: vec![0x48, seq as u8],
            ..frame(seq)
        };
        let mut history = History::default();
        history.insert(small(1));
        history.insert(small(2));
        assert_eq!(
            build(111, &small(3), &history, &[1, 2]),
            [
                0xEF, 30, 0, 2, 0xEF, 15, 0, 2, 0x6F, 0x48, 1, 0x48, 2, 0x48, 3
            ]
        );
    }

    #[test]
    fn only_the_copies_a_packet_can_carry_are_offered() {
        // 60 ms frames: twelve back is beyond what RED can address.
        let long = |seq: u64, size: usize| Frame {
            seq,
            timestamp: (seq * 2_880) as u32,
            data: vec![1; size],
        };
        let mut history = History::default();
        for seq in 0..20 {
            history.insert(long(seq, 300));
        }
        let primary = long(19, 300);
        assert_eq!(history.copies(&primary, &[5, 12]).count(), 1);
        // Nor past what a path carries: three of 300 bytes are too many beside a fourth.
        assert_eq!(history.copies(&primary, &[1, 2, 3, 4]).count(), 2);
    }

    #[test]
    fn an_emergency_adds_copies_only_where_loss_is_extreme() {
        assert_eq!(
            copies_for(0.1, 0, false, true),
            copies_for(0.1, 0, false, false)
        );
        let half = LinkConfig {
            loss: 0.5,
            ..LinkConfig::default()
        };
        for seed in [1, 2, 3] {
            let usual = missing(half.clone(), seed, copies_for(0.5, 0, false, false));
            let emergency = missing(half.clone(), seed, copies_for(0.5, 0, false, true));
            assert!(emergency < 0.5 * usual, "{emergency} against {usual}");
        }
    }

    #[test]
    fn a_packet_cannot_multiply_itself() {
        let block = [0x80 | 111, 1, 0, 0];
        let mut flood = block.repeat(290);
        flood.extend([111, 9]);
        assert_eq!(parse(&flood, 5_000, 9_000_000), None);
        // Empty copies are not frames.
        let mut few = block.repeat(3);
        few.extend([111, 9]);
        assert_eq!(parse(&few, 5_000, 9_000_000).unwrap().len(), 1);
    }

    #[test]
    fn copies_of_a_frame_carrying_repairs_hold_its_sound_only() {
        // A 2 byte Opus frame behind 5 bytes of padding that hold the browser channel's repairs.
        let own = |seq| Frame {
            data: vec![0x4B, 0x41, 5, seq as u8, 0xF7, 0, seq as u8, 0, 0],
            ..frame(seq)
        };
        // Padding that a constant bit rate encoder adds is not a repair.
        let padded = |seq| Frame {
            data: vec![0x4B, 0x41, 3, seq as u8, 0, 0, 0],
            ..frame(seq)
        };
        let mut history = History::default();
        history.insert(own(1));
        history.insert(own(2));
        history.insert(padded(3));
        let sent = |primary: Frame| {
            let payload = build(111, &primary, &history, &[1, 2]);
            parse(&payload, primary.seq, primary.timestamp).unwrap()
        };
        assert_eq!(bare_len(&own(3).data), bare(&own(3).data).len());
        let frames = sent(own(3));
        // The newest goes as it is; the two before it as plain single frames.
        assert_eq!(frames[0].data, [0x48, 1]);
        assert_eq!(frames[1].data, [0x48, 2]);
        assert_eq!(frames[2].data, own(3).data);
        assert_eq!(sent(padded(4))[1].data, padded(3).data);
        // Two frames whose padding happens to open like a repair are not the channel's packet.
        let two = [0x4B, 0x42, 2, 1, 2, 0xF7, 0];
        assert!(!carries_repair(&two));
        assert_eq!(bare(&two)[..], two);
        // No room beside a large primary: it goes alone rather than over the size of a packet.
        let large = Frame {
            data: vec![0x48; 1_145],
            ..frame(3)
        };
        assert_eq!(sent(large).len(), 1);
    }

    /// Share of frames that never reach the listener through a lossy link.
    fn missing(config: LinkConfig, seed: u64, back: &[u64]) -> f64 {
        let mut link = Link::new(config, seed);
        let mut history = History::default();
        let mut got = std::collections::HashSet::new();
        let total = 6_000u64;
        for seq in 1..=total {
            history.insert(frame(seq));
            let payload = build(111, &frame(seq), &history, back);
            if link.send(seq * 20_000, payload.len()).is_some() {
                got.extend(
                    parse(&payload, seq, (seq * 960) as u32)
                        .unwrap()
                        .iter()
                        .map(|f| f.seq),
                );
            }
        }
        1.0 - got.len() as f64 / total as f64
    }

    #[test]
    fn copies_repair_random_and_burst_loss() {
        for (loss, limit) in [(0.1, 0.002), (0.2, 0.003), (0.3, 0.012)] {
            let link = LinkConfig {
                loss,
                ..LinkConfig::default()
            };
            let residual = missing(link, 3, copies_for(loss as f32, 1, false, false));
            assert!(residual < limit, "loss {loss}: {residual}");
        }
        // 200 ms bursts, about 6% of the time.
        let link = LinkConfig {
            burst_chance: 0.006,
            burst_us: 200_000,
            ..LinkConfig::default()
        };
        let plain = missing(link.clone(), 5, &[]);
        let protected = missing(link, 5, copies_for(0.06, 10, false, false));
        assert!(protected < plain / 4.0, "{protected} vs {plain}");
    }
}
