//! Greedy climbing for searches that keep going from the same layout.

use crate::{
    fast_layout::FastLayout,
    generate::{
        LayoutCache, Oxeylyzer, SMALLEST_SCORE,
        swap_table::{Arrangement, Climbed, Scratch, SwapTable, Swaps},
        visited::Visited,
    },
    layout::PosPair,
};

/// Climbs from arrangements of the keys on one layout.
pub(crate) struct Climber<'a> {
    analyzer: &'a Oxeylyzer,
    layout: FastLayout,
    table: Option<(SwapTable, Scratch)>,
    visited: Visited,
}

/// An arrangement of the keys of a [`Climber`]'s layout.
pub(crate) enum Position {
    Table(Arrangement),
    /// For layouts that [`SwapTable`] doesn't support.
    Cached(Box<FastLayout>, LayoutCache),
}

impl Clone for Position {
    fn clone(&self) -> Self {
        match self {
            Self::Table(arrangement) => Self::Table(arrangement.clone()),
            Self::Cached(layout, cache) => Self::Cached(layout.clone(), cache.clone()),
        }
    }

    fn clone_from(&mut self, other: &Self) {
        match (self, other) {
            (Self::Table(arrangement), Self::Table(other)) => arrangement.clone_from(other),
            (position, other) => *position = other.clone(),
        }
    }
}

impl Position {
    pub fn score(&self) -> i64 {
        match self {
            Self::Table(arrangement) => arrangement.score,
            Self::Cached(_, cache) => cache.total_score(),
        }
    }
}

impl<'a> Climber<'a> {
    pub fn new(analyzer: &'a Oxeylyzer, layout: FastLayout) -> (Self, Position) {
        let (table, position) = match SwapTable::new(analyzer, &layout) {
            Some((table, mut arrangement)) => {
                arrangement.score += analyzer.extra_presses_score;
                let scratch = table.scratch();
                (Some((table, scratch)), Position::Table(arrangement))
            }
            None => {
                let cache = analyzer.initialize_cache(&layout);
                (None, Position::Cached(Box::new(layout.clone()), cache))
            }
        };

        let climber = Self {
            analyzer,
            layout,
            table,
            visited: Visited::default(),
        };
        (climber, position)
    }

    /// See [`Oxeylyzer::climb`].
    pub fn climb(&mut self, position: &mut Position, swaps: &Swaps, max_swaps: usize) {
        match (position, &mut self.table) {
            (Position::Table(arrangement), Some((table, scratch))) => {
                table.climb(arrangement, scratch, swaps, max_swaps, |_| true);
            }
            (Position::Cached(layout, cache), _) => {
                self.analyzer.climb(layout, cache, swaps, max_swaps)
            }
            (Position::Table(_), None) => unreachable!("made together with a table"),
        }
    }

    /// The same as [`Self::climb`], but stops when it gets to where an earlier climb of this kind has
    /// been, since it would end in the same place from there. Returns whether it didn't.
    pub fn climb_to_new(
        &mut self,
        position: &mut Position,
        swaps: &Swaps,
        max_swaps: usize,
    ) -> bool {
        let (Position::Table(arrangement), Some((table, scratch))) =
            (&mut *position, &mut self.table)
        else {
            self.climb(position, swaps, max_swaps);
            return true;
        };

        let visited = &mut self.visited;
        match table.climb(arrangement, scratch, swaps, max_swaps, |keys| {
            visited.insert(keys)
        }) {
            Climbed::ToTop => true,
            Climbed::Stopped => false,
            Climbed::MaxSwaps => {
                // Another climb could get further from the same place
                visited.clear();
                true
            }
        }
    }

    /// The score after a swap, if it could change anything.
    pub fn score_swap(&mut self, position: &mut Position, swap: PosPair) -> Option<i64> {
        match (position, &mut self.table) {
            (Position::Table(arrangement), Some((table, _))) => table.score_swap(arrangement, swap),
            (Position::Cached(layout, cache), _) => {
                self.analyzer.score_swap_cached(layout, &swap, cache)
            }
            (Position::Table(_), None) => unreachable!("made together with a table"),
        }
    }

    /// The first swap with the highest score, even if that is lower than it is now.
    pub fn best_swap(&mut self, position: &mut Position, swaps: &Swaps) -> Option<(PosPair, i64)> {
        match (position, &mut self.table) {
            (Position::Table(arrangement), Some((table, scratch))) => {
                table.best_swap(arrangement, scratch, swaps, SMALLEST_SCORE)
            }
            (Position::Cached(layout, cache), _) => {
                let (swap, score) = self.analyzer.best_swap_cached(layout, cache, swaps, None);
                Some((swap?, score))
            }
            (Position::Table(_), None) => unreachable!("made together with a table"),
        }
    }

    /// Swaps two keys, with `score` being the score after that. Returns whether it could change
    /// anything.
    pub fn accept_swap(&self, position: &mut Position, swap: PosPair, score: i64) -> bool {
        match (position, &self.table) {
            (Position::Table(arrangement), Some((table, _))) => {
                arrangement.score = score;
                table.swap(arrangement, swap)
            }
            (Position::Cached(layout, cache), _) => {
                self.analyzer.accept_swap(layout, &swap, cache).is_some()
            }
            (Position::Table(_), None) => unreachable!("made together with a table"),
        }
    }

    /// Applies random swaps from `next_swap` until `amount` of them changed something. Gives up
    /// after ten times as many attempts.
    pub fn perturb(
        &self,
        position: &mut Position,
        amount: usize,
        mut next_swap: impl FnMut() -> PosPair,
    ) {
        let mut applied = 0;

        for _ in 0..amount * 10 {
            if applied == amount {
                break;
            }
            let swap = next_swap();
            let is_applied = match (&mut *position, &self.table) {
                (Position::Table(arrangement), Some((table, _))) => table.swap(arrangement, swap),
                (Position::Cached(layout, cache), _) => {
                    self.analyzer.accept_swap(layout, &swap, cache).is_some()
                }
                (Position::Table(_), None) => unreachable!("made together with a table"),
            };
            applied += is_applied as usize;
        }

        if let (Position::Table(arrangement), Some((table, _))) = (position, &self.table) {
            table.update_score(arrangement);
            arrangement.score += self.analyzer.extra_presses_score;
        }
    }

    pub fn into_layout(mut self, position: Position) -> FastLayout {
        match (position, self.table) {
            (Position::Table(arrangement), Some((table, _))) => {
                table.write_keys(&arrangement, &mut self.layout);
                self.layout
            }
            (Position::Cached(layout, _), _) => *layout,
            (Position::Table(_), None) => unreachable!("made together with a table"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::test_util::{analyzer, qwerty};

    #[test]
    fn extra_presses_always_count() {
        let mut analyzer = analyzer().clone();
        analyzer.extra_presses_score = -123_456_789;
        let (climber, mut position) = Climber::new(&analyzer, qwerty().clone());
        assert!(matches!(position, Position::Table(_)));
        let score = |layout: &FastLayout| analyzer.initialize_cache(layout).total_score();
        assert_eq!(position.score(), score(qwerty()));

        climber.perturb(&mut position, 1, || PosPair(0, 15));
        let perturbed = position.score();
        assert_eq!(perturbed, score(&climber.into_layout(position)));
    }
}
