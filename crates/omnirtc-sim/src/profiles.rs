//! Named network conditions, so that every measurement means the same thing by the same name.
//!
//! A [`Profile`] describes one direction of an access link; the caller uses one [`Link`] per
//! direction, each with its own seed. Step times count from the start of the measurement.
//!
//! [`Link`]: crate::Link

use crate::{Fades, LinkConfig, Stalls};

#[derive(Debug, Clone)]
pub enum Action {
    /// The link behaves like this from now on.
    Set(LinkConfig),
    /// Nothing gets through until [`Action::Up`].
    Down,
    Up,
    /// The device moves to another network: a new address, and the old path is dead.
    NewPath,
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub name: &'static str,
    /// How the link behaves from the start.
    pub link: LinkConfig,
    /// What happens later, in time order.
    pub steps: Vec<(u64, Action)>,
    /// How long to measure.
    pub duration_us: u64,
}

const SECOND: u64 = 1_000_000;

fn base() -> LinkConfig {
    LinkConfig {
        jitter_us: 5_000,
        ..LinkConfig::default()
    }
}

fn steady(name: &'static str, link: LinkConfig) -> Profile {
    Profile {
        name,
        link,
        steps: Vec::new(),
        duration_us: 30 * SECOND,
    }
}

fn lossy(name: &'static str, loss: f64) -> Profile {
    steady(name, LinkConfig { loss, ..base() })
}

fn narrow(rate_bps: u64) -> LinkConfig {
    LinkConfig {
        rate_bps: Some(rate_bps),
        queue_us: 500_000,
        ..base()
    }
}

fn lossy_narrow(rate_bps: u64, loss: f64) -> LinkConfig {
    LinkConfig {
        loss,
        ..narrow(rate_bps)
    }
}

fn far(delay_us: u64, link: LinkConfig) -> LinkConfig {
    LinkConfig { delay_us, ..link }
}

fn outage(name: &'static str, seconds: u64) -> Profile {
    Profile {
        name,
        link: base(),
        steps: vec![
            (5 * SECOND, Action::Down),
            ((5 + seconds) * SECOND, Action::Up),
        ],
        duration_us: (seconds + 20) * SECOND,
    }
}

/// Every profile, in the order scorecards list them.
pub fn all() -> Vec<Profile> {
    let clean = LinkConfig::default();
    vec![
        steady("clean", clean.clone()),
        steady(
            "jitter",
            LinkConfig {
                jitter_us: 30_000,
                ..clean.clone()
            },
        ),
        lossy("loss2", 0.02),
        lossy("loss5", 0.05),
        lossy("loss10", 0.10),
        lossy("loss20", 0.20),
        lossy("loss30", 0.30),
        lossy("loss50", 0.50),
        // Loss on a link that is also narrow, and on one with a long round trip.
        steady("1mbit-loss10", lossy_narrow(1_000_000, 0.10)),
        steady("1mbit-loss30", lossy_narrow(1_000_000, 0.30)),
        steady("300kbit-loss10", lossy_narrow(300_000, 0.10)),
        steady("300kbit-loss30", lossy_narrow(300_000, 0.30)),
        steady(
            "far-loss20",
            LinkConfig {
                delay_us: 150_000,
                loss: 0.20,
                ..base()
            },
        ),
        steady(
            "burst",
            LinkConfig {
                fades: Some(Fades {
                    good_us: 2 * SECOND,
                    bad_us: 200_000,
                    loss: 0.9,
                }),
                ..base()
            },
        ),
        steady(
            "stalls",
            LinkConfig {
                stalls: Some(Stalls {
                    every_us: 6 * SECOND,
                    min_us: 800_000,
                    max_us: 2_500_000,
                }),
                ..base()
            },
        ),
        steady(
            "bufferbloat",
            LinkConfig {
                queue_us: 3 * SECOND,
                ..narrow(800_000)
            },
        ),
        steady("1mbit", narrow(1_000_000)),
        steady("300kbit", narrow(300_000)),
        steady("80kbit", narrow(80_000)),
        Profile {
            name: "rate-steps",
            link: narrow(2_000_000),
            steps: vec![
                (8 * SECOND, Action::Set(narrow(300_000))),
                (18 * SECOND, Action::Set(narrow(1_000_000))),
                (26 * SECOND, Action::Set(narrow(150_000))),
                (32 * SECOND, Action::Set(narrow(2_000_000))),
            ],
            duration_us: 45 * SECOND,
        },
        // Four times, the link all but goes for a second: what suits a lasting shrink does harm.
        Profile {
            name: "dips",
            link: narrow(4_000_000),
            steps: (1..=4)
                .flat_map(|i| {
                    [
                        (i * 10 * SECOND, Action::Set(narrow(250_000))),
                        ((i * 10 + 1) * SECOND, Action::Set(narrow(4_000_000))),
                    ]
                })
                .collect(),
            duration_us: 50 * SECOND,
        },
        // A long way round, 300 ms or 200 ms there and back: alone, with loss, on a narrow link.
        steady("far", far(150_000, base())),
        steady(
            "far-loss",
            far(
                100_000,
                LinkConfig {
                    loss: 0.05,
                    ..base()
                },
            ),
        ),
        steady("far-1mbit", far(150_000, narrow(1_000_000))),
        // Mid-call the traffic takes a route 150 ms longer each way.
        Profile {
            name: "detour",
            link: narrow(2_000_000),
            steps: vec![(10 * SECOND, Action::Set(far(190_000, narrow(2_000_000))))],
            duration_us: 30 * SECOND,
        },
        Profile {
            name: "detour-loss",
            link: LinkConfig {
                loss: 0.1,
                ..narrow(2_000_000)
            },
            steps: vec![(
                10 * SECOND,
                Action::Set(far(
                    190_000,
                    LinkConfig {
                        loss: 0.1,
                        ..narrow(2_000_000)
                    },
                )),
            )],
            duration_us: 30 * SECOND,
        },
        outage("outage3", 3),
        outage("outage10", 10),
        outage("outage40", 40),
        Profile {
            name: "path-change",
            link: base(),
            steps: vec![(10 * SECOND, Action::NewPath)],
            duration_us: 30 * SECOND,
        },
        steady(
            "mobile",
            LinkConfig {
                loss: 0.02,
                jitter_us: 40_000,
                fades: Some(Fades {
                    good_us: 4 * SECOND,
                    bad_us: 300_000,
                    loss: 0.6,
                }),
                stalls: Some(Stalls {
                    every_us: 12 * SECOND,
                    min_us: 800_000,
                    max_us: 1_500_000,
                }),
                ..narrow(1_500_000)
            },
        ),
    ]
}

/// Slow and lossy together, the most common bad network. `-loss` drops packets on their own,
/// `-fade` in runs: 200 ms that lose nine in ten, as often as makes up the same share.
pub fn combined() -> Vec<Profile> {
    let random = |name, rate, loss| {
        steady(
            name,
            LinkConfig {
                loss,
                ..narrow(rate)
            },
        )
    };
    let fading = |name, rate, loss: f64| {
        let bad_us = SECOND / 5;
        let fades = Fades {
            good_us: (bad_us as f64 * (0.9 / loss - 1.0)) as u64,
            bad_us,
            loss: 0.9,
        };
        steady(
            name,
            LinkConfig {
                fades: Some(fades),
                ..narrow(rate)
            },
        )
    };
    vec![
        random("80kbit-loss5", 80_000, 0.05),
        random("80kbit-loss10", 80_000, 0.10),
        random("80kbit-loss20", 80_000, 0.20),
        fading("80kbit-fade5", 80_000, 0.05),
        fading("80kbit-fade10", 80_000, 0.10),
        fading("80kbit-fade20", 80_000, 0.20),
        random("300kbit-loss5", 300_000, 0.05),
        random("300kbit-loss10", 300_000, 0.10),
        random("300kbit-loss20", 300_000, 0.20),
        fading("300kbit-fade5", 300_000, 0.05),
        fading("300kbit-fade10", 300_000, 0.10),
        fading("300kbit-fade20", 300_000, 0.20),
        random("1mbit-loss5", 1_000_000, 0.05),
        random("1mbit-loss10", 1_000_000, 0.10),
        random("1mbit-loss20", 1_000_000, 0.20),
        fading("1mbit-fade5", 1_000_000, 0.05),
        fading("1mbit-fade10", 1_000_000, 0.10),
        fading("1mbit-fade20", 1_000_000, 0.20),
    ]
}

pub fn by_name(name: &str) -> Option<Profile> {
    all()
        .into_iter()
        .chain(combined())
        .find(|profile| profile.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Link;

    #[test]
    fn names_are_unique_and_steps_are_in_order_inside_the_run() {
        let profiles: Vec<Profile> = all().into_iter().chain(combined()).collect();
        for (i, profile) in profiles.iter().enumerate() {
            assert!(profiles[..i].iter().all(|p| p.name != profile.name));
            assert!(profile.steps.windows(2).all(|w| w[0].0 < w[1].0));
            assert!(profile.steps.iter().all(|s| s.0 < profile.duration_us));
        }
    }

    #[test]
    fn random_and_narrow_profiles_do_what_their_names_say() {
        for (name, loss) in [("loss2", 0.02), ("loss10", 0.1), ("loss30", 0.3)] {
            let mut link = Link::new(by_name(name).unwrap().link, 4);
            let got = (0..20_000u64)
                .filter(|n| link.send(n * 20_000, 100).is_some())
                .count();
            assert!((1.0 - got as f64 / 20_000.0 - loss).abs() < 0.01, "{name}");
        }
        for (name, rate) in [("1mbit", 1_000_000), ("80kbit", 80_000)] {
            let mut link = Link::new(by_name(name).unwrap().link, 4);
            // Twice what fits, for 20 s.
            let gap = 500 * 8 * SECOND / (rate * 2);
            let got = (0..20 * SECOND / gap)
                .filter_map(|n| link.send(n * gap, 500))
                .filter(|at| *at < 20 * SECOND)
                .count();
            let bps = got as u64 * 500 * 8 / 20;
            assert!(bps > rate * 9 / 10 && bps <= rate, "{name}: {bps}");
        }
    }
}
