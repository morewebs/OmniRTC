//! Which video layers fit one receiver: screen share, then the person speaking, then everyone
//! else. Whole layers only; step down at once, step up one at a time and only after it has
//! been quiet, so the picture never flaps.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

const FIRST_HOLD: Duration = Duration::from_secs(4);
const MAX_HOLD: Duration = Duration::from_secs(60);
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
}

impl<K> Default for Allocator<K> {
    fn default() -> Self {
        Allocator {
            states: HashMap::new(),
            last_raise: None,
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
        let have = pick[i].map_or(0, |at| options[at].1);
        let mut at = pick[i].map_or(0, |at| at + 1);
        while at < options.len() && used - have + options[at].1.max(have) <= budget {
            used = used - pick[i].map_or(0, |p| options[p].1) + options[at].1;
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
        let may_raise = self
            .last_raise
            .is_none_or(|at| now.duration_since(at) > Duration::from_secs(1));
        let mut raised = false;
        let mut order: Vec<usize> = (0..sources.len()).collect();
        order.sort_by_key(|&i| sources[i].priority);
        let mut out = vec![None; sources.len()];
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
            } else if over && cost(source, wanted) < cost(source, current)
                || over && wanted.is_none()
            {
                next = wanted;
                used = used - cost(source, current) + cost(source, next);
                if state
                    .raised_at
                    .is_some_and(|at| now.duration_since(at) < FAILED_WITHIN)
                {
                    state.hold = (state.hold * 2).min(MAX_HOLD);
                } else {
                    state.hold = FIRST_HOLD;
                }
                state.blocked_until = Some(now + state.hold);
            } else {
                let better = layer_at(roomy[i]);
                let extra = cost(source, better).saturating_sub(cost(source, current));
                let higher = match (current, better) {
                    (None, Some(_)) => true,
                    (Some(a), Some(b)) => (b.spatial, b.temporal) > (a.spatial, a.temporal),
                    _ => false,
                };
                if higher
                    && may_raise
                    && !raised
                    && used + extra <= budget
                    && state.blocked_until.is_none_or(|until| now >= until)
                {
                    next = better;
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
}
