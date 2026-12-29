//! The [`Engine`] trait: a common interface for layout search algorithms.

use rayon::iter::{IntoParallelIterator, ParallelIterator};

use crate::fast_layout::FastLayout;
use crate::generate::Oxeylyzer;
use crate::layout::PosPair;
use crate::utility::random_seed;

/// A layout search algorithm. Implementors only need [`Engine::generate_seeded`];
/// the other methods have default implementations. `Sync` is required by the rayon-based
/// default methods. The `impl ParallelIterator` return types make the trait not dyn-compatible;
/// use an enum or generics for runtime algorithm selection.
pub trait Engine: Sync {
    /// Generates one optimized layout derived from `based_on`'s key set, keeping pinned
    /// positions fixed. Most implementations start from a random shuffle of the unpinned keys.
    /// The same seed always gives the same layout.
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout;

    /// [`Self::generate_seeded`] with a random seed.
    fn generate_with_pins(&self, based_on: &FastLayout, pins: &[usize]) -> FastLayout {
        self.generate_seeded(based_on, pins, random_seed())
    }

    /// Generates one optimized layout derived from `basis`'s key set, without any pins.
    /// Most implementations start from a random shuffle of the keys.
    fn generate(&self, basis: &FastLayout) -> FastLayout {
        self.generate_with_pins(basis, &[])
    }

    /// Generates `amount` optimized layouts in parallel.
    fn generate_n_iter<'a>(
        &'a self,
        amount: usize,
        based_on: &'a FastLayout,
    ) -> impl ParallelIterator<Item = FastLayout> + 'a {
        self.generate_n_with_pins_iter(amount, based_on, &[])
    }

    /// Generates `amount` optimized layouts in parallel with pinned keys.
    fn generate_n_with_pins_iter<'a>(
        &'a self,
        amount: usize,
        based_on: &'a FastLayout,
        pins: &'a [usize],
    ) -> impl ParallelIterator<Item = FastLayout> + 'a {
        (0..amount)
            .into_par_iter()
            .map(move |_| self.generate_with_pins(based_on, pins))
    }
}

impl Engine for Oxeylyzer {
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        Oxeylyzer::generate_seeded(self, based_on, pins, seed)
    }
}

/// Returns `based_on.possible_swaps` minus any swap touching a pinned position.
/// Returns a `Vec` so callers can extend or convert (e.g. `.into()` for `Arc<[PosPair]>`).
pub fn filtered_swaps(based_on: &FastLayout, pins: &[usize]) -> Vec<PosPair> {
    based_on
        .possible_swaps
        .iter()
        .copied()
        .filter(|&PosPair(a, b)| !pins.contains(&(a as usize)) && !pins.contains(&(b as usize)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{generate::test_util, layout::Layout};

    fn assert_engine<E: Engine>(_: &E) {}

    /// Checks that seeds are respected, that a magic key is treated like any other key and that the
    /// rules stay the same.
    fn assert_generates_with_rules<E: Engine>(engine: E, analyzer: &Oxeylyzer, opal: &Layout) {
        let opal = analyzer.fast_layout(opal, &[]);
        let score = |l: &FastLayout| analyzer.initialize_cache(l).total_score();
        let magic = analyzer.mapping.get_u(crate::magic::MAGIC_CHARS[0]);

        let generated = engine.generate_seeded(&opal, &[], 1);
        test_util::assert_valid(&opal, &generated);
        assert_eq!(generated.magic, opal.magic);
        assert_eq!(generated.adaptive, opal.adaptive);
        assert_eq!(generated, engine.generate_seeded(&opal, &[], 1));
        assert_ne!(generated.keys, engine.generate_seeded(&opal, &[], 2).keys);

        let shuffled = opal.random_with_pins_from(&[], &mut nanorand::WyRand::new_seed(1));
        assert!(score(&generated) > score(&shuffled));

        let pinned = engine.generate_seeded(&opal, &[2, 10], 1);
        assert_eq!(pinned.keys[2], magic);
        assert_eq!(pinned.keys[10], opal.keys[10]);
        assert!((3..8).any(|seed| {
            let layout = engine.generate_seeded(&opal, &[], seed);
            layout.keys[2] != magic
        }));
    }

    #[test]
    fn all_engines_generate_layouts_with_rules() {
        use crate::generate::{annealing::*, depth::*, hill_climber::*, ils::*, lahc::*};

        for (analyzer, opal) in [
            (test_util::magic_analyzer(), test_util::opal()),
            (test_util::adaptive_analyzer(), test_util::opal_adaptive()),
        ] {
            assert_generates_with_rules(CachedHillClimber { analyzer }, analyzer, &opal);
            assert_generates_with_rules(
                IteratedLocalSearch {
                    analyzer,
                    perturb_swaps: 4,
                    rounds: 2,
                },
                analyzer,
                &opal,
            );
            assert_generates_with_rules(
                SimulatedAnnealing {
                    analyzer,
                    cooling: 0.999,
                    iters: 2_000,
                },
                analyzer,
                &opal,
            );
            assert_generates_with_rules(
                LateAcceptanceHillClimbing {
                    analyzer,
                    history: 100,
                    iters: 5_000,
                },
                analyzer,
                &opal,
            );
            assert_generates_with_rules(
                DepthTwoHillClimber {
                    analyzer,
                    max_moves: 1,
                },
                analyzer,
                &opal,
            );
            assert_generates_with_rules(
                VariableNeighborhoodDescent {
                    analyzer,
                    max_escapes: 0,
                },
                analyzer,
                &opal,
            );
        }
    }

    #[test]
    fn oxeylyzer_implements_engine() {
        assert_engine(test_util::analyzer());
    }

    #[test]
    fn engine_generate_produces_valid_improved_layout() {
        let analyzer = test_util::analyzer();
        let qwerty = test_util::qwerty();

        let generated = Engine::generate(analyzer, qwerty);

        test_util::assert_valid(qwerty, &generated);
        assert!(test_util::score(&generated) > test_util::score(qwerty));
    }

    #[test]
    fn filtered_swaps_excludes_pins() {
        let qwerty = test_util::qwerty();
        let pins = [0usize, 5, 10];

        let swaps = filtered_swaps(qwerty, &pins);

        assert!(swaps.len() < qwerty.possible_swaps.len());
        assert!(!swaps.is_empty());
        for crate::layout::PosPair(a, b) in &swaps {
            assert!(!pins.contains(&(*a as usize)));
            assert!(!pins.contains(&(*b as usize)));
        }
    }
}
