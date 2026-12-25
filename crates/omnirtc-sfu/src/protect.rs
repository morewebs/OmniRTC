//! Parity for the video one listener gets, so that most of what is lost on the way need not be
//! asked for again: which packets to cover, and building the parity from the bytes as sent.
//!
//! Only the base temporal layer (keyframes included) is wrapped and covered: a picture stands
//! on it, while a lost frame of a higher layer only costs that frame. Each parity packet reaches
//! back over the base frame before as well, so what one frame's parity cannot repair the next
//! frame's can.
//!
//! A covered packet is never resent the usual way. What is sent carries padding that a browser
//! keeps on a packet that arrived but not on one restored from a resend, so parity over a
//! restored packet would rebuild rubbish. A request for one is answered with parity over that
//! packet alone, which restores it byte for byte. libwebrtc keeps only the newest 48 packets it
//! has taken this way, so a request for an older one goes unmet, where a resend would serve.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use omnirtc_core::fec;
use str0m::media::Mid;

/// Payload types offered for protected video: redundant coding (RFC 2198) as the wrapper, its
/// resends, and the parity inside it (RFC 5109). Browsers accept the offerer's numbers.
pub(crate) const RED_PT: u8 = 116;
pub(crate) const RED_RTX_PT: u8 = 117;
pub(crate) const PARITY_PT: u8 = 118;
/// Covered packets kept for parity still to be built and for requests: some seconds of them, and
/// room for the largest keyframe.
const SENT: usize = 512;
/// Frames waiting for their packets to leave. Dropping one would leave a hole in the numbers, so
/// this is far more than the pacer lets wait; it only bounds what a failed send leaves behind.
const PLANS: usize = 64;

/// Header extensions a receiver zeroes before it XORs, since they differ on every send.
const MUTABLE: [&str; 4] = [
    "abs-send-time",
    "transport-wide-cc-extensions-01",
    "toffset",
    "video-timing",
];

/// Parity packets promised for one frame: their numbers are already taken.
pub(crate) struct Plan<T> {
    /// Sequence numbers of everything the frame's parity covers.
    cover: Vec<u16>,
    /// Per parity packet, which of `cover`.
    rows: Vec<Vec<usize>>,
    /// The first parity packet's number; the others follow.
    pub first: u64,
    pub template: T,
}

/// A covered packet that has left.
struct Kept {
    seq: u16,
    /// As the receiver has it.
    packet: Vec<u8>,
    /// When it was last repaired on request.
    repaired: Option<Instant>,
    /// A repair of it has been refused.
    refused: bool,
}

struct Stream<T> {
    /// The base frame being queued: its packets and timestamp.
    frame: Vec<u64>,
    timestamp: u32,
    /// Its longest packet, which is what one parity packet for it costs.
    longest: usize,
    /// The block before the next one.
    previous: Vec<u64>,
    sent: VecDeque<Kept>,
    plans: VecDeque<Plan<T>>,
    /// The newest packets sent, wrapped or not, as the receiver has them: what padding is made of.
    spare: VecDeque<Vec<u8>>,
}

impl<T> Default for Stream<T> {
    fn default() -> Self {
        Stream {
            frame: Vec::new(),
            timestamp: 0,
            longest: 0,
            previous: Vec::new(),
            sent: VecDeque::new(),
            plans: VecDeque::new(),
            spare: VecDeque::new(),
        }
    }
}

/// A frame's parity, ready for its numbers.
pub(crate) struct Block {
    cover: Vec<u64>,
    pub rows: Vec<Vec<usize>>,
    /// Bytes one of its parity packets takes.
    pub bytes: usize,
}

pub(crate) struct Protection<T> {
    /// Video sections whose listener takes parity.
    pub mids: HashSet<Mid>,
    mutable: Vec<u8>,
    streams: HashMap<Mid, Stream<T>>,
}

impl<T> Default for Protection<T> {
    fn default() -> Self {
        Protection {
            mids: HashSet::new(),
            mutable: Vec::new(),
            streams: HashMap::new(),
        }
    }
}

impl<T> Protection<T> {
    /// What the listener's answer takes.
    pub fn negotiated(&mut self, answer: &str) {
        let has = |section: &str, pt: u8, name: &str| {
            let line = format!("a=rtpmap:{pt} {name}/90000");
            section.lines().any(|l| l.starts_with(&line))
        };
        self.mids = answer
            .split("\nm=")
            .skip(1)
            .filter(|s| has(s, RED_PT, "red") && has(s, PARITY_PT, "ulpfec"))
            .filter_map(|s| s.lines().find_map(|l| l.strip_prefix("a=mid:")))
            .map(|mid| Mid::from(mid.trim()))
            .collect();
        self.mutable = mutable_ids(answer);
    }

    /// A packet of the base layer, `bytes` long, is queued under `seq`.
    pub fn queued(&mut self, mid: Mid, seq: u64, timestamp: u32, bytes: usize) {
        let stream = self.streams.entry(mid).or_default();
        if stream.frame.is_empty() || stream.timestamp != timestamp {
            stream.frame.clear();
            stream.timestamp = timestamp;
            stream.longest = 0;
        }
        stream.longest = stream.longest.max(bytes);
        stream.frame.push(seq);
    }

    /// The frame being queued is complete: what to protect, given the parity packets wanted per
    /// two of its packets. A long frame is covered in blocks, but all its parity leaves after its
    /// last packet: the numbers taken for it come after the frame's, and a receiver would ask for
    /// everything that parity sent any earlier seemed to skip.
    pub fn close(&mut self, mid: Mid, halves: usize) -> Option<Block> {
        let stream = self.streams.get_mut(&mid)?;
        let mut frame = std::mem::take(&mut stream.frame);
        frame.sort_unstable();
        let mut all = Block {
            cover: Vec::new(),
            rows: Vec::new(),
            // The parity and wrapper headers come on top of the longest packet it covers.
            bytes: stream.longest + 19,
        };
        for block in frame.chunks(fec::BLOCK) {
            let (first, last) = (block[0], block[block.len() - 1]);
            let from = all.cover.len();
            let previous = std::mem::replace(&mut stream.previous, block.to_vec());
            all.cover.extend(
                previous
                    .into_iter()
                    .filter(|&seq| seq < first && last - seq < u64::from(fec::REACH)),
            );
            all.cover.extend(block);
            // As many as the block alone calls for, over everything covered.
            let rows = fec::masks(all.cover.len() - from, fec::count(block.len(), halves));
            all.rows.extend(
                rows.into_iter()
                    .map(|row| row.into_iter().map(|i| from + i).collect::<Vec<usize>>()),
            );
        }
        (!all.rows.is_empty()).then_some(all)
    }

    /// The frame's parity packets have the numbers from `first` on.
    pub fn plan(&mut self, mid: Mid, block: Block, first: u64, template: T) {
        let stream = self.streams.entry(mid).or_default();
        stream.plans.push_back(Plan {
            cover: block.cover.iter().map(|&seq| seq as u16).collect(),
            rows: block.rows,
            first,
            template,
        });
        if stream.plans.len() > PLANS {
            stream.plans.pop_front();
        }
    }

    /// A wrapped media packet left, `header` bytes of it RTP header. Returns the parity that can
    /// now be built: the plan and each payload, the parity payload type first.
    pub fn sent(&mut self, mid: Mid, packet: &[u8], header: usize) -> Vec<(Plan<T>, Vec<Vec<u8>>)> {
        let Some(&inner) = packet.get(header) else {
            return Vec::new();
        };
        let Some(stream) = self.streams.get_mut(&mid) else {
            return Vec::new();
        };
        if inner & 0x7f == PARITY_PT {
            return Vec::new();
        }
        let received = unwrap(packet, header, &self.mutable);
        let seq = u16::from_be_bytes([received[2], received[3]]);
        keep_spare(&mut stream.spare, received.clone());
        stream.sent.push_back(Kept {
            seq,
            packet: received,
            repaired: None,
            refused: false,
        });
        if stream.sent.len() > SENT {
            stream.sent.pop_front();
        }
        let find = |seq: u16| stream.sent.iter().rev().find(|s| s.seq == seq);
        let mut ready = Vec::new();
        let mut waiting = VecDeque::new();
        for plan in stream.plans.drain(..) {
            let Some(cover) = plan
                .cover
                .iter()
                .map(|&seq| find(seq).map(|s| s.packet.as_slice()))
                .collect::<Option<Vec<&[u8]>>>()
            else {
                waiting.push_back(plan);
                continue;
            };
            let payloads: Vec<Vec<u8>> = plan
                .rows
                .iter()
                .filter_map(|row| {
                    let packets: Vec<&[u8]> = row.iter().map(|&i| cover[i]).collect();
                    let mut payload = fec::protect(&packets)?;
                    payload.insert(0, PARITY_PT);
                    Some(payload)
                })
                .collect();
            ready.push((plan, payloads));
        }
        stream.plans = waiting;
        ready
    }

    /// The listener asked for `seq` again: the payload of a repair, unless it is not a covered
    /// packet or was repaired less than `wait` ago and that may still be on its way.
    pub fn repair(&mut self, mid: Mid, seq: u16, wait: Duration, now: Instant) -> Option<Vec<u8>> {
        let stream = self.streams.get_mut(&mid)?;
        let kept = stream.sent.iter_mut().rev().find(|s| s.seq == seq)?;
        if kept
            .repaired
            .is_some_and(|at| now.saturating_duration_since(at) < wait)
        {
            return None;
        }
        let mut payload = fec::protect(&[kept.packet.as_slice()])?;
        payload.insert(0, PARITY_PT);
        kept.repaired = Some(now);
        Some(payload)
    }

    /// A video packet left without a wrapper.
    pub fn left(&mut self, mid: Mid, packet: &[u8], header: usize) {
        if !self.mids.contains(&mid) || packet.len() <= header || header < 12 {
            return;
        }
        // As if wrapped, so that the same taking off zeroes what differs on every send.
        let mut wrapped = packet.to_vec();
        wrapped.insert(header, packet[1] & 0x7f);
        let received = unwrap(&wrapped, header, &self.mutable);
        keep_spare(&mut self.streams.entry(mid).or_default().spare, received);
    }

    /// Parity over the smallest of the newest packets sent: something to send that is of use if
    /// that packet was lost, for when more has to go out than there is video. The smallest, so
    /// that a voice behind it on a slow link waits little.
    pub fn padding(&self, mid: Mid) -> Option<Vec<u8>> {
        let spare = &self.streams.get(&mid)?.spare;
        let packet = spare.iter().min_by_key(|packet| packet.len())?;
        let mut payload = fec::protect(&[packet.as_slice()])?;
        payload.insert(0, PARITY_PT);
        Some(payload)
    }

    /// The repair of `seq` was refused. Returns whether an earlier one was too.
    pub fn refused(&mut self, mid: Mid, seq: u16) -> bool {
        let kept = self
            .streams
            .get_mut(&mid)
            .and_then(|stream| stream.sent.iter_mut().rev().find(|s| s.seq == seq));
        kept.is_some_and(|kept| std::mem::replace(&mut kept.refused, true))
    }

    /// Packets queued for these sections were thrown away: nothing that waits for them will be
    /// built. What waits for other sections' packets still will be.
    pub fn clear(&mut self, mids: &HashSet<Mid>) {
        for (_, stream) in self
            .streams
            .iter_mut()
            .filter(|(mid, _)| mids.contains(mid))
        {
            stream.frame.clear();
            stream.previous.clear();
            stream.plans.clear();
        }
    }
}

fn keep_spare(spare: &mut VecDeque<Vec<u8>>, packet: Vec<u8>) {
    spare.push_back(packet);
    if spare.len() > 8 {
        spare.pop_front();
    }
}

/// The numbers under which the answer carries the extensions of [`MUTABLE`].
pub(crate) fn mutable_ids(answer: &str) -> Vec<u8> {
    answer
        .lines()
        .filter_map(|line| {
            let (id, uri) = line.strip_prefix("a=extmap:")?.split_once(' ')?;
            let uri = uri.split(' ').next()?;
            MUTABLE
                .iter()
                .any(|name| uri.ends_with(name))
                .then(|| id.split('/').next()?.parse().ok())?
        })
        .collect()
}

/// The packet as the receiver has it after taking the wrapper off, with what it zeroes zeroed.
pub(crate) fn unwrap(packet: &[u8], header: usize, mutable: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(packet.len() - 1);
    out.extend_from_slice(&packet[..header]);
    out.extend_from_slice(&packet[header + 1..]);
    out[1] = out[1] & 0x80 | packet[header] & 0x7f;
    // Version 2 with an extension and no contributing sources, which is all that is sent here.
    if out[0] & 0x1f == 0x10 && header >= 16 {
        let two_bytes = out[12] != 0xbe;
        let mut at = 16;
        while at < header {
            let (id, len, data) = match two_bytes {
                _ if out[at] == 0 => (0, 0, at + 1),
                false => (out[at] >> 4, usize::from(out[at] & 0x0f) + 1, at + 1),
                true => (out[at], usize::from(*out.get(at + 1).unwrap_or(&0)), at + 2),
            };
            let end = (data + len).min(header);
            if mutable.contains(&id) {
                out[data.min(end)..end].fill(0);
            }
            at = end.max(at + 1);
        }
    }
    out
}

/// Offer (or, for a listener in tests, accept) parity in every video section with the given
/// direction.
pub(crate) fn add_parity(sdp: &str, direction: &str) -> String {
    let added = [RED_PT, RED_RTX_PT, PARITY_PT].map(|pt| pt.to_string());
    let mut out = String::new();
    let mut sections = sdp.split_inclusive('\n').peekable();
    let mut section: Vec<&str> = Vec::new();
    while let Some(line) = sections.next() {
        section.push(line.trim_end());
        if sections.peek().is_some_and(|next| !next.starts_with("m=")) {
            continue;
        }
        let fields: Vec<&str> = section[0].split(' ').collect();
        let wanted = section[0].starts_with("m=video")
            && section.contains(&direction)
            && !fields.iter().any(|f| added.iter().any(|pt| pt == f));
        for (i, line) in section.iter().enumerate() {
            out.push_str(line);
            if i == 0 && wanted {
                out.push(' ');
                out.push_str(&added.join(" "));
            }
            out.push_str("\r\n");
        }
        if wanted {
            let [red, rtx, parity] = &added;
            for line in [
                format!("a=rtpmap:{red} red/90000"),
                format!("a=rtcp-fb:{red} transport-cc"),
                format!("a=rtcp-fb:{red} ccm fir"),
                format!("a=rtcp-fb:{red} nack"),
                format!("a=rtcp-fb:{red} nack pli"),
                format!("a=rtpmap:{rtx} rtx/90000"),
                format!("a=fmtp:{rtx} apt={red}"),
                format!("a=rtpmap:{parity} ulpfec/90000"),
                format!("a=rtcp-fb:{parity} transport-cc"),
            ] {
                out.push_str(&line);
                out.push_str("\r\n");
            }
        }
        section.clear();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_is_offered_on_what_is_sent_and_taken_where_the_answer_names_it() {
        let sdp = "v=0\r\nm=video 9 X 96\r\na=mid:a\r\na=sendonly\r\nm=video 9 X 96\r\na=mid:b\r\na=recvonly\r\nm=audio 9 X 111\r\na=mid:c\r\na=sendonly\r\n";
        let offer = add_parity(sdp, "a=sendonly");
        assert!(
            offer.contains("m=video 9 X 96 116 117 118\r\na=mid:a\r\n"),
            "{offer}"
        );
        assert!(offer.contains("m=video 9 X 96\r\na=mid:b\r\n"), "{offer}");
        assert!(offer.contains("m=audio 9 X 111\r\n"), "{offer}");
        assert_eq!(add_parity(&offer, "a=sendonly"), offer);
        let mut protection = Protection::<()>::default();
        protection.negotiated(&offer.replace("sendonly", "recvonly"));
        assert_eq!(protection.mids, HashSet::from([Mid::from("a")]));
        protection.negotiated(sdp);
        assert!(protection.mids.is_empty());
    }

    /// A frame of `packets` numbered from `seq` is queued and closed. Returns the numbers
    /// taken for its parity.
    fn queue(protection: &mut Protection<()>, mid: &str, seq: u64, packets: u64) -> usize {
        let mid = Mid::from(mid);
        for i in seq..seq + packets {
            protection.queued(mid, i, seq as u32, 100);
        }
        let block = protection.close(mid, 1).expect("parity wanted");
        let taken = block.rows.len();
        protection.plan(mid, block, seq + packets, ());
        taken
    }

    /// The packet numbered `seq` leaves. Returns how many parity packets that lets be built.
    fn leave(protection: &mut Protection<()>, mid: &str, seq: u64) -> usize {
        let mut packet = vec![0x80, RED_PT, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2, 96, 1, 2, 3];
        packet[2..4].copy_from_slice(&(seq as u16).to_be_bytes());
        let ready = protection.sent(Mid::from(mid), &packet, 12);
        ready.iter().map(|(_, payloads)| payloads.len()).sum()
    }

    #[test]
    fn every_number_taken_for_parity_is_sent_whatever_the_frame_and_the_backlog() {
        // One large keyframe.
        for packets in [80, 200] {
            let mut protection = Protection::default();
            let taken = queue(&mut protection, "a", 0, packets);
            assert!(taken as u64 >= packets / 2);
            // Its parity has the numbers after the frame, so it must not leave before the end
            // of the frame: a receiver would ask for everything it seemed to skip.
            let early: usize = (0..packets - 1)
                .map(|seq| leave(&mut protection, "a", seq))
                .sum();
            assert_eq!(early, 0, "{packets}");
            assert_eq!(leave(&mut protection, "a", packets - 1), taken, "{packets}");
        }
        // Many frames waiting behind each other.
        let mut protection = Protection::default();
        let taken: usize = (0..20)
            .map(|n| queue(&mut protection, "a", n * 10, 1))
            .sum();
        let built: usize = (0..20).map(|n| leave(&mut protection, "a", n * 10)).sum();
        assert_eq!(built, taken);
    }

    #[test]
    fn a_refused_repair_is_told_apart_from_the_same_one_refused_again() {
        let mut protection = Protection::default();
        queue(&mut protection, "a", 0, 2);
        leave(&mut protection, "a", 0);
        let mid = Mid::from("a");
        assert!(!protection.refused(mid, 0));
        assert!(protection.refused(mid, 0));
        // One that is not held was never refused.
        assert!(!protection.refused(mid, 7));
    }

    #[test]
    fn throwing_away_one_streams_backlog_leaves_the_others_parity() {
        let mut protection = Protection::default();
        queue(&mut protection, "a", 0, 3);
        let taken = queue(&mut protection, "b", 100, 3);
        protection.clear(&HashSet::from([Mid::from("a")]));
        let built = |protection: &mut Protection<()>, mid, from| -> usize {
            (from..from + 3)
                .map(|seq| leave(protection, mid, seq))
                .sum()
        };
        assert_eq!(built(&mut protection, "a", 0), 0);
        assert_eq!(built(&mut protection, "b", 100), taken);
    }

    #[test]
    fn what_is_protected_is_the_packet_without_its_wrapper_or_its_changing_extensions() {
        // Header of 24 bytes: extension 2 (mutable) and 4 (not), then the wrapper's one byte.
        let mut packet = vec![0x90, 116, 0, 5, 0, 0, 0, 1, 0, 0, 0, 2, 0xbe, 0xde, 0, 2];
        packet.extend([0x21, 7, 7, 0x40, 9, 0, 0, 0]);
        packet.extend([96, 1, 2, 3]);
        let received = unwrap(&packet, 24, &[2]);
        assert_eq!(&received[..2], &[0x90, 96]);
        assert_eq!(&received[16..], &[0x21, 0, 0, 0x40, 9, 0, 0, 0, 1, 2, 3]);
    }
}
