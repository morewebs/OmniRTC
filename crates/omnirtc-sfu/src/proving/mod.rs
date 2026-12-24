//! The proving ground: a real [`crate::Room`] between real WebRTC stacks over simulated links, on
//! a virtual clock. A speaker publishes voice, a two-layer camera and a shared screen; a
//! listener receives them. One of the two has the bad network, in both directions.
//!
//! Every sending decision is the server's own. What a browser would do is modelled here, and
//! only that:
//!
//! - the publisher encodes at fixed bit rates (it does not adapt to its own uplink, so uplink
//!   runs publish voice only), sends voice with one redundant copy, and resends on request;
//! - the listener asks for resends through str0m on a 100 ms grid (str0m gives a packet up
//!   after five requests, or once a hundred newer ones are in; browsers try longer, so frozen
//!   video under heavy loss is on the pessimistic side), plays a voice frame if it arrives within
//!   [`score::PLAYOUT_US`], and shows a video frame once it and the frame it refers to are
//!   complete (no jitter buffer);
//! - after silence the client starts over with a new ICE username, on the timings of the
//!   JavaScript `MediaConnection` (it never replaces the whole connection).
//!
//! Signalling is instant and reliable, and there is no TCP path.
//!
//! Scorecard (under a minute): `cargo test --release -p omnirtc-sfu scorecard -- --ignored
//! --nocapture`. `SCORE=loss10,outage3` picks profiles, `SEEDS=5` changes the number of seeds.

mod media;
mod net;
mod score;

use omnirtc_sim::profiles::{self, Profile};

use score::Score;
pub(crate) use score::Tapped;

/// Which of the two is on the bad network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Listener,
    Speaker,
}

fn run(profile: &Profile, side: Side, seed: u64) -> Score {
    let emergency = std::env::var("EMERGENCY").is_ok_and(|on| on == "1");
    run_with(profile, side, seed, emergency)
}

fn run_with(profile: &Profile, side: Side, seed: u64, emergency: bool) -> Score {
    let mut net = net::Net::new(profile, side, seed);
    net.emergency = emergency;
    net.run()
}

fn named(name: &str, seconds: u64) -> Profile {
    let mut profile = profiles::by_name(name).expect("a profile of that name");
    profile.duration_us = seconds * 1_000_000;
    profile
}

#[test]
fn a_clean_call_delivers_everything_and_repairs_nothing() {
    for seed in [1, 2] {
        // The screen takes some seconds to reach its full frame rate at the start of a call.
        let score = run(&named("clean", 20), Side::Listener, seed);
        assert_eq!(score.conflicts, 0);
        assert!(score.heard_pct > 99.9, "{score:?}");
        assert!(score.silence_ms == 0 && score.p95_ms < 150, "{score:?}");
        // The high layer at 24 frames a second, and the screen at 10.
        let (camera, screen) = (score.camera.unwrap(), score.screen.unwrap());
        assert!(camera.fps > 22.0 && camera.high_pct > 90.0, "{score:?}");
        assert!(screen.fps > 8.0, "{score:?}");
        assert!(
            camera.frozen_pct < 1.0 && screen.frozen_pct < 1.0,
            "{score:?}"
        );
        assert!(
            score.resent_pct < 0.5 && score.needless_pct < 0.5,
            "{score:?}"
        );
    }
}

#[test]
fn loss_shows_up_as_repair_and_needless_repair_is_part_of_it() {
    let score = run(&named("loss10", 10), Side::Listener, 3);
    assert_eq!(score.conflicts, 0);
    assert!(score.resent_pct > 5.0, "{score:?}");
    assert!(score.redundant_pct > 1.0, "{score:?}");
    assert!(
        score.needless_pct > 0.0 && score.needless_pct < score.resent_pct + score.redundant_pct,
        "{score:?}"
    );
}

#[test]
fn an_outage_is_a_silence_of_its_length_and_the_call_comes_back() {
    let score = run(&named("outage3", 15), Side::Listener, 1);
    assert!((3_000..4_500).contains(&score.silence_ms), "{score:?}");
    assert!(score.back_ms.is_some_and(|ms| ms < 1_500), "{score:?}");
    assert!(
        score.heard_pct > 75.0 && score.heard_pct <= 80.5,
        "{score:?}"
    );
}

#[test]
fn a_speaker_on_a_lossy_uplink_is_measured_at_the_listener() {
    let score = run(&named("loss20", 10), Side::Speaker, 1);
    // One copy of the frame before is all the browser sends: about loss squared is left.
    assert!(
        score.heard_pct > 92.0 && score.heard_pct < 99.0,
        "{score:?}"
    );
    assert!(score.redundant_pct > 90.0, "{score:?}");
}

#[test]
fn repair_stays_under_its_cap_and_emergency_raises_it_in_the_middle_of_a_call() {
    // Resending all of what a loss of 45% takes would be 80% of the media.
    let mut profile = named("loss30", 10);
    profile.link.loss = 0.45;
    let mut frozen = [0.0, 0.0];
    for seed in [1, 2, 3, 4] {
        let normal = run_with(&profile, Side::Listener, seed, false);
        let emergency = run_with(&profile, Side::Listener, seed, true);
        // Resends by default stay at their 40% share, plus a little for the floor.
        assert!(normal.resent_pct < 45.0, "{normal:?}");
        assert!(
            emergency.resent_pct > normal.resent_pct + 10.0 && emergency.resent_pct < 155.0,
            "{normal:?} {emergency:?}"
        );
        assert_eq!(emergency.conflicts, 0);
        for (sum, score) in frozen.iter_mut().zip([normal, emergency]) {
            *sum += score.camera.expect("a camera").frozen_pct;
        }
    }
    // More bytes are only worth it if more is seen.
    assert!(frozen[1] < frozen[0] - 10.0, "{frozen:?}");
}

#[test]
fn a_link_that_only_reorders_gets_next_to_no_resends() {
    for seed in [1, 2, 3] {
        // About 2% of the media was sent again for nothing before.
        let score = run(&named("jitter", 20), Side::Listener, seed);
        assert!(score.resent_pct < 1.0, "{score:?}");
    }
}

#[test]
fn resends_do_not_pile_on_to_a_link_that_is_too_narrow() {
    for seed in [1, 2, 3] {
        for name in ["300kbit", "80kbit"] {
            let score = run(&named(name, 20), Side::Listener, seed);
            assert!(score.resent_pct < 5.0, "{name}: {score:?}");
        }
    }
}

/// Everything, averaged over seeds; the longest silence and the slowest return are the worst seen.
#[test]
#[ignore = "the scorecard: takes a while, prints instead of asserting"]
fn scorecard() {
    let only = std::env::var("SCORE").ok().filter(|s| !s.is_empty());
    let seeds: u64 = std::env::var("SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    let picked: Vec<Profile> = profiles::all()
        .into_iter()
        .filter(|p| {
            only.as_ref()
                .is_none_or(|o| o.split(',').any(|n| n == p.name))
        })
        .collect();
    let jobs: Vec<(Side, &Profile)> = [Side::Listener, Side::Speaker]
        .into_iter()
        .flat_map(|side| picked.iter().map(move |p| (side, p)))
        .collect();
    // Two at a time: this computer may be busy, and the results do not depend on speed.
    let rows: Vec<Vec<Score>> = std::thread::scope(|scope| {
        let halves: Vec<_> = (0..2)
            .map(|half| {
                let jobs = &jobs;
                scope.spawn(move || {
                    jobs.iter()
                        .enumerate()
                        .skip(half)
                        .step_by(2)
                        .map(|(i, (side, p))| (i, (1..=seeds).map(|s| run(p, *side, s + std::env::var("SEED0").ok().and_then(|v| v.parse().ok()).unwrap_or(0))).collect()))
                        .collect::<Vec<(usize, Vec<Score>)>>()
                })
            })
            .collect();
        let mut rows: Vec<_> = halves
            .into_iter()
            .flat_map(|h| h.join().expect("a run panicked"))
            .collect();
        rows.sort_by_key(|row| row.0);
        rows.into_iter().map(|row| row.1).collect()
    });
    println!("\n{}", score::table_header());
    for ((side, profile), runs) in jobs.iter().zip(&rows) {
        let side = match side {
            Side::Listener => "down",
            Side::Speaker => "up",
        };
        println!("{}", Score::mean(runs).table_row(side, profile.name));
    }
    println!("\nCSV,{}", score::CSV_HEADER);
    for ((side, profile), runs) in jobs.iter().zip(&rows) {
        let side = match side {
            Side::Listener => "down",
            Side::Speaker => "up",
        };
        println!("CSV,{}", Score::mean(runs).csv(side, profile.name, seeds));
    }
}

/// Heavy loss and long round trips, which the named profiles leave out. `SEED0` moves the seeds,
/// `EMERGENCY=1` turns emergency repair on.
#[test]
#[ignore = "a sweep: takes a while, prints instead of asserting"]
fn heavy_loss_and_long_round_trips() {
    let base: u64 = std::env::var("SEED0")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // Name, the profile it starts from, loss and one-way delay where they differ.
    let cases: [(&str, &str, Option<f64>, Option<u64>); 10] = [
        ("loss15-rtt300", "loss2", Some(0.15), Some(150)),
        ("loss30-rtt300", "loss2", Some(0.30), Some(150)),
        ("loss40", "loss2", Some(0.40), None),
        ("loss50", "loss2", Some(0.50), None),
        ("loss40-rtt300", "loss2", Some(0.40), Some(150)),
        ("burst-rtt300", "burst", None, Some(150)),
        ("mobile-rtt300", "mobile", None, Some(150)),
        ("1mbit-loss10", "1mbit", Some(0.10), None),
        ("300kbit-loss10", "300kbit", Some(0.10), None),
        ("1mbit-loss30", "1mbit", Some(0.30), None),
    ];
    println!("\n{}", score::table_header());
    for (name, from, loss, delay) in cases {
        let mut profile = named(from, 30);
        if let Some(loss) = loss {
            profile.link.loss = loss;
        }
        if let Some(ms) = delay {
            profile.link.delay_us = ms * 1_000;
        }
        let runs: Vec<Score> = (1..=20)
            .map(|s| run(&profile, Side::Listener, base + s))
            .collect();
        println!("{}", Score::mean(&runs).table_row("down", name));
    }
}
