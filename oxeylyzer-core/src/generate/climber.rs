//! Greedy climbing for searches that keep going from the same layout.

use crate::{
    fast_layout::FastLayout,
    generate::{
        LayoutCache, Oxeylyzer,
        swap_table::{Arrangement, Scratch, SwapTable},
    },
    layout::PosPair,
};

/// Climbs from arrangements of the keys on one layout.
pub(crate) struct Climber<'a> {
    analyzer: &'a Oxeylyzer,
    layout: FastLayout,
    table: Option<(SwapTable, Scratch)>,
}

/// An arrangement of the keys of a [`Climber`]'s layout.
#[derive(Clone)]
pub(crate) enum Position {
    Table(Arrangement),
    /// For layouts that [`SwapTable`] doesn't support.
    Cached(Box<FastLayout>, LayoutCache),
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
            Some((table, arrangement)) => {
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
        };
        (climber, position)
    }

    /// See [`Oxeylyzer::climb`].
    pub fn climb(&mut self, position: &mut Position, swaps: &[PosPair], max_swaps: usize) {
        match (position, &mut self.table) {
            (Position::Table(arrangement), Some((table, scratch))) => {
                table.climb(arrangement, scratch, swaps, max_swaps)
            }
            (Position::Cached(layout, cache), _) => {
                self.analyzer.climb(layout, cache, swaps, max_swaps)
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
