//! Whatever arrives from the network, nothing here may panic. Inputs are random but seeded, so a
//! failure repeats.

use std::time::{Duration, Instant};

use omnirtc_core::allocator::{Allocator, Layer, Priority, Source};
use omnirtc_core::bwe::BandwidthController;
use omnirtc_core::numbering::{Numbering, extend};
use omnirtc_core::pacer::Pacer;
use omnirtc_core::path::{is_binding_success, parse_binding_request};
use omnirtc_core::red::{self, Frame, History};
use omnirtc_core::video::{parse_h264, parse_vp8, parse_vp9, rewrite_vp8};
use omnirtc_sim::Rng;

const ROUNDS: usize = 20_000;

fn below(rng: &mut Rng, n: u64) -> u64 {
    (rng.unit() * n as f64) as u64
}

/// Random bytes, biased towards the extremes that length and flag fields care about.
fn bytes(rng: &mut Rng, max: u64) -> Vec<u8> {
    (0..below(rng, max + 1))
        .map(|_| match below(rng, 4) {
            0 => 0,
            1 => 0xff,
            _ => below(rng, 256) as u8,
        })
        .collect()
}

/// Any number, with the ends of the range often.
fn number(rng: &mut Rng) -> u64 {
    match below(rng, 4) {
        0 => below(rng, 40),
        1 => u64::from(u32::MAX) - below(rng, 40),
        2 => (1 << 62) - below(rng, 40),
        _ => below(rng, 1 << 40),
    }
}

#[test]
fn redundancy_headers() {
    for seed in 1..=3 {
        let mut rng = Rng::new(seed);
        let mut history = History::default();
        for _ in 0..ROUNDS {
            let payload = bytes(&mut rng, 80);
            let (seq, timestamp) = (number(&mut rng), number(&mut rng) as u32);
            let Some(frames) = red::parse(&payload, seq, timestamp) else {
                continue;
            };
            assert!(frames.len() <= 5);
            for frame in frames {
                history.insert(frame);
            }
            let primary = Frame {
                seq,
                timestamp,
                data: bytes(&mut rng, 1_300),
            };
            let back = [below(&mut rng, 40), number(&mut rng)];
            red::build(111, &primary, &history, &back);
        }
    }
}

#[test]
fn video_payloads() {
    for seed in 1..=3 {
        let mut rng = Rng::new(seed);
        for _ in 0..ROUNDS {
            let mut payload = bytes(&mut rng, 12);
            parse_h264(&payload);
            if let Some(info) = parse_vp8(&payload) {
                let id = below(&mut rng, 1 << 16) as u16;
                rewrite_vp8(&mut payload, &info, Some(id), Some(id as u8));
            }
            if let Some(info) = parse_vp9(&payload) {
                let id = below(&mut rng, 1 << 16) as u16;
                rewrite_vp8(&mut payload, &info, Some(id), Some(id as u8));
            }
        }
    }
}

#[test]
fn connectivity_checks() {
    for seed in 1..=3 {
        let mut rng = Rng::new(seed);
        for _ in 0..ROUNDS {
            let mut data = bytes(&mut rng, 64);
            // Often with a good header, to reach the attributes.
            if data.len() >= 20 && below(&mut rng, 4) > 0 {
                data[..2].copy_from_slice(&[0, 1]);
                data[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes());
                if data.len() >= 24 {
                    data[20..23].copy_from_slice(&[0, 6, 0]);
                }
            }
            parse_binding_request(&data);
            is_binding_success(&data);
        }
    }
}

#[test]
fn numbering() {
    for seed in 1..=3 {
        let mut rng = Rng::new(seed);
        let mut numbers = Numbering::default();
        let mut extended = None;
        for _ in 0..ROUNDS {
            // Sequence numbers come from 16-bit fields extended by the receiver.
            extended = Some(extend(extended, below(&mut rng, 1 << 16), 16));
            let input = extended.unwrap_or_default();
            match below(&mut rng, 8) {
                0 => numbers.resync(input),
                1 => numbers.resync(0),
                2 => drop(numbers.skip(input)),
                3 => drop(numbers.skip(0)),
                _ => drop(numbers.map(input)),
            }
        }
    }
}

#[test]
fn feedback_that_makes_no_sense() {
    for seed in 1..=3 {
        let mut rng = Rng::new(seed);
        let start = Instant::now();
        let mut now = start;
        let mut bwe = BandwidthController::new(start);
        for _ in 0..2_000 {
            now += Duration::from_millis(below(&mut rng, 2_000));
            for _ in 0..below(&mut rng, 20) {
                bwe.on_sent(
                    below(&mut rng, 64) as u16,
                    number(&mut rng) as usize % 65_536,
                    now,
                );
            }
            let results: Vec<_> = (0..below(&mut rng, 40))
                .map(|_| {
                    let arrival = (below(&mut rng, 3) > 0)
                        .then(|| number(&mut rng) as i64 - below(&mut rng, 1 << 40) as i64);
                    (below(&mut rng, 80) as u16, arrival)
                })
                .collect();
            bwe.on_feedback(results, now);
            if below(&mut rng, 50) == 0 {
                bwe.path_changed();
            }
            assert!((80_000..=8_000_000).contains(&bwe.estimate_bps()));
            assert!((0.0..=1.0).contains(&bwe.loss()));
        }
    }
}

#[test]
fn layers_and_budgets_that_come_and_go() {
    for seed in 1..=3 {
        let mut rng = Rng::new(seed);
        let mut now = Instant::now();
        let mut allocator: Allocator<u32> = Allocator::default();
        let mut pacer = Pacer::default();
        for _ in 0..2_000 {
            now += Duration::from_millis(below(&mut rng, 3_000));
            let sources: Vec<Source<u32>> = (0..below(&mut rng, 8) as u32)
                .map(|key| Source {
                    key,
                    priority: [Priority::Share, Priority::Speaker, Priority::Camera]
                        [below(&mut rng, 3) as usize],
                    options: (0..below(&mut rng, 4) as u8)
                        .map(|spatial| {
                            let temporal = below(&mut rng, 3) as u8;
                            (Layer { spatial, temporal }, below(&mut rng, 2_000_000))
                        })
                        .collect(),
                })
                .collect();
            allocator.allocate(&sources, below(&mut rng, 3_000_000), now);
            pacer.push(
                below(&mut rng, 4) as usize,
                number(&mut rng) as usize % 65_536,
                (),
                now,
            );
            pacer.drain(number(&mut rng), number(&mut rng), now);
        }
    }
}
