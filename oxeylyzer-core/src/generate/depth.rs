//! Depth-2 swap search: evaluating pairs of swaps instead of single swaps.
//!
//! [`DepthTwoHillClimber`] runs the full quadratic search every move (expected
//! to lose on throughput-adjusted quality — it exists to be measured).
//! [`VariableNeighborhoodDescent`] only pays the quadratic cost at depth-1
//! local optima, as an escape mechanism.

use nanorand::WyRand;

use crate::fast_layout::FastLayout;
use crate::generate::Oxeylyzer;
use crate::generate::climber::{Climber, Position};
use crate::generate::engine::{Engine, filtered_swaps};
use crate::generate::swap_table::Swaps;
use crate::layout::PosPair;

/// Finds the best move of either one swap or two consecutive swaps.
///
/// Returns `(first, Some(second), score)` for a double swap or
/// `(first, None, score)` for a single swap. The layout is left unmodified.
/// At a strict depth-2 local optimum this can return a degenerate pair (the second swap undoing the first)
/// scoring exactly the current total — callers must guard applications with a strict `score > current` check.
pub(crate) fn best_double_swap(
    climber: &mut Climber,
    position: &mut Position,
    swaps: &Swaps,
) -> Option<(PosPair, Option<PosPair>, i64)> {
    let mut best: Option<(PosPair, Option<PosPair>, i64)> = None;

    for &a in swaps.iter() {
        let Some(single) = climber.score_swap(position, a) else {
            continue;
        };
        if best.is_none_or(|(_, _, s)| single > s) {
            best = Some((a, None, single));
        }

        // temporarily apply `a` on a copy to search the second level
        let mut swapped = position.clone();
        climber.accept_swap(&mut swapped, a, single);

        if let Some((b, double)) = climber.best_swap(&mut swapped, swaps)
            && best.is_none_or(|(_, _, s)| double > s)
        {
            best = Some((a, Some(b), double));
        }
    }

    best
}

/// Greedy search over the depth-2 neighborhood: every move evaluates all
/// single swaps and all ordered swap pairs, and applies the best.
pub struct DepthTwoHillClimber<'a> {
    /// The analyzer providing scoring and swap evaluation.
    pub analyzer: &'a Oxeylyzer,
    /// Maximum number of (double) moves before stopping.
    pub max_moves: usize,
}

impl Engine for DepthTwoHillClimber<'_> {
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        let swaps = Swaps::from(filtered_swaps(based_on, pins));
        let layout = based_on.random_with_pins_from(pins, &mut WyRand::new_seed(seed));

        if swaps.is_empty() {
            return layout;
        }

        let (mut climber, mut position) = Climber::new(self.analyzer, layout);

        for _ in 0..self.max_moves {
            match best_double_swap(&mut climber, &mut position, &swaps) {
                Some((a, b, score)) if score > position.score() => {
                    climber.accept_swap(&mut position, a, score);
                    if let Some(b) = b {
                        climber.accept_swap(&mut position, b, score);
                    }
                }
                _ => break,
            }
        }

        climber.into_layout(position)
    }
}

/// Variable neighborhood descent: climb with single swaps until stalled, then
/// search the depth-2 neighborhood once to escape; repeat until even depth-2
/// finds nothing better.
pub struct VariableNeighborhoodDescent<'a> {
    /// The analyzer providing scoring and swap evaluation.
    pub analyzer: &'a Oxeylyzer,
    /// Maximum number of depth-2 escapes before giving up.
    pub max_escapes: usize,
}

impl Engine for VariableNeighborhoodDescent<'_> {
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        let swaps = Swaps::from(filtered_swaps(based_on, pins));
        let layout = based_on.random_with_pins_from(pins, &mut WyRand::new_seed(seed));

        if swaps.is_empty() {
            return layout;
        }

        let (mut climber, mut position) = Climber::new(self.analyzer, layout);
        let mut escapes = 0;

        loop {
            climber.climb(&mut position, &swaps, 200);
            let current = position.score();

            // after a full climb no single swap improves, so only a true
            // double swap can escape
            if escapes < self.max_escapes
                && let Some((a, Some(b), score)) =
                    best_double_swap(&mut climber, &mut position, &swaps)
                && score > current
            {
                climber.accept_swap(&mut position, a, score);
                climber.accept_swap(&mut position, b, score);
                escapes += 1;
                continue;
            }

            break;
        }

        climber.into_layout(position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::test_util;

    #[test]
    fn best_double_swap_improves_and_score_is_exact() {
        let analyzer = test_util::analyzer();
        let mut layout = test_util::qwerty().clone();
        let mut cache = analyzer.initialize_cache(&layout);
        let swaps = Swaps::from(layout.possible_swaps.to_vec());
        let current = cache.total_score();

        let (mut climber, mut position) = Climber::new(analyzer, layout.clone());
        let (a, b, score) = best_double_swap(&mut climber, &mut position, &swaps).unwrap();

        // the search itself must not leave the layout modified
        assert_eq!(climber.into_layout(position), layout);
        assert!(
            score > current,
            "qwerty must have an improving (double) swap"
        );

        // applying the reported swaps must reproduce the reported score exactly
        analyzer.accept_swap(&mut layout, &a, &mut cache);
        if let Some(b) = b {
            analyzer.accept_swap(&mut layout, &b, &mut cache);
        }
        assert_eq!(cache.total_score(), score);
    }

    #[test]
    fn depth_two_generates_valid_layout() {
        let analyzer = test_util::analyzer();
        let qwerty = test_util::qwerty();
        let engine = DepthTwoHillClimber {
            analyzer,
            max_moves: 5,
        };

        let generated = engine.generate(qwerty);

        test_util::assert_valid(qwerty, &generated);
    }

    #[test]
    fn vnd_ends_at_depth_two_local_optimum() {
        let analyzer = test_util::analyzer();
        let qwerty = test_util::qwerty();
        let engine = VariableNeighborhoodDescent {
            analyzer,
            max_escapes: 3,
        };

        let mut generated = engine.generate(qwerty);

        test_util::assert_valid(qwerty, &generated);
        assert!(test_util::score(&generated) > test_util::score(qwerty));

        // no single swap may improve the result (it ends with a climb)
        let cache = analyzer.initialize_cache(&generated);
        let swaps = Swaps::from(generated.possible_swaps.to_vec());
        let (swap, _) =
            analyzer.best_swap_cached(&mut generated, &cache, &swaps, Some(cache.total_score()));
        assert!(swap.is_none());
    }
}
