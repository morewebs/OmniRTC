//! The proving ground: a real [`crate::Room`] between real WebRTC stacks over simulated links, on
//! a virtual clock. A speaker publishes voice, a two-layer camera and a shared screen; a
//! listener receives them. One of the two has the bad network, in both directions.
//!
//! Every sending decision is the server's own. What a browser would do is modelled here, and
//! only that:
//!
//! - the publisher encodes at fixed bit rates (it does not adapt to its own uplink, so the
//!   scorecard's uplink runs publish voice only; `upload_scorecard` publishes video too), sends
//!   voice with one redundant copy, and resends on request, not twice within a round trip;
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
use omnirtc_sim::{Fades, LinkConfig};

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
fn deeper_redundancy_on_a_bad_uplink_needs_no_resend() {
    let profile = named("loss30", 15);
    // What a browser sends by itself, then what the client's `redundancy` option sends.
    let [plain, deeper] = [&[1][..], &[1, 2, 3, 12]].map(|back| {
        let runs = [1, 2, 3].map(|seed| {
            let mut net = net::Net::new(&profile, Side::Speaker, seed);
            net.voice.back = back;
            net.run().soon_pct
        });
        runs.iter().sum::<f64>() / 3.0
    });
    assert!(plain < 93.0 && deeper > 98.5, "{plain} {deeper}");
}

/// Uplinks for the speaker: lossy, bursty, narrow, and both at once.
fn uplinks() -> Vec<(&'static str, LinkConfig)> {
    let base = |loss| LinkConfig {
        loss,
        jitter_us: 5_000,
        ..LinkConfig::default()
    };
    let narrow = |rate_bps, loss| LinkConfig {
        rate_bps: Some(rate_bps),
        queue_us: 500_000,
        ..base(loss)
    };
    let burst = named("burst", 1).link;
    // Short outages: nothing gets through for this long, about this often.
    let cuts = |good_us, bad_us| LinkConfig {
        fades: Some(Fades {
            good_us,
            bad_us,
            loss: 1.0,
        }),
        ..base(0.0)
    };
    vec![
        ("cut300", cuts(5_000_000, 300_000)),
        ("cut600", cuts(8_000_000, 600_000)),
        ("clean", base(0.0)),
        (
            "reorder",
            LinkConfig {
                jitter_us: 30_000,
                ..base(0.0)
            },
        ),
        ("loss5", base(0.05)),
        ("loss10", base(0.10)),
        ("loss15", base(0.15)),
        ("loss20", base(0.20)),
        ("loss30", base(0.30)),
        ("burst", burst.clone()),
        ("80k", narrow(80_000, 0.0)),
        ("80k+l10", narrow(80_000, 0.10)),
        ("300k", narrow(300_000, 0.0)),
        ("300k+l10", narrow(300_000, 0.10)),
        ("1000k", narrow(1_000_000, 0.0)),
        ("1000k+l10", narrow(1_000_000, 0.10)),
        (
            "1000k+burst",
            LinkConfig {
                fades: burst.fades,
                ..narrow(1_000_000, 0.0)
            },
        ),
    ]
}

/// What the speaker publishes. Most of a class has no screen shared, but its sender is there.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Sends {
    Voice,
    Camera,
    CameraAndScreen,
}

fn upload(
    seconds: u64,
    name: &'static str,
    link: LinkConfig,
    sends: Sends,
    emergency: bool,
    seed: u64,
) -> Score {
    let mut profile = named("clean", seconds);
    profile.name = name;
    profile.link = link;
    let mut net = net::Net::with_video(&profile, Side::Speaker, seed, sends != Sends::Voice);
    net.sharing = sends == Sends::CameraAndScreen;
    net.emergency = emergency;
    net.run()
}

#[test]
fn a_bad_upload_is_asked_for_sparingly_and_the_picture_still_moves() {
    let run = |name: &str| {
        let link = uplinks().into_iter().find(|u| u.0 == name).unwrap().1;
        let runs = [1, 2, 3].map(|seed| {
            let sends = Sends::CameraAndScreen;
            upload(15, "upload", link.clone(), sends, false, seed)
        });
        Score::mean(&runs)
    };
    // Side by side: each is its own call on its own clock.
    let [reordered, lossy, heavy, narrow] = std::thread::scope(|scope| {
        ["reorder", "loss10", "loss20", "1000k"]
            .map(|name| scope.spawn(move || run(name)))
            .map(|case| case.join().expect("a run panicked"))
    });
    // Packets that are only late are not asked for.
    assert!(reordered.requests_per_s < 1.0, "{reordered:?}");
    // Nothing twice before an answer could have come, and the picture hardly stands.
    assert!(lossy.requests_early_pct < 2.0, "{lossy:?}");
    assert!(lossy.camera.unwrap().frozen_pct < 10.0, "{lossy:?}");
    assert!(lossy.screen.unwrap().frozen_pct < 10.0, "{lossy:?}");
    // At heavy loss the small layer is served: it comes through whole far more often.
    assert!(heavy.camera.unwrap().frozen_pct < 30.0, "{heavy:?}");
    // Asking never floods an uplink that the video already fills.
    assert!(narrow.resent_pct < 40.0, "{narrow:?}");
}

#[test]
fn a_screen_sender_with_nothing_to_send_does_not_lose_the_requests() {
    let link = uplinks().into_iter().find(|u| u.0 == "loss10").unwrap().1;
    let runs = [1, 2, 3].map(|seed| upload(15, "upload", link.clone(), Sends::Camera, false, seed));
    let m = Score::mean(&runs);
    assert!(m.camera.unwrap().frozen_pct < 10.0, "{m:?}");
}

/// The speaker's bad upload with camera and screen on (the publisher does not adapt), the same with
/// emergency repair, with the camera alone, then with voice alone. `SCORE` and `SEEDS` as for the scorecard.
#[test]
#[ignore = "the upload scorecard: takes a while, prints instead of asserting"]
fn upload_scorecard() {
    let only = std::env::var("SCORE").ok().filter(|s| !s.is_empty());
    let seeds: u64 = std::env::var("SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    println!(
        "\nUP,sends,emergency,link,heard%,soon%,p95ms,cam_fps,cam_frozen%,screen_fps,screen_frozen%,asked/s,asked_early%,resent%,needless%,conflicts"
    );
    for (sends, emergency) in [
        (Sends::CameraAndScreen, false),
        (Sends::CameraAndScreen, true),
        (Sends::Camera, false),
        (Sends::Voice, false),
    ] {
        for (name, link) in uplinks() {
            if only
                .as_ref()
                .is_some_and(|o| !o.split(',').any(|n| n == name))
            {
                continue;
            }
            let runs: Vec<Score> = (1..=seeds)
                .map(|seed| upload(30, name, link.clone(), sends, emergency, seed))
                .collect();
            let m = Score::mean(&runs);
            let v = |v: Option<score::Video>| {
                v.map_or("-,-".into(), |v| {
                    format!("{:.1},{:.1}", v.fps, v.frozen_pct)
                })
            };
            println!(
                "UP,{sends:?},{emergency},{name},{:.1},{:.1},{},{},{},{:.1},{:.1},{:.1},{:.1},{}",
                m.heard_pct,
                m.soon_pct,
                m.p95_ms,
                v(m.camera),
                v(m.screen),
                m.requests_per_s,
                m.requests_early_pct,
                m.resent_pct,
                m.needless_pct,
                m.conflicts,
            );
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
