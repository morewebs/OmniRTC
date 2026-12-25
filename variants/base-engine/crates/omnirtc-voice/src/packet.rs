//! The wire format: a single-frame Opus packet (RFC 6716) whose padding carries the sequence
//! number and the repair symbols of a sliding-window code (the idea of RFC 8681). Any Opus
//! decoder plays the frame and skips the rest.
//!
//! Padding: `0xF7, seq (u16), window (u8), count (u8), count * (length (u16), symbol)`.

/// The largest packet accepted: it has to fit one datagram.
pub const MAX_LEN: usize = 1200;
/// The longest run of earlier frames a repair symbol may cover.
pub const MAX_WINDOW: u8 = 48;
const MAGIC: u8 = 0xF7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub seq: u16,
    pub window: u8,
    pub repairs: u8,
}

/// Reads the header of a voice packet; `None` for anything else.
pub fn inspect(data: &[u8]) -> Option<Header> {
    if data.len() < 8 || data.len() > MAX_LEN || data[0] & 3 != 3 || data[1] != 0x41 {
        return None;
    }
    let mut at = 2;
    let mut padding = 0;
    while *data.get(at)? == 255 {
        padding += 254;
        at += 1;
    }
    padding += usize::from(data[at]);
    let start = data.len().checked_sub(padding)?;
    if start < at + 1 {
        return None;
    }
    let [magic, high, low, window, repairs] = *data.get(start..start + 5)? else {
        return None;
    };
    if magic != MAGIC || window > MAX_WINDOW {
        return None;
    }
    let mut end = start + 5;
    for _ in 0..repairs {
        let width = usize::from(u16::from_be_bytes([*data.get(end)?, *data.get(end + 1)?]));
        end += 2 + width;
    }
    (end == data.len()).then_some(Header {
        seq: u16::from_be_bytes([high, low]),
        window,
        repairs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Built by the browser encoder: two frames, the second with one repair over the first.
    fn sample() -> Vec<u8> {
        vec![
            0x4B, 0x41, 0x0C, 1, 2, 3, // TOC, count byte, 12 bytes of padding, frame
            0xF7, 0x00, 0x07, 1, 1, 0, 5, 9, 9, 9, 9, 9,
        ]
    }

    #[test]
    fn reads_a_voice_packet() {
        assert_eq!(
            inspect(&sample()),
            Some(Header {
                seq: 7,
                window: 1,
                repairs: 1
            })
        );
    }

    #[test]
    fn rejects_anything_else() {
        assert_eq!(inspect(&[0x48, 1, 2, 3, 4, 5, 6, 7, 8]), None);
        let mut short = sample();
        short.pop();
        assert_eq!(inspect(&short), None);
        for length in 0..sample().len() {
            inspect(&sample()[..length]);
        }
        assert_eq!(inspect(&vec![0x4B; MAX_LEN + 1]), None);
    }
}
