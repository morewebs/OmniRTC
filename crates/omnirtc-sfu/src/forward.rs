//! What one listener gets of one published stream: which layer, under which numbers.

use std::time::Instant;

use omnirtc_core::allocator::Layer;
use omnirtc_core::numbering::{Numbering, extend};
use omnirtc_core::video::VideoInfo;

/// RTP timestamps of the published layers are unrelated; keep the outgoing clock running on.
#[derive(Debug, Default)]
struct Clock {
    offset: u32,
    last: Option<(u32, Instant)>,
}

impl Clock {
    fn resync(&mut self, input: u32, rate: u32, now: Instant) {
        if let Some((out, at)) = self.last {
            let ticks = (now.saturating_duration_since(at).as_secs_f64() * f64::from(rate)) as u32;
            self.offset = out.wrapping_add(ticks.max(1)).wrapping_sub(input);
        }
    }

    fn map(&mut self, input: u32, now: Instant) -> u32 {
        let out = input.wrapping_add(self.offset);
        if self
            .last
            .is_none_or(|(last, _)| out.wrapping_sub(last) < u32::MAX / 2)
        {
            self.last = Some((out, now));
        }
        out
    }
}

/// Numbers to put on a forwarded video packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outgoing {
    pub seq: u64,
    pub timestamp: u32,
    pub picture_id: Option<u16>,
    pub tl0: Option<u8>,
}

#[derive(Debug, Clone, Copy)]
pub struct Incoming {
    /// Simulcast layer, 0 being the smallest.
    pub rank: u8,
    pub seq: u64,
    pub timestamp: u32,
    pub info: VideoInfo,
    /// Every packet of this frame is here.
    pub whole: bool,
}

#[derive(Debug)]
pub struct Forward {
    want: Option<Layer>,
    /// The simulcast layer being forwarded; `None` until a keyframe starts one.
    current: Option<u8>,
    temporal: u8,
    numbers: Numbering,
    clock: Clock,
    pictures: Numbering,
    base_pictures: Numbering,
    last_picture: Option<u64>,
    last_base: Option<u64>,
}

impl Default for Forward {
    fn default() -> Self {
        Forward {
            // Before the first allocation: the smallest layer, which is safe on any link.
            want: Some(Layer {
                spatial: 0,
                temporal: 2,
            }),
            current: None,
            temporal: 0,
            numbers: Numbering::default(),
            clock: Clock::default(),
            pictures: Numbering::default(),
            base_pictures: Numbering::default(),
            last_picture: None,
            last_base: None,
        }
    }
}

impl Forward {
    pub fn set_want(&mut self, want: Option<Layer>) {
        self.want = want;
        if want.is_none() {
            self.current = None;
        }
    }

    /// The layer a keyframe is needed on before what is wanted can start.
    pub fn keyframe_wanted(&self) -> Option<u8> {
        self.want
            .filter(|want| self.current != Some(want.spatial))
            .map(|want| want.spatial)
    }

    pub fn current(&self) -> Option<u8> {
        self.current
    }

    /// Whether another layer is shown while `rank` is waited for.
    pub fn moving_to(&self, rank: u8) -> bool {
        self.current.is_some() && self.keyframe_wanted() == Some(rank)
    }

    /// Take `count` outgoing numbers for parity; see [`Numbering::reserve`].
    pub(crate) fn reserve(&mut self, count: u64) -> Option<u64> {
        if count == 0 {
            return None;
        }
        self.numbers.reserve(count)
    }

    /// The newest outgoing timestamp.
    pub(crate) fn sent_timestamp(&self) -> u32 {
        self.clock.last.map_or(0, |(out, _)| out)
    }

    /// Queued packets were thrown away: nothing decodes until the next keyframe.
    pub fn interrupt(&mut self) {
        self.current = None;
    }

    pub fn audio(&mut self, seq: u64, timestamp: u32, now: Instant) -> (u64, u32) {
        if self.current.is_none() {
            self.current = Some(0);
            self.numbers.resync(seq);
            self.clock.resync(timestamp, 48_000, now);
        }
        let out = self.numbers.map(seq).unwrap_or_else(|| {
            // Older than where this listener started.
            self.numbers.resync(seq);
            self.numbers.map(seq).unwrap_or_default()
        });
        (out, self.clock.map(timestamp, now))
    }

    /// Leave one audio frame out without the listener seeing a gap.
    pub(crate) fn drop_audio(&mut self, seq: u64) {
        if self.current.is_some() {
            self.numbers.skip(seq);
        }
    }

    pub fn video(&mut self, packet: Incoming, now: Instant) -> Option<Outgoing> {
        let want = self.want?;
        let info = packet.info;
        // A picture that is shown goes on until the whole keyframe is here: part of one was lost on
        // the way in as often as not, and the listener would stand still until it is resent.
        if self.current != Some(want.spatial)
            && packet.rank == want.spatial
            && info.keyframe
            && (packet.whole || self.current.is_none())
        {
            self.current = Some(packet.rank);
            self.temporal = want.temporal;
            self.numbers.resync(packet.seq);
            self.clock.resync(packet.timestamp, 90_000, now);
            self.last_picture = None;
            self.last_base = None;
            if let Some((_, value, wide)) = info.picture_id {
                self.pictures
                    .resync(extend(None, value.into(), if wide { 15 } else { 7 }));
            }
            if let Some((_, value)) = info.tl0 {
                self.base_pictures.resync(extend(None, value.into(), 8));
            }
        }
        if self.current != Some(packet.rank) {
            return None;
        }
        // Step down at any frame; step up only where the decoder can follow.
        if info.frame_start {
            if want.temporal < self.temporal {
                self.temporal = want.temporal;
            } else if info.tid <= want.temporal && info.tid > self.temporal && info.layer_sync {
                self.temporal = info.tid;
            }
        }
        let picture = info.picture_id.map(|(_, value, wide)| {
            let ext = extend(self.last_picture, value.into(), if wide { 15 } else { 7 });
            self.last_picture = Some(self.last_picture.map_or(ext, |last| last.max(ext)));
            ext
        });
        if info.tid > self.temporal && self.numbers.skip(packet.seq) {
            if let Some(picture) = picture
                && info.frame_start
                && !info.ids_keep_gaps
            {
                self.pictures.skip(picture);
            }
            return None;
        }
        let seq = self.numbers.map(packet.seq)?;
        let base = info.tl0.and_then(|(_, value)| {
            let ext = extend(self.last_base, value.into(), 8);
            self.last_base = Some(self.last_base.map_or(ext, |last| last.max(ext)));
            self.base_pictures.map(ext)
        });
        Some(Outgoing {
            seq,
            timestamp: self.clock.map(packet.timestamp, now),
            picture_id: picture
                .and_then(|p| self.pictures.map(p))
                .map(|p| (p % 32_768) as u16),
            tl0: base.map(|b| b as u8),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnirtc_core::video::{parse_vp8, parse_vp9};
    use std::time::Duration;

    fn packet(rank: u8, seq: u64, picture: u16, keyframe: bool, tid: u8) -> Incoming {
        let mut payload = vec![
            0x90,
            0xe0,
            0x80 | (picture >> 8) as u8,
            picture as u8,
            5,
            (tid << 6) | 0x20,
        ];
        payload.push(u8::from(!keyframe));
        Incoming {
            rank,
            seq,
            timestamp: seq as u32 * 3_000,
            info: parse_vp8(&payload).unwrap(),
            whole: true,
        }
    }

    #[test]
    fn switches_layers_on_a_keyframe_with_continuous_numbers() {
        let now = Instant::now();
        let mut forward = Forward::default();
        assert_eq!(forward.keyframe_wanted(), Some(0));
        assert_eq!(forward.video(packet(0, 10, 100, false, 0), now), None);
        let first = forward.video(packet(0, 11, 101, true, 0), now).unwrap();
        let second = forward.video(packet(0, 12, 102, false, 0), now).unwrap();
        assert_eq!(second.seq, first.seq + 1);
        forward.set_want(Some(Layer {
            spatial: 1,
            temporal: 2,
        }));
        // The old layer keeps flowing until the new one has a keyframe.
        let later = now + Duration::from_millis(33);
        assert_eq!(forward.video(packet(1, 500, 7_000, false, 0), later), None);
        assert_eq!(forward.keyframe_wanted(), Some(1));
        let third = forward.video(packet(0, 13, 103, false, 0), later).unwrap();
        let mut part = packet(1, 501, 7_001, true, 0);
        part.whole = false;
        assert_eq!(forward.video(part, later), None);
        assert!(forward.moving_to(1));
        let switched = forward
            .video(packet(1, 501, 7_001, true, 0), later)
            .unwrap();
        assert_eq!(switched.seq, third.seq + 1);
        assert_eq!(switched.picture_id.unwrap(), third.picture_id.unwrap() + 1);
        assert!(switched.timestamp > third.timestamp);
    }

    #[test]
    fn a_left_out_vp9_layer_keeps_its_picture_ids() {
        let vp9 = |seq: u64, predicted: bool, tid: u8| {
            let flags = 0xac | if predicted { 0x40 } else { 0 };
            let payload = [flags, 0x80, seq as u8, tid << 5, 3];
            Incoming {
                rank: 0,
                seq,
                timestamp: seq as u32 * 3_000,
                info: parse_vp9(&payload).unwrap(),
                whole: true,
            }
        };
        let now = Instant::now();
        let mut forward = Forward::default();
        forward.set_want(Some(Layer {
            spatial: 0,
            temporal: 0,
        }));
        let key = forward.video(vp9(10, false, 0), now).unwrap();
        assert_eq!(forward.video(vp9(11, true, 2), now), None);
        let base = forward.video(vp9(12, true, 0), now).unwrap();
        // The packets close up; the pictures, which the next ones count back over, do not.
        assert_eq!(base.seq, key.seq + 1);
        assert_eq!(base.picture_id, key.picture_id.map(|p| p + 2));
    }

    #[test]
    fn upstream_loss_stays_visible_and_dropped_layers_leave_no_hole() {
        let now = Instant::now();
        let mut forward = Forward::default();
        let first = forward.video(packet(0, 1, 1, true, 0), now).unwrap();
        // Packet 2 is lost on the way in: its slot is kept and filled when it is resent.
        let third = forward.video(packet(0, 3, 3, false, 0), now).unwrap();
        assert_eq!(third.seq, first.seq + 2);
        let second = forward.video(packet(0, 2, 2, false, 0), now).unwrap();
        assert_eq!(
            (second.seq, second.picture_id),
            (first.seq + 1, first.picture_id.map(|p| p + 1))
        );
        forward.set_want(Some(Layer {
            spatial: 0,
            temporal: 0,
        }));
        assert_eq!(forward.video(packet(0, 4, 4, false, 2), now), None);
        let base = forward.video(packet(0, 5, 5, false, 0), now).unwrap();
        assert_eq!(
            (base.seq, base.picture_id),
            (third.seq + 1, third.picture_id.map(|p| p + 1))
        );
    }
}
