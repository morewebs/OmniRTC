//! The browser's side of parity (RFC 5109), written apart from the sender's: what arrived is
//! XORed with a parity packet to get back the one packet of its group that did not. As little
//! is remembered as libwebrtc remembers for ULPFEC, so late repairs are not flattered.

const REMEMBERED: usize = 48;

#[derive(Default)]
pub struct Receiver {
    /// The stream all of it belongs to.
    ssrc: u32,
    /// Media packets, as RFC 5109 sees them, in sequence order.
    media: Vec<(u16, Vec<u8>)>,
    parity: Vec<Vec<u8>>,
}

/// How far `a` is after `b`, negative if before.
fn after(a: u16, b: u16) -> i16 {
    a.wrapping_sub(b) as i16
}

impl Receiver {
    pub fn new(ssrc: u32) -> Self {
        Receiver {
            ssrc,
            ..Receiver::default()
        }
    }

    /// A media packet arrived. Returns the packets this lets be rebuilt.
    pub fn media(&mut self, packet: Vec<u8>) -> Vec<Vec<u8>> {
        let seq = u16::from_be_bytes([packet[2], packet[3]]);
        if self.media.len() == REMEMBERED
            && self
                .media
                .last()
                .is_some_and(|newest| usize::from(seq.abs_diff(newest.0)) > REMEMBERED)
        {
            self.media.clear();
            self.parity.clear();
        }
        self.remember(seq, packet);
        self.recover()
    }

    /// A parity payload (without its wrapper) arrived.
    pub fn parity(&mut self, parity: &[u8]) -> Vec<Vec<u8>> {
        self.parity.push(parity.to_vec());
        if self.parity.len() > REMEMBERED {
            self.parity.remove(0);
        }
        self.recover()
    }

    /// Whether the packet is still there after being added.
    fn remember(&mut self, seq: u16, packet: Vec<u8>) -> bool {
        if self.media.iter().any(|m| m.0 == seq) {
            return false;
        }
        let at = self.media.partition_point(|m| after(seq, m.0) > 0);
        self.media.insert(at, (seq, packet));
        let mut kept = true;
        while self.media.len() > REMEMBERED {
            kept &= self.media.remove(0).0 != seq;
        }
        kept
    }

    fn recover(&mut self) -> Vec<Vec<u8>> {
        let mut rebuilt = Vec::new();
        let mut i = 0;
        while i < self.parity.len() {
            let fec = &self.parity[i];
            let base = u16::from_be_bytes([fec[2], fec[3]]);
            let mask_bytes = if fec[0] & 0x40 != 0 { 6 } else { 2 };
            let covered: Vec<u16> = (0..mask_bytes * 8)
                .filter(|bit| fec[12 + bit / 8] & (0x80 >> (bit % 8)) != 0)
                .map(|bit| base.wrapping_add(bit as u16))
                .collect();
            let missing: Vec<u16> = covered
                .iter()
                .copied()
                .filter(|seq| !self.media.iter().any(|m| m.0 == *seq))
                .collect();
            match missing[..] {
                [] => {
                    self.parity.remove(i);
                }
                [hole] => {
                    let fec = self.parity.remove(i);
                    let packet = self.rebuild(&fec, &covered, hole);
                    if self.remember(hole, packet.clone()) {
                        rebuilt.push(packet);
                    }
                    // This may have opened a repair that was looked at before.
                    i = 0;
                }
                _ => i += 1,
            }
        }
        rebuilt
    }

    fn rebuild(&self, fec: &[u8], covered: &[u16], hole: u16) -> Vec<u8> {
        let mask_bytes = if fec[0] & 0x40 != 0 { 6 } else { 2 };
        let protected = usize::from(u16::from_be_bytes([fec[10], fec[11]]));
        let mut head = [fec[0], fec[1]];
        let mut timestamp = [fec[4], fec[5], fec[6], fec[7]];
        let mut length = u16::from_be_bytes([fec[8], fec[9]]);
        let mut body = fec[12 + mask_bytes..][..protected].to_vec();
        for (_, packet) in self.media.iter().filter(|m| covered.contains(&m.0)) {
            head[0] ^= packet[0];
            head[1] ^= packet[1];
            for i in 0..4 {
                timestamp[i] ^= packet[4 + i];
            }
            length ^= (packet.len() - 12) as u16;
            for (a, b) in body.iter_mut().zip(&packet[12..]) {
                *a ^= b;
            }
        }
        let mut out = vec![0x80 | head[0] & 0x3f, head[1]];
        out.extend(hole.to_be_bytes());
        out.extend(timestamp);
        out.extend(self.ssrc.to_be_bytes());
        body.truncate(usize::from(length));
        out.extend(body);
        out
    }
}

/// The payload of a whole RTP packet, without header and padding.
pub fn payload(packet: &[u8]) -> &[u8] {
    let mut header = 12;
    if packet[0] & 0x10 != 0 {
        header += 4 + 4 * usize::from(u16::from_be_bytes([packet[14], packet[15]]));
    }
    let padding = if packet[0] & 0x20 != 0 {
        usize::from(packet[packet.len() - 1])
    } else {
        0
    };
    packet
        .get(header..packet.len().saturating_sub(padding))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnirtc_core::fec;

    fn packet(seq: u16) -> Vec<u8> {
        let mut p = vec![0x80, 96, 0, 0, 0, 0, seq as u8, 0, 0, 0, 0, 9];
        p[2..4].copy_from_slice(&seq.to_be_bytes());
        p.extend((0..50 + seq % 7).map(|i| (i * 31).wrapping_add(seq) as u8));
        p
    }

    #[test]
    fn overlapping_parity_rebuilds_two_losses_byte_for_byte() {
        let all: Vec<Vec<u8>> = (65_534u16..=65_535).chain(0..4).map(packet).collect();
        let parities: Vec<Vec<u8>> = fec::masks(all.len(), 3)
            .iter()
            .map(|row| {
                let covered: Vec<&[u8]> = row.iter().map(|&i| all[i].as_slice()).collect();
                fec::protect(&covered).unwrap()
            })
            .collect();
        let mut receiver = Receiver::new(9);
        let mut rebuilt = Vec::new();
        for p in all.iter().enumerate().filter(|p| p.0 != 1 && p.0 != 2) {
            rebuilt.extend(receiver.media(p.1.clone()));
        }
        for parity in &parities {
            rebuilt.extend(receiver.parity(parity));
        }
        rebuilt.sort_by_key(|p| all.iter().position(|a| a == p));
        assert_eq!(rebuilt, [all[1].clone(), all[2].clone()]);
    }
}
