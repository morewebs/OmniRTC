//! The proving ground: a real [`crate::Room`] between real WebRTC stacks over simulated links, on
//! a virtual clock. A speaker publishes voice, a two-layer camera and a screen share in two qualities; a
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
    net::Net::new(profile, side, seed).run()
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

/// A screen's keyframe takes seconds on a weak link. Thrown away half sent it is only asked
/// for again, and sent faster than the link takes it, it stands in front of the voice.
#[test]
fn a_screen_keyframe_gets_through_a_weak_link_behind_the_voice() {
    let mut frozen = 0.0;
    for seed in [1, 2, 3, 4] {
        let score = run(&named("300kbit", 30), Side::Listener, seed);
        assert!(score.heard_pct > 99.0, "{score:?}");
        frozen += score.screen.unwrap().frozen_pct / 4.0;
    }
    assert!(frozen < 90.0, "{frozen}");
}

/// The rest of a paused screen's keyframe would go into the link that has no room for it.
#[test]
fn a_paused_screen_does_not_go_on_filling_the_link() {
    let mut heard = 0.0;
    for seed in [1, 2, 3, 4, 5, 6] {
        heard += run(&named("80kbit", 30), Side::Listener, seed).heard_pct / 6.0;
    }
    assert!(heard > 91.0, "{heard}");
}

/// Counted as running cost, a screen's keyframe gets the screen paused for having sent it.
#[test]
fn a_screen_stays_on_after_its_keyframe() {
    for seed in [1, 2] {
        let score = run(&named("1mbit", 30), Side::Listener, seed);
        assert!(score.screen.unwrap().frozen_pct < 20.0, "{score:?}");
    }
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
                        .map(|(i, (side, p))| (i, (1..=seeds).map(|s| run(p, *side, s)).collect()))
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
