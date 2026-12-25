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

use omnirtc_sim::LinkConfig;
use omnirtc_sim::profiles::{self, Action, Profile};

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
}

impl Default for Options {
    fn default() -> Self {
        Options {
            parity: false,
            resends: true,
            delay_us: None,
            rate_bps: None,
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

/// Emergency repair holds back the large pictures and counts on the link carrying more than
/// the estimate. On a link narrow as well as lossy no parity goes out without both.
#[test]
fn emergency_repair_keeps_a_narrow_link_with_heavy_loss_going() {
    let (mut heard, mut parity) = (0.0, 0.0);
    for seed in [1, 2, 3, 4] {
        let score = run_with(
            &named("1mbit-loss30", 20),
            Side::Listener,
            seed,
            EMERGENCY_ON,
        );
        heard += score.heard_pct / 4.0;
        parity += score.parity_pct / 4.0;
    }
    assert!(heard > 96.0 && parity > 5.0, "{heard} {parity}");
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
};

/// Mean over two seeds of the listener on the bad network, neither of which may have rebuilt a
/// packet wrongly.
fn seeds(name: &str, change: fn(&mut Profile), options: Options) -> Score {
    // With nothing resent, or after a loss parity could not repair, one frame stands the
    // picture for the 3 s until a keyframe is asked for: most runs never freeze and a few do
    // for a third of the time, so two runs say little.

    let mut profile = named(name, 10);
    change(&mut profile);
    let runs: Vec<Score> = std::thread::scope(|scope| {
        let profile = &profile;
        let runs = [1, 2, 3, 4, 5, 6, 7, 8]
            .map(|seed| scope.spawn(move || run_with(profile, Side::Listener, seed, options)));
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
    assert!(waiting(&without) > 2.0 * most_waiting, "{without:?}");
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
        // The bursts that look for more room on a narrow link are built like parity and counted
        // as it here: a twelfth of the media at the most.
        let allowed = if name == "clean" { 0.0 } else { 8.0 };
        assert!(score.parity_pct <= allowed, "{name}: {score:?}");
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

/// Fifteen seconds of a bad link, then a perfectly good one: how long until everything is large.
fn large_again(bad: LinkConfig, seed: u64) -> Score {
    let mut profile = named("clean", 30);
    let good = profile.link.clone();
    profile.steps = vec![(2_000_000, Action::Set(bad)), (17_000_000, Action::Set(good))];
    run(&profile, Side::Listener, seed)
}

fn narrow(rate_bps: u64, loss: f64) -> LinkConfig {
    LinkConfig {
        rate_bps: Some(rate_bps),
        queue_us: 300_000,
        loss,
        ..named("clean", 1).link
    }
}

#[test]
fn the_large_pictures_are_back_within_two_seconds_of_a_link_healing() {
    let lossy = LinkConfig {
        loss: 0.2,
        ..named("clean", 1).link
    };
    let mut late = Vec::new();
    for (name, bad) in [
        ("loss20", lossy),
        ("300kbit", narrow(300_000, 0.0)),
        ("80kbit", narrow(80_000, 0.0)),
        ("1mbit-loss10", narrow(1_000_000, 0.1)),
    ] {
        for seed in [1, 2, 3] {
            let score = large_again(bad.clone(), seed);
            println!("{name} {seed}: {:?}", score.large_again_ms);
            assert_eq!(score.conflicts, 0, "{name} {seed}: {score:?}");
            if score.large_again_ms.is_none_or(|ms| ms > 2_000) {
                late.push((name, seed, score.large_again_ms));
            }
        }
    }
    assert!(late.is_empty(), "{late:?}");
}

/// A link that is good for three seconds and bad for two, over and over: proving it good must
/// not make it worse than leaving it alone.
#[test]
fn a_flickering_link_keeps_its_voice_and_does_not_flap() {
    let good = named("clean", 1).link;
    let (mut heard, mut p95) = (0.0, 0);
    for seed in [1, 2, 3] {
        let mut profile = named("clean", 60);
        profile.steps = (0..12)
            .flat_map(|i| {
                let at = i * 5_000_000;
                [
                    (at, Action::Set(narrow(300_000, 0.0))),
                    (at + 2_000_000, Action::Set(good.clone())),
                ]
            })
            .collect();
        let score = run(&profile, Side::Listener, seed);
        println!("flicker {seed}: {score:?}");
        heard += score.heard_pct / 3.0;
        p95 = p95.max(score.p95_ms);
    }
    assert!(heard > 97.0 && p95 < 450, "{heard} {p95}");
}
