//! Which video layers fit one receiver: screen share, then the person speaking, then everyone
//! else. Whole layers only; step down at once, step up one at a time and only after it has
//! been quiet, so the picture never flaps. The one exception: the first camera returns at its
//! cheapest as soon as that fits.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

const FIRST_HOLD: Duration = Duration::from_secs(4);
const MAX_HOLD: Duration = Duration::from_secs(60);
/// How long after [`Allocator::release`] everything may be taken at once.
const FREE_FOR: Duration = Duration::from_secs(1);
/// A step down this soon after a step up means the step did not fit.
const FAILED_WITHIN: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Share,
    Speaker,
    Camera,
}

/// Simulcast layer (by rank) and highest temporal layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layer {
    pub spatial: u8,
    pub temporal: u8,
}

#[derive(Debug, Clone)]
pub struct Source<K> {
    pub key: K,
    pub priority: Priority,
    /// What can be sent and what it costs, cheapest first.
    pub options: Vec<(Layer, u64)>,
}

struct State {
    layer: Option<Layer>,
    hold: Duration,
    blocked_until: Option<Instant>,
    raised_at: Option<Instant>,
}

pub struct Allocator<K> {
    states: HashMap<K, State>,
    last_raise: Option<Instant>,
    free_until: Option<Instant>,
}

impl<K> Default for Allocator<K> {
    fn default() -> Self {
        Allocator {
            states: HashMap::new(),
            last_raise: None,
            free_until: None,
        }
    }
}

/// The best layer per source that fits `budget`, ignoring history.
fn plan<K>(sources: &[Source<K>], budget: u64) -> Vec<Option<usize>> {
    let mut pick: Vec<Option<usize>> = vec![None; sources.len()];
    let mut used = 0;
    let mut order: Vec<usize> = (0..sources.len()).collect();
    order.sort_by_key(|&i| sources[i].priority);
    let mut raise = |i: usize, all: bool, pick: &mut Vec<Option<usize>>| {
        let options = &sources[i].options;
        let mut at = pick[i].map_or(0, |at| at + 1);
        while at < options.len() {
            // What is counted for this source now. A later option can cost less than an earlier.
            let have = pick[i].map_or(0, |p| options[p].1);
            if used - have + options[at].1.max(have) > budget {
                break;
            }
            used = used - have + options[at].1;
            pick[i] = Some(at);
            if !all {
                break;
            }
            at += 1;
        }
    };
    let of = |priority| {
        order
            .iter()
            .copied()
            .filter(move |&i| sources[i].priority == priority)
    };
    // Everyone alive before anyone gets better, except that the share gets its detail before
    // the other cameras appear.
    for i in of(Priority::Share).chain(of(Priority::Speaker)) {
        raise(i, false, &mut pick);
    }
    for i in of(Priority::Share) {
        raise(i, true, &mut pick);
    }
    for i in of(Priority::Camera) {
        raise(i, false, &mut pick);
    }
    for i in of(Priority::Speaker).chain(of(Priority::Camera)) {
        raise(i, true, &mut pick);
    }
    pick
}

impl<K: Clone + Eq + Hash> Allocator<K> {
    /// The link has been proven good: what did not fit it before is forgotten, and for a moment
    /// every source may go straight to what fits, several steps at once.
    pub fn release(&mut self, now: Instant) {
        for state in self.states.values_mut() {
            (state.hold, state.blocked_until, state.raised_at) = (FIRST_HOLD, None, None);
        }
        self.free_until = Some(now + FREE_FOR);
    }

    /// Some source is kept below what it might have for having failed before.
    pub fn holding(&self, now: Instant) -> bool {
        self.states
            .values()
            .any(|state| state.blocked_until.is_some_and(|until| now < until))
    }

    pub fn allocate(
        &mut self,
        sources: &[Source<K>],
        budget: u64,
        now: Instant,
    ) -> Vec<(K, Option<Layer>)> {
        self.states
            .retain(|key, _| sources.iter().any(|s| s.key == *key));
        let cost = |source: &Source<K>, layer: Option<Layer>| -> u64 {
            layer.map_or(0, |layer| {
                source
                    .options
                    .iter()
                    .filter(|(l, _)| {
                        l.spatial < layer.spatial
                            || (l.spatial == layer.spatial && l.temporal <= layer.temporal)
                    })
                    .map(|(_, bps)| *bps)
                    .next_back()
                    .unwrap_or_else(|| source.options.first().map_or(0, |o| o.1))
            })
        };
        let spent: u64 = sources
            .iter()
            .map(|s| cost(s, self.states.get(&s.key).and_then(|st| st.layer)))
            .sum();
        // Keep what runs while it roughly fits; otherwise replan into the budget.
        let over = spent > budget + budget / 10;
        let target = plan(sources, budget);
        // Steps up are planned with headroom.
        let roomy = plan(sources, budget - budget / 10);
        let mut used = spent;
        let free_now = self.free_until.is_some_and(|until| now < until);
        let may_raise = free_now
            || self
                .last_raise
                .is_none_or(|at| now.duration_since(at) > Duration::from_secs(1));
        let mut raised = false;
        // Set when the share took room that a camera holds: cameras then give it up.
        let mut yielding = false;
        // What each camera holds above its part of a fresh plan.
        let held: u64 = sources
            .iter()
            .zip(&roomy)
            .filter(|(source, _)| source.priority != Priority::Share)
            .map(|(source, &pick)| {
                let running = self.states.get(&source.key).and_then(|st| st.layer);
                let part = pick.map(|at| source.options[at].0);
                cost(source, running).saturating_sub(cost(source, part))
            })
            .sum();
        let mut order: Vec<usize> = (0..sources.len()).collect();
        order.sort_by_key(|&i| sources[i].priority);
        let mut out = vec![None; sources.len()];
        // The most important camera.
        let lead = order
            .iter()
            .copied()
            .find(|&i| sources[i].priority != Priority::Share);
        for i in order {
            let source = &sources[i];
            let fresh = !self.states.contains_key(&source.key);
            let state = self.states.entry(source.key.clone()).or_insert(State {
                layer: None,
                hold: FIRST_HOLD,
                blocked_until: None,
                raised_at: None,
            });
            let current = state.layer;
            let layer_at = |pick: Option<usize>| pick.map(|at| source.options[at].0);
            let wanted = layer_at(target[i]);
            let mut next = current;
            // The publisher stopped sending this layer, on a weak uplink the sharp one goes first.
            // Waiting for it would freeze the picture while a smaller one is there.
            let gone =
                current.is_some_and(|c| source.options.iter().all(|(l, _)| l.spatial != c.spatial));
            if fresh || gone {
                next = wanted;
                used = used - cost(source, current) + cost(source, next);
            } else if yielding && cost(source, layer_at(roomy[i])) < cost(source, current) {
                next = layer_at(roomy[i]);
                used = used - cost(source, current) + cost(source, next);
            } else if over && cost(source, wanted) < cost(source, current)
                || over && wanted.is_none()
            {
                next = wanted;
                used = used - cost(source, current) + cost(source, next);
                // A raise fails once: one collapse is several steps down, and counting each
                // as another failure holds a layer back for a minute after a short dip.
                if state
                    .raised_at
                    .take()
                    .is_some_and(|at| now.duration_since(at) < FAILED_WITHIN)
                {
                    state.hold = (state.hold * 2).min(MAX_HOLD);
                } else if source.priority != Priority::Share
                    || state.blocked_until.is_none_or(|until| now >= until)
                {
                    state.hold = FIRST_HOLD;
                }
                state.blocked_until = Some(now + state.hold);
            } else {
                // More frames of the same picture need no headroom: taken up with no keyframe
                // and given back with none, at any frame.
                let better = match (current, layer_at(target[i])) {
                    (Some(a), Some(b))
                        if source.priority != Priority::Share
                            && a.spatial == b.spatial
                            && b.temporal > a.temporal =>
                    {
                        Some(b)
                    }
                    _ => layer_at(roomy[i]),
                };
                let extra = cost(source, better).saturating_sub(cost(source, current));
                let higher = match (current, better) {
                    (None, Some(_)) => true,
                    (Some(a), Some(b)) => (b.spatial, b.temporal) > (a.spatial, a.temporal),
                    _ => false,
                };
                // A camera is only stepped down when the total is over, so the share counts
                // what cameras hold above their part, or it would wait for them for ever.
                let free = match source.priority {
                    Priority::Share => budget + held,
                    _ => budget,
                };
                let open = state.blocked_until.is_none_or(|until| now >= until);
                // Holds are against trying a better picture again. No picture at all is worse
                // than any try, so the first camera is held back by none: it returns at its
                // cheapest as soon as that fits.
                let back = !open && lead == Some(i) && current.is_none();
                let (better, extra) = match back {
                    true => {
                        let first = source.options.first().map(|option| option.0);
                        (first, cost(source, first))
                    }
                    false => (better, extra),
                };
                if (higher || back)
                    && may_raise
                    && (!raised || free_now)
                    && used + extra <= free
                    && (open || back)
                {
                    next = better;
                    yielding = used + extra > budget;
                    used += extra;
                    raised = true;
                    state.raised_at = Some(now);
                    self.last_raise = Some(now);
                }
            }
            state.layer = next;
            out[i] = next;
        }
        sources
            .iter()
            .zip(out)
            .map(|(s, layer)| (s.key.clone(), layer))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(spatial: u8, temporal: u8) -> Layer {
        Layer { spatial, temporal }
    }

    fn camera(key: u32, priority: Priority) -> Source<u32> {
        let options = vec![
            (layer(0, 0), 60_000),
            (layer(0, 2), 110_000),
            (layer(1, 2), 600_000),
        ];
        Source {
            key,
            priority,
            options,
        }
    }

    fn class() -> Vec<Source<u32>> {
        let share = Source {
            key: 0,
            priority: Priority::Share,
            options: vec![
                (layer(0, 0), 250_000),
                (layer(0, 1), 400_000),
                (layer(0, 2), 600_000),
            ],
        };
        vec![
            camera(4, Priority::Camera),
            share,
            camera(1, Priority::Speaker),
            camera(2, Priority::Camera),
            camera(3, Priority::Camera),
        ]
    }

    fn of(result: &[(u32, Option<Layer>)], key: u32) -> Option<Layer> {
        result.iter().find(|(k, _)| *k == key).unwrap().1
    }

    #[test]
    fn more_frames_of_the_same_picture_need_no_headroom() {
        let sources = vec![Source {
            key: 0,
            priority: Priority::Camera,
            options: vec![
                (layer(0, 2), 130_000),
                (layer(1, 0), 450_000),
                (layer(1, 1), 800_000),
            ],
        }];
        let start = Instant::now();
        let mut allocator = Allocator::default();
        let first = allocator.allocate(&sources, 600_000, start);
        assert_eq!(of(&first, 0), Some(layer(1, 0)));
        let fits = allocator.allocate(&sources, 830_000, start + Duration::from_secs(2));
        assert_eq!(of(&fits, 0), Some(layer(1, 1)));
    }

    #[test]
    fn share_first_then_everyone_alive() {
        let result = Allocator::default().allocate(&class(), 900_000, Instant::now());
        assert_eq!(of(&result, 0), Some(layer(0, 2)));
        for key in 1..=4 {
            assert!(of(&result, key).is_some(), "{result:?}");
        }
        // Too small for everything: cameras pause cleanly, the share stays.
        let result = Allocator::default().allocate(&class(), 320_000, Instant::now());
        assert_eq!(of(&result, 0), Some(layer(0, 0)));
        assert_eq!(of(&result, 1), Some(layer(0, 0)));
        assert_eq!(of(&result, 4), None);
    }

    #[test]
    fn released_it_takes_everything_that_fits_at_once() {
        let start = Instant::now();
        let mut allocator = Allocator::default();
        let sources = class();
        let at = |ms| start + Duration::from_millis(ms);
        allocator.allocate(&sources, 4_000_000, at(0));
        // Two dips right after raises: held away for a long while.
        allocator.allocate(&sources, 100_000, at(200));
        allocator.allocate(&sources, 4_000_000, at(20_000));
        allocator.allocate(&sources, 100_000, at(20_200));
        assert!(allocator.holding(at(20_400)));
        allocator.release(at(20_400));
        let result = allocator.allocate(&sources, 4_000_000, at(20_400));
        let best = |key| {
            sources
                .iter()
                .find(|s| s.key == key)
                .and_then(|s| s.options.last())
                .map(|o| o.0)
        };
        assert!(
            result.iter().all(|(key, layer)| *layer == best(*key)),
            "{result:?}"
        );
    }

    #[test]
    fn takes_what_is_still_sent_when_the_layer_in_use_stops() {
        let start = Instant::now();
        let mut allocator = Allocator::default();
        let mut camera = camera(1, Priority::Camera);
        let run = |allocator: &mut Allocator<u32>, camera: &Source<u32>, ms| {
            let at = start + Duration::from_millis(ms);
            of(
                &allocator.allocate(std::slice::from_ref(camera), 2_000_000, at),
                1,
            )
        };
        assert_eq!(run(&mut allocator, &camera, 0), Some(layer(1, 2)));
        let sharp = camera.options.pop().unwrap();
        assert_eq!(run(&mut allocator, &camera, 200), Some(layer(0, 2)));
        camera.options.push(sharp);
        assert_eq!(run(&mut allocator, &camera, 2_000), Some(layer(1, 2)));
    }

    #[test]
    fn steps_down_at_once_and_does_not_flap() {
        let start = Instant::now();
        let mut allocator = Allocator::default();
        let total = |r: &[(u32, Option<Layer>)]| {
            r.iter()
                .filter_map(|(_, l)| *l)
                .map(|l| u32::from(l.spatial) * 10 + u32::from(l.temporal) + 1)
                .sum::<u32>()
        };
        allocator.allocate(&class(), 2_000_000, start);
        let low = allocator.allocate(&class(), 500_000, start + Duration::from_millis(200));
        assert!(of(&low, 0).unwrap().temporal < 2);
        // The estimate swings around a boundary every second: the choice settles.
        let mut changes = 0;
        let mut last = total(&low);
        for tick in 1..600u64 {
            let budget = if (tick / 5) % 2 == 0 {
                900_000
            } else {
                780_000
            };
            let now = total(&allocator.allocate(
                &class(),
                budget,
                start + Duration::from_millis(200 + tick * 200),
            ));
            changes += u32::from(now != last);
            last = now;
        }
        assert!(changes < 20, "{changes}");
        // Room again: it comes back one step at a time.
        let mut result = Vec::new();
        for tick in 0..200u64 {
            result =
                allocator.allocate(&class(), 4_000_000, start + Duration::from_secs(300 + tick));
        }
        assert!(
            (1..=4).all(|key| of(&result, key) == Some(layer(1, 2))),
            "{result:?}"
        );
    }

    #[test]
    fn a_paused_share_takes_its_place_back_from_a_camera() {
        let start = Instant::now();
        let mut allocator = Allocator::default();
        let sources = &class()[1..3]; // the share and the speaker's camera
        let mut run = |budget, seconds| {
            let at = start + Duration::from_secs(seconds);
            let result = allocator.allocate(sources, budget, at);
            (of(&result, 0), of(&result, 1))
        };
        assert_eq!(run(320_000, 0), (Some(layer(0, 0)), Some(layer(0, 0))));
        // A dip too deep for the share leaves the camera running.
        assert_eq!(run(100_000, 1), (None, Some(layer(0, 0))));
        // Room for one of the two again: the camera goes, not the share stays away.
        assert_eq!(run(290_000, 2), (None, Some(layer(0, 0))), "held back");
        assert_eq!(run(290_000, 10), (Some(layer(0, 0)), None));
        assert_eq!(run(290_000, 11), (Some(layer(0, 0)), None));
    }

    #[test]
    fn a_collapse_taken_in_steps_is_one_failed_climb() {
        let start = Instant::now();
        let mut allocator = Allocator::default();
        let share = &class()[1..2];
        let mut run = |budget, ms| {
            let at = start + Duration::from_millis(ms);
            of(&allocator.allocate(share, budget, at), 0)
        };
        run(300_000, 0);
        assert_eq!(run(900_000, 1_100), Some(layer(0, 2)));
        // The estimate falls for a second, taking the share down one step after another.
        assert_eq!(run(500_000, 1_500), Some(layer(0, 1)));
        assert_eq!(run(300_000, 1_900), Some(layer(0, 0)));
        assert_eq!(run(100_000, 2_300), None);
        // One failed climb: the first hold doubled once, not once per step down.
        assert_eq!(run(900_000, 10_200), None);
        assert_eq!(run(900_000, 10_400), Some(layer(0, 2)));
    }

    #[test]
    fn the_first_camera_is_not_kept_away_by_its_earlier_failures() {
        let start = Instant::now();
        let mut allocator = Allocator::default();
        let sources = [camera(1, Priority::Speaker)];
        let mut run = |budget, seconds| {
            let at = start + Duration::from_secs(seconds);
            of(&allocator.allocate(&sources, budget, at), 1)
        };
        // Each time it is back it fails at once, which used to keep it away twice as long.
        run(2_000_000, 0);
        assert_eq!(run(10_000, 1), None);
        assert!(run(2_000_000, 5).is_some());
        assert_eq!(run(10_000, 6), None);
        assert!(run(2_000_000, 14).is_some());
        assert_eq!(run(10_000, 15), None);
        // Room again: it is back at once, at its cheapest, and no better until the hold ends.
        assert_eq!(run(2_000_000, 16), Some(layer(0, 0)));
        assert_eq!(run(2_000_000, 18), Some(layer(0, 0)));
        assert_eq!(run(2_000_000, 31), Some(layer(1, 2)));
    }

    /// A quiet screen's two qualities cost nearly the same: the sharp one costs little to take.
    #[test]
    fn a_quiet_screen_sharpens_however_close_the_costs() {
        for (light, sharp) in [(31_500, 42_000), (105_000, 90_000)] {
            let start = Instant::now();
            let mut allocator = Allocator::default();
            let screen = [Source {
                key: 0,
                priority: Priority::Share,
                options: vec![(layer(0, 0), light), (layer(1, 2), sharp)],
            }];
            let mut run = |seconds| {
                let at = start + Duration::from_secs(seconds);
                of(&allocator.allocate(&screen, 2_000_000, at), 0)
            };
            run(0);
            assert_eq!(run(5), Some(layer(1, 2)), "{light} {sharp}");
        }
    }

    /// The sharp quality at a low frame rate can cost less than all of the light one.
    #[test]
    fn a_sharper_layer_may_cost_less_than_a_lighter_one() {
        let screen = [Source {
            key: 0,
            priority: Priority::Share,
            options: vec![
                (layer(0, 0), 105_000),
                (layer(1, 0), 40_000),
                (layer(1, 1), 60_000),
                (layer(1, 2), 90_000),
            ],
        }];
        assert_eq!(plan(&screen, 2_000_000), [Some(3)]);
    }

    #[test]
    fn a_screen_the_link_cannot_hold_is_tried_less_and_less() {
        let start = Instant::now();
        let mut allocator = Allocator::default();
        let screen = &class()[1..2];
        let (mut starts, mut on) = (0, false);
        for tick in 0..1_500u64 {
            // Room enough while nothing runs, too little once it does.
            let budget = if on { 150_000 } else { 300_000 };
            let at = start + Duration::from_millis(tick * 200);
            let now_on = of(&allocator.allocate(screen, budget, at), 0).is_some();
            starts += usize::from(now_on && !on);
            on = now_on;
        }
        // Five minutes: the holds grow to a minute.
        assert!(starts <= 10, "{starts}");
    }
}
