//! Generating layouts from any base layout, whatever rules it has.

use std::sync::{Arc, atomic::AtomicBool};

use itertools::Itertools;
use rayon::iter::ParallelIterator;

use crate::{
    OxeylyzerError, Result,
    chiral::{can_be_chiral, typed_char},
    fast_layout::FastLayout,
    generate::{
        Oxeylyzer, annealing::SimulatedAnnealing, engine::Engine, hill_climber::CachedHillClimber,
        ils::IteratedLocalSearch, lahc::LateAcceptanceHillClimbing, magic_search::MagicSearch,
    },
    magic::MAGIC_CHARS,
};

/// How to search when only the key positions change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Algorithm {
    /// [`IteratedLocalSearch`]
    #[default]
    IteratedLocalSearch,
    /// [`CachedHillClimber`]
    HillClimb,
    /// [`SimulatedAnnealing`]
    Annealing,
    /// [`LateAcceptanceHillClimbing`]
    LateAcceptance,
}

enum SearchEngine<'a> {
    IteratedLocalSearch(IteratedLocalSearch<'a>),
    HillClimb(CachedHillClimber<'a>),
    Annealing(SimulatedAnnealing<'a>),
    LateAcceptance(LateAcceptanceHillClimbing<'a>),
    Rules(Box<MagicSearch>),
}

impl Engine for SearchEngine<'_> {
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        match self {
            Self::IteratedLocalSearch(e) => e.generate_seeded(based_on, pins, seed),
            Self::HillClimb(e) => e.generate_seeded(based_on, pins, seed),
            Self::Annealing(e) => e.generate_seeded(based_on, pins, seed),
            Self::LateAcceptance(e) => e.generate_seeded(based_on, pins, seed),
            Self::Rules(e) => e.generate_seeded(based_on, pins, seed),
        }
    }
}

/// Generates layouts from a base layout.
pub struct Search<'a> {
    /// The analyzer without the rules of any layout.
    without_rules: &'a Arc<Oxeylyzer>,
    /// The analyzer for the base layout.
    analyzer: &'a Arc<Oxeylyzer>,
    engine: SearchEngine<'a>,
    /// Whether every generated layout is typed with the same key presses as the base layout.
    same_presses: bool,
}

impl<'a> Search<'a> {
    /// `analyzer` and `layout` are what [`Oxeylyzer::prepare`] gives for the base layout. With a limit
    /// for magic rules or adaptive swaps it also searches for those, and otherwise they stay the same.
    ///
    /// The algorithm isn't used for layouts with chiral keys or when searching for rules or swaps.
    pub fn new(
        without_rules: &'a Arc<Oxeylyzer>,
        analyzer: &'a Arc<Oxeylyzer>,
        layout: &FastLayout,
        algorithm: Algorithm,
        max_rules: Option<usize>,
        max_swaps: Option<usize>,
    ) -> Result<Self> {
        if max_rules.is_some() && layout.magic.is_empty() {
            return Err(OxeylyzerError::NoMagicKeys);
        }

        // The other algorithms need the same key presses for every layout
        if max_rules.is_some() || max_swaps.is_some() || !layout.chiral.is_empty() {
            let basis = layout.clone().into();
            let search = MagicSearch::new(without_rules, &basis, max_rules, max_swaps)?;

            return Ok(Self {
                without_rules,
                analyzer,
                engine: SearchEngine::Rules(search.into()),
                same_presses: false,
            });
        }

        // Repeated keys can end up on different hands, which makes them chiral
        let keys = layout.keys.iter().map(|key| layout.mapping.get_c(*key));
        let has_repeated_key = !keys.filter(|key| can_be_chiral(*key)).all_unique();
        if has_repeated_key && !layout.dead.is_empty() {
            return Err(OxeylyzerError::UnsupportedWithDeadKeys("repeated keys"));
        }

        Ok(Self {
            without_rules,
            analyzer,
            engine: match algorithm {
                Algorithm::IteratedLocalSearch => {
                    SearchEngine::IteratedLocalSearch(IteratedLocalSearch::tuned(analyzer))
                }
                Algorithm::HillClimb => SearchEngine::HillClimb(CachedHillClimber { analyzer }),
                Algorithm::Annealing => SearchEngine::Annealing(SimulatedAnnealing {
                    analyzer,
                    cooling: 0.9997,
                    iters: 50_000,
                }),
                Algorithm::LateAcceptance => {
                    SearchEngine::LateAcceptance(LateAcceptanceHillClimbing {
                        analyzer,
                        history: 1_000,
                        iters: 100_000,
                    })
                }
            },
            same_presses: !has_repeated_key,
        })
    }

    /// Lets a search for rules stop early when the flag is set, with the best layout it has by then.
    /// The other algorithms are fast enough to wait for.
    pub fn with_cancel_flag(mut self, cancelled: Arc<AtomicBool>) -> Self {
        if let SearchEngine::Rules(search) = &mut self.engine {
            search.cancelled = cancelled;
        }
        self
    }

    /// The analyzer for the rules of a generated layout, and the layout for that analyzer.
    pub fn prepare(&self, layout: &FastLayout) -> Result<(Arc<Oxeylyzer>, FastLayout)> {
        match self.same_presses {
            true => Ok((self.analyzer.clone(), layout.clone())),
            false => self.without_rules.prepare(&layout.clone().into()),
        }
    }

    /// Generates layouts in parallel, with the same score as in the stats of each one.
    pub fn generate_n<'b>(
        &'b self,
        amount: usize,
        based_on: &'b FastLayout,
        pins: &'b [usize],
    ) -> impl ParallelIterator<Item = Result<(i64, FastLayout)>> + 'b {
        self.engine
            .generate_n_with_pins_iter(amount, based_on, pins)
            .map(|layout| {
                let (analyzer, layout) = self.prepare(&layout)?;
                Ok((analyzer.score_with_precision(&layout, usize::MAX), layout))
            })
    }
}

/// Sorts generated layouts by their score and leaves out duplicates.
pub fn best_first(mut layouts: Vec<(i64, FastLayout)>) -> Vec<(i64, FastLayout)> {
    layouts.sort_by(|(score_a, a), (score_b, b)| {
        score_b.cmp(score_a).then_with(|| a.keys.cmp(&b.keys))
    });
    layouts.dedup_by(|(_, a), (_, b)| {
        a.keys == b.keys && a.magic == b.magic && a.adaptive == b.adaptive
    });
    layouts
}

/// The positions of the keys that type `pins`. `*` pins every magic and dead key.
pub fn pin_positions(layout: &FastLayout, pins: &str) -> Vec<usize> {
    let keys = layout.keys.iter().map(|u| layout.mapping.get_c(*u));

    keys.positions(|key| {
        let is_magic = MAGIC_CHARS[..layout.magic.len()].contains(&key);
        let is_dead = layout.dead.chars().contains(&key);
        let pinned = pins.contains(typed_char(key, &layout.chiral));

        pinned || (is_magic || is_dead) && pins.contains('*')
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{data::Data, layout::Layout, weights::Config};

    fn analyzer() -> Arc<Oxeylyzer> {
        let text = "the quick brown fox jumps over the lazy dog, and then it sleeps. ".repeat(20);
        let config = Config::with_defaults();
        Arc::new(Oxeylyzer::new(Data::from(text.as_str()), config))
    }

    #[test]
    fn results_are_sorted_by_their_own_score_without_duplicates() {
        let analyzer = analyzer();
        let layout = Layout::load("static/layouts/gust.dof").unwrap();
        let (for_layout, base) = analyzer.prepare(&layout).unwrap();
        // Only two keys can move, so there are at most two different layouts
        let pins = (2..base.keys.len()).collect::<Vec<_>>();

        for algorithm in [
            Algorithm::IteratedLocalSearch,
            Algorithm::HillClimb,
            Algorithm::Annealing,
            Algorithm::LateAcceptance,
        ] {
            let search = Search::new(&analyzer, &for_layout, &base, algorithm, None, None).unwrap();
            let layouts = search.generate_n(8, &base, &pins);
            let layouts = best_first(layouts.collect::<Result<Vec<_>>>().unwrap());

            assert!(layouts.len() <= 2);
            assert!(layouts.is_sorted_by(|(a, _), (b, _)| a >= b));
            for (score, layout) in &layouts {
                assert_eq!(*score, for_layout.get_layout_stats(layout).score);
            }
        }
    }

    #[test]
    fn searching_rules_needs_a_magic_key() {
        let analyzer = analyzer();
        let layout = Layout::load("static/layouts/gust.dof").unwrap();
        let (for_layout, base) = analyzer.prepare(&layout).unwrap();
        let search = Search::new(
            &analyzer,
            &for_layout,
            &base,
            Algorithm::default(),
            Some(5),
            None,
        );

        assert!(matches!(search.err(), Some(OxeylyzerError::NoMagicKeys)));
    }
}
