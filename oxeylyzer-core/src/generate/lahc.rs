//! Late acceptance hill climbing: accept a swap if it beats the score from
//! `history` iterations ago. One parameter, no cooling schedule.

use nanorand::{Rng, WyRand};

use crate::fast_layout::FastLayout;
use crate::generate::Oxeylyzer;
use crate::generate::climber::Climber;
use crate::generate::engine::{Engine, filtered_swaps};
use crate::generate::swap_table::Swaps;

/// Late acceptance hill climbing over the swap neighborhood.
pub struct LateAcceptanceHillClimbing<'a> {
    /// The analyzer providing scoring and swap evaluation.
    pub analyzer: &'a Oxeylyzer,
    /// History length L: a candidate is accepted if it beats the score from L iterations ago.
    pub history: usize,
    /// Total number of LAHC iterations before the final greedy polish.
    pub iters: usize,
}

impl Engine for LateAcceptanceHillClimbing<'_> {
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        let swaps = Swaps::from(filtered_swaps(based_on, pins));
        let mut rng = WyRand::new_seed(seed);
        let layout = based_on.random_with_pins_from(pins, &mut rng);

        if swaps.is_empty() || self.history == 0 {
            return layout;
        }

        let (mut climber, mut position) = Climber::new(self.analyzer, layout);
        let mut current = position.score();
        let mut history = vec![current; self.history];

        for i in 0..self.iters {
            let swap = swaps[rng.generate_range(0..swaps.len())];
            let Some(candidate) = climber.score_swap(&mut position, swap) else {
                continue;
            };

            let v = i % self.history;
            if candidate >= history[v] || candidate >= current {
                climber.accept_swap(&mut position, swap, candidate);
                current = candidate;
            }
            if current > history[v] {
                history[v] = current;
            }
        }

        climber.climb(&mut position, &swaps, 200);

        climber.into_layout(position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::test_util;

    #[test]
    fn lahc_generates_valid_improved_layout() {
        let analyzer = test_util::analyzer();
        let qwerty = test_util::qwerty();
        let engine = LateAcceptanceHillClimbing {
            analyzer,
            history: 100,
            iters: 10_000,
        };

        let generated = engine.generate(qwerty);

        test_util::assert_valid(qwerty, &generated);
        assert!(test_util::score(&generated) > test_util::score(qwerty));
    }
}
