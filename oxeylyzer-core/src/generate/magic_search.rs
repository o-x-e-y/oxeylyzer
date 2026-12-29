//! Iterated local search over key positions and magic rules at the same time.
//!
//! Good rules depend on where the keys are and the other way around. Positions are improved one
//! swap at a time, and after a number of swaps the rules are updated to fit the new positions.
//!
//! Changing a rule changes the n-gram counts, so every search has its own copy of those. What a
//! change does to the score is looked up from counts in [`RuleIndex`], see [`State::gain`].

use std::sync::Arc;

use nanorand::{Rng, WyRand};

use crate::{
    OxeylyzerError, Result, SPACE_CHAR,
    analyzer_data::{AnalyzerData, PairWeights},
    fast_layout::{BigramPair, FastLayout},
    generate::{
        Oxeylyzer,
        engine::{Engine, filtered_swaps},
        ils::TUNED_PERTURB_SWAPS,
        rule_index::{BothWays, Pair, RuleIndex},
        swap_table::{Arrangement, Scratch, SwapTable},
    },
    layout::{Layout, PosPair},
    magic::{KeyTable, MagicKey, can_be_in_rule},
};

/// The default for [`MagicSearch::max_rules`].
pub const DEFAULT_MAX_RULES: usize = 10;
/// The default for [`MagicSearch::swaps_per_update`].
pub const DEFAULT_SWAPS_PER_UPDATE: usize = 0;
/// The default for [`MagicSearch::min_rule_usage`].
pub const DEFAULT_MIN_RULE_USAGE: f64 = 0.0003;
/// The default for [`MagicSearch::rounds`].
pub const DEFAULT_ROUNDS: usize = 400;

/// Stands for the finger of keys that aren't on the layout.
const NO_FINGER: usize = 10;

/// Searches for key positions and magic rules at the same time.
///
/// Layouts to generate from must be made with [`Self::analyzer`]. Their own magic rules are not
/// used, and the generated layouts have the rules that were found for them.
pub struct MagicSearch {
    analyzer: Oxeylyzer,
    /// The counts without any rules.
    data: AnalyzerData,
    index: RuleIndex,
    /// See [`State::key_pairs`].
    key_pairs: Box<[BothWays]>,
    /// The score of a trigram by the fingers it's typed with, including [`NO_FINGER`].
    trigram_scores: Box<[i64]>,
    /// The most rules a layout can have, over all of its magic keys. Repeats are not counted.
    pub max_rules: usize,
    /// How many swaps to accept before updating the rules. With 0, rules are only updated once no
    /// swap improves the layout.
    pub swaps_per_update: usize,
    /// Only looks for rules that would be used for at least this fraction of all characters until
    /// the end of the search, where every rule is tried.
    pub min_rule_usage: f64,
    /// The amount of random swaps between each climb.
    pub perturb_swaps: usize,
    /// The amount of times to perturb and climb again.
    pub rounds: usize,
}

impl MagicSearch {
    /// Prepares a search for layouts with the same keys as `layout`.
    pub fn new(analyzer: &Oxeylyzer, layout: &Layout, max_rules: usize) -> Result<Self> {
        let without_rules = layout
            .magic
            .iter()
            .map(|key| MagicKey {
                label: key.label.clone(),
                ..Default::default()
            })
            .collect();
        let context_counts = analyzer.context_counts()?.clone();
        let analyzer = analyzer.with_magic(&without_rules)?;

        let mut chars = analyzer
            .fast_layout(layout, &[])
            .keys
            .iter()
            .copied()
            .filter(|c| *c != 0)
            .collect::<Vec<_>>();
        chars.sort_unstable();
        if let Some(repeated) = chars.windows(2).find(|c| c[0] == c[1]) {
            let c = analyzer.mapping.get_c(repeated[0]);
            return Err(OxeylyzerError::RepeatedKey(c));
        }

        let fingers = NO_FINGER + 1;
        let trigram_scores = (0..fingers.pow(3))
            .map(|i| {
                let [a, b, c] = [i / (fingers * fingers), i / fingers % fingers, i % fingers];
                match a.max(b).max(c) {
                    NO_FINGER => 0,
                    _ => analyzer.pattern_weight(analyzer.trigram_patterns[a * 100 + b * 10 + c]),
                }
            })
            .collect();

        let mut data = analyzer.data.clone();
        data.gen_trigrams = Vec::new();
        let index = RuleIndex::new(&context_counts, chars.into())?;
        let counts = |a: u8, b: u8| data.pair_counts(a as usize * data.len() + b as usize);
        let key_pairs = index
            .layout_chars
            .iter()
            .flat_map(|&a| index.layout_chars.iter().map(move |&b| (a, b)))
            .map(|(a, b)| {
                let (after, before) = (counts(a, b), counts(b, a));
                std::array::from_fn(|i| if i < 4 { after[i] } else { before[i - 4] } as i32)
            })
            .collect();

        Ok(Self {
            index,
            key_pairs,
            data,
            analyzer,
            trigram_scores,
            max_rules,
            swaps_per_update: DEFAULT_SWAPS_PER_UPDATE,
            min_rule_usage: DEFAULT_MIN_RULE_USAGE,
            perturb_swaps: TUNED_PERTURB_SWAPS,
            rounds: DEFAULT_ROUNDS,
        })
    }

    /// The analyzer to make layouts with. It has the right magic keys, but none of their rules.
    pub fn analyzer(&self) -> &Oxeylyzer {
        &self.analyzer
    }
}

impl Engine for MagicSearch {
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        let swaps = filtered_swaps(based_on, pins);
        let mut rng = WyRand::new_seed(seed);
        let layout = based_on.random_with_pins_from(pins, &mut rng);

        let mut state = State::new(self, layout);
        state.climb(&swaps);

        if swaps.is_empty() {
            state.try_all_rules();
            state.climb(&swaps);
            return state.into_layout();
        }

        let mut best = state.save();
        for _ in 0..self.rounds {
            state.perturb(&swaps, self.perturb_swaps, &mut rng);
            state.climb(&swaps);

            if state.score() > best.arrangement.score {
                best = state.save();
            } else {
                state.restore(&best);
            }
        }

        state.try_all_rules();
        state.climb(&swaps);
        state.into_layout()
    }
}

/// How counts change because of different rules. All zeros when not in use.
struct Changes {
    /// Bigrams and skipgrams 1 to 3 for each pair of keys.
    pairs: Box<[[i64; 4]]>,
    changed_pairs: Vec<u32>,
    trigrams: Box<[i64]>,
    changed_trigrams: Vec<u32>,
    is_changed_pair: Box<[bool]>,
    is_changed_trigram: Box<[bool]>,
    /// Which characters are typed how much more or less.
    chars: Vec<(u8, i64)>,
}

impl Changes {
    fn new(len: usize) -> Self {
        Self {
            pairs: vec![[0; 4]; len.pow(2)].into(),
            changed_pairs: Vec::new(),
            trigrams: vec![0; len.pow(3)].into(),
            changed_trigrams: Vec::new(),
            is_changed_pair: vec![false; len.pow(2)].into(),
            is_changed_trigram: vec![false; len.pow(3)].into(),
            chars: Vec::new(),
        }
    }

    fn add_pair(&mut self, index: usize, distance: usize, count: i64) {
        if !self.is_changed_pair[index] {
            self.is_changed_pair[index] = true;
            self.changed_pairs.push(index as u32);
        }
        self.pairs[index][distance] += count;
    }

    fn add_trigram(&mut self, index: usize, count: i64) {
        if !self.is_changed_trigram[index] {
            self.is_changed_trigram[index] = true;
            self.changed_trigrams.push(index as u32);
        }
        self.trigrams[index] += count;
    }

    fn clear(&mut self) {
        self.chars.clear();
        for i in self.changed_pairs.drain(..) {
            self.pairs[i as usize] = [0; 4];
            self.is_changed_pair[i as usize] = false;
        }
        for i in self.changed_trigrams.drain(..) {
            self.trigrams[i as usize] = 0;
            self.is_changed_trigram[i as usize] = false;
        }
    }
}

/// A trigram by its index, and its count.
type TrigramCount = (u32, i64);

/// Whether `a` comes before `b` when sorting from most to least frequent.
#[inline]
fn is_before(a: TrigramCount, b: TrigramCount) -> bool {
    a.1 > b.1 || (a.1 == b.1 && a.0 < b.0)
}

/// The trigrams that a rule change could affect the score of: those that are among the
/// `trigram_precision` most frequent ones, and those that could end up there.
#[derive(Default)]
struct Frequent {
    /// Everything that occurs at least this often is in here.
    bound: i64,
    /// From most to least frequent.
    sorted: Vec<TrigramCount>,
    /// The same trigrams, for the key positions at the last [`State::measure_distances`].
    with_keys: Vec<KeyTrigram>,
    /// Trigrams by their first key, by their first two and by their last two.
    by_first: Grouped,
    by_start: Grouped,
    by_end: Grouped,
}

/// A trigram that is grouped by some of its keys.
#[derive(Debug, Clone, Copy, Default)]
struct KeyTrigram {
    keys: [u8; 3],
    is_selected: bool,
    count: u32,
    /// The score of a single one of these with the current key positions.
    score: i32,
}

/// Trigrams in groups, from most to least frequent within each group.
#[derive(Default)]
struct Grouped {
    starts: Vec<u32>,
    trigrams: Vec<KeyTrigram>,
}

impl Grouped {
    fn update(&mut self, sorted: &[KeyTrigram], groups: usize, group: impl Fn([u8; 3]) -> usize) {
        self.starts.clear();
        self.starts.resize(groups + 2, 0);
        self.trigrams.resize(sorted.len(), Default::default());

        for trigram in sorted {
            self.starts[group(trigram.keys) + 2] += 1;
        }
        for i in 2..self.starts.len() {
            self.starts[i] += self.starts[i - 1];
        }
        for &trigram in sorted {
            let next = &mut self.starts[group(trigram.keys) + 1];
            self.trigrams[*next as usize] = trigram;
            *next += 1;
        }
    }

    fn get(&self, groups: std::ops::Range<usize>) -> &[KeyTrigram] {
        &self.trigrams[self.starts[groups.start] as usize..self.starts[groups.end] as usize]
    }
}

/// Changes what a magic key does after a character.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RuleChange {
    /// The index of the magic key.
    key: usize,
    from: u8,
    /// The new output, or `None` to remove the rule.
    to: Option<u8>,
}

/// A pair of characters of which the second will be typed with a different key.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Move {
    pair: Pair,
    old_key: u8,
    new_key: u8,
}

impl Move {
    /// How the amount of times this key is used for the pair changes.
    #[inline]
    fn sign(&self, key: u8) -> i64 {
        (key == self.new_key) as i64 - (key == self.old_key) as i64
    }
}

/// Up to two changes, with up to two moves each.
#[derive(Default)]
struct Moves {
    moves: [Move; 4],
    amount: usize,
}

impl Moves {
    fn push(&mut self, new: Move) {
        self.moves[self.amount] = new;
        self.amount += 1;
    }
}

impl std::ops::Deref for Moves {
    type Target = [Move];

    fn deref(&self) -> &[Move] {
        &self.moves[..self.amount]
    }
}

/// How much bigrams with another key count towards the score, given where both keys are.
#[derive(Debug, Clone, Copy)]
struct Neighbor {
    key: u8,
    fspeed: i64,
    stretch: i64,
    pinky_ring: i64,
}

/// The arrangement and rules of a [`State`] at some point.
struct Saved {
    arrangement: Arrangement,
    rules: Box<[Box<[Option<u8>]>]>,
}

/// Memory to reuse between calls of [`State::trigram_gain`].
#[derive(Default)]
struct GainScratch {
    changed: Vec<u32>,
    selected: Vec<TrigramCount>,
    not_selected: Vec<TrigramCount>,
}

/// A layout and its rules, with everything that depends on them.
struct State<'a> {
    search: &'a MagicSearch,
    layout: FastLayout,
    table: SwapTable,
    scratch: Scratch,
    arrangement: Arrangement,

    /// The counts for the current rules. Its `gen_trigrams` are not used.
    data: AnalyzerData,
    frequent: Frequent,
    /// See [`RuleIndex::pairs_with_char`], but with the keys that characters are typed with.
    pairs_with_key: Box<[BothWays]>,
    /// How often each pair of keys occurs together, by [`RuleIndex::number`].
    key_pairs: Box<[BothWays]>,
    keys: KeyTable,
    /// The output of each magic key after each character.
    rules: Box<[Box<[Option<u8>]>]>,
    /// The rules that type each character, as what they come after and the magic key.
    rules_to: Box<[Vec<(u8, u8)>]>,
    /// The characters that rules can start with, and the ones they can type.
    rule_chars: [Arc<[u8]>; 2],
    /// The characters worth trying after each character, a subset of `rule_chars`.
    outputs: Box<[Arc<[u8]>]>,

    /// The key positions for which no rule change improves the score, with the current rules.
    settled: Option<Box<[u8]>>,

    changes: Changes,
    gain_scratch: GainScratch,
    pair_weights: PairWeights,
    /// These two are for the key positions at the last [`Self::measure_distances`].
    neighbors: Box<[Vec<Neighbor>]>,
    fingers: Box<[u8]>,
}

impl<'a> State<'a> {
    fn new(search: &'a MagicSearch, layout: FastLayout) -> Self {
        let analyzer = &search.analyzer;
        let len = analyzer.data.len();
        let from = search
            .index
            .layout_chars
            .iter()
            .copied()
            .filter(|&u| can_be_in_rule(analyzer.mapping.get_c(u)))
            .collect::<Arc<[_]>>();
        let to = from
            .iter()
            .copied()
            .filter(|&u| analyzer.mapping.get_c(u) != SPACE_CHAR)
            .collect();
        let (table, arrangement) =
            SwapTable::new(analyzer, &layout).expect("MagicSearch::new checks for repeated keys");

        let mut state = Self {
            search,
            scratch: table.scratch(),
            table,
            arrangement,
            data: search.data.clone(),
            frequent: Frequent::default(),
            pairs_with_key: search.index.pairs_with_char.clone(),
            key_pairs: search.key_pairs.clone(),
            keys: KeyTable::new(&analyzer.mapping, &[], &Default::default()),
            rules: vec![vec![None; search.index.len()].into(); analyzer.magic().len()].into(),
            rules_to: vec![Vec::new(); len].into(),
            outputs: vec![Arc::new([]) as Arc<[u8]>; len].into(),
            rule_chars: [from, to],
            settled: None,
            changes: Changes::new(len),
            gain_scratch: GainScratch::default(),
            pair_weights: PairWeights::new(&analyzer.config_weights),
            neighbors: vec![Vec::new(); len].into(),
            fingers: vec![NO_FINGER as u8; len].into(),
            layout,
        };
        state.find_frequent_trigrams();
        state.set_min_rule_usage(search.min_rule_usage);
        state
    }

    fn set_min_rule_usage(&mut self, min_usage: f64) {
        let needed = (min_usage * self.data.char_total as f64) as i64;
        let context_counts = &self.search.index.context_counts;

        for &from in self.rule_chars[0].iter() {
            let outputs = self.rule_chars[1].iter().copied();
            self.outputs[from as usize] = outputs
                .filter(|&to| context_counts.pair((from, to)) >= needed)
                .collect();
        }
    }

    fn try_all_rules(&mut self) {
        if self.search.min_rule_usage > 0.0 {
            self.set_min_rule_usage(0.0);
            self.settled = None;
        }
    }

    fn score(&self) -> i64 {
        self.arrangement.score
    }

    fn save(&self) -> Saved {
        Saved {
            arrangement: self.arrangement.clone(),
            rules: self.rules.clone(),
        }
    }

    fn restore(&mut self, saved: &Saved) {
        let mut any_changed = false;

        // Two magic keys can't have the same rule, not even in between. A rule can have moved from
        // one to the other, so first remove the ones that shouldn't be there.
        for is_removal in [true, false] {
            for (key, rules) in saved.rules.iter().enumerate() {
                for (from, &to) in (0u8..).zip(rules) {
                    let current = self.rules[key][from as usize];
                    if current == to || current.is_some() != is_removal {
                        continue;
                    }

                    let to = to.filter(|_| !is_removal);
                    self.apply(&[RuleChange { key, from, to }]);
                    any_changed = true;
                }
            }
        }

        self.arrangement.clone_from(&saved.arrangement);
        // Climbing always ends with rules that can't be improved
        self.settled = Some(self.arrangement.keys().into());
        if any_changed {
            self.update_table();
        }
    }

    fn into_layout(mut self) -> FastLayout {
        self.update_layout();
        self.layout
    }

    fn update_layout(&mut self) {
        let mapping = &self.search.analyzer.mapping;

        self.table.write_keys(&self.arrangement, &mut self.layout);
        self.layout.magic = self
            .search
            .analyzer
            .magic()
            .iter()
            .zip(&self.rules)
            .map(|(key, rules)| MagicKey {
                label: key.label.clone(),
                rules: (0u8..)
                    .zip(rules)
                    .filter_map(|(from, to)| Some((mapping.get_c(from), mapping.get_c((*to)?))))
                    .collect(),
            })
            .collect();
    }

    fn perturb(&mut self, swaps: &[PosPair], amount: usize, rng: &mut WyRand) {
        let mut applied = 0;

        for _ in 0..amount * 10 {
            if applied == amount {
                break;
            }
            let swap = swaps[rng.generate_range(0..swaps.len())];
            applied += self.table.swap(&mut self.arrangement, swap) as usize;
        }
        self.table.update_score(&mut self.arrangement);
    }

    /// Improves the layout until no single swap and no single rule change improves it further.
    fn climb(&mut self, swaps: &[PosPair]) {
        loop {
            let no_better_swap = self.climb_swaps(swaps);
            let no_better_rule = !self.update_rules();

            if no_better_swap && no_better_rule {
                break;
            }
        }
    }

    /// Accepts swaps until the rules should be updated. Returns whether no swaps are left that
    /// improve the score.
    fn climb_swaps(&mut self, swaps: &[PosPair]) -> bool {
        let mut accepted = 0;

        while let Some((swap, score)) = self.table.best_swap(
            &self.arrangement,
            &mut self.scratch,
            swaps,
            self.arrangement.score,
        ) {
            self.table.swap(&mut self.arrangement, swap);
            self.arrangement.score = score;
            accepted += 1;

            if accepted == self.search.swaps_per_update {
                return false;
            }
        }

        true
    }

    /// Changes rules until the rules can't be improved by changing a single one. Returns whether
    /// anything changed.
    fn update_rules(&mut self) -> bool {
        if self.settled.as_deref() == Some(self.arrangement.keys()) {
            return false;
        }

        self.measure_distances();
        let mut any_changed = false;

        loop {
            // Start with the rules that help the most, so those get the limited amount of slots.
            let mut improvements = self
                .rule_slots()
                .filter_map(|(key, from)| self.best_change(key, from))
                .collect::<Vec<_>>();
            improvements.sort_by_key(|(gain, _)| std::cmp::Reverse(*gain));

            let mut changed = false;
            for (_, RuleChange { key, from, .. }) in improvements {
                // The changes before this one can have made it better or worse
                if let Some((_, change)) = self.best_change(key, from) {
                    self.apply(&[change]);
                    changed = true;
                }
            }

            if !changed && !self.replace_rule() {
                break;
            }
            any_changed = true;
        }

        if any_changed {
            self.update_table();
        }
        self.settled = Some(self.arrangement.keys().into());
        any_changed
    }

    /// Every magic key with every character that a rule can start with.
    fn rule_slots(&self) -> impl Iterator<Item = (usize, u8)> + use<> {
        let from = self.rule_chars[0].clone();

        (0..self.rules.len()).flat_map(move |key| {
            let from = from.clone();
            (0..from.len()).map(move |i| (key, from[i]))
        })
    }

    fn non_repeat_rules(&self) -> usize {
        let rules = self.rules.iter().flat_map(|rules| (0u8..).zip(rules));

        rules
            .filter(|(from, to)| to.is_some_and(|to| to != *from))
            .count()
    }

    /// The best thing for a magic key to do after `from`, if that improves the score.
    fn best_change(&mut self, key: usize, from: u8) -> Option<(i64, RuleChange)> {
        let current = self.rules[key][from as usize];
        let uses_slot = current.is_some_and(|to| to != from);
        let slot_available = uses_slot || self.non_repeat_rules() < self.search.max_rules;
        let mut best = None;

        for to in self.outputs(from).map(Some).chain([None]) {
            let change = RuleChange { key, from, to };

            if to == current
                || !self.is_unambiguous(change)
                || (!slot_available && to.is_some_and(|to| to != from))
            {
                continue;
            }

            let gain = self.gain(&[change]);
            if gain > best.map_or(0, |(gain, _)| gain) {
                best = Some((gain, change));
            }
        }

        best
    }

    fn outputs(&self, from: u8) -> impl Iterator<Item = u8> + use<> {
        let outputs = self.outputs[from as usize].clone();
        (0..outputs.len()).map(move |i| outputs[i])
    }

    /// Whether no other magic key already types this.
    fn is_unambiguous(&self, RuleChange { key, from, to }: RuleChange) -> bool {
        to.is_none()
            || self
                .rules
                .iter()
                .enumerate()
                .all(|(k, rules)| k == key || rules[from as usize] != to)
    }

    /// Once all rules are in use, tries to replace one of them by a better one for a different
    /// character. Returns whether that improved the score.
    fn replace_rule(&mut self) -> bool {
        if self.non_repeat_rules() < self.search.max_rules {
            return false;
        }

        let slots = self.rule_slots().collect::<Vec<_>>();
        let (used, unused) = slots.into_iter().partition::<Vec<_>, _>(|&(key, from)| {
            self.rules[key][from as usize].is_some_and(|to| to != from)
        });

        let mut removals = used
            .into_iter()
            .map(|(key, from)| {
                let removal = RuleChange {
                    key,
                    from,
                    to: None,
                };
                (self.gain(&[removal]), removal)
            })
            .collect::<Vec<_>>();
        removals.sort_by_key(|(gain, _)| std::cmp::Reverse(*gain));

        let Some(&(best_removal, _)) = removals.first() else {
            return false;
        };

        let mut additions = Vec::new();
        for (key, from) in unused {
            for to in self.outputs(from).filter(|to| *to != from).map(Some) {
                let addition = RuleChange { key, from, to };
                if self.is_unambiguous(addition) {
                    let gain = self.gain(&[addition]);
                    if gain + best_removal > 0 {
                        additions.push((gain, addition));
                    }
                }
            }
        }
        additions.sort_by_key(|(gain, _)| std::cmp::Reverse(*gain));

        for (gain, addition) in additions {
            for &(loss, removal) in &removals {
                if gain + loss <= 0 {
                    break;
                }
                if self.gain(&[removal, addition]) > 0 {
                    self.apply(&[removal, addition]);
                    return true;
                }
            }
        }

        false
    }

    /// Updates what depends on the key positions for [`Self::gain`].
    fn measure_distances(&mut self) {
        self.table.write_keys(&self.arrangement, &mut self.layout);
        let layout = &self.layout;

        for (&key, finger) in layout.keys.iter().zip(layout.fingers.iter()) {
            self.fingers[key as usize] = *finger as u8;
        }
        // Empty keys
        self.fingers[0] = NO_FINGER as u8;

        self.neighbors.iter_mut().for_each(Vec::clear);
        let mut add = |PosPair(a, b): PosPair, fspeed, stretch, pinky_ring| {
            let (a, b) = (layout.keys[a as usize], layout.keys[b as usize]);
            if a == 0 || b == 0 {
                return;
            }
            for (a, b) in [(a, b), (b, a)] {
                let neighbors = &mut self.neighbors[a as usize];
                let i = neighbors.iter().position(|n| n.key == b);
                let i = i.unwrap_or_else(|| {
                    neighbors.push(Neighbor {
                        key: b,
                        fspeed: 0,
                        stretch: 0,
                        pinky_ring: 0,
                    });
                    neighbors.len() - 1
                });
                neighbors[i].fspeed += fspeed;
                neighbors[i].stretch += stretch;
                neighbors[i].pinky_ring += pinky_ring;
            }
        };

        for &BigramPair { pair, dist } in &layout.fspeed_indices.all {
            add(pair, dist, 0, 0);
        }
        for &BigramPair { pair, dist } in &layout.stretch_indices.all_pairs {
            add(pair, 0, dist, 0);
        }
        for &pair in &layout.pinky_ring_indices.pairs {
            add(pair, 0, 0, self.search.analyzer.weights.pinky_ring_bigrams);
        }

        self.group_frequent_trigrams();
    }

    /// Lists the pairs that these changes affect.
    fn moves(&self, changes: &[RuleChange]) -> Moves {
        let mut moves = Moves::default();

        for &RuleChange { key, from, to } in changes {
            let magic_key = self.magic_key(key);
            if let Some(previous) = self.rules[key][from as usize] {
                moves.push(Move {
                    pair: (from, previous),
                    old_key: magic_key,
                    new_key: previous,
                });
            }
            if let Some(to) = to {
                moves.push(Move {
                    pair: (from, to),
                    old_key: to,
                    new_key: magic_key,
                });
            }
        }

        moves
    }

    #[inline]
    fn magic_key(&self, index: usize) -> u8 {
        (self.search.index.len() + index) as u8
    }

    /// How much the score would improve. [`Self::measure_distances`] must have been called since
    /// the last swap.
    ///
    /// Every pair of characters in `changes` moves from one key to another. An n-gram of keys is
    /// affected if it has one of those keys in it, and how much its count changes only depends on
    /// how often the pair occurs next to the characters that the other keys stand for there.
    fn gain(&mut self, changes: &[RuleChange]) -> i64 {
        let moves = self.moves(changes);
        let shares_new_key = moves
            .iter()
            .enumerate()
            .any(|(i, a)| moves[..i].iter().any(|b| a.new_key == b.new_key));

        let trigram_gain = match shares_new_key {
            false => self.trigram_gain(&moves),
            true => None,
        };

        match trigram_gain {
            Some(gain) => gain + self.pair_gain(&moves),
            None => self.gain_from_counts(changes),
        }
    }

    /// The gain from finger speed, stretches and pinky-ring bigrams.
    fn pair_gain(&self, moves: &[Move]) -> i64 {
        let index = &self.search.index;
        let weights = &self.search.analyzer.config_weights;
        let size = index.size();
        let pair_amount = size * size;
        let mut gain = 0;

        let mut affected = [0; 8];
        let mut amount = 0;
        for key in moves.iter().flat_map(|m| [m.old_key, m.new_key]) {
            if !affected[..amount].contains(&key) {
                affected[amount] = key;
                amount += 1;
            }
        }

        let len = self.data.len();
        for (i, &key) in affected[..amount].iter().enumerate() {
            let number = index.number(key);

            for neighbor in &self.neighbors[key as usize] {
                let other = neighbor.key;
                if affected[..i].contains(&other) {
                    continue;
                }
                let other_number = index.number(other);

                // How often `other` comes after `key`, and then the other way around
                let mut counts = self.key_pairs[number * size + other_number];
                let old_bigrams = counts[0] as i64 + counts[4] as i64;
                let mut add = |sign: i32, change: &BothWays| {
                    // Only the final counts are sure to fit
                    for (count, change) in counts.iter_mut().zip(change) {
                        *count = count.wrapping_add(sign * change);
                    }
                };

                let other_moves = affected[..amount].contains(&other);
                for m in moves {
                    let with_key = &self.pairs_with_key[index.pair_number(m.pair) * size..][..size];
                    let sign = m.sign(key) as i32;
                    if sign != 0 {
                        add(sign, &with_key[other_number]);
                    }
                    let sign = m.sign(other) as i32;
                    if other_moves && sign != 0 {
                        let [a, b, c, d, e, f, g, h] = with_key[number];
                        add(sign, &[e, f, g, h, a, b, c, d]);
                    }
                }

                if other_moves {
                    // Both keys can be from pairs that move
                    for a in moves {
                        for b in moves {
                            let after = (a.sign(key) * b.sign(other)) as i32;
                            let before = (a.sign(other) * b.sign(key)) as i32;
                            if after != 0 || before != 0 {
                                let i = index.pair_number(b.pair) * pair_amount
                                    + index.pair_number(a.pair);
                                let [c0, c1, c2, c3, ..] = index.pairs_together[i];
                                add(after, &[c0, c1, c2, c3, 0, 0, 0, 0]);
                                add(before, &[0, 0, 0, 0, c0, c1, c2, c3]);
                            }
                        }
                    }
                }

                let new_bigrams = counts[0] as i64 + counts[4] as i64;
                gain += (new_bigrams - old_bigrams) * neighbor.pinky_ring;

                let weigh = |weight| self.pair_weights.weigh_both(&counts, weight);
                let i = key as usize * len + other as usize;

                if neighbor.fspeed != 0 {
                    let old = self.data.same_finger_weighted_bigrams[i];
                    gain += (weigh(weights.sfbs) - old) * neighbor.fspeed;
                }
                if neighbor.stretch != 0 {
                    let old = self.data.stretch_weighted_bigrams[i];
                    gain += (weigh(weights.stretches) - old) * neighbor.stretch;
                }
            }
        }

        gain
    }

    /// The gain from trigrams. A trigram can also start or stop being one of the
    /// `trigram_precision` most frequent ones, which decides whether others are in there.
    ///
    /// A key is in one of the three places of a trigram, so the count of a trigram can increase by
    /// at most the three pairs that end there. [`Frequent::bound`] is a quarter of what is needed to
    /// be selected, so trigrams that occur less often than that only matter if one of the pairs
    /// occurs that often in a certain context as well.
    ///
    /// Returns `None` when too many trigrams change to be certain about that.
    fn trigram_gain(&mut self, moves: &[Move]) -> Option<i64> {
        let mut scratch = std::mem::take(&mut self.gain_scratch);
        scratch.changed.clear();
        scratch.selected.clear();
        scratch.not_selected.clear();

        let gain = self.trigram_gain_with(moves, &mut scratch);
        self.gain_scratch = scratch;
        gain
    }

    fn trigram_gain_with(&self, moves: &[Move], scratch: &mut GainScratch) -> Option<i64> {
        let len = self.data.len();
        let index = &self.search.index;
        let bound = self.frequent.bound;
        let sorted = &self.frequent.sorted;
        let precision = self.search.analyzer.trigram_precision;
        let selected = precision.min(sorted.len());
        let last_selected = selected.checked_sub(1).map(|i| sorted[i]);
        let is_selected = |t| last_selected.is_some_and(|last| t == last || is_before(t, last));

        let GainScratch {
            changed,
            selected: now_selected,
            not_selected,
        } = scratch;
        // Trigrams that are less frequent than this don't matter when they only become less frequent
        let needed = sorted
            .get(precision.saturating_add(spare_trigrams(precision)))
            .map_or(1, |(_, count)| *count as u32);
        let mut gain = 0;
        let mut no_longer_selected = 0;
        let mut changed_needed = 0;

        let mut visit = |old: &KeyTrigram, change: i64| {
            if change == 0 {
                return;
            }

            let i = trigram_index(old.keys, len) as u32;
            let score = old.score as i64;
            let new = (i, old.count as i64 + change);
            changed.push(i);
            changed_needed += (old.count >= needed) as usize;

            if old.is_selected {
                gain -= score * old.count as i64;
                no_longer_selected += 1;
            }
            if new.1 != 0 {
                if is_selected(new) {
                    gain += score * new.1;
                    now_selected.push(new);
                } else {
                    not_selected.push(new);
                }
            }
        };

        // Frequent trigrams. For the second and third place, the first of the pair has to be typed
        // by the key before it, which is either that character or a magic key.
        let is_moved = |key: u8| moves.iter().any(|m| m.old_key == key || m.new_key == key);
        let is_new = |key: u8| moves.iter().any(|m| m.new_key == key);
        let magic_keys = (0..self.rules.len()).map(|i| self.magic_key(i));
        let is_before_moved =
            |key: u8| key as usize >= index.len() || moves.iter().any(|m| m.pair.0 == key);

        for_each_moved(moves, |key| {
            let key_is_new = is_new(key);

            for t in self.frequent.by_first.get(key as usize..key as usize + 1) {
                let others_move = is_moved(t.keys[1]) || is_moved(t.keys[2]);
                if t.count < needed && !key_is_new && !others_move {
                    continue;
                }
                let change = match others_move {
                    false => self.first_count_change(t.keys, moves),
                    true => self.count_change(t.keys, moves),
                };
                visit(t, change);
            }
        });

        let mut previous_keys = [0; 12];
        let mut previous_amount = 0;
        for key in moves.iter().map(|m| m.pair.0).chain(magic_keys.clone()) {
            if !previous_keys[..previous_amount].contains(&key) {
                previous_keys[previous_amount] = key;
                previous_amount += 1;
            }
        }
        for &previous in &previous_keys[..previous_amount] {
            for_each_moved(moves, |key| {
                let pair = previous as usize * len + key as usize;

                for t in self.frequent.by_end.get(pair..pair + 1) {
                    if !is_moved(t.keys[0]) {
                        visit(t, self.count_change(t.keys, moves));
                    }
                }
                if !is_moved(previous) {
                    for t in self.frequent.by_start.get(pair..pair + 1) {
                        if !(is_moved(t.keys[2]) && is_before_moved(key)) {
                            visit(t, self.count_change(t.keys, moves));
                        }
                    }
                }
            });
        }

        // Trigrams that aren't frequent now, but could be with one of the pairs added
        let mut added = Vec::new();
        let mut add = |keys: [u8; 3]| {
            let i = trigram_index(keys, len);
            let count = self.data.trigrams[i];
            if count < bound && !added.contains(&i) {
                added.push(i);
                let t = KeyTrigram {
                    keys,
                    // A lower bound of 1 means that all trigrams are frequent
                    is_selected: false,
                    count: count as u32,
                    score: self.trigram_score(keys) as i32,
                };
                visit(&t, self.count_change(keys, moves));
            }
        };
        let new_key = |pair: Pair| {
            let moved = moves.iter().find(|m| m.pair == pair);
            moved.map_or_else(|| self.keys.get(pair.0, pair.1), |m| m.new_key)
        };
        for m in moves {
            let (p, o) = m.pair;

            for &([_, _, b, c], count) in index.skipgrams[0][0].get(m.pair) {
                if count < bound {
                    break;
                }
                if b != 0 {
                    add([m.new_key, new_key((o, b)), new_key((b, c))]);
                }
            }
            for &([_, _, c], count) in index.trigrams[0].get(m.pair) {
                if count < bound {
                    break;
                }
                for first in magic_keys.clone().chain([p]) {
                    add([first, m.new_key, new_key((o, c))]);
                }
            }
            for &([a, ..], count) in index.trigrams[1].get(m.pair) {
                if count < bound {
                    break;
                }
                for first in magic_keys.clone().chain([a]) {
                    add([first, new_key((a, p)), m.new_key]);
                }
            }
            // These can come from several pairs that are all below the bound
            for first in magic_keys.clone() {
                for second in magic_keys.clone().chain([p]) {
                    add([first, second, m.new_key]);
                }
            }
        }

        if needed > 1 && changed_needed > spare_trigrams(precision) {
            return None;
        }

        // What is selected now is everything that is at least as frequent as the last one that was
        // selected before. Add or remove the ones around that until the amount is right.
        let mut amount = selected - no_longer_selected + now_selected.len();
        let is_unchanged = |t: &&TrigramCount| !changed.contains(&t.0);
        let score_of = |t: TrigramCount| self.trigram_score(trigram(t.0 as usize, len)) * t.1;

        if amount < precision {
            let mut unselected = sorted[selected..].iter().filter(is_unchanged).peekable();

            while amount < precision {
                let best = not_selected
                    .iter()
                    .copied()
                    .enumerate()
                    .reduce(|a, b| if is_before(b.1, a.1) { b } else { a });
                let next = match (best, unselected.peek()) {
                    (Some((i, new)), Some(old)) if is_before(new, **old) => {
                        not_selected.swap_remove(i)
                    }
                    (_, Some(old)) => {
                        let old = **old;
                        unselected.next();
                        old
                    }
                    (Some((i, _)), None) => not_selected.swap_remove(i),
                    (None, None) => break,
                };
                gain += score_of(next);
                amount += 1;
            }
        } else {
            let mut unchanged = sorted[..selected]
                .iter()
                .rev()
                .filter(is_unchanged)
                .peekable();

            while amount > precision {
                let worst = now_selected
                    .iter()
                    .copied()
                    .enumerate()
                    .reduce(|a, b| if is_before(a.1, b.1) { b } else { a });
                let last = match (worst, unchanged.peek()) {
                    (Some((i, new)), Some(old)) if is_before(**old, new) => {
                        now_selected.swap_remove(i)
                    }
                    (_, Some(old)) => {
                        let old = **old;
                        unchanged.next();
                        old
                    }
                    (Some((i, _)), None) => now_selected.swap_remove(i),
                    (None, None) => break,
                };
                gain -= score_of(last);
                amount -= 1;
            }
        }

        Some(gain)
    }

    #[inline]
    fn trigram_score(&self, keys: [u8; 3]) -> i64 {
        let [a, b, c] = keys;
        let finger = |key: u8| self.fingers[key as usize] as usize;
        let fingers = NO_FINGER + 1;
        self.search.trigram_scores[(finger(a) * fingers + finger(b)) * fingers + finger(c)]
    }

    /// The character that `key` types after `previous`, if it's used there at all.
    #[inline]
    fn output(&self, previous: u8, key: u8) -> Option<u8> {
        match (key as usize).checked_sub(self.search.index.len()) {
            Some(magic) => self.rules[magic][previous as usize],
            None => (self.keys.get(previous, key) == key).then_some(key),
        }
    }

    /// How often `[u, v, w]` occurs with `u` being typed with `key`.
    fn count_after_key(&self, key: u8, u: u8, v: u8, w: u8) -> i64 {
        let index = &self.search.index;
        let rules = self.rules_to[u as usize].iter();

        if key == u {
            let with_magic = rules.map(|&(p, _)| index.window((p, u), v, w)).sum::<i64>();
            index.trigram([u, v, w]) - with_magic
        } else {
            rules
                .filter(|(_, magic)| *magic == key)
                .map(|&(p, _)| index.window((p, u), v, w))
                .sum()
        }
    }

    /// [`Self::count_change`] for when only the first key is one that moves.
    #[inline]
    fn first_count_change(&self, [x, y, z]: [u8; 3], moves: &[Move]) -> i64 {
        let mut change = 0;

        for m in moves {
            let sign = m.sign(x);
            if sign != 0
                && let Some(b) = self.output(m.pair.1, y)
                && let Some(c) = self.output(b, z)
            {
                change += sign * self.search.index.window(m.pair, b, c);
            }
        }

        change
    }

    /// How the count of a trigram of keys changes.
    ///
    /// Adds up what each move does in each of the three places as if nothing else moves, and then
    /// corrects that for when multiple places of the same trigram move.
    fn count_change(&self, [x, y, z]: [u8; 3], moves: &[Move]) -> i64 {
        let index = &self.search.index;
        let mut change = 0;
        let mut moved_places = 0;

        for m in moves {
            let (p, o) = m.pair;
            let [sign_x, sign_y, sign_z] = [x, y, z].map(|key| m.sign(key));

            if sign_x != 0 {
                moved_places |= 1;
                if let Some(b) = self.output(o, y)
                    && let Some(c) = self.output(b, z)
                {
                    change += sign_x * index.window(m.pair, b, c);
                }
            }
            if sign_y != 0 {
                moved_places |= 2;
                if let Some(c) = self.output(o, z) {
                    change += sign_y * self.count_after_key(x, p, o, c);
                }
            }
            if sign_z != 0 {
                moved_places |= 4;
                change += sign_z * self.count_before_pair(x, y, m.pair);
            }
        }

        if (moved_places as u32).is_power_of_two() || moved_places == 0 {
            return change;
        }

        for a in moves {
            for b in moves {
                let is_chain = a.pair.1 == b.pair.0;
                let first_and_second = a.sign(x) * b.sign(y);
                let second_and_third = a.sign(y) * b.sign(z);
                let first_and_third = a.sign(x) * b.sign(z);

                if is_chain && first_and_second != 0 {
                    if let Some(c) = self.output(b.pair.1, z) {
                        change += first_and_second * index.window(a.pair, b.pair.1, c);
                    }
                    for c in moves {
                        let all = first_and_second * c.sign(z);
                        if all != 0 && b.pair.1 == c.pair.0 {
                            change += all * index.window(a.pair, b.pair.1, c.pair.1);
                        }
                    }
                }
                if is_chain && second_and_third != 0 {
                    let count = self.count_after_key(x, a.pair.0, a.pair.1, b.pair.1);
                    change += second_and_third * count;
                }
                if first_and_third != 0 && self.keys.get(a.pair.1, b.pair.0) == y {
                    change += first_and_third * index.window(a.pair, b.pair.0, b.pair.1);
                }
            }
        }

        change
    }

    /// How often `pair` occurs after typing the first character of it with `y`, and the one before
    /// that with `x`.
    fn count_before_pair(&self, x: u8, y: u8, (p, o): Pair) -> i64 {
        let index = &self.search.index;
        let first_magic = index.len();
        let types_p = |a: u8| self.output(a, y) == Some(p);

        if (x as usize) < first_magic {
            return match types_p(x) {
                true => self.count_after_key(x, x, p, o),
                false => 0,
            };
        }

        let rules = (0u8..).zip(&self.rules[x as usize - first_magic]);
        rules
            .filter_map(|(previous, a)| Some((previous, (*a)?)))
            .filter(|(_, a)| types_p(*a))
            .map(|pair| index.window(pair, p, o))
            .sum()
    }

    /// Changes rules, and updates the counts.
    fn apply(&mut self, changes: &[RuleChange]) {
        let index = &self.search.index;
        let size = index.size();
        for m in self.moves(changes).iter() {
            let together = &index.pairs_together[index.pair_number(m.pair) * size * size..];
            let (old, new) = (index.number(m.old_key), index.number(m.new_key));

            for (with_key, counts) in self.pairs_with_key.chunks_exact_mut(size).zip(together) {
                for (i, count) in counts.iter().enumerate() {
                    with_key[old][i] -= count;
                    with_key[new][i] += count;
                }
            }
        }

        for &change in changes {
            self.change_counts(change);
        }

        let len = self.data.len();
        for &(c, count) in &self.changes.chars {
            self.data.chars[c as usize] += count;
        }
        for &i in &self.changes.changed_pairs {
            let change = self.changes.pairs[i as usize];
            let (a, b) = (i as usize / len, i as usize % len);
            if index.has_number(a as u8) && index.has_number(b as u8) {
                let (a, b) = (index.number(a as u8), index.number(b as u8));
                for (d, change) in change.into_iter().enumerate() {
                    self.key_pairs[a * size + b][d] += change as i32;
                    self.key_pairs[b * size + a][4 + d] += change as i32;
                }
            }
            self.data.change_pair_counts(
                i as usize,
                change,
                &self.search.analyzer.config_weights,
                &self.pair_weights,
            );
        }
        for &i in &self.changes.changed_trigrams {
            self.data.trigrams[i as usize] += self.changes.trigrams[i as usize];
        }

        self.update_frequent_trigrams();
        self.changes.clear();
    }

    /// Updates the trigrams that are frequent after [`Self::changes`].
    fn update_frequent_trigrams(&mut self) {
        let Changes {
            trigrams: changes,
            changed_trigrams,
            ..
        } = &self.changes;
        let bound = self.frequent.bound;

        let mut changed = changed_trigrams
            .iter()
            .map(|&i| (i, self.data.trigrams[i as usize]))
            .filter(|&(i, count)| changes[i as usize] != 0 && count >= bound)
            .collect::<Vec<_>>();
        changed.sort_unstable_by_key(|&(i, count)| (std::cmp::Reverse(count), i));

        let mut changed = changed.into_iter().peekable();
        let mut sorted = Vec::with_capacity(self.frequent.sorted.len() + changed.len());
        for &unchanged in &self.frequent.sorted {
            if changes[unchanged.0 as usize] == 0 {
                while let Some(t) = changed.next_if(|t| is_before(*t, unchanged)) {
                    sorted.push(t);
                }
                sorted.push(unchanged);
            }
        }
        sorted.extend(changed);
        self.frequent.sorted = sorted;

        if self.lowest_needed_count() < bound {
            self.find_frequent_trigrams();
        } else {
            self.group_frequent_trigrams();
        }
    }

    /// Trigrams with a lower count than this can't become selected by changing rules, unless one of
    /// the changed pairs is more frequent than this itself.
    fn lowest_needed_count(&self) -> i64 {
        let precision = self.search.analyzer.trigram_precision;
        let last = precision.saturating_add(spare_trigrams(precision));

        self.frequent
            .sorted
            .get(last)
            .map_or(1, |(_, count)| (count / 4).max(1))
    }

    fn find_frequent_trigrams(&mut self) {
        let all = (0..).zip(&self.data.trigrams).map(|(i, count)| (i, *count));
        let order = |&(i, count): &TrigramCount| (std::cmp::Reverse(count), i);

        self.frequent.sorted.clear();
        self.frequent.sorted.extend(all.filter(|t| t.1 != 0));
        self.frequent.sorted.sort_unstable_by_key(order);
        // Some room for the counts to change before this has to be done again
        self.frequent.bound = (self.lowest_needed_count() * 7 / 8).max(1);

        let bound = self.frequent.bound;
        let amount = self.frequent.sorted.partition_point(|t| t.1 >= bound);
        self.frequent.sorted.truncate(amount);
        self.group_frequent_trigrams();
    }

    /// Updates how frequent trigrams can be looked up after they or the key positions have changed.
    fn group_frequent_trigrams(&mut self) {
        let len = self.data.len();
        let precision = self.search.analyzer.trigram_precision;

        let mut trigrams = std::mem::take(&mut self.frequent.with_keys);
        trigrams.clear();
        let sorted = self.frequent.sorted.iter().enumerate();
        trigrams.extend(sorted.map(|(rank, &(i, count))| {
            let keys = trigram(i as usize, len);
            KeyTrigram {
                keys,
                is_selected: rank < precision,
                count: count as u32,
                score: self.trigram_score(keys) as i32,
            }
        }));

        let frequent = &mut self.frequent;
        frequent
            .by_first
            .update(&trigrams, len, |[a, ..]| a as usize);
        frequent.by_start.update(&trigrams, len * len, |[a, b, _]| {
            a as usize * len + b as usize
        });
        frequent.by_end.update(&trigrams, len * len, |[_, b, c]| {
            b as usize * len + c as usize
        });
        frequent.with_keys = trigrams;
    }

    /// Makes swaps use the current counts.
    fn update_table(&mut self) {
        let len = self.data.len();
        let selected = self.frequent.sorted.iter();
        let trigrams = selected
            .take(self.search.analyzer.trigram_precision)
            .map(|&(i, count)| (trigram(i as usize, len), count));

        self.table
            .update_counts(&self.data, trigrams, &mut self.arrangement);
    }

    fn set_rule(&mut self, RuleChange { key, from, to }: RuleChange) {
        let previous = std::mem::replace(&mut self.rules[key][from as usize], to);
        let magic_key = self.magic_key(key);

        if let Some(previous) = previous {
            self.keys.set((from, previous), previous);
            self.rules_to[previous as usize].retain(|rule| *rule != (from, magic_key));
        }
        if let Some(to) = to {
            self.keys.set((from, to), magic_key);
            self.rules_to[to as usize].push((from, magic_key));
        }
    }

    /// Changes a rule and adds the effect on the counts to [`Self::changes`].
    fn change_counts(&mut self, change: RuleChange) {
        let previous = self.rules[change.key][change.from as usize];
        let pairs = [previous, change.to]
            .into_iter()
            .flatten()
            .map(|to| (change.from, to));

        for (i, pair) in pairs.enumerate() {
            // When one rule replaces another, first remove the old one
            let to = change.to.filter(|_| i == 1 || previous.is_none());
            let before = self.keys.get(pair.0, pair.1);
            self.set_rule(RuleChange { to, ..change });
            self.move_pair(pair, before);
        }
    }

    /// Adds the effect of `pair` being typed with a different key than `before`.
    fn move_pair(&mut self, pair: Pair, before: u8) {
        let index = &self.search.index;
        let changes = &mut self.changes;
        let keys = &self.keys;
        let len = keys.len();

        let now = |p: u8, c: u8| keys.get(p, c);
        let previously = |p: u8, c: u8| match (p, c) == pair {
            true => before,
            false => keys.get(p, c),
        };
        let pair_index = |a: u8, b: u8| a as usize * len + b as usize;

        let count = index.context_counts.pair(pair);
        changes.chars.push((before, -count));
        changes.chars.push((now(pair.0, pair.1), count));

        let [first, second] = &index.bigrams;
        let second = second.get(pair).iter();
        let bigrams = first
            .get(pair)
            .iter()
            .chain(second.filter(|([p, a, _], _)| (*p, *a) != pair));
        for &([p, a, b], count) in bigrams {
            changes.add_pair(pair_index(previously(p, a), previously(a, b)), 0, -count);
            changes.add_pair(pair_index(now(p, a), now(a, b)), 0, count);
        }

        for (distance, [first, second]) in (1..).zip(&index.skipgrams) {
            let second = second.get(pair).iter();
            let ngrams = first
                .get(pair)
                .iter()
                .chain(second.filter(|([p, a, ..], _)| (*p, *a) != pair));

            for &([p, a, q, c], count) in ngrams {
                let (old1, old2) = (previously(p, a), previously(q, c));
                let (new1, new2) = (now(p, a), now(q, c));
                changes.add_pair(pair_index(old1, old2), distance, -count);
                changes.add_pair(pair_index(new1, new2), distance, count);

                if distance == 1 && q != 0 {
                    let old = pair_index(old1, previously(a, q)) * len + old2 as usize;
                    let new = pair_index(new1, now(a, q)) * len + new2 as usize;
                    changes.add_trigram(old, -count);
                    changes.add_trigram(new, count);
                }
            }
        }

        let middles = index.trigram_middles.get(pair).iter();
        for &([p, a, b, c], count) in
            middles.filter(|([p, a, b, c], _)| (*p, *a) != pair && (*b, *c) != pair)
        {
            let (k1, k3) = (now(p, a), now(b, c) as usize);
            changes.add_trigram(pair_index(k1, before) * len + k3, -count);
            changes.add_trigram(pair_index(k1, now(a, b)) * len + k3, count);
        }
    }

    /// The same as [`Self::gain`], by applying the changes to the counts and scoring what's
    /// different. Much slower, but supports any combination of changes.
    fn gain_from_counts(&mut self, changes: &[RuleChange]) -> i64 {
        let previous = changes
            .iter()
            .map(|&change| {
                let previous = self.rules[change.key][change.from as usize];
                self.change_counts(change);
                RuleChange {
                    to: previous,
                    ..change
                }
            })
            .collect::<Vec<_>>();

        let weights = &self.search.analyzer.config_weights;
        let len = self.data.len();
        let mut gain = 0;

        for &i in &self.changes.changed_pairs {
            let i = i as usize;
            let (key, other) = (i / len, (i % len) as u8);
            let neighbors = self.neighbors[key].iter();
            for neighbor in neighbors.filter(|neighbor| neighbor.key == other) {
                let change = self.changes.pairs[i];
                let old = self.data.pair_counts(i);
                let new = std::array::from_fn(|d| old[d] + change[d]);
                let weighed = |weight| {
                    self.pair_weights.weigh(new, weight) - self.pair_weights.weigh(old, weight)
                };

                gain += weighed(weights.sfbs) * neighbor.fspeed;
                gain += weighed(weights.stretches) * neighbor.stretch;
                gain += change[0] * neighbor.pinky_ring;
            }
        }

        let precision = self.search.analyzer.trigram_precision;
        let score = |changes: Option<&[i64]>| {
            let mut trigrams = (0..)
                .zip(&self.data.trigrams)
                .map(|(i, count)| (i, count + changes.map_or(0, |c| c[i as usize])))
                .filter(|(_, count)| *count != 0)
                .collect::<Vec<TrigramCount>>();
            trigrams.sort_unstable_by_key(|&(i, count)| (std::cmp::Reverse(count), i));
            trigrams
                .iter()
                .take(precision)
                .map(|&(i, count)| self.trigram_score(trigram(i as usize, len)) * count)
                .sum::<i64>()
        };
        gain += score(Some(&self.changes.trigrams)) - score(None);

        for change in previous.into_iter().rev() {
            self.set_rule(change);
        }
        self.changes.clear();

        gain
    }
}

/// How many trigrams after the selected ones to keep track of, for when selected ones become less
/// frequent.
fn spare_trigrams(trigram_precision: usize) -> usize {
    trigram_precision / 3 + 64
}

/// Calls the function once for every key that a pair moves from or to.
fn for_each_moved(moves: &[Move], mut f: impl FnMut(u8)) {
    for (i, m) in moves.iter().enumerate() {
        for key in [m.old_key, m.new_key] {
            let is_done = |other: &Move| other.old_key == key || other.new_key == key;
            if !moves[..i].iter().any(is_done) {
                f(key);
            }
        }
    }
}

fn trigram_index([a, b, c]: [u8; 3], len: usize) -> usize {
    (a as usize * len + b as usize) * len + c as usize
}

#[inline]
fn trigram(index: usize, len: usize) -> [u8; 3] {
    [index / (len * len), index / len % len, index % len].map(|u| u as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::test_util;

    fn search(max_rules: usize) -> MagicSearch {
        MagicSearch::new(test_util::magic_analyzer(), &test_util::opal(), max_rules).unwrap()
    }

    fn assert_matches_fresh_analysis(state: &mut State) {
        state.update_layout();
        let analyzer = &state.search.analyzer;
        let fresh = analyzer.with_magic(&state.layout.magic).unwrap();
        let len = fresh.data.len();

        assert_eq!(
            state.score(),
            fresh.initialize_cache(&state.layout).total_score()
        );

        let frequent = state.frequent.sorted.iter();
        let mut expected = fresh.data.gen_trigrams.iter();
        for &(i, count) in frequent {
            assert_eq!(expected.next(), Some(&(trigram(i as usize, len), count)));
        }
        assert!(expected.all(|(_, count)| *count < state.frequent.bound));

        let mut data = fresh.data;
        data.gen_trigrams = Vec::new();
        assert!(state.data == data);
    }

    fn random_change(state: &State, rng: &mut WyRand) -> RuleChange {
        loop {
            let [from, to] = &state.rule_chars;
            let change = RuleChange {
                key: rng.generate_range(0..state.rules.len()),
                from: from[rng.generate_range(0..from.len())],
                to: match rng.generate_range(0..4u32) {
                    0 => None,
                    _ => Some(to[rng.generate_range(0..to.len())]),
                },
            };
            if state.is_unambiguous(change)
                && state.rules[change.key][change.from as usize] != change.to
            {
                return change;
            }
        }
    }

    fn check_random_changes(mut search: MagicSearch, layout: &crate::layout::Layout) {
        for trigram_precision in [1000, 20, 0, usize::MAX] {
            search.analyzer.trigram_precision = trigram_precision;
            let layout = search.analyzer.fast_layout(layout, &[]);
            let swaps = layout.possible_swaps.clone();
            let mut state = State::new(&search, layout);
            let mut rng = WyRand::new_seed(trigram_precision as u64);

            for i in 0..60 {
                let changes = match i % 3 {
                    0 => vec![
                        random_change(&state, &mut rng),
                        random_change(&state, &mut rng),
                    ],
                    _ => vec![random_change(&state, &mut rng)],
                };
                if let [a, b] = changes[..]
                    && (a.from == b.from)
                {
                    continue;
                }

                state.measure_distances();
                let before = state.score();
                let gain = state.gain(&changes);
                assert_eq!(state.gain_from_counts(&changes), gain);

                state.apply(&changes);
                state.update_table();
                assert_eq!(state.score() - before, gain);

                if i % 10 == 0 {
                    assert_matches_fresh_analysis(&mut state);
                }
                state.perturb(&swaps, 3, &mut rng);
            }
            assert_matches_fresh_analysis(&mut state);
        }
    }

    /// Compares every single change, and every replacement of a rule, with the slow version.
    #[test]
    fn all_gains_are_exact() {
        for trigram_precision in [1000, 100] {
            let mut search = search(6);
            search.analyzer.trigram_precision = trigram_precision;
            let layout = search.analyzer.fast_layout(&test_util::opal(), &[]);
            let swaps = layout.possible_swaps.clone();
            let mut state = State::new(&search, layout);
            state.climb(&swaps);
            state.measure_distances();
            assert_eq!(state.non_repeat_rules(), 6);

            let slots = state.rule_slots().collect::<Vec<_>>();
            let removals = slots
                .iter()
                .filter(|(key, from)| state.rules[*key][*from as usize].is_some())
                .map(|&(key, from)| RuleChange {
                    key,
                    from,
                    to: None,
                })
                .collect::<Vec<_>>();
            let step = if cfg!(debug_assertions) { 37 } else { 1 };
            let mut fast = 0;
            let mut total = 0;
            let mut check = |changes: &[RuleChange]| {
                total += 1;
                let moves = state.moves(changes);
                fast += state.trigram_gain(&moves).is_some() as usize;
                assert_eq!(state.gain(changes), state.gain_from_counts(changes));
            };

            for (i, &(key, from)) in slots.iter().enumerate() {
                for (j, to) in search_outputs(&search).into_iter().enumerate() {
                    let change = RuleChange { key, from, to };
                    if (i * 31 + j) % step == 0 {
                        check(&[change]);
                        let removal = removals[(i + j) % removals.len()];
                        if removal.from != from {
                            check(&[removal, change]);
                        }
                    }
                }
            }
            assert!(fast * 100 > total * 98, "{fast} of {total}");
        }
    }

    fn search_outputs(search: &MagicSearch) -> Vec<Option<u8>> {
        let chars = search.index.layout_chars.iter();
        chars
            .filter(|c| (**c as usize) < search.index.len())
            .map(|c| Some(*c))
            .chain([None])
            .collect()
    }

    #[test]
    fn rule_changes_are_exact() {
        check_random_changes(search(10), &test_util::opal());
    }

    #[test]
    fn rule_changes_are_exact_with_two_magic_keys() {
        let mut layout = serde_json::to_value(test_util::opal()).unwrap();
        layout["layers"]["main"][2] = "q v c m x  l h &two z j".into();
        let layout = serde_json::from_value::<crate::layout::Layout>(layout).unwrap();
        assert_eq!(layout.magic.len(), 2);

        let analyzer = test_util::magic_analyzer();
        let search = MagicSearch::new(analyzer, &layout, 10).unwrap();
        check_random_changes(search, &layout);
    }

    #[test]
    fn restoring_undoes_every_change() {
        let mut layout = serde_json::to_value(test_util::opal()).unwrap();
        layout["layers"]["main"][2] = "q v c m x  l h &two z j".into();
        let layout = serde_json::from_value::<crate::layout::Layout>(layout).unwrap();
        let analyzer = test_util::magic_analyzer();
        let search = MagicSearch::new(analyzer, &layout, 10).unwrap();
        let layout = search.analyzer.fast_layout(&layout, &[]);
        let swaps = layout.possible_swaps.clone();
        let mut state = State::new(&search, layout);
        let mut rng = WyRand::new_seed(1);

        for _ in 0..20 {
            for _ in 0..5 {
                let change = random_change(&state, &mut rng);
                state.apply(&[change]);
            }
            state.update_table();
            let saved = state.save();
            let score = state.score();

            // Rules that move from one magic key to the other, in both directions
            for from in state.rule_chars[0].clone().iter().copied() {
                let [a, b] = [0, 1].map(|key| state.rules[key][from as usize]);
                for (key, to) in [(0, None), (1, None), (0, b), (1, a)] {
                    state.apply(&[RuleChange { key, from, to }]);
                }
            }
            state.perturb(&swaps, 3, &mut rng);
            state.restore(&saved);

            assert_eq!(state.score(), score);
            assert_matches_fresh_analysis(&mut state);
        }
    }

    #[test]
    fn ends_where_no_single_change_improves_the_score() {
        for (swaps_per_update, min_rule_usage) in [(0, 0.0), (0, 0.001), (1, 0.001), (4, 0.0)] {
            let search = MagicSearch {
                swaps_per_update,
                min_rule_usage,
                rounds: 1,
                ..search(4)
            };
            let opal = search.analyzer().fast_layout(&test_util::opal(), &[]);
            let generated = search.generate_seeded(&opal, &[], 1);
            assert_eq!(generated, search.generate_seeded(&opal, &[], 1));
            test_util::assert_valid(&opal, &generated);

            let analyzer = search.analyzer.with_magic(&generated.magic).unwrap();
            let cache = analyzer.initialize_cache(&generated);
            let score = cache.total_score();
            let swaps = generated.possible_swaps.clone();
            let (swap, _) =
                analyzer.best_swap_cached(&mut generated.clone(), &cache, &swaps, Some(score));
            assert_eq!(swap, None);

            let mut state = State::new(&search, generated.clone());
            state.try_all_rules();
            let mapping = analyzer.mapping.clone();
            for (&from, &to) in &generated.magic[0].rules {
                let [from, to] = [from, to].map(|c| mapping.get_u(c));
                state.apply(&[RuleChange {
                    key: 0,
                    from,
                    to: Some(to),
                }]);
            }
            state.update_table();
            assert_eq!(state.score(), score);
            assert_eq!(state.non_repeat_rules(), 4);

            state.measure_distances();
            for (key, from) in state.rule_slots() {
                assert_eq!(state.best_change(key, from), None);
            }
            assert!(!state.replace_rule());
        }
    }

    #[test]
    fn respects_the_rule_limit_and_pins() {
        for max_rules in [0, 1] {
            let search = MagicSearch {
                rounds: 0,
                ..search(max_rules)
            };
            let opal = search.analyzer().fast_layout(&test_util::opal(), &[]);
            let generated = search.generate_seeded(&opal, &[2, 10], 3);

            assert_eq!(generated.magic[0].label, "mgc");
            assert_eq!(generated.magic[0].non_repeat_rules(), max_rules);
            assert_eq!(generated.keys[2], opal.keys[2]);
            assert_eq!(generated.keys[10], opal.keys[10]);
        }
    }
}
