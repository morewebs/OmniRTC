//! Several Opus packets put into one (RFC 6716 3.2.5), without decoding them. Sound sent 20 ms
//! at a time spends more on packet headers than on sound; on a narrow link, three frames to a
//! packet leave room for another voice.

/// The longest a packet may last: 120 ms of the 48 kHz clock.
const MAX_TICKS: u32 = 5_760;

/// Duration, on the 48 kHz clock, of each frame of a packet starting with `toc` (RFC 6716 3.1).
pub fn frame_ticks(toc: u8) -> u32 {
    let config = usize::from(toc >> 3);
    match config {
        0..12 => [480, 960, 1_920, 2_880][config % 4],
        12..16 => [480, 960][config % 2],
        _ => [120, 240, 480, 960][config % 4],
    }
}

/// How long a packet of exactly one frame lasts. `None` for any other: those are left as they
/// are, padding and whatever a sender put there included.
pub fn single_ticks(packet: &[u8]) -> Option<u32> {
    packet
        .first()
        .filter(|&&toc| toc & 3 == 0)
        .map(|&toc| frame_ticks(toc))
}

/// One packet of the frames of single-frame packets that follow one another. `None` unless they
/// share a configuration and fit in one.
pub fn join(packets: &[&[u8]]) -> Option<Vec<u8>> {
    let toc = *packets.first()?.first()?;
    let alike = |p: &&[u8]| p.first() == Some(&toc) && p.len() <= 1_276;
    let ticks = single_ticks(packets[0])? * packets.len() as u32;
    if ticks > MAX_TICKS || !packets.iter().all(alike) {
        return None;
    }
    // Code 3, lengths that differ.
    let mut out = vec![toc | 3, 0x80 | packets.len() as u8];
    for packet in &packets[..packets.len() - 1] {
        let len = packet.len() - 1;
        if len < 252 {
            out.push(len as u8);
        } else {
            out.push(252 + (len & 3) as u8);
            out.push(((len - 252 - (len & 3)) / 4) as u8);
        }
    }
    for packet in packets {
        out.extend_from_slice(&packet[1..]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_joined_behind_one_configuration_byte() {
        let (a, b, c) = ([0x78, 1, 2], [0x78], [0x78, 3]);
        assert_eq!(join(&[&a, &b, &c]), Some(vec![0x7b, 0x83, 2, 0, 1, 2, 3]));
        let mut long = vec![0x78; 301];
        long[0] = 0x78;
        let joined = join(&[&long, &a]).unwrap();
        // 300 = 252 + 0 + 4 * 12.
        assert_eq!(joined[..4], [0x7b, 0x82, 252, 12]);
        assert_eq!(joined.len(), 4 + 300 + 2);
    }

    #[test]
    fn what_cannot_be_one_packet_is_not() {
        assert_eq!(join(&[&[0x78, 1], &[0x08, 1]]), None);
        assert_eq!(join(&[&[0x7b, 0x41, 0], &[0x7b, 0x41, 0]]), None);
        // Seven frames of 20 ms are more than 120 ms.
        assert_eq!(join(&[&[0x78, 1][..]; 7]), None);
        assert_eq!(single_ticks(&[0x78, 1]), Some(960));
        assert_eq!(frame_ticks(0x18), 2_880);
    }
}
