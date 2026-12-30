//! Simulated annealing: random swaps, accepting worse moves with probability
//! `e^(Δ/T)` under a geometric cooling schedule, followed by a greedy polish.

use nanorand::{Rng, WyRand};

use crate::fast_layout::FastLayout;
use crate::generate::Oxeylyzer;
use crate::generate::climber::Climber;
use crate::generate::engine::{Engine, filtered_swaps};
use crate::generate::swap_table::Swaps;

/// Simulated annealing over the swap neighborhood.
pub struct SimulatedAnnealing<'a> {
    /// The analyzer providing scoring and swap evaluation.
    pub analyzer: &'a Oxeylyzer,
    /// Geometric cooling factor per iteration, e.g. `0.9995`.
    pub cooling: f64,
    /// Total number of annealing iterations before the final greedy polish.
    pub iters: usize,
}

impl Engine for SimulatedAnnealing<'_> {
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        let swaps = Swaps::from(filtered_swaps(based_on, pins));
        let mut rng = WyRand::new_seed(seed);
        let layout = based_on.random_with_pins_from(pins, &mut rng);

        if swaps.is_empty() {
            return layout;
        }

        let (mut climber, mut position) = Climber::new(self.analyzer, layout);

        // Initial temperature: mean |Δ| over a sample of random swaps, so the
        // schedule self-scales to the corpus/weight magnitudes.
        let mut t = {
            let current = position.score();
            let (sum, count) = (0..128)
                .filter_map(|_| {
                    let swap = swaps[rng.generate_range(0..swaps.len())];
                    climber.score_swap(&mut position, swap)
                })
                .fold((0.0f64, 0u32), |(s, c), cand| {
                    (s + (cand - current).abs() as f64, c + 1)
                });

            if count == 0 { 1.0 } else { sum / count as f64 }
        };
        let t_min = t * 1e-4;

        for _ in 0..self.iters {
            let swap = swaps[rng.generate_range(0..swaps.len())];

            if let Some(candidate) = climber.score_swap(&mut position, swap) {
                let delta = candidate - position.score();
                let accept = delta >= 0 || {
                    let unit = rng.generate::<u64>() as f64 / u64::MAX as f64;
                    unit < (delta as f64 / t).exp()
                };

                if accept {
                    climber.accept_swap(&mut position, swap, candidate);
                }
            }

            t = (t * self.cooling).max(t_min);
        }

        // polish: annealing rarely ends exactly on a local optimum
        climber.climb(&mut position, &swaps, 200);

        climber.into_layout(position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::test_util;

    #[test]
    fn annealing_generates_valid_improved_layout() {
        let analyzer = test_util::analyzer();
        let qwerty = test_util::qwerty();
        let engine = SimulatedAnnealing {
            analyzer,
            cooling: 0.999,
            iters: 5_000,
        };

        let generated = engine.generate(qwerty);

        test_util::assert_valid(qwerty, &generated);
        assert!(test_util::score(&generated) > test_util::score(qwerty));
    }

    #[test]
    fn annealing_respects_pins() {
        let analyzer = test_util::analyzer();
        let qwerty = test_util::qwerty();
        let engine = SimulatedAnnealing {
            analyzer,
            cooling: 0.999,
            iters: 2_000,
        };
        let pins = [3usize, 17, 25];

        let generated = engine.generate_with_pins(qwerty, &pins);

        test_util::assert_valid(qwerty, &generated);
        for &p in &pins {
            assert_eq!(generated.keys[p], qwerty.keys[p], "pinned key moved at {p}");
        }
    }
}
