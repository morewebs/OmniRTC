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

use omnirtc_sim::profiles::{self, Action, Profile};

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

/// Who is in a call with a starved listener.
#[derive(Debug, Clone, Copy)]
struct Call {
    /// People talking all the time, the speaker included.
    talking: usize,
    /// Others whose microphone is open and who say nothing.
    quiet: usize,
    /// Whether the speaker also shows a camera and a screen.
    video: bool,
}

fn call(profile: &Profile, call: Call, seed: u64) -> Score {
    let mut net = net::Net::new(profile, Side::Listener, seed);
    for who in 1..call.talking + call.quiet {
        net.add_mic(seed, who < call.talking);
    }
    if !call.video {
        net.voice_only();
    }
    net.run()
}

/// The worst-heard of everyone who talked: heard percent and longest silence.
fn worst(score: &Score) -> (f64, u64) {
    score.others.iter().fold(
        (score.heard_pct, score.silence_ms),
        |(heard, silence), other| (heard.min(other.0), silence.max(other.1)),
    )
}

/// Everyone who talked, as `(heard percent, longest silence ms)`.
fn everyone(score: &Score) -> impl Iterator<Item = (f64, u64)> + '_ {
    std::iter::once((score.heard_pct, score.silence_ms))
        .chain(score.others.iter().map(|o| (o.0, o.1)))
}

#[test]
fn two_people_are_both_heard_on_80_kbit() {
    for seed in [1, 2, 3] {
        let shape = Call {
            talking: 2,
            quiet: 0,
            video: false,
        };
        let score = call(&named("80kbit", 20), shape, seed);
        assert_eq!(score.conflicts, 0);
        let (heard, silence) = worst(&score);
        assert!(heard > 97.0 && silence < 500, "{seed}: {score:?}");
    }
}

#[test]
fn open_microphones_of_a_class_do_not_drown_who_talks() {
    for seed in [1, 2, 3] {
        let shape = Call {
            talking: 2,
            quiet: 18,
            video: false,
        };
        let score = call(&named("300kbit", 20), shape, seed);
        assert_eq!(score.conflicts, 0);
        let (heard, silence) = worst(&score);
        assert!(heard > 97.0 && silence < 500, "{seed}: {score:?}");
    }
}

#[test]
fn muted_microphones_do_not_hide_what_talk_costs() {
    for seed in [1, 2, 3] {
        let mut net = net::Net::new(&named("80kbit", 20), Side::Listener, seed);
        net.add_mic(seed, true);
        for _ in 0..4 {
            net.add_mic(seed, false);
        }
        net.voice_only();
        net.mute_quiet_mics();
        let score = net.run();
        let (heard, silence) = worst(&score);
        assert!(heard > 97.0 && silence < 500, "{seed}: {score:?}");
    }
}

/// 80 kbit/s for 15 s, then a clean link for 45 s, with `talking` people and every microphone
/// closing as the link comes back if `close`. Returns how long the camera stood still.
fn frozen_after_a_dip(seed: u64, talking: usize, close: bool) -> f64 {
    let mut profile = named("80kbit", 60);
    let clean = profiles::by_name("clean").expect("a profile of that name");
    profile.steps = vec![(15_000_000, Action::Set(clean.link))];
    let mut net = net::Net::new(&profile, Side::Listener, seed);
    for _ in 1..talking {
        net.add_mic(seed, true);
    }
    if close {
        net.close_mics_after(15_000_000);
    }
    net.run().camera.expect("a camera").frozen_pct
}

#[test]
fn pictures_return_after_a_dip() {
    let frozen = [1, 2, 3].map(|seed| frozen_after_a_dip(seed, 1, false));
    let mean = frozen.iter().sum::<f64>() / frozen.len() as f64;
    // A quarter of the time is the narrow link itself.
    assert!(mean < 60.0, "{frozen:?}");
}

#[test]
fn pictures_return_when_everyone_who_was_rationed_stops_sending() {
    for seed in [1, 2, 3] {
        let frozen = frozen_after_a_dip(seed, 2, true);
        assert!(frozen < 60.0, "{seed}: {frozen}");
    }
}

#[test]
fn a_picture_returns_when_it_was_paused_and_then_nothing_at_all_was_sent() {
    for seed in [1, 2, 3, 4, 5] {
        let frozen = frozen_after_a_dip(seed, 1, true);
        assert!(frozen < 60.0, "{seed}: {frozen}");
    }
}

/// Two talkers who both fall silent for 7 s now and then: a picture sent into the silence would
/// leave the estimate too high and be in the way when they go on.
#[test]
fn a_long_pause_in_talk_does_not_put_a_picture_in_the_way() {
    let heard: Vec<f64> = (1..=8)
        .map(|seed| {
            let mut net = net::Net::new(&named("80kbit", 30), Side::Listener, seed);
            net.add_mic(seed, true);
            net.pause_mics(15, 7);
            net.playout_ms(300);
            worst(&net.run()).0
        })
        .collect();
    let mean = heard.iter().sum::<f64>() / heard.len() as f64;
    assert!(mean > 85.0, "{heard:?}");
}

/// A full queue drops in runs too. Taken for fades, they would move the copies far back on a link
/// that loses nothing on its own, too far for what a shallow jitter buffer still plays.
#[test]
fn a_clean_narrow_link_is_not_taken_for_a_fading_one_after_a_pause() {
    let heard: Vec<f64> = (1..=16)
        .map(|seed| {
            let mut net = net::Net::new(&named("80kbit", 30), Side::Listener, seed);
            net.pause_mics(15, 7);
            net.playout_ms(400);
            net.run().heard_pct
        })
        .collect();
    let mean = heard.iter().sum::<f64>() / heard.len() as f64;
    assert!(mean > 86.0, "{heard:?}");
}

#[test]
fn a_crowd_talking_at_once_leaves_two_voices_whole_on_80_kbit() {
    for seed in [1, 2, 3] {
        let shape = Call {
            talking: 5,
            quiet: 0,
            video: false,
        };
        let score = call(&named("80kbit", 20), shape, seed);
        let whole = everyone(&score).filter(|v| v.0 > 97.0).count();
        assert_eq!(whole, 2, "{seed}: {score:?}");
    }
}

#[test]
fn a_speaker_with_camera_and_screen_is_heard_on_80_kbit() {
    for seed in [1, 2, 3] {
        let score = run(&named("80kbit", 30), Side::Listener, seed);
        assert!(score.heard_pct > 97.0, "{seed}: {score:?}");
    }
}

/// `cargo test --release -p omnirtc-sfu voices -- --ignored --nocapture`, `SEEDS=5`.
#[test]
#[ignore = "the scorecard of crowded calls: prints instead of asserting"]
fn voices() {
    let seeds: u64 = std::env::var("SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    println!("\nVOICES,profile,talking,quiet,video,worst_heard_pct,worst_silence_ms,p95_ms,whole");
    for name in ["80kbit", "80kbit-loss10", "300kbit", "1mbit", "mobile"] {
        for (talking, quiet, video) in [
            (1, 0, true),
            (1, 0, false),
            (2, 0, true),
            (2, 0, false),
            (5, 0, false),
            (2, 18, false),
        ] {
            let shape = Call {
                talking,
                quiet,
                video,
            };
            let (link, loss) = name.split_once("-loss").unwrap_or((name, ""));
            let mut profile = profiles::by_name(link).expect("a profile of that name");
            if let Ok(percent) = loss.parse::<f64>() {
                profile.link.loss = percent / 100.0;
            }
            let runs: Vec<Score> = (1..=seeds).map(|s| call(&profile, shape, s)).collect();
            let heard = runs.iter().map(|r| worst(r).0).sum::<f64>() / seeds as f64;
            let silence = runs.iter().map(|r| worst(r).1).max().unwrap_or(0);
            let p95 = runs.iter().map(|r| r.p95_ms).max().unwrap_or(0);
            // How many people, on average, were heard all but whole.
            let whole = runs
                .iter()
                .map(|r| everyone(r).filter(|v| v.0 > 97.0).count())
                .sum::<usize>() as f64
                / seeds as f64;
            println!(
                "VOICES,{name},{talking},{quiet},{video},{heard:.1},{silence},{p95},{whole:.1}"
            );
        }
    }
}

#[test]
fn a_voice_on_a_narrow_link_that_fades_is_all_but_whole() {
    let heard: Vec<f64> = (1..=16)
        .map(|seed| run(&named("1mbit-fade10", 30), Side::Listener, seed).heard_pct)
        .collect();
    let mean = heard.iter().sum::<f64>() / heard.len() as f64;
    assert!(mean > 94.3, "{heard:?}");
}

/// What arrives within 300 ms, roughly what the client's deepened jitter buffer can still use.
#[test]
fn pictures_do_not_make_a_voice_late_on_a_narrow_lossy_link() {
    let heard: Vec<f64> = (1..=6)
        .map(|seed| {
            let mut net = net::Net::new(&named("80kbit-loss10", 30), Side::Listener, seed);
            net.playout_ms(300);
            net.run().heard_pct
        })
        .collect();
    let mean = heard.iter().sum::<f64>() / heard.len() as f64;
    assert!(mean > 66.0, "{heard:?}");
}

/// Every slow and lossy profile, with one and two people talking, camera and screen on.
/// `cargo test --release -p omnirtc-sfu narrowloss -- --ignored --nocapture`, `SEEDS=5`,
/// `SCORE=80kbit` (a part of the name), `RESENDS=off` for a listener that asks for nothing again,
/// `PLAYOUT_MS=300` to count only what a shallower jitter buffer would still play.
#[test]
#[ignore = "the scorecard of slow and lossy links: prints instead of asserting"]
fn narrowloss() {
    let seeds: u64 = std::env::var("SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let only = std::env::var("SCORE").unwrap_or_default();
    let resends = std::env::var("RESENDS").as_deref() != Ok("off");
    println!(
        "\nNARROW,profile,talking,worst_heard_pct,worst_silence_ms,p95_ms,cam_fps,\
cam_frozen_pct,screen_fps,screen_frozen_pct,estimate_kbps,resent_pct,redundant_pct,\
cam_longest_wait_s,screen_longest_wait_s"
    );
    let picked: Vec<Profile> = profiles::combined()
        .into_iter()
        .filter(|p| only.split(',').any(|o| p.name.contains(o)))
        .collect();
    for profile in &picked {
        for talking in [1, 2] {
            let runs: Vec<Score> = (1..=seeds)
                .map(|seed| {
                    let mut net = net::Net::new(profile, Side::Listener, seed);
                    for _ in 1..talking {
                        net.add_mic(seed, true);
                    }
                    if !resends {
                        net.no_resends();
                    }
                    if let Some(ms) = std::env::var("PLAYOUT_MS")
                        .ok()
                        .and_then(|s| s.parse().ok())
                    {
                        net.playout_ms(ms);
                    }
                    net.run()
                })
                .collect();
            let mean = Score::mean(&runs);
            let heard = runs.iter().map(|r| worst(r).0).sum::<f64>() / seeds as f64;
            let silence = runs.iter().map(|r| worst(r).1).max().unwrap_or(0);
            let (camera, screen) = (mean.camera.unwrap(), mean.screen.unwrap());
            println!(
                "NARROW,{},{talking},{heard:.1},{silence},{},{:.2},{:.1},{:.2},{:.1},{:.0},{:.1},{:.1},{:.1},{:.1}",
                profile.name,
                mean.p95_ms,
                camera.fps,
                camera.frozen_pct,
                screen.fps,
                screen.frozen_pct,
                mean.estimate_kbps.unwrap_or(0.0),
                mean.resent_pct,
                mean.redundant_pct,
                camera.gap_s,
                screen.gap_s,
            );
        }
    }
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
