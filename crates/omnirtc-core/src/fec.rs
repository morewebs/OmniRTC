//! Parity for video (ULPFEC, RFC 5109): which packets each parity packet covers, how many there
//! are, and the XOR itself. A receiver that can XOR gets a lost packet back without asking.

/// An RTP header without extensions: what RFC 5109 treats apart from the rest of a packet.
const RTP_HEADER: usize = 12;
/// The widest mask RFC 5109 can express.
pub const REACH: u16 = 48;
/// Longer frames are protected in blocks of this many, so that two blocks fit one mask.
pub const BLOCK: usize = 16;

/// Parity packets per two packets of a frame: none while the link is healthy (no loss to repair)
/// or full (parity would only deepen the queue). See also [`room`]. Generous on purpose: a picture that does not
/// have to wait for a resend is worth more than a sharper one.
pub fn halves(loss: f32, congested: bool) -> usize {
    match loss {
        _ if congested || loss <= 0.02 => 0,
        _ if loss > 0.10 => 2,
        _ => 1,
    }
}

/// Whether the link has room for parity beside the video: `video` is what every source costs at
/// its best, and `had` the answer so far. Parity on a link too small for that only deepens the
/// queue and pushes video out, where a resend costs no more than what was lost.
///
/// What the link carries is taken as the `estimate` plus what is lost on the way, since the
/// estimate follows what arrives. It takes 15% to spare to start, and parity stays while the
/// video itself fits.
pub fn room(had: bool, video: u64, estimate: u64, loss: f32) -> bool {
    let carried = estimate as f32 / (1.0 - loss.min(0.5));
    let need = video as f32 * if had { 1.0 } else { 1.15 };
    video > 0 && need <= carried
}

/// How many parity packets a block of `packets` gets.
pub fn count(packets: usize, halves: usize) -> usize {
    (packets * halves).div_ceil(2)
}

/// Which of `packets` each of `parity` parity packets covers. The sets overlap, and neighbouring
/// packets are never covered by the same ones: then one parity packet's repair frees the next,
/// where sets that do not overlap give up at the first two losses in one of them.
pub fn masks(packets: usize, parity: usize) -> Vec<Vec<usize>> {
    let pairs = |step: usize| (0..parity).map(move |row| vec![row, (row + step) % parity]);
    let columns: Vec<Vec<usize>> = match parity {
        0 => return Vec::new(),
        1 => vec![vec![0]],
        2 => vec![vec![0, 1], vec![0], vec![1]],
        _ => (1..=(parity - 1) / 2)
            .flat_map(pairs)
            .chain((0..parity).map(|row| vec![row]))
            .collect(),
    };
    let mut rows = vec![Vec::new(); parity];
    for packet in 0..packets {
        for &row in &columns[packet % columns.len()] {
            rows[row].push(packet);
        }
    }
    rows.retain(|row| !row.is_empty());
    rows
}

/// The parity payload (FEC header, level 0 header, XOR) over whole RTP packets, exactly as the
/// receiver will have them. They are in sequence order and within [`REACH`] of the first.
pub fn protect(packets: &[&[u8]]) -> Option<Vec<u8>> {
    let base = sequence(packets.first()?)?;
    let longest = packets.iter().map(|p| p.len()).max()?;
    let mut mask = 0u64;
    let mut first = [0u8; 2];
    let mut timestamp = [0u8; 4];
    let mut length = 0u16;
    let mut body = vec![0u8; longest.checked_sub(RTP_HEADER)?];
    for packet in packets {
        let at = sequence(packet)?.wrapping_sub(base);
        if at >= REACH || packet.len() < RTP_HEADER {
            return None;
        }
        mask |= 1 << (REACH - 1 - at);
        xor(&mut first, &packet[..2]);
        xor(&mut timestamp, &packet[4..8]);
        length ^= (packet.len() - RTP_HEADER) as u16;
        xor(&mut body, &packet[RTP_HEADER..]);
    }
    let long = mask.trailing_zeros() < u32::from(REACH - 16);
    let mut out = Vec::with_capacity(18 + body.len());
    out.push(first[0] & 0x3f | if long { 0x40 } else { 0 });
    out.push(first[1]);
    out.extend(base.to_be_bytes());
    out.extend(timestamp);
    out.extend(length.to_be_bytes());
    out.extend((body.len() as u16).to_be_bytes());
    out.extend(&mask.to_be_bytes()[2..if long { 8 } else { 4 }]);
    out.extend(body);
    Some(out)
}

fn sequence(packet: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes([*packet.get(2)?, *packet.get(3)?]))
}

fn xor(into: &mut [u8], from: &[u8]) {
    for (a, b) in into.iter_mut().zip(from) {
        *a ^= b;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_starts_with_room_to_spare_and_stays_while_the_video_fits() {
        assert!(!room(false, 1_000_000, 1_100_000, 0.0));
        assert!(room(false, 1_000_000, 1_200_000, 0.0));
        assert!(room(false, 1_000_000, 1_000_000, 0.2));
        assert!(room(true, 1_000_000, 1_000_000, 0.0));
        assert!(!room(true, 1_000_000, 900_000, 0.02));
        // Nothing measured yet says nothing about room.
        assert!(!room(false, 0, 1_000_000, 0.1));
    }

    #[test]
    fn a_healthy_or_full_link_gets_no_parity() {
        assert_eq!(halves(0.0, false), 0);
        assert_eq!(halves(0.02, false), 0);
        assert_eq!(halves(0.3, true), 0);
        assert_eq!(count(3, halves(0.05, false)), 2);
        assert_eq!(count(3, halves(0.2, false)), 3);
        assert_eq!(count(1, halves(0.05, false)), 1);
    }

    /// The share of loss patterns of a block, parity lost as often as media, that leave a packet
    /// missing after repeated single repairs, which is what a receiver does.
    fn unrepaired(rows: &[Vec<usize>], packets: usize, loss: f64) -> f64 {
        let total = packets + rows.len();
        (0..1u32 << total)
            .map(|lost| {
                let gone = |i: usize| lost >> i & 1 == 1;
                let mut missing: Vec<usize> = (0..packets).filter(|&i| gone(i)).collect();
                while let Some(one) = rows.iter().enumerate().find_map(|(r, row)| {
                    let mut holes = row.iter().filter(|i| missing.contains(i));
                    let hole = holes.next().filter(|_| holes.next().is_none())?;
                    (!gone(packets + r)).then_some(*hole)
                }) {
                    missing.retain(|&i| i != one);
                }
                let n = lost.count_ones() as i32;
                let chance = loss.powi(n) * (1.0 - loss).powi(total as i32 - n);
                if missing.is_empty() { 0.0 } else { chance }
            })
            .sum()
    }

    #[test]
    fn overlapping_masks_repair_far_more_than_separate_rows() {
        let separate = |packets: usize, parity: usize| -> Vec<Vec<usize>> {
            (0..parity)
                .map(|row| (row..packets).step_by(parity).collect())
                .collect()
        };
        // A frame of three packets, and two frames of three.
        for (packets, parity) in [(3, 2), (3, 3), (6, 3), (6, 4)] {
            let ours = unrepaired(&masks(packets, parity), packets, 0.2);
            let rows = unrepaired(&separate(packets, parity), packets, 0.2);
            assert!(ours < rows * 0.75, "{packets}+{parity}: {ours} {rows}");
        }
    }

    #[test]
    fn a_parity_packet_is_as_rfc_5109_lays_it_out() {
        let packet = |seq: u16, marker: u8, body: &[u8]| {
            let mut p = vec![0x90, marker | 96, 0, 0, 0, 0, 0, 7, 0, 0, 0, 1];
            p[2..4].copy_from_slice(&seq.to_be_bytes());
            p.extend(body);
            p
        };
        let (a, b) = (packet(65_535, 0, &[1, 2, 3]), packet(2, 0x80, &[4]));
        let fec = protect(&[&a, &b]).unwrap();
        // Short mask: the first and the fourth packet from the base.
        assert_eq!(&fec[..2], &[0x10 ^ 0x10, 0x80]);
        assert_eq!(&fec[2..4], &65_535u16.to_be_bytes());
        assert_eq!(&fec[8..10], &(3u16 ^ 1).to_be_bytes());
        assert_eq!(&fec[10..14], &[0, 3, 0x90, 0]);
        assert_eq!(&fec[14..], &[1 ^ 4, 2, 3]);
        // Beyond sixteen packets the long mask is needed, beyond forty-eight nothing helps.
        let far = packet(45, 0, &[9]);
        assert_eq!(protect(&[&a, &far]).unwrap()[0] & 0x40, 0x40);
        assert_eq!(protect(&[&a, &packet(48, 0, &[9])]), None);
    }
}
