//! Iterated local search over key positions and magic rules at the same time.
//!
//! Good rules depend on where the keys are and the other way around. Positions are improved one
//! swap at a time, and after a number of swaps the rules are updated to fit the new positions.
//!
//! Changing a rule changes the n-gram counts, so every search has its own copy of those. Only the
//! parts of the corpus that contain the rule's two characters are looked at, see [`RuleIndex`].

use std::sync::Arc;

use nanorand::{Rng, WyRand};

use crate::{
    Result, SPACE_CHAR,
    analyzer_data::{trigram_order, weigh},
    fast_layout::{BigramPair, FastLayout},
    generate::{
        LayoutCache, Oxeylyzer,
        engine::{Engine, filtered_swaps},
        ils::{TUNED_PERTURB_SWAPS, TUNED_ROUNDS},
    },
    layout::PosPair,
    magic::{ContextCounts, KeyTable, MAGIC_CHARS, MagicKey, can_be_in_rule},
    trigram_patterns::TrigramPattern,
};

/// The default for [`MagicSearch::max_rules`].
pub const DEFAULT_MAX_RULES: usize = 10;
/// The default for [`MagicSearch::swaps_per_update`].
pub const DEFAULT_SWAPS_PER_UPDATE: usize = 0;

/// Two characters in a row. A rule `a -> b` is about the pair `(a, b)`.
type Pair = (u8, u8);

/// Searches for key positions and magic rules at the same time.
///
/// Layouts to generate from must be made with [`Self::analyzer`]. Their own magic rules are not
/// used, and the generated layouts have the rules that were found for them.
pub struct MagicSearch {
    analyzer: Oxeylyzer,
    index: RuleIndex,
    /// The most rules a layout can have, over all of its magic keys. Repeats are not counted.
    pub max_rules: usize,
    /// How many swaps to accept before updating the rules. With 0, rules are only updated once no
    /// swap improves the layout.
    pub swaps_per_update: usize,
    /// The amount of random swaps between each climb.
    pub perturb_swaps: usize,
    /// The amount of times to perturb and climb again.
    pub rounds: usize,
}

impl MagicSearch {
    /// Prepares a search for layouts with the same magic keys as `magic`.
    pub fn new(analyzer: &Oxeylyzer, magic: &[MagicKey], max_rules: usize) -> Result<Self> {
        let without_rules = magic
            .iter()
            .map(|key| MagicKey {
                label: key.label.clone(),
                ..Default::default()
            })
            .collect();

        Ok(Self {
            index: RuleIndex::new(analyzer.context_counts()?),
            analyzer: analyzer.with_magic(&without_rules)?,
            max_rules,
            swaps_per_update: DEFAULT_SWAPS_PER_UPDATE,
            perturb_swaps: TUNED_PERTURB_SWAPS,
            rounds: TUNED_ROUNDS,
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

        let mut best = State::new(self, layout);
        best.climb(&swaps);

        if swaps.is_empty() {
            return best.into_layout();
        }

        for _ in 0..self.rounds {
            let mut candidate = best.clone();
            candidate.perturb(&swaps, self.perturb_swaps, &mut rng);
            candidate.climb(&swaps);

            if candidate.score() > best.score() {
                best = candidate;
            }
        }

        best.into_layout()
    }
}

/// N-grams grouped by one of the pairs in them.
struct Groups<const N: usize> {
    starts: Box<[u32]>,
    ngrams: Box<[([u8; N], i64)]>,
}

impl<const N: usize> Groups<N> {
    fn new(ngrams: &[([u8; N], i64)], len: usize, pair: impl Fn(&[u8; N]) -> Pair) -> Self {
        let index = |ngram: &[u8; N]| {
            let (a, b) = pair(ngram);
            a as usize * len + b as usize
        };

        let mut ngrams = ngrams.to_vec();
        ngrams.sort_by_key(|(ngram, _)| index(ngram));

        let mut starts = vec![0; len * len + 1];
        for (ngram, _) in &ngrams {
            starts[index(ngram) + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }

        Self {
            starts: starts.into(),
            ngrams: ngrams.into(),
        }
    }

    fn get(&self, (a, b): Pair, len: usize) -> &[([u8; N], i64)] {
        let i = a as usize * len + b as usize;
        &self.ngrams[self.starts[i] as usize..self.starts[i + 1] as usize]
    }
}

/// Finds the n-grams that are typed differently when the key for a pair of characters changes.
struct RuleIndex {
    /// The amount of characters in the corpus, without magic keys.
    len: usize,
    context_counts: Arc<ContextCounts>,
    /// `[p, a, b]` by `(p, a)` and by `(a, b)`.
    bigrams: [Groups<3>; 2],
    /// `[p, a, q, c]` by `(p, a)` and by `(q, c)`, for each distance between `a` and `c`.
    skipgrams: [[Groups<4>; 2]; 3],
    /// `[p, a, b, c]` by `(a, b)`.
    trigram_middles: Groups<4>,
}

impl RuleIndex {
    fn new(context_counts: &Arc<ContextCounts>) -> Self {
        let len = context_counts.mapping.len();
        let bigrams = &context_counts.context_bigrams;
        let trigrams = context_counts.contexts[0]
            .iter()
            .filter(|([_, _, b, _], _)| *b != 0)
            .copied()
            .collect::<Vec<_>>();

        Self {
            len,
            context_counts: context_counts.clone(),
            bigrams: [
                Groups::new(bigrams, len, |&[p, a, _]| (p, a)),
                Groups::new(bigrams, len, |&[_, a, b]| (a, b)),
            ],
            skipgrams: [0, 1, 2].map(|i| {
                let ngrams = &context_counts.contexts[i];
                [
                    Groups::new(ngrams, len, |&[p, a, _, _]| (p, a)),
                    Groups::new(ngrams, len, |&[_, _, q, c]| (q, c)),
                ]
            }),
            trigram_middles: Groups::new(&trigrams, len, |&[_, a, b, _]| (a, b)),
        }
    }
}

/// How counts change because of different rules. All zeros when not in use.
#[derive(Clone)]
struct Changes {
    /// Which characters are typed how much more or less.
    chars: Vec<(u8, i64)>,
    /// Bigrams and skipgrams 1 to 3 for each pair of keys.
    pairs: Box<[[i64; 4]]>,
    changed_pairs: Vec<u32>,
    trigrams: Box<[i64]>,
    changed_trigrams: Vec<u32>,
    is_changed_pair: Box<[bool]>,
    is_changed_trigram: Box<[bool]>,
}

impl Changes {
    fn new(len: usize) -> Self {
        Self {
            chars: Vec::new(),
            pairs: vec![[0; 4]; len.pow(2)].into(),
            changed_pairs: Vec::new(),
            trigrams: vec![0; len.pow(3)].into(),
            changed_trigrams: Vec::new(),
            is_changed_pair: vec![false; len.pow(2)].into(),
            is_changed_trigram: vec![false; len.pow(3)].into(),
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

/// How much each pair of characters counts towards the score with the current key positions.
#[derive(Clone)]
struct PairDistances {
    fspeed: Box<[i64]>,
    stretch: Box<[i64]>,
    pinky_ring: Box<[i64]>,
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

/// A layout and its rules, with everything that depends on them.
#[derive(Clone)]
struct State<'a> {
    search: &'a MagicSearch,
    layout: FastLayout,
    /// Has the counts for the current rules.
    analyzer: Oxeylyzer,
    cache: LayoutCache,
    keys: KeyTable,
    /// The output of each magic key after each character.
    rules: Box<[Box<[Option<u8>]>]>,
    /// The characters that rules can start with, and the ones they can type.
    rule_chars: [Arc<[u8]>; 2],
    changes: Changes,
    distances: PairDistances,
}

impl<'a> State<'a> {
    fn new(search: &'a MagicSearch, layout: FastLayout) -> Self {
        let mut analyzer = search.analyzer.clone();
        let len = analyzer.data.len();
        let chars = layout
            .keys
            .iter()
            .copied()
            .filter(|&u| can_be_in_rule(analyzer.mapping.get_c(u)))
            .collect::<std::collections::BTreeSet<_>>();
        let outputs = chars
            .iter()
            .copied()
            .filter(|&u| analyzer.mapping.get_c(u) != SPACE_CHAR)
            .collect();

        analyzer.group_trigrams(&layout);

        Self {
            search,
            cache: analyzer.initialize_cache(&layout),
            keys: KeyTable::new(&analyzer.mapping, &[]),
            rules: vec![vec![None; search.index.len].into(); analyzer.magic().len()].into(),
            rule_chars: [chars.into_iter().collect(), outputs],
            changes: Changes::new(len),
            distances: PairDistances {
                fspeed: vec![0; len * len].into(),
                stretch: vec![0; len * len].into(),
                pinky_ring: vec![0; len * len].into(),
            },
            layout,
            analyzer,
        }
    }

    fn score(&self) -> i64 {
        self.cache.total_score()
    }

    fn into_layout(mut self) -> FastLayout {
        let mapping = &self.analyzer.mapping;

        self.layout.magic = self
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
        self.layout
    }

    fn perturb(&mut self, swaps: &[PosPair], amount: usize, rng: &mut WyRand) {
        let mut applied = 0;

        for _ in 0..amount * 10 {
            if applied == amount {
                break;
            }
            let swap = swaps[rng.generate_range(0..swaps.len())];
            let accepted = self
                .analyzer
                .accept_swap(&mut self.layout, &swap, &mut self.cache);
            applied += accepted.is_some() as usize;
        }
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

        while let (Some(swap), _) = self.analyzer.best_swap_cached(
            &mut self.layout,
            &self.cache,
            swaps,
            Some(self.cache.total_score()),
        ) {
            self.analyzer
                .accept_swap(&mut self.layout, &swap, &mut self.cache);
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
            self.analyzer.group_trigrams(&self.layout);
        }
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

        for to in self.outputs().map(Some).chain([None]) {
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

    fn outputs(&self) -> impl Iterator<Item = u8> + use<> {
        let outputs = self.rule_chars[1].clone();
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
            for to in self.outputs().filter(|to| *to != from).map(Some) {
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

    /// Updates [`Self::distances`] to the current key positions.
    fn measure_distances(&mut self) {
        let len = self.analyzer.data.len();
        let keys = &self.layout.keys;
        let PairDistances {
            fspeed,
            stretch,
            pinky_ring,
        } = &mut self.distances;

        let set = |table: &mut [i64], pairs: &mut dyn Iterator<Item = (PosPair, i64)>| {
            table.fill(0);
            for (PosPair(a, b), dist) in pairs {
                let (a, b) = (keys[a as usize] as usize, keys[b as usize] as usize);
                table[a * len + b] += dist;
                table[b * len + a] += dist;
            }
        };
        let with_dist = |BigramPair { pair, dist }: &BigramPair| (*pair, *dist);

        set(
            fspeed,
            &mut self.layout.fspeed_indices.all.iter().map(with_dist),
        );
        set(
            stretch,
            &mut self.layout.stretch_indices.all_pairs.iter().map(with_dist),
        );
        let weight = self.analyzer.weights.pinky_ring_bigrams;
        let pairs = self.layout.pinky_ring_indices.pairs.iter();
        set(pinky_ring, &mut pairs.map(|pair| (*pair, weight)));
    }

    /// How much the score would improve. [`Self::distances`] must be up to date.
    fn gain(&mut self, changes: &[RuleChange]) -> i64 {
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

        let gain = self.score_change();

        for change in previous.into_iter().rev() {
            self.set_rule(change);
        }
        self.changes.clear();

        gain
    }

    fn apply(&mut self, changes: &[RuleChange]) {
        for &change in changes {
            self.change_counts(change);
        }

        let data = &mut self.analyzer.data;
        let len = data.len();

        for &(c, count) in &self.changes.chars {
            data.chars[c as usize] += count;
        }
        for &i in &self.changes.changed_pairs {
            let change = self.changes.pairs[i as usize];
            data.change_pair_counts(i as usize, change, &self.analyzer.config_weights);
        }

        let mut changed_trigrams = Vec::new();
        for &i in &self.changes.changed_trigrams {
            let i = i as usize;
            data.trigrams[i] += self.changes.trigrams[i];
            if self.changes.trigrams[i] != 0 && data.trigrams[i] != 0 {
                changed_trigrams.push((trigram(i, len), data.trigrams[i]));
            }
        }
        changed_trigrams.sort_unstable_by_key(trigram_order);

        let mut changed_trigrams = changed_trigrams.into_iter().peekable();
        let mut sorted = Vec::with_capacity(data.gen_trigrams.len() + changed_trigrams.len());
        for unchanged in &data.gen_trigrams {
            if self.changes.trigrams[trigram_index(unchanged.0, len)] == 0 {
                let order = trigram_order(unchanged);
                while let Some(t) = changed_trigrams.next_if(|t| trigram_order(t) < order) {
                    sorted.push(t);
                }
                sorted.push(*unchanged);
            }
        }
        sorted.extend(changed_trigrams);
        data.gen_trigrams = sorted;

        self.changes.clear();
        self.cache = self.analyzer.initialize_cache(&self.layout);
    }

    fn set_rule(&mut self, RuleChange { key, from, to }: RuleChange) {
        let previous = std::mem::replace(&mut self.rules[key][from as usize], to);

        if let Some(previous) = previous {
            self.keys.set((from, previous), previous);
        }
        if let Some(to) = to {
            let magic_key = self.analyzer.mapping.get_u(MAGIC_CHARS[key]);
            self.keys.set((from, to), magic_key);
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
        let second = second.get(pair, index.len).iter();
        let bigrams = first
            .get(pair, index.len)
            .iter()
            .chain(second.filter(|([p, a, _], _)| (*p, *a) != pair));
        for &([p, a, b], count) in bigrams {
            changes.add_pair(pair_index(previously(p, a), previously(a, b)), 0, -count);
            changes.add_pair(pair_index(now(p, a), now(a, b)), 0, count);
        }

        for (distance, [first, second]) in (1..).zip(&index.skipgrams) {
            let second = second.get(pair, index.len).iter();
            let ngrams = first
                .get(pair, index.len)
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

        let middles = index.trigram_middles.get(pair, index.len).iter();
        for &([p, a, b, c], count) in
            middles.filter(|([p, a, b, c], _)| (*p, *a) != pair && (*b, *c) != pair)
        {
            let (k1, k3) = (now(p, a), now(b, c) as usize);
            changes.add_trigram(pair_index(k1, before) * len + k3, -count);
            changes.add_trigram(pair_index(k1, now(a, b)) * len + k3, count);
        }
    }

    /// The change in score from everything in [`Self::changes`].
    fn score_change(&self) -> i64 {
        let data = &self.analyzer.data;
        let weights = &self.analyzer.config_weights;
        let mut score = 0;

        let on_layout = |c: u8| self.layout.keys.iter().filter(|k| **k == c).count() as i64;
        for &(c, count) in &self.changes.chars {
            score += self.analyzer.weights.max_finger_use.penalty * count * on_layout(c);
        }

        for &i in &self.changes.changed_pairs {
            let i = i as usize;
            let change = self.changes.pairs[i];
            let fspeed = self.distances.fspeed[i];
            let stretch = self.distances.stretch[i];

            if fspeed != 0 || stretch != 0 {
                let old = data.pair_counts(i);
                let new = std::array::from_fn(|d| old[d] + change[d]);
                let weighed = |weight| weigh(new, weights, weight) - weigh(old, weights, weight);

                score += weighed(weights.sfbs) * fspeed;
                score += weighed(weights.stretches) * stretch;
            }
            score += change[0] * self.distances.pinky_ring[i];
        }

        score + self.trigram_score_change()
    }

    /// The change in score from trigrams. A trigram can also start or stop being one of the
    /// `trigram_precision` most frequent ones, which decides whether others are in there.
    fn trigram_score_change(&self) -> i64 {
        let data = &self.analyzer.data;
        let len = data.len();
        let sorted = &data.gen_trigrams;
        let amount = self.analyzer.trigram_precision.min(sorted.len());
        let is_changed = |t: &[u8; 3]| self.changes.trigrams[trigram_index(*t, len)] != 0;
        let score_of = |&(t, count): &([u8; 3], i64)| self.trigram_weight(&t) * count;

        let mut score = 0;
        let mut selected = amount;
        let mut changed = Vec::new();
        let last_selected = amount.checked_sub(1).map(|i| trigram_order(&sorted[i]));

        for &i in &self.changes.changed_trigrams {
            let i = i as usize;
            if self.changes.trigrams[i] == 0 {
                continue;
            }

            let old = (trigram(i, len), data.trigrams[i]);
            if old.1 != 0 && Some(trigram_order(&old)) <= last_selected {
                score -= score_of(&old);
                selected -= 1;
            }
            let new = (old.0, old.1 + self.changes.trigrams[i]);
            if new.1 != 0 {
                changed.push(new);
            }
        }
        changed.sort_unstable_by_key(trigram_order);

        let mut changed = changed.iter().peekable();
        let mut unselected = sorted[amount..]
            .iter()
            .filter(|(t, _)| !is_changed(t))
            .peekable();

        // Fill up the places that have become available
        while selected < self.analyzer.trigram_precision {
            let next = match (changed.peek(), unselected.peek()) {
                (Some(c), Some(u)) if trigram_order(c) < trigram_order(u) => changed.next(),
                (_, Some(_)) => unselected.next(),
                (_, None) => changed.next(),
            };
            let Some(next) = next else {
                break;
            };
            score += score_of(next);
            selected += 1;
        }

        // Then replace the least frequent ones for as long as there are more frequent ones left
        let mut selected = sorted[..amount]
            .iter()
            .rev()
            .filter(|(t, _)| !is_changed(t));
        for new in changed {
            match selected.next() {
                Some(last) if trigram_order(new) < trigram_order(last) => {
                    score += score_of(new) - score_of(last);
                }
                _ => break,
            }
        }

        score
    }

    fn trigram_weight(&self, trigram: &[u8; 3]) -> i64 {
        use TrigramPattern::*;

        let weights = &self.analyzer.weights;

        match self.analyzer.get_trigram_pattern(&self.layout, trigram) {
            Alternate => weights.alternates,
            AlternateSfs => weights.alternates_sfs,
            Inroll => weights.inrolls,
            Outroll => weights.outrolls,
            Onehand => weights.onehands,
            Redirect => weights.redirects,
            RedirectSfs => weights.redirects_sfs,
            BadRedirect => weights.bad_redirects,
            BadRedirectSfs => weights.bad_redirects_sfs,
            Sfb | BadSfb | Sft | Thumb | Other | Invalid => 0,
        }
    }
}

fn trigram_index([a, b, c]: [u8; 3], len: usize) -> usize {
    (a as usize * len + b as usize) * len + c as usize
}

fn trigram(index: usize, len: usize) -> [u8; 3] {
    [index / (len * len), index / len % len, index % len].map(|u| u as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::test_util;

    fn search(max_rules: usize) -> MagicSearch {
        let magic = test_util::opal().magic;
        MagicSearch::new(test_util::magic_analyzer(), &magic, max_rules).unwrap()
    }

    fn assert_matches_fresh_analysis(state: &State) {
        let layout = state.clone().into_layout();
        let fresh = state.search.analyzer.with_magic(&layout.magic).unwrap();

        assert!(state.analyzer.data == fresh.data);
        assert_eq!(state.cache, fresh.initialize_cache(&layout));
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

                let before = state.score();
                state.measure_distances();
                let gain = state.gain(&changes);
                assert_eq!(state.score(), before);
                state.apply(&changes);
                assert_eq!(state.score() - before, gain);

                if i % 10 == 0 {
                    assert_matches_fresh_analysis(&state);
                }
                state.analyzer.group_trigrams(&state.layout);
                state.perturb(&swaps, 3, &mut rng);
            }
            assert_matches_fresh_analysis(&state);
        }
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
        let search = MagicSearch::new(analyzer, &layout.magic, 10).unwrap();
        check_random_changes(search, &layout);
    }

    #[test]
    fn ends_where_no_single_change_improves_the_score() {
        for swaps_per_update in [0, 1, 4] {
            let search = MagicSearch {
                swaps_per_update,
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
            let mapping = analyzer.mapping.clone();
            for (&from, &to) in &generated.magic[0].rules {
                let [from, to] = [from, to].map(|c| mapping.get_u(c));
                state.apply(&[RuleChange {
                    key: 0,
                    from,
                    to: Some(to),
                }]);
            }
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
