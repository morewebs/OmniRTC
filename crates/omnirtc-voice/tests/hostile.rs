//! Whatever arrives from the network, nothing here may panic. Inputs are random but seeded, so a
//! failure repeats.

use omnirtc_voice::packet;

#[test]
fn voice_packets() {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut below = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    for _ in 0..100_000 {
        let mut data: Vec<u8> = (0..below(64))
            .map(|_| match below(4) {
                0 => 0,
                1 => 0xff,
                _ => below(256) as u8,
            })
            .collect();
        // Often shaped like a voice packet, to reach the lengths inside it.
        if data.len() >= 16 && below(4) > 0 {
            data[..3].copy_from_slice(&[0x4B, 0x41, below(16) as u8]);
            let start = data.len() - usize::from(data[2]).min(data.len() - 3);
            if start < data.len() {
                data[start] = 0xF7;
            }
        }
        packet::inspect(&data);
    }
}
