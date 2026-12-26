//! The proving ground: a real [`crate::Room`] between real WebRTC stacks over simulated links, on
//! a virtual clock. A speaker publishes voice, a two-layer camera and a screen share in two qualities; a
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
//! - where video parity is on, the listener rebuilds lost packets as libwebrtc does (see
//!   `recover`), and every rebuilt packet is compared with the one sent;
//! - after silence the client starts over with a new ICE username, on the timings of the
//!   JavaScript `MediaConnection` (it never replaces the whole connection).
//!
//! Signalling is instant and reliable, and there is no TCP path.
//!
//! Scorecard (under a minute): `cargo test --release -p omnirtc-sfu scorecard -- --ignored
//! --nocapture`. `SCORE=loss10,outage3` picks profiles, `SEEDS=5` changes the number of seeds,
//! `PARITY=on` turns video parity on, `RESENDS=off` stops the server answering requests for
//! lost video, `DELAY_MS=100` changes the bad link's one-way delay and `RATE_KBPS=1000` gives it
//! that rate.

mod media;
mod net;
mod recover;
mod score;

use omnirtc_sim::profiles::{self, Action, Profile};
use omnirtc_sim::{Fades, LinkConfig};

use score::Score;
pub(crate) use score::Tapped;

/// Which of the two is on the bad network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Listener,
    Speaker,
}

/// What is switched on or off besides the profile.
#[derive(Debug, Clone, Copy)]
struct Options {
    /// [`crate::Room::set_video_parity`].
    parity: bool,
    /// Whether the server answers requests for lost video at all.
    resends: bool,
    /// One-way delay of the bad link in place of the profile's.
    delay_us: Option<u64>,
    /// Rate of the bad link, with half a second of queue, in place of the profile's: what gives
    /// any profile a narrow link.
    rate_bps: Option<u64>,
    /// [`crate::Room::set_emergency_repair`], switched on once the call meets its network.
    emergency: bool,
    /// The screen as a browser encodes a page of text: little between keyframes, each of which
    /// is seconds of a slow link. Without it the large quality costs 600 kbit/s all the time,
    /// so a slow link never takes it, and its keyframes are never in anyone's way.
    text_screen: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            parity: false,
            resends: true,
            delay_us: None,
            rate_bps: None,
            text_screen: false,
            emergency: false,
        }
    }
}

fn run(profile: &Profile, side: Side, seed: u64) -> Score {
    let emergency = std::env::var("EMERGENCY").is_ok_and(|on| on == "1");
    run_with(
        profile,
        side,
        seed,
        Options {
            emergency,
            ..Options::default()
        },
    )
}

fn run_with(profile: &Profile, side: Side, seed: u64, options: Options) -> Score {
    net::Net::new(profile, side, seed, options).run()
}

/// `SEED0` moves the seeds of the scorecard and the sweep.
fn seed_base() -> u64 {
    std::env::var("SEED0")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Emergency repair switched on once the call meets its network.
const EMERGENCY_ON: Options = Options {
    parity: false,
    resends: true,
    delay_us: None,
    rate_bps: None,
    emergency: true,
    text_screen: false,
};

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
    let mut net = net::Net::new(profile, Side::Listener, seed, Options::default());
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

/// The client takes a voice the server holds back for a broken media path and fetches it over
/// the relay, so the channel's packets are all forwarded. They cannot share packets either.
#[test]
fn voice_channel_microphones_are_not_left_out_on_a_narrow_link() {
    for seed in [1, 2, 3] {
        let mut net = net::Net::new(
            &named("300kbit", 20),
            Side::Listener,
            seed,
            Options::default(),
        );
        for _ in 0..8 {
            net.add_mic(seed, false);
        }
        net.voice_only();
        net.mute_quiet_mics();
        net.channel_voice();
        let score = net.run();
        assert_eq!(score.conflicts, 0);
        // Some 1400 frames each. Withheld, as ordinary microphones are here, under 200 of them
        // come; the link is a little short of all, so not every one does.
        assert!(score.arrived.iter().all(|&n| n > 450), "{seed}: {score:?}");
        assert!(score.heard_pct > 97.0, "{seed}: {score:?}");
    }
}

#[test]
fn muted_microphones_do_not_hide_what_talk_costs() {
    for seed in [1, 2, 3] {
        let mut net = net::Net::new(
            &named("80kbit", 20),
            Side::Listener,
            seed,
            Options::default(),
        );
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
    let mut net = net::Net::new(&profile, Side::Listener, seed, Options::default());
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
    // What the camera costs swings around what the link is thought to carry, and it was taken up
    // and dropped to the end of about 6 calls in 100. Now it is under 1.
    let frozen = (1..=60).map(|seed| frozen_after_a_dip(seed, 1, true));
    let stuck: Vec<f64> = frozen.filter(|frozen| *frozen > 60.0).collect();
    assert!(stuck.len() <= 2, "{stuck:?}");
}

/// Two talkers who both fall silent for 7 s now and then: a picture sent into the silence would
/// leave the estimate too high and be in the way when they go on.
#[test]
fn a_long_pause_in_talk_does_not_put_a_picture_in_the_way() {
    let heard: Vec<f64> = (1..=8)
        .map(|seed| {
            let mut net = net::Net::new(
                &named("80kbit", 30),
                Side::Listener,
                seed,
                Options::default(),
            );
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
    let heard: Vec<f64> = (1..=64)
        .map(|seed| {
            let mut net = net::Net::new(
                &named("80kbit", 30),
                Side::Listener,
                seed,
                Options::default(),
            );
            net.pause_mics(15, 7);
            net.playout_ms(400);
            net.run().heard_pct
        })
        .collect();
    let mean = heard.iter().sum::<f64>() / heard.len() as f64;
    assert!(mean > 85.0, "{mean}");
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
    // Judged on the mean: str0m draws random ids, so one seed ranges from about 96 to 99 from run
    // to run, on either side of the line.
    let heard = [1, 2, 3, 4, 5, 6].map(|seed| {
        let score = run(&named("80kbit", 30), Side::Listener, seed);
        assert!(score.heard_pct > 94.0, "{seed}: {score:?}");
        score.heard_pct
    });
    assert!(heard.iter().sum::<f64>() / 6.0 > 97.0, "{heard:?}");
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
            let mut net = net::Net::new(
                &named("80kbit-loss10", 30),
                Side::Listener,
                seed,
                Options::default(),
            );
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
    let picked: Vec<Profile> = profiles::all()
        .into_iter()
        .filter(|p| p.name.contains("bit-loss"))
        .chain(profiles::combined())
        .filter(|p| only.split(',').any(|o| p.name.contains(o)))
        .collect();
    for profile in &picked {
        for talking in [1, 2] {
            let runs: Vec<Score> = (1..=seeds)
                .map(|seed| {
                    let mut net = net::Net::new(profile, Side::Listener, seed, Options::default());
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

/// A screen's keyframe takes seconds on a weak link. Thrown away half sent it is only asked
/// for again, and sent faster than the link takes it, it stands in front of the voice. On 500
/// kbit/s there is room for it beside the camera; on 300 the camera has the room.
#[test]
fn a_screen_keyframe_gets_through_a_weak_link_behind_the_voice() {
    let mut profile = named("300kbit", 30);
    profile.link.rate_bps = Some(500_000);
    // One call differs much from the next: whether the first keyframe is through early decides.
    let runs: Vec<Score> = std::thread::scope(|scope| {
        let profile = &profile;
        let runs: Vec<_> = (1..=12)
            .map(|seed| scope.spawn(move || run(profile, Side::Listener, seed)))
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("a run panicked"))
            .collect()
    });
    let score = Score::mean(&runs);
    assert!(score.heard_pct > 99.0, "{score:?}");
    assert!(score.screen.unwrap().frozen_pct < 60.0, "{score:?}");
}

/// Voice comes first: with a camera and a screen to carry, on a link too narrow for both, it
/// must not wait behind them. Counted without its packet headers the voice took four times
/// what was left for it: with loss on top, one frame in twenty waited almost 400 ms.
#[test]
fn voice_does_not_wait_behind_video_on_a_narrow_link() {
    let profile = named("300kbit-loss10", 30);
    let runs: Vec<Score> = std::thread::scope(|scope| {
        let profile = &profile;
        let runs: Vec<_> = (1..=16)
            .map(|seed| scope.spawn(move || run(profile, Side::Listener, seed)))
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("a run panicked"))
            .collect()
    });
    let score = Score::mean(&runs);
    assert!(score.p95_ms < 310, "{score:?}");
    assert!(score.heard_pct > 97.0, "{score:?}");
    // And not by the camera standing still.
    assert!(score.camera.unwrap().frozen_pct < 65.0, "{score:?}");
}

/// A screen's keyframe takes seconds of a narrow link. The camera keeps its rate meanwhile:
/// queued behind the whole keyframe it stood for all of those seconds.
#[test]
fn a_camera_keeps_moving_on_a_link_too_slow_for_the_screen() {
    let frozen: Vec<f64> = [1, 2, 3, 4, 5, 6]
        .map(|seed| {
            let text = Options {
                text_screen: true,
                ..Options::default()
            };
            let score = run_with(&named("300kbit", 30), Side::Listener, seed, text);
            score.camera.expect("a camera").frozen_pct
        })
        .to_vec();
    let mean = frozen.iter().sum::<f64>() / 6.0;
    println!("{mean} {frozen:?}");
    assert!(mean < 20.0, "{mean} {frozen:?}");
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

/// Turning emergency repair on for a whole room costs nobody on a healthier link anything: no
/// parity, and the sharp pictures stay.
#[test]
fn emergency_repair_leaves_a_link_with_moderate_loss_alone() {
    for name in ["loss5", "loss10"] {
        let mut screen = 0.0;
        for seed in [1, 2, 3, 4] {
            let score = run_with(&named(name, 20), Side::Listener, seed, EMERGENCY_ON);
            assert!(score.parity_pct < 2.0, "{name}: {score:?}");
            screen += score.screen.expect("a screen").frozen_pct / 4.0;
        }
        assert!(screen < 20.0, "{name}: {screen}");
    }
}

#[test]
fn repair_stays_under_its_cap_and_emergency_raises_it_in_the_middle_of_a_call() {
    // Resending all of what a loss of 45% takes would be 80% of the media.
    let mut profile = named("loss30", 10);
    profile.link.loss = 0.45;
    let mut frozen = [0.0, 0.0];
    for seed in [1, 2, 3, 4] {
        let normal = run(&profile, Side::Listener, seed);
        let emergency = run_with(&profile, Side::Listener, seed, EMERGENCY_ON);
        // Resends by default stay at their 40% share, plus a little for the floor.
        assert!(normal.resent_pct < 45.0, "{normal:?}");
        // In an emergency repair goes ahead of the loss, as parity, so that less waits to be
        // asked for again; both stay bounded.
        assert!(normal.parity_pct == 0.0, "{normal:?}");
        assert!(
            emergency.parity_pct > 100.0
                && emergency.resent_pct < normal.resent_pct
                && emergency.parity_pct + emergency.resent_pct < 300.0,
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

/// On a link narrow as well as lossy, emergency repair is what keeps speech whole. Whether parity
/// goes out there hangs on where the estimate happens to settle, so that is not asserted.
#[test]
fn emergency_repair_keeps_a_narrow_link_with_heavy_loss_going() {
    let profile = named("1mbit-loss30", 20);
    let (mut with, mut without) = (0.0, 0.0);
    for seed in [1, 2, 3, 4] {
        with += run_with(&profile, Side::Listener, seed, EMERGENCY_ON).heard_pct / 4.0;
        without += run(&profile, Side::Listener, seed).heard_pct / 4.0;
    }
    assert!(with > 96.0 && with > without + 3.0, "{with} {without}");
}

#[test]
fn a_link_that_only_reorders_gets_next_to_no_resends() {
    for seed in [1, 2, 3] {
        // About 2% of the media was sent again for nothing before.
        // Nor does turning emergency repair on for everyone bring them back.
        for options in [Options::default(), EMERGENCY_ON] {
            let score = run_with(&named("jitter", 20), Side::Listener, seed, options);
            assert!(score.resent_pct < 1.0, "{score:?}");
        }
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

#[test]
fn deeper_redundancy_on_a_bad_uplink_needs_no_resend() {
    let profile = named("loss30", 15);
    // What a browser sends by itself, then what the client's `redundancy` option sends.
    let [plain, deeper] = [&[1][..], &[1, 2, 3, 12]].map(|back| {
        let runs = [1, 2, 3].map(|seed| {
            let mut net = net::Net::new(&profile, Side::Speaker, seed, Options::default());
            net.copies_back(back);
            net.run().soon_pct
        });
        runs.iter().sum::<f64>() / 3.0
    });
    assert!(plain < 93.0 && deeper > 98.5, "{plain} {deeper}");
}

const PARITY: Options = Options {
    parity: true,
    resends: true,
    delay_us: None,
    rate_bps: None,
    emergency: false,
    text_screen: false,
};

/// Mean over sixteen seeds of the listener on the bad network, none of which may have rebuilt a
/// packet wrongly.
fn seeds(name: &str, change: fn(&mut Profile), options: Options) -> Score {
    // With nothing resent, or after a loss parity could not repair, one frame stands the
    // picture for the 3 s until a keyframe is asked for: most runs never freeze and a few do
    // for a third of the time, so two runs say little. How many frames wait for a resend also
    // depends on when in the frame's beat the call came up, by several points: every seed has a
    // delay of its own, up to 12 ms more, so that they come up all over it.
    let mut profile = named(name, 10);
    change(&mut profile);
    let runs: Vec<Score> = std::thread::scope(|scope| {
        let profile = &profile;
        let run = |seed: u64| {
            let mut profile = profile.clone();
            profile.link.delay_us += (seed - 1) * 800;
            run_with(&profile, Side::Listener, seed, options)
        };
        let runs: Vec<_> = (1..=16)
            .map(|seed| scope.spawn(move || run(seed)))
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("a run panicked"))
            .collect()
    });
    assert!(runs.iter().all(|r| r.conflicts == 0), "{runs:?}");
    Score::mean(&runs)
}

fn parity_against_resends_alone(name: &str, most_waiting: f64, most_frozen: f64) {
    let without = seeds(name, |_| {}, Options::default());
    let with = seeds(name, |_| {}, PARITY);
    let waiting = |s: &Score| s.base_wait_pct.unwrap();
    // The premise, well clear of what parity leaves. It varies by several points run to run.
    assert!(waiting(&without) > 1.5 * most_waiting, "{without:?}");
    assert!(waiting(&with) < most_waiting, "{with:?}");
    assert!(with.cam_delay_ms < without.cam_delay_ms, "{with:?}");
    assert!(with.camera.unwrap().frozen_pct < most_frozen, "{with:?}");
    assert!(with.parity_pct > 10.0 && without.parity_pct == 0.0);
}

#[test]
fn at_10_percent_loss_parity_spares_most_frames_the_wait_for_a_resend() {
    parity_against_resends_alone("loss10", 10.0, 1.0);
}

#[test]
fn at_20_percent_loss_parity_spares_most_frames_the_wait_for_a_resend() {
    parity_against_resends_alone("loss20", 15.0, 10.0);
}

#[test]
fn with_nothing_resent_parity_is_what_moves_the_picture() {
    let options = Options {
        resends: false,
        ..PARITY
    };
    let without = Options {
        parity: false,
        ..options
    };
    let without = seeds("loss10", |_| {}, without);
    let with = seeds("loss10", |_| {}, options);
    assert_eq!((without.resent_pct, with.resent_pct), (0.0, 0.0));
    let frozen = |s: &Score| s.camera.unwrap().frozen_pct;
    assert!(frozen(&without) > 70.0, "{without:?}");
    assert!(frozen(&with) < 30.0, "{with:?}");
}

/// Short fades take a frame and the parity sent with it together, so parity gains little here:
/// what is checked is that what it does rebuild is exactly what was sent.
#[test]
fn what_is_rebuilt_after_bursts_is_exactly_what_was_sent() {
    // A tenth of the time lost, a few milliseconds at once.
    let score = seeds(
        "loss10",
        |profile| {
            profile.link.loss = 0.0;
            profile.link.fades = Some(omnirtc_sim::Fades {
                good_us: 36_000,
                bad_us: 4_000,
                loss: 1.0,
            });
        },
        PARITY,
    );
    // `seeds` has checked every rebuilt packet against the one sent.
    assert!(score.rebuilt > 20, "{score:?}");
}

#[test]
fn a_healthy_or_narrow_link_is_sent_no_parity() {
    for name in ["clean", "1mbit", "300kbit"] {
        let score = seeds(name, |_| {}, PARITY);
        assert_eq!(score.parity_pct, 0.0, "{name}: {score:?}");
        assert!(score.probe_pct < 6.0, "{name}: {score:?}");
    }
}

/// Where the video at its best does not fit with room to spare, parity would be paid for with
/// the queue: resends, which cost only what is lost, are left to it.
#[test]
fn a_narrow_lossy_link_is_left_to_resends() {
    let narrow = |profile: &mut Profile| {
        profile.link.rate_bps = Some(1_000_000);
        profile.link.queue_us = 500_000;
        profile.duration_us = 30_000_000;
    };
    for name in ["loss5", "loss10"] {
        let score = seeds(name, narrow, PARITY);
        assert!(score.parity_pct < 15.0, "{name}: {score:?}");
        assert!(score.probe_pct < 6.0, "{name}: {score:?}");
    }
}

// How much less the picture stands for it is the scorecard's to say: str0m's random ids move
// frozen time too much from run to run to assert on a few of them.
#[test]
fn under_heavy_loss_the_small_camera_picture_is_sent() {
    for seed in [1, 2, 3] {
        let score = run(&named("loss20", 20), Side::Listener, seed);
        assert!(score.camera.unwrap().high_pct < 40.0, "{score:?}");
    }
}

#[test]
fn the_large_camera_picture_returns_some_time_after_the_loss_stops() {
    let mut profile = named("loss20", 40);
    let clean = LinkConfig {
        loss: 0.0,
        ..profile.link.clone()
    };
    profile.steps = vec![(10_000_000, Action::Set(clean))];
    for seed in [1, 2, 3] {
        // Small for the ten seconds of loss and a few more, large for the rest.
        let high = run(&profile, Side::Listener, seed).camera.unwrap().high_pct;
        assert!((40.0..90.0).contains(&high), "{high}");
    }
}

#[test]
fn a_listener_that_moves_has_a_keyframe_asked_for_at_once() {
    for seed in [1, 2, 3] {
        // Nothing is lost on this link but what was on the way, so nothing else asks.
        let score = run(&named("path-change", 20), Side::Listener, seed);
        assert!(score.asked_ms.is_some_and(|ms| ms < 1_000), "{score:?}");
    }
}

#[test]
fn a_gap_on_a_clean_link_does_not_shrink_the_picture() {
    for name in ["path-change", "outage3"] {
        for seed in [1, 2, 3] {
            // The gap itself takes some of the call; what arrives should still be the sharp one.
            let score = run(&named(name, 30), Side::Listener, seed);
            assert!(score.camera.unwrap().high_pct > 90.0, "{name}: {score:?}");
        }
    }
}

#[test]
fn a_large_camera_layer_that_stops_does_not_freeze_the_picture() {
    for seed in [1, 2, 3] {
        let mut net = net::Net::new(
            &named("clean", 40),
            Side::Listener,
            seed,
            Options::default(),
        );
        // Four times left out for four seconds.
        net.small_only = (0..4)
            .map(|n| (12_000_000 + n * 8_000_000, 16_000_000 + n * 8_000_000))
            .collect();
        let camera = net.run().camera.unwrap();
        // Four freezes of 0.9 s would be 9 percent; one just over half a second may remain.
        assert!(camera.frozen_pct < 2.0, "{camera:?}");
    }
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
    let options = Options {
        emergency,
        ..Options::default()
    };
    let video = sends != Sends::Voice;
    let mut net = net::Net::with_video(&profile, Side::Speaker, seed, options, video);
    net.sharing = sends == Sends::CameraAndScreen;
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
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v == value);
    let options = Options {
        parity: is("PARITY", "on"),
        text_screen: is("SCREEN", "text"),
        resends: !is("RESENDS", "off"),
        delay_us: std::env::var("DELAY_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(|ms| ms * 1_000),
        emergency: is("EMERGENCY", "1"),
        rate_bps: std::env::var("RATE_KBPS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(|kbps| kbps * 1_000),
    };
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
                        .map(|(i, (side, p))| {
                            (
                                i,
                                (1..=seeds)
                                    .map(|s| run_with(p, *side, seed_base() + s, options))
                                    .collect(),
                            )
                        })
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

/// Heavy loss and long round trips, which the named profiles leave out. `EMERGENCY=1` turns
/// emergency repair on.
#[test]
#[ignore = "a sweep: takes a while, prints instead of asserting"]
fn heavy_loss_and_long_round_trips() {
    let base = seed_base();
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

/// Fifteen seconds of a lossy link, then a perfectly good one.
#[test]
fn the_large_pictures_are_back_within_two_seconds_of_loss_ending() {
    let lossy = LinkConfig {
        loss: 0.2,
        ..named("clean", 1).link
    };
    let late: Vec<_> = [1, 2, 3]
        .into_iter()
        .filter_map(|seed| {
            let mut profile = named("clean", 30);
            let good = profile.link.clone();
            profile.steps = vec![
                (2_000_000, Action::Set(lossy.clone())),
                (17_000_000, Action::Set(good)),
            ];
            let score = run(&profile, Side::Listener, seed);
            println!("loss20 {seed}: {:?}", score.large_again_ms);
            assert_eq!(score.conflicts, 0, "{seed}: {score:?}");
            (score.large_again_ms.is_none_or(|ms| ms > 2_000))
                .then_some((seed, score.large_again_ms))
        })
        .collect();
    assert!(late.is_empty(), "{late:?}");
}

/// A link that is narrow for two seconds and good for three, over and over: taking it back up
/// must not make it worse than leaving it alone.
#[test]
fn a_flickering_link_keeps_its_voice_and_does_not_flap() {
    let good = named("clean", 1).link;
    let narrow = LinkConfig {
        rate_bps: Some(300_000),
        queue_us: 300_000,
        ..good.clone()
    };
    let (mut heard, mut p95) = (0.0, 0);
    for seed in [1, 2, 3] {
        let mut profile = named("clean", 60);
        profile.steps = (0..12)
            .flat_map(|i| {
                let at = i * 5_000_000;
                [
                    (at, Action::Set(narrow.clone())),
                    (at + 2_000_000, Action::Set(good.clone())),
                ]
            })
            .collect();
        let score = run(&profile, Side::Listener, seed);
        println!("flicker {seed}: {score:?}");
        heard += score.heard_pct / 3.0;
        p95 = p95.max(score.p95_ms);
    }
    assert!(heard > 95.5 && p95 < 450, "{heard} {p95}");
}

/// Nothing shows that a narrow link has healed while no more than the old rate is sent: no loss
/// ends and no delay falls. Only sending more tells.
#[test]
fn a_narrow_link_that_heals_is_found_within_seconds() {
    let late: Vec<_> = [(300_000, 8_000), (150_000, 12_000)]
        .into_iter()
        .flat_map(|(rate, most)| [1, 2, 3].map(|seed| (rate, most, seed)))
        .filter_map(|(rate, most, seed)| {
            let mut profile = named("clean", 30);
            let good = profile.link.clone();
            let narrow = LinkConfig {
                rate_bps: Some(rate),
                ..good.clone()
            };
            profile.steps = vec![
                (2_000_000, Action::Set(narrow)),
                (17_000_000, Action::Set(good)),
            ];
            let score = run(&profile, Side::Listener, seed);
            println!("{rate} {seed}: {:?}", score.large_again_ms);
            (score.large_again_ms.is_none_or(|ms| ms > most)).then_some((
                rate,
                seed,
                score.large_again_ms,
            ))
        })
        .collect();
    assert!(late.is_empty(), "{late:?}");
}

/// Probing a link which stays narrow must not cost its voice.
#[test]
fn a_link_that_stays_narrow_for_five_minutes_keeps_its_voice() {
    let mut profile = named("clean", 300);
    profile.link.rate_bps = Some(300_000);
    let score = run(&profile, Side::Listener, 1);
    println!("narrow: {score:?}");
    assert!(score.heard_pct > 99.0 && score.p95_ms < 260, "{score:?}");
    assert!(score.silence_ms < 500, "{score:?}");
}

#[test]
#[ignore = "diagnosis"]
fn zz_bb() {
    for seed in 1..=40 {
        println!("SEED {seed}");
        let score = run(&profiles::by_name("bufferbloat").unwrap(), Side::Listener, seed);
        println!("R {seed} p95 {} silence {} heard {:.2} screen {:?}", score.p95_ms, score.silence_ms, score.heard_pct, score.screen.map(|s| (s.fps, s.frozen_pct)));
    }
}

#[test]
#[ignore = "diagnosis"]
fn zz_heal() {
    for seed in [1, 2, 3, 4] {
        eprintln!("SEED {seed}");
        let mut profile = named("clean", 30);
        let good = profile.link.clone();
        let narrow = LinkConfig { rate_bps: Some(300_000), ..good.clone() };
        profile.steps = vec![(2_000_000, Action::Set(narrow)), (17_000_000, Action::Set(good))];
        let score = run(&profile, Side::Listener, seed);
        eprintln!("H {seed}: {:?}", score.large_again_ms);
    }
}
