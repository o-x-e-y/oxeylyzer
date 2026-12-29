//! Iterated local search over key positions, magic rules and adaptive swaps at the same time.
//!
//! Good rules depend on where the keys are and the other way around. Positions are improved one
//! swap at a time, and after a number of swaps the rules are updated to fit the new positions.
//!
//! Changing a rule changes the n-gram counts, so every search has its own copy of those. What a
//! change does to the score is looked up from counts in [`RuleIndex`], see [`State::gain`].

use std::sync::Arc;

use libdof::prelude::Hand;
use nanorand::{Rng, WyRand};

use crate::{
    OxeylyzerError, Result, SPACE_CHAR,
    adaptive::AdaptiveSwaps,
    analyzer_data::{AnalyzerData, PairWeights},
    chiral::ChiralKeys,
    fast_layout::{BigramPair, FastLayout},
    generate::{
        Oxeylyzer,
        engine::{Engine, filtered_swaps},
        ils::TUNED_PERTURB_SWAPS,
        rule_index::{BothWays, Pair, RuleIndex, Window},
        swap_table::{Arrangement, Scratch, SwapTable},
    },
    layout::{Layout, PosPair},
    magic::{KeyTable, MagicKey, can_be_in_rule},
};

/// The default limit for magic rules.
pub const DEFAULT_MAX_RULES: usize = 10;
/// The default limit for adaptive swaps.
pub const DEFAULT_MAX_SWAPS: usize = 4;
/// The default for [`MagicSearch::swaps_per_update`].
pub const DEFAULT_SWAPS_PER_UPDATE: usize = 3;
/// The default for [`MagicSearch::min_rule_usage`].
pub const DEFAULT_MIN_RULE_USAGE: f64 = 0.0003;
/// The default for [`MagicSearch::min_swap_usage`].
pub const DEFAULT_MIN_SWAP_USAGE: f64 = 0.001;
/// The default for [`MagicSearch::rounds`].
pub const DEFAULT_ROUNDS: usize = 1000;
/// The default for [`MagicSearch::rounds`] when not searching for rules or swaps.
pub const DEFAULT_ROUNDS_WITH_FIXED_RULES: usize = 400;

/// The default for [`MagicSearch::candidates`].
pub const DEFAULT_CANDIDATES: usize = 8;

/// Pairs that are less than one in this many characters are not estimated.
const RARE_PAIR_FRACTION: i64 = 10_000;

/// The size of [`MagicSearch::scores_by_finger`]'s rows, which is a multiple of 4 to be faster.
const FINGER_ROW: usize = 12;

/// Stands for the output of keys that aren't used after a certain character.
const UNUSED: u8 = u8::MAX;

/// Stands for the finger of keys that aren't on the layout.
const NO_FINGER: usize = 10;

/// Searches for key positions, magic rules and adaptive swaps at the same time.
///
/// Layouts to generate from must be made with [`Self::analyzer`]. The generated layouts have the rules
/// and swaps that were found for them.
pub struct MagicSearch {
    analyzer: Oxeylyzer,
    /// The counts without any rules.
    data: AnalyzerData,
    index: RuleIndex,
    layout_chars: Box<[u8]>,
    /// See [`State::key_pairs`].
    key_pairs: Box<[BothWays]>,
    /// The score of a trigram by the fingers it's typed with, including [`NO_FINGER`].
    trigram_scores: Box<[i64]>,
    chiral: ChiralKeys,
    /// The magic rules and swaps that are not searched for.
    fixed_rules: Rules,
    fixed_moves: Vec<Move>,
    /// Trigram scores for each finger that one of the keys can be on, by the place of that key and the
    /// fingers of the other two.
    scores_by_finger: Vec<[f32; FINGER_ROW]>,
    /// All pairs that occur often enough to estimate changes for.
    common_pairs: Vec<Pair>,
    /// The most rules a layout can have, over all of its magic keys. Repeats are not counted. With
    /// `None`, the rules of the layout are kept.
    max_rules: Option<usize>,
    /// The most adaptive swaps a layout can have. With `None`, the swaps of the layout are kept.
    max_swaps: Option<usize>,
    /// How many swaps to accept before updating the rules. With 0, rules are only updated once no
    /// swap improves the layout.
    pub swaps_per_update: usize,
    /// Only looks for rules that would be used for at least this fraction of all characters until
    /// the end of the search, where every rule is tried.
    pub min_rule_usage: f64,
    /// The same as `min_rule_usage`, but for the two characters that a swap is about together.
    pub min_swap_usage: f64,
    /// How many of the rules and swaps that are estimated to be the best to try each time, until the
    /// end of the search. With `None`, everything is always tried.
    pub candidates: Option<usize>,
    /// The amount of random swaps between each climb.
    pub perturb_swaps: usize,
    /// The amount of times to perturb and climb again.
    pub rounds: usize,
}

impl MagicSearch {
    /// Prepares a search for layouts with the same keys as `layout`. The limits are for magic rules
    /// that aren't repeats and for adaptive swaps. Those without a limit are kept as they are.
    pub fn new(
        analyzer: &Oxeylyzer,
        layout: &Layout,
        max_rules: Option<usize>,
        max_swaps: Option<usize>,
    ) -> Result<Self> {
        let without_rules = layout
            .magic
            .iter()
            .map(|key| MagicKey {
                label: key.label.clone(),
                ..Default::default()
            })
            .collect::<Arc<[_]>>();
        let context_counts = analyzer.context_counts()?.clone();
        let mapping =
            context_counts.key_mapping(&layout.magic, &layout.adaptive, &layout.chiral)?;
        // Which one is used depends on the key positions, so those are updated while searching
        let no_chiral = ChiralKeys::new(&mapping, &[]);
        let chiral = ChiralKeys::new(&mapping, &layout.chiral);
        let len = context_counts.mapping.len();

        let fixed_magic = match max_rules {
            Some(_) => &without_rules,
            None => &layout.magic,
        };
        let fixed_swaps = match max_swaps {
            Some(_) => AdaptiveSwaps::new(),
            None => layout.adaptive.as_ref().clone(),
        };
        let fixed_rules = Rules {
            magic: fixed_magic
                .iter()
                .map(|key| {
                    let mut outputs = vec![None; len];
                    for (&from, &to) in &key.rules {
                        // Other characters aren't in the corpus
                        let [from, to] = [from, to].map(|c| mapping.get_u(c));
                        let in_corpus = 1..len as u8;
                        if in_corpus.contains(&from) && in_corpus.contains(&to) {
                            outputs[from as usize] = Some(to);
                        }
                    }
                    outputs.into()
                })
                .collect(),
            swapped: KeyTable::new(&mapping, &[], &fixed_swaps, &no_chiral),
            swaps: Vec::new(),
        };
        let unchanged = KeyTable::unchanged(mapping.len());
        let mut fixed_moves = unchanged.moves_to(&KeyTable::new(
            &mapping,
            fixed_magic,
            &fixed_swaps,
            &no_chiral,
        ));
        // Others aren't in the corpus
        fixed_moves.retain(|m| (m.pair.0 as usize) < len && (m.pair.1 as usize) < len);

        let analyzer = analyzer.with_key_table(
            &context_counts,
            mapping,
            &unchanged,
            &without_rules,
            &Default::default(),
        );

        let mut layout_chars = analyzer
            .fast_layout(layout, &[])
            .keys
            .iter()
            .copied()
            .filter(|c| *c != 0)
            .collect::<Vec<_>>();
        layout_chars.sort_unstable();
        if let Some(repeated) = layout_chars.windows(2).find(|c| c[0] == c[1]) {
            let c = analyzer.mapping.get_c(repeated[0]);
            return Err(OxeylyzerError::RepeatedKey(c));
        }

        // Fixed rules can be about characters that aren't on the layout
        let mut chars = layout_chars.clone();
        chars.extend(fixed_moves.iter().flat_map(|m| [m.pair.0, m.pair.1]));
        chars.sort_unstable();
        chars.dedup();

        let fingers = NO_FINGER + 1;
        let trigram_scores = (0..fingers.pow(3))
            .map(|i| {
                let [a, b, c] = [i / (fingers * fingers), i / fingers % fingers, i % fingers];
                match a.max(b).max(c) {
                    NO_FINGER => 0,
                    _ => analyzer.pattern_weight(analyzer.trigram_patterns[a * 100 + b * 10 + c]),
                }
            })
            .collect::<Box<[i64]>>();
        let scores_by_finger = (0..3 * fingers * fingers)
            .map(|i| {
                let (place, a, b) = (i / (fingers * fingers), i / fingers % fingers, i % fingers);
                std::array::from_fn(|own| {
                    let own = own.min(NO_FINGER);
                    let [x, y, z] = match place {
                        0 => [own, a, b],
                        1 => [a, own, b],
                        _ => [a, b, own],
                    };
                    trigram_scores[(x * fingers + y) * fingers + z] as f32
                })
            })
            .collect();

        let mut data = analyzer.data.clone();
        data.gen_trigrams = Vec::new();
        let index = RuleIndex::new(&context_counts, chars.into(), &chiral.letters(len))?;
        let needed = data.char_total / RARE_PAIR_FRACTION;
        let mut common_pairs = index.numbered_pairs();
        common_pairs.retain(|pair| context_counts.pair(*pair) >= needed);
        let key_pairs = index.count_key_pairs(&data);

        Ok(Self {
            index,
            key_pairs,
            data,
            analyzer,
            trigram_scores,
            scores_by_finger,
            common_pairs,
            layout_chars: layout_chars.into(),
            chiral,
            fixed_rules,
            fixed_moves,
            max_rules,
            max_swaps,
            swaps_per_update: match (max_rules, max_swaps) {
                (None, None) => 0,
                _ => DEFAULT_SWAPS_PER_UPDATE,
            },
            min_rule_usage: DEFAULT_MIN_RULE_USAGE,
            min_swap_usage: DEFAULT_MIN_SWAP_USAGE,
            candidates: Some(DEFAULT_CANDIDATES),
            perturb_swaps: TUNED_PERTURB_SWAPS,
            rounds: match (max_rules, max_swaps) {
                (None, None) => DEFAULT_ROUNDS_WITH_FIXED_RULES,
                _ => DEFAULT_ROUNDS,
            },
        })
    }

    /// The analyzer to make layouts with. It has the right magic keys, but none of their rules.
    pub fn analyzer(&self) -> &Oxeylyzer {
        &self.analyzer
    }

    /// How far apart rows with something for each key are, so they can be added up in groups of 8.
    fn key_stride(&self) -> usize {
        self.index.size().next_multiple_of(8)
    }

    /// Swaps chiral keys that ended up on the wrong hand with a random key on the other one.
    fn put_on_right_hands(&self, layout: &mut FastLayout, pins: &[usize], rng: &mut WyRand) {
        let hand_of = |key: u8| {
            let mut keys = self.chiral.keys.iter();
            keys.find_map(|&[left, right]| match key {
                _ if key == left => Some(Hand::Left),
                _ if key == right => Some(Hand::Right),
                _ => None,
            })
        };

        for &key in self.chiral.keys.iter().flatten() {
            let position = layout.keys.iter().position(|k| *k == key);
            let position = position.expect("chiral keys are on the layout");
            let hand = hand_of(key).expect("this is a chiral key");
            if layout.fingers[position].hand() == hand {
                continue;
            }

            let options = (0..layout.keys.len())
                .filter(|p| layout.fingers[*p].hand() == hand && !pins.contains(p))
                .filter(|p| hand_of(layout.keys[*p]) != Some(hand))
                .collect::<Vec<_>>();
            // Another chiral key that is on the wrong hand is only needed with a lot of pins
            let not_chiral = options.iter().copied();
            let not_chiral = not_chiral
                .filter(|p| hand_of(layout.keys[*p]).is_none())
                .collect::<Vec<_>>();
            let options = match not_chiral.is_empty() {
                true => options,
                false => not_chiral,
            };
            let other = options[rng.generate_range(0..options.len())];
            layout.swap(position as u8, other as u8);
        }
    }
}

impl Engine for MagicSearch {
    fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        let swaps = filtered_swaps(based_on, pins);
        let mut rng = WyRand::new_seed(seed);
        let mut layout = based_on.random_with_pins_from(pins, &mut rng);
        self.put_on_right_hands(&mut layout, pins, &mut rng);

        let mut state = State::new(self, layout);
        state.climb(&swaps);

        if swaps.is_empty() {
            state.finish(&swaps);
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

        state.finish(&swaps);
        state.into_layout()
    }
}

/// How counts change because of different rules. All zeros when not in use.
struct Changes {
    /// Bigrams and skipgrams 1 to 3 for each pair of keys.
    pairs: Box<[[i64; 4]]>,
    changed_pairs: Vec<u32>,
    trigrams: Box<[i32]>,
    /// Can have the same one multiple times.
    changed_trigrams: Vec<u32>,
    is_changed_pair: Box<[bool]>,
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
        let change = &mut self.trigrams[index];
        if *change == 0 {
            self.changed_trigrams.push(index as u32);
        }
        // Only the final change is sure to fit
        *change = change.wrapping_add(count as i32);
    }

    fn clear(&mut self) {
        self.chars.clear();
        for i in self.changed_pairs.drain(..) {
            self.pairs[i as usize] = [0; 4];
            self.is_changed_pair[i as usize] = false;
        }
        for i in self.changed_trigrams.drain(..) {
            self.trigrams[i as usize] = 0;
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
    /// Whether the fields below are for the current trigrams.
    is_grouped: bool,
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

/// Two keys that trade places after a character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Swap {
    after: u8,
    keys: [u8; 2],
}

/// A swap that is worth trying, with what is needed to look up its estimate.
#[derive(Debug, Clone, Copy)]
struct PossibleSwap {
    swap: Swap,
    /// The numbers of the pairs with each of the keys.
    pairs: [u16; 2],
    /// The numbers of the keys.
    keys: [u8; 2],
}

impl Swap {
    fn overlaps(&self, other: &Self) -> bool {
        self.after == other.after && self.keys.iter().any(|key| other.keys.contains(key))
    }
}

/// The changes with the best estimated gains, best first. Each is one or two changes that can be made
/// together.
struct Candidates {
    max: usize,
    changes: Vec<(f32, [Option<Change>; 2])>,
}

impl Candidates {
    /// Whether this gain is high enough to be one of the best.
    #[inline]
    fn has_place(&self, gain: f32) -> bool {
        self.changes.len() < self.max || self.changes.last().is_some_and(|last| gain > last.0)
    }

    fn push(&mut self, gain: f32, changes: [Option<Change>; 2]) {
        if self.has_place(gain) {
            let i = self.changes.partition_point(|other| other.0 >= gain);
            self.changes.insert(i, (gain, changes));
            self.changes.truncate(self.max);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Change {
    Rule(RuleChange),
    AddSwap(Swap),
    RemoveSwap(Swap),
}

/// The magic rules and adaptive swaps of a layout.
#[derive(Clone)]
struct Rules {
    /// The output of each magic key after each character.
    magic: Box<[Box<[Option<u8>]>]>,
    /// The key that types each character after each other one if there were no magic keys. This also
    /// has the keys for chiral letters.
    swapped: KeyTable,
    /// The swaps that were found by searching.
    swaps: Vec<Swap>,
}

impl Rules {
    fn apply(&mut self, change: Change) {
        match change {
            Change::Rule(RuleChange { key, from, to }) => self.magic[key][from as usize] = to,
            Change::AddSwap(swap) => {
                let Swap {
                    after,
                    keys: [a, b],
                } = swap;
                self.swapped.set((after, a), b);
                self.swapped.set((after, b), a);
                self.swaps.push(swap);
            }
            Change::RemoveSwap(swap) => {
                for key in swap.keys {
                    self.swapped.set((swap.after, key), key);
                }
                self.swaps.retain(|other| *other != swap);
            }
        }
    }

    /// Whether no other magic key already types this.
    fn is_unambiguous(&self, RuleChange { key, from, to }: RuleChange) -> bool {
        let mut rules = self.magic.iter().enumerate();
        to.is_none() || rules.all(|(k, rules)| k == key || rules[from as usize] != to)
    }

    fn non_repeat_rules(&self) -> usize {
        let rules = self.magic.iter().flat_map(|rules| (0u8..).zip(rules));

        rules
            .filter(|(from, to)| to.is_some_and(|to| to != *from))
            .count()
    }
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

/// The moves of up to two changes, with up to two moves each.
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
    rules: Rules,
    keys: KeyTable,
    chiral: ChiralKeys,
}

/// Memory to reuse between calls of [`State::trigram_gain`].
#[derive(Default)]
struct GainScratch {
    changed: Vec<u32>,
    selected: Vec<TrigramCount>,
    not_selected: Vec<TrigramCount>,
    previous_keys: Vec<u8>,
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
    rules: Rules,
    chiral: ChiralKeys,
    /// The key that types each character after each other one, because of `rules`.
    keys: KeyTable,
    /// The character that each key types after each other one, or [`UNUSED`].
    key_outputs: KeyTable,
    /// When each character is not typed with its own key, as what it comes after and the key.
    moved_from: Box<[Vec<(u8, u8)>]>,
    /// The pairs of which the second character is typed with each key that isn't its own.
    moved_to: Box<[Vec<Pair>]>,
    /// The characters that rules can start with, and the ones they can type.
    rule_chars: [Arc<[u8]>; 2],
    /// The characters worth trying after each character, a subset of `rule_chars`.
    outputs: Box<[Arc<[u8]>]>,
    /// The swaps worth trying.
    possible_swaps: Arc<[PossibleSwap]>,

    /// The key positions for which no rule change improves the score, with the current rules.
    settled: Option<Box<[u8]>>,

    changes: Changes,
    gain_scratch: GainScratch,
    pair_weights: PairWeights,
    /// These two are for the key positions at the last [`Self::measure_distances`].
    neighbors: Box<[Vec<Neighbor>]>,
    fingers: Box<[u8]>,
    candidates: Option<usize>,
    /// Whether grouped trigrams have scores, which is faster for trying a lot of changes without
    /// moving any keys.
    groups_have_scores: bool,
    /// Whether `pairs_with_key` and `key_pairs` are kept up to date. They are only needed for
    /// [`Self::gain`].
    counts_pairs: bool,
    /// How much each pair of keys costs, by the numbers of the second key and then the first.
    key_costs: Vec<f32>,
    pinky_ring_costs: Vec<f32>,
    /// How much using each key costs for being off home or on the bottom row, by its number.
    usage_costs: Vec<f32>,
    /// How often each pair is next to each key, by the numbers of the pair and then the key.
    /// Skipgrams are weighed and added up.
    weighed_pairs: Vec<f32>,
    bigrams_with_key: Vec<f32>,
    typing_fingers: Vec<u8>,
    /// See [`Self::estimate`].
    estimates: Vec<f32>,
    candidate_changes: Vec<(f32, [Option<Change>; 2])>,
}

impl<'a> State<'a> {
    fn new(search: &'a MagicSearch, layout: FastLayout) -> Self {
        let analyzer = &search.analyzer;
        let len = analyzer.data.len();
        let from = search
            .layout_chars
            .iter()
            .copied()
            .filter(|&u| (u as usize) < search.index.len())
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
            rules: search.fixed_rules.clone(),
            chiral: search.chiral.clone(),
            keys: KeyTable::unchanged(len),
            key_outputs: KeyTable::unchanged(len),
            moved_from: vec![Vec::new(); len].into(),
            moved_to: vec![Vec::new(); len].into(),
            possible_swaps: Arc::new([]),
            outputs: vec![Arc::new([]) as Arc<[u8]>; len].into(),
            rule_chars: [from, to],
            settled: None,
            changes: Changes::new(len),
            gain_scratch: GainScratch::default(),
            pair_weights: PairWeights::new(&analyzer.config_weights),
            neighbors: vec![Vec::new(); len].into(),
            fingers: vec![NO_FINGER as u8; len].into(),
            candidates: search.candidates,
            groups_have_scores: search.candidates.is_none(),
            counts_pairs: search.max_rules.is_some() || search.max_swaps.is_some(),
            key_costs: Vec::new(),
            pinky_ring_costs: Vec::new(),
            usage_costs: Vec::new(),
            weighed_pairs: vec![0.0; search.index.pair_amount() * search.key_stride()],
            bigrams_with_key: vec![0.0; search.index.pair_amount() * search.key_stride()],
            typing_fingers: Vec::new(),
            estimates: vec![0.0; search.index.pair_amount() * search.key_stride()],
            candidate_changes: Vec::new(),
            layout,
        };
        // Magic keys don't type anything without rules
        for previous in 0..len as u8 {
            for key in search.index.len()..len {
                state.key_outputs.set((previous, key as u8), UNUSED);
            }
        }
        state.find_frequent_trigrams();
        state.weigh_pairs_with(0..search.index.size());
        state.set_min_usage(search.min_rule_usage, search.min_swap_usage);

        if !search.fixed_moves.is_empty() {
            state.apply_moves(&search.fixed_moves);
            state.update_table();
        }
        if !search.chiral.keys.is_empty() {
            let one_handed = search.chiral.keys.iter().flatten().copied();
            state.table.keep_on_hand(one_handed);
            state.update_chiral_keys();
            state.improve_defaults();
        }
        state
    }

    fn set_min_usage(&mut self, min_rule_usage: f64, min_swap_usage: f64) {
        let needed = |usage: f64| (usage * self.data.char_total as f64) as i64;
        let context_counts = &self.search.index.context_counts;

        if self.search.max_swaps.is_some() {
            // Swapping keys that are never used there doesn't do anything
            let needed = needed(min_swap_usage).max(1);
            let [from, to] = &self.rule_chars;
            let mut possible_swaps = Vec::new();

            for &after in from.iter() {
                for (i, &b) in to.iter().enumerate() {
                    for &a in &to[..i] {
                        if self
                            .chiral
                            .keys
                            .iter()
                            .any(|[letter, _]| [a, b].contains(letter))
                        {
                            continue;
                        }
                        if context_counts.pair((after, a)) + context_counts.pair((after, b))
                            >= needed
                        {
                            let index = &self.search.index;
                            possible_swaps.push(PossibleSwap {
                                swap: Swap {
                                    after,
                                    keys: [a, b],
                                },
                                pairs: [a, b].map(|key| index.pair_number((after, key)) as u16),
                                keys: [a, b].map(|key| index.number(key) as u8),
                            });
                        }
                    }
                }
            }
            self.possible_swaps = possible_swaps.into();
        }

        let needed = needed(min_rule_usage);
        for &from in self.rule_chars[0].iter() {
            let outputs = self.rule_chars[1].iter().copied();
            self.outputs[from as usize] = outputs
                .filter(|&to| context_counts.pair((from, to)) >= needed)
                .collect();
        }
    }

    fn try_all_rules(&mut self) {
        if self.candidates.take().is_some() {
            self.use_group_scores(true);
            self.settled = None;
        }
        let has_swaps = self.search.max_swaps.is_some();
        if self.search.min_rule_usage > 0.0 || (has_swaps && self.search.min_swap_usage > 0.0) {
            self.set_min_usage(0.0, 0.0);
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
            keys: self.keys.clone(),
            chiral: self.chiral.clone(),
        }
    }

    fn restore(&mut self, saved: &Saved) {
        let moves = self.keys.moves_to(&saved.keys);

        self.arrangement.clone_from(&saved.arrangement);
        self.rules.clone_from(&saved.rules);
        self.chiral.clone_from(&saved.chiral);
        // Climbing always ends with rules that can't be improved
        self.settled = Some(self.arrangement.keys().into());
        if !moves.is_empty() {
            self.apply_moves(&moves);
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
        if self.search.max_rules.is_some() {
            self.layout.magic = self
                .search
                .analyzer
                .magic()
                .iter()
                .zip(&self.rules.magic)
                .map(|(key, rules)| MagicKey {
                    label: key.label.clone(),
                    rules: (0u8..)
                        .zip(rules)
                        .filter_map(|(from, to)| Some((mapping.get_c(from), mapping.get_c((*to)?))))
                        .collect(),
                })
                .collect();
        }

        if self.search.max_swaps.is_some() {
            let mut adaptive = AdaptiveSwaps::new();
            for Swap { after, keys } in &self.rules.swaps {
                let mut keys = keys.map(|key| mapping.get_c(key));
                keys.sort_unstable();
                let swaps = adaptive.entry(mapping.get_c(*after)).or_default();
                swaps.push(keys.to_vec());
                swaps.sort_unstable();
            }
            self.layout.adaptive = Arc::new(adaptive);
        }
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
        self.update_chiral_keys();
    }

    /// Updates which key of each chiral letter is used after keys have moved to the other hand or the
    /// default has changed.
    fn update_chiral_keys(&mut self) {
        if self.chiral.keys.is_empty() {
            return;
        }

        let new_keys = self.new_chiral_keys();
        let moves = self.chiral_moves(&new_keys);
        for &(pair, new_key) in &new_keys {
            self.rules.swapped.set(pair, new_key);
        }

        if !moves.is_empty() {
            self.apply_moves(&moves);
            self.update_table();
        }
    }

    /// Updates which hand each key is on, and lists the chiral keys that should change because of it.
    fn new_chiral_keys(&mut self) -> Vec<(Pair, u8)> {
        let chars = self.table.chars_of(&self.arrangement);
        let fingers = self.layout.fingers.iter().copied();
        self.chiral.set_hands(chars.zip(fingers));

        let mut new_keys = Vec::new();
        let len = self.search.index.len();
        for (i, [letter, _]) in self.chiral.keys.iter().enumerate() {
            // Without data for the letter it doesn't matter which key is used
            if *letter as usize >= len {
                continue;
            }
            for previous in 0..len as u8 {
                let new_key = self.chiral.key(i, previous);
                if self.rules.swapped.get(previous, *letter) != new_key {
                    new_keys.push(((previous, *letter), new_key));
                }
            }
        }
        new_keys
    }

    /// The moves for these chiral keys, other than for letters that are typed with a magic key.
    fn chiral_moves(&self, new_keys: &[(Pair, u8)]) -> Vec<Move> {
        new_keys
            .iter()
            .filter(|((previous, letter), _)| {
                let mut rules = self.rules.magic.iter();
                rules.all(|rules| rules[*previous as usize] != Some(*letter))
            })
            .map(|&(pair, new_key)| Move {
                pair,
                old_key: self.keys.get(pair.0, pair.1),
                new_key,
            })
            .collect()
    }

    /// Tries the other keys for chiral letters after characters that aren't on either hand. Returns
    /// whether that improved the score.
    fn improve_defaults(&mut self) -> bool {
        let score = self.score();
        let current = self.chiral.defaults.clone();

        for defaults in self.chiral.possible_defaults() {
            if defaults == current {
                continue;
            }
            self.chiral.defaults = defaults;
            self.update_chiral_keys();
            if self.score() > score {
                self.settled = None;
                return true;
            }
        }

        self.chiral.defaults = current;
        self.update_chiral_keys();
        false
    }

    /// Climbs once more while trying everything, also what is unlikely to be an improvement.
    fn finish(&mut self, swaps: &[PosPair]) {
        self.try_all_rules();
        self.climb(swaps);

        while self.improve_with_any_swap(swaps) || self.improve_with_other_defaults(swaps) {
            self.climb(swaps);
        }
    }

    /// Tries changing rules and swaps with every default for chiral keys. Returns whether that
    /// improved the score.
    fn improve_with_other_defaults(&mut self, swaps: &[PosPair]) -> bool {
        let searches = self.search.max_rules.is_some() || self.search.max_swaps.is_some();
        if self.chiral.keys.is_empty() || !searches {
            return false;
        }
        let saved = self.save();

        for defaults in self.chiral.possible_defaults() {
            if defaults == saved.chiral.defaults {
                continue;
            }
            // Either kind of change can be the one that is an improvement by itself
            for swaps_first in [true, false] {
                self.chiral.defaults = defaults.clone();
                self.update_chiral_keys();
                self.settled = None;
                self.measure_distances();
                if swaps_first && self.improve_swaps() {
                    self.update_table();
                }
                self.update_rules();
                self.climb_swaps(swaps);

                if self.score() > saved.arrangement.score {
                    self.settled = None;
                    return true;
                }
                self.restore(&saved);
            }
        }

        false
    }

    /// With chiral keys, tries every swap with every default. Without those `climb_swaps` already
    /// does. Returns whether that improved the score.
    fn improve_with_any_swap(&mut self, swaps: &[PosPair]) -> bool {
        if self.chiral.keys.is_empty() {
            return false;
        }
        let score = self.score();
        let current = self.chiral.defaults.clone();
        let had_scores = self.groups_have_scores;
        self.count_pairs();
        self.use_group_scores(false);

        for defaults in self.chiral.possible_defaults() {
            self.chiral.defaults = defaults;
            self.update_chiral_keys();

            for &swap in swaps {
                let new_score = self.score_with_chiral(swap);
                if new_score.is_some_and(|new| new > score) && self.try_swap(swap, score) {
                    self.use_group_scores(had_scores);
                    self.settled = None;
                    return true;
                }
            }
        }

        self.chiral.defaults = current;
        self.update_chiral_keys();
        self.use_group_scores(had_scores);
        false
    }

    /// The score after a swap, including the effect on chiral keys. Nothing if it doesn't change
    /// anything.
    fn score_with_chiral(&mut self, swap: PosPair) -> Option<i64> {
        let table = &self.table;
        let score = table.score_swap(&self.arrangement, &mut self.scratch, swap)?;
        let finger = |position: u8| self.layout.fingers[position as usize];
        if finger(swap.0).hand() == finger(swap.1).hand() {
            return Some(score);
        }

        self.table.swap(&mut self.arrangement, swap);
        let new_keys = self.new_chiral_keys();
        let moves = self.chiral_moves(&new_keys);
        self.measure_distances();
        let gain = self.gain_of_moves(&moves);
        self.table.swap(&mut self.arrangement, swap);

        Some(score + gain)
    }

    fn use_group_scores(&mut self, use_scores: bool) {
        self.groups_have_scores = use_scores;
        self.frequent.is_grouped = false;
    }

    /// Starts keeping the counts that [`Self::gain`] needs.
    fn count_pairs(&mut self) {
        if self.counts_pairs {
            return;
        }
        let index = &self.search.index;

        self.pairs_with_key.copy_from_slice(&index.pairs_with_char);
        let moves = KeyTable::unchanged(self.keys.len()).moves_to(&self.keys);
        move_pairs(index, &moves, &mut self.pairs_with_key);
        self.key_pairs = index.count_key_pairs(&self.data);
        self.counts_pairs = true;
    }

    /// Swaps two keys if that gives a higher score than `score`, including the effect on chiral keys.
    fn try_swap(&mut self, swap: PosPair, score: i64) -> bool {
        if !self.table.swap(&mut self.arrangement, swap) {
            return false;
        }
        self.table.update_score(&mut self.arrangement);
        self.update_chiral_keys();

        let is_better = self.score() > score;
        if !is_better {
            self.table.swap(&mut self.arrangement, swap);
            self.table.update_score(&mut self.arrangement);
            self.update_chiral_keys();
        }
        is_better
    }

    /// [`Self::climb_swaps`] for layouts with chiral keys. Swaps between hands change how often the
    /// keys are used, so their scores are only an estimate until they have been tried.
    fn climb_swaps_with_chiral(&mut self, swaps: &[PosPair]) -> bool {
        let mut accepted = 0;

        loop {
            let score = self.score();
            let mut better_swaps = Vec::new();
            self.table.score_swaps(
                &self.arrangement,
                &mut self.scratch,
                swaps,
                |swap, new_score| {
                    if new_score > score {
                        better_swaps.push((new_score, swap));
                    }
                },
            );
            better_swaps.sort_by_key(|(score, _)| std::cmp::Reverse(*score));

            let mut better_swaps = better_swaps.into_iter();
            if !better_swaps.any(|(_, swap)| self.try_swap(swap, score)) {
                return true;
            }

            accepted += 1;
            if accepted == self.search.swaps_per_update {
                return false;
            }
        }
    }

    /// Improves the layout until no single swap and no single rule change improves it further.
    fn climb(&mut self, swaps: &[PosPair]) {
        loop {
            let no_better_swap = self.climb_swaps(swaps);
            let no_better_rule = !self.update_rules();
            let no_better_default = self.chiral.keys.is_empty() || !self.improve_defaults();

            if no_better_swap && no_better_rule && no_better_default {
                break;
            }
        }
    }

    /// Accepts swaps until the rules should be updated. Returns whether no swaps are left that
    /// improve the score.
    fn climb_swaps(&mut self, swaps: &[PosPair]) -> bool {
        if !self.chiral.keys.is_empty() {
            return self.climb_swaps_with_chiral(swaps);
        }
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

    /// Changes rules and swaps until none can be improved by changing a single one. Returns whether
    /// anything changed.
    fn update_rules(&mut self) -> bool {
        if self.search.max_rules.is_none() && self.search.max_swaps.is_none() {
            return false;
        }
        if self.settled.as_deref() == Some(self.arrangement.keys()) {
            return false;
        }

        self.measure_distances();
        let mut any_changed = false;

        if let Some(candidates) = self.candidates {
            // Moving keys first can make different changes better. This leaves `settled` as it is, so
            // if the keys end up where they were, the rules aren't updated again. Doing that anyway
            // takes longer than it's worth, and the end of the search tries everything.
            if self.improve_by_estimate(candidates) {
                self.update_table();
                return true;
            }
        } else {
            while self.improve_rules()
                || self.move_rule()
                || self.replace_rule()
                || self.improve_swaps()
            {
                any_changed = true;
            }
        }

        if any_changed {
            self.update_table();
        }
        self.settled = Some(self.arrangement.keys().into());
        any_changed
    }

    /// Tries to improve what every magic key does after each character. Returns whether anything
    /// changed.
    fn improve_rules(&mut self) -> bool {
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
                self.apply(&[Change::Rule(change)]);
                changed = true;
            }
        }

        changed
    }

    /// Tries to remove, add and replace adaptive swaps. Returns whether anything changed.
    fn improve_swaps(&mut self) -> bool {
        let Some(max_swaps) = self.search.max_swaps else {
            return false;
        };
        let mut changed = false;

        for swap in self.rules.swaps.clone() {
            let removal = [Change::RemoveSwap(swap)];
            if self.gain(&removal) > 0 {
                self.apply(&removal);
                changed = true;
            }
        }

        if self.rules.swaps.len() < max_swaps {
            let mut improvements = Vec::new();
            for i in 0..self.possible_swaps.len() {
                let swap = self.possible_swaps[i].swap;
                if self.can_add(&swap) {
                    let gain = self.gain(&[Change::AddSwap(swap)]);
                    if gain > 0 {
                        improvements.push((gain, swap));
                    }
                }
            }
            improvements.sort_by_key(|(gain, _)| std::cmp::Reverse(*gain));

            for (_, swap) in improvements {
                let addition = [Change::AddSwap(swap)];
                if self.rules.swaps.len() < max_swaps
                    && self.can_add(&swap)
                    && self.gain(&addition) > 0
                {
                    self.apply(&addition);
                    changed = true;
                }
            }
        }

        changed || self.replace_swap()
    }

    /// Tries every swap in the place of each current one. Returns whether that improved the score.
    fn replace_swap(&mut self) -> bool {
        let mut best = (0, None);

        for swap in self.rules.swaps.clone() {
            let removal = [Change::RemoveSwap(swap)];
            let loss = self.gain(&removal);

            self.apply(&removal);
            for i in 0..self.possible_swaps.len() {
                let new = self.possible_swaps[i].swap;
                if new != swap && self.can_add(&new) {
                    let gain = loss + self.gain(&[Change::AddSwap(new)]);
                    if gain > best.0 {
                        best = (gain, Some((swap, new)));
                    }
                }
            }
            self.apply(&[Change::AddSwap(swap)]);
        }

        let Some((old, new)) = best.1 else {
            return false;
        };
        self.apply(&[Change::RemoveSwap(old)]);
        self.apply(&[Change::AddSwap(new)]);
        true
    }

    fn can_add(&self, swap: &Swap) -> bool {
        !self.rules.swaps.iter().any(|other| other.overlaps(swap))
    }

    /// Every magic key with every character that a rule can start with.
    fn rule_slots(&self) -> impl Iterator<Item = (usize, u8)> + use<> {
        let from = self.rule_chars[0].clone();

        let magic_keys = match self.search.max_rules {
            Some(_) => self.rules.magic.len(),
            None => 0,
        };
        (0..magic_keys).flat_map(move |key| {
            let from = from.clone();
            (0..from.len()).map(move |i| (key, from[i]))
        })
    }

    /// The best thing for a magic key to do after `from`, if that improves the score.
    fn best_change(&mut self, key: usize, from: u8) -> Option<(i64, RuleChange)> {
        let current = self.rules.magic[key][from as usize];
        let uses_slot = current.is_some_and(|to| to != from);
        let max_rules = self.search.max_rules.unwrap_or(0);
        let slot_available = uses_slot || self.rules.non_repeat_rules() < max_rules;
        let mut best = None;

        for to in self.outputs(from).map(Some).chain([None]) {
            let change = RuleChange { key, from, to };

            if to == current
                || !self.rules.is_unambiguous(change)
                || (!slot_available && to.is_some_and(|to| to != from))
            {
                continue;
            }

            let gain = self.gain(&[Change::Rule(change)]);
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

    /// The changes that move each rule to each other magic key.
    fn rule_moves(&self) -> Vec<[Change; 2]> {
        let mut moves = Vec::new();

        for (key, from) in self.rule_slots() {
            let Some(to) = self.rules.magic[key][from as usize] else {
                continue;
            };
            for other in (0..self.rules.magic.len()).filter(|other| *other != key) {
                moves.push(
                    [(key, None), (other, Some(to))]
                        .map(|(key, to)| Change::Rule(RuleChange { key, from, to })),
                );
            }
        }

        moves
    }

    /// Tries to move a rule to a different magic key. Returns whether that improved the score.
    fn move_rule(&mut self) -> bool {
        let moves = self.rule_moves().into_iter();
        let improvement = moves
            .map(|changes| (self.gain(&changes), changes))
            .filter(|(gain, _)| *gain > 0)
            .max_by_key(|(gain, _)| *gain);

        if let Some((_, changes)) = &improvement {
            self.apply(changes);
        }
        improvement.is_some()
    }

    /// Once all rules are in use, tries to replace one of them by a better one for a different
    /// character. Returns whether that improved the score.
    fn replace_rule(&mut self) -> bool {
        let Some(max_rules) = self.search.max_rules else {
            return false;
        };
        if self.rules.non_repeat_rules() < max_rules {
            return false;
        }

        let slots = self.rule_slots().collect::<Vec<_>>();
        let (used, unused) = slots.into_iter().partition::<Vec<_>, _>(|&(key, from)| {
            self.rules.magic[key][from as usize].is_some_and(|to| to != from)
        });

        let mut removals = used
            .into_iter()
            .map(|(key, from)| {
                let removal = Change::Rule(RuleChange {
                    key,
                    from,
                    to: None,
                });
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
                if self.rules.is_unambiguous(addition) {
                    let addition = Change::Rule(addition);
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

        // The scores of the grouped trigrams depend on the positions, if they have them
        if self.groups_have_scores {
            self.frequent.is_grouped = false;
        }
    }

    /// Lists the pairs that are typed with a different key after these changes.
    fn moves(&self, changes: &[Change]) -> Moves {
        let mut moves = Moves::default();

        for change in changes {
            let pairs = match *change {
                Change::Rule(RuleChange { key, from, to }) => {
                    [self.rules.magic[key][from as usize], to].map(|to| Some((from, to?)))
                }
                Change::AddSwap(Swap { after, keys })
                | Change::RemoveSwap(Swap { after, keys }) => keys.map(|key| Some((after, key))),
            };

            for pair in pairs.into_iter().flatten() {
                let old_key = self.keys.get(pair.0, pair.1);
                let new_key = self.key_after(pair, changes);
                if old_key != new_key && !moves.iter().any(|m| m.pair == pair) {
                    moves.push(Move {
                        pair,
                        old_key,
                        new_key,
                    });
                }
            }
        }

        moves
    }

    /// The key for a pair of characters after applying these changes.
    fn key_after(&self, (from, to): Pair, changes: &[Change]) -> u8 {
        for (key, rules) in self.rules.magic.iter().enumerate() {
            let changed = changes.iter().rev().find_map(|change| match change {
                Change::Rule(rule) if (rule.key, rule.from) == (key, from) => Some(rule.to),
                _ => None,
            });
            if changed.unwrap_or(rules[from as usize]) == Some(to) {
                return self.magic_key(key);
            }
        }

        let mut key = self.rules.swapped.get(from, to);
        for change in changes {
            match *change {
                Change::AddSwap(Swap {
                    after,
                    keys: [a, b],
                }) if after == from => {
                    key = match to {
                        to if to == a => b,
                        to if to == b => a,
                        _ => key,
                    }
                }
                Change::RemoveSwap(swap) if swap.after == from && swap.keys.contains(&to) => {
                    key = to
                }
                _ => {}
            }
        }
        key
    }

    #[inline]
    fn magic_key(&self, index: usize) -> u8 {
        (self.search.index.len() + index) as u8
    }

    /// Estimates how much every pair would add to the score if it was typed with each key, by the
    /// numbers of the pair and then the key. The difference between two keys is an estimate for
    /// [`Self::gain`] of moving the pair from one to the other.
    ///
    /// This is a lot faster than calculating the gain of everything that can be changed. It ignores
    /// uncommon n-grams, that a change can affect the same n-gram in multiple places, and which
    /// trigrams are selected.
    fn estimate(&mut self) {
        let index = &self.search.index;
        let weights = &self.search.analyzer.config_weights;
        let stride = self.search.key_stride();
        let len = index.len();

        // How much each count of a pair of keys adds to the score
        self.key_costs.clear();
        self.key_costs.resize(index.size() * stride, 0.0);
        self.pinky_ring_costs.clear();
        self.pinky_ring_costs.resize(index.size() * stride, 0.0);
        for (number, &key) in index.chars.iter().enumerate() {
            for neighbor in &self.neighbors[key as usize] {
                let i = index.number(neighbor.key) * stride + number;
                let cost = weights.sfbs * neighbor.fspeed as f64
                    + weights.stretches * neighbor.stretch as f64;
                self.key_costs[i] = cost as f32;
                self.pinky_ring_costs[i] = neighbor.pinky_ring as f32;
            }
        }

        let weights = &self.search.analyzer.weights;
        let indices = &self.layout.usage_indices;
        self.usage_costs.clear();
        self.usage_costs.resize(index.size(), 0.0);
        for (finger, positions) in indices.per_finger.iter().enumerate() {
            let count = |i: usize| self.data.get_char_u(self.layout.keys[i]);
            let home = positions.iter().copied().max_by_key(|&i| count(i));
            for &i in positions.iter().filter(|&&i| self.layout.keys[i] != 0) {
                let mut cost = 0;
                if home != Some(i) {
                    cost += weights.off_home[finger];
                }
                if indices.is_bottom_row[i] {
                    cost += weights.bottom_row[finger];
                }
                self.usage_costs[index.number(self.layout.keys[i])] = cost as f32;
            }
        }

        // The finger that types each character after each other one
        let fingers = &self.fingers;
        self.typing_fingers.clear();
        for previous in 0..len as u8 {
            let keys = (0..len as u8).map(|c| self.keys.get(previous, c));
            self.typing_fingers
                .extend(keys.map(|key| fingers[key as usize]));
        }
        let finger = |a: u8, b: u8| self.typing_fingers[a as usize * len + b as usize] as usize;

        for &(p, o) in &self.search.common_pairs {
            let pair = index.pair_number((p, o));
            let rows = pair * stride..(pair + 1) * stride;
            let estimates = &mut self.estimates[rows.clone()];
            estimates.fill(0.0);

            let counts = &self.weighed_pairs[rows.clone()];
            add_products(estimates, counts, &self.key_costs);
            let bigrams = &self.bigrams_with_key[rows];
            add_products(estimates, bigrams, &self.pinky_ring_costs);

            let mut by_finger = [0.0; FINGER_ROW];
            let mut add = |place: usize, a: usize, b: usize, count: f32| {
                let i = (place * (NO_FINGER + 1) + a) * (NO_FINGER + 1) + b;
                let scores = &self.search.scores_by_finger[i];
                for (total, score) in by_finger.iter_mut().zip(scores) {
                    *total += count * score;
                }
            };
            let [first, second, third] = &index.common_windows;
            for &Window {
                others: [a, b],
                count,
            } in first.get(pair)
            {
                add(0, finger(o, a), finger(a, b), count);
            }
            for &Window {
                others: [a, b],
                count,
            } in second.get(pair)
            {
                add(1, finger(a, p), finger(o, b), count);
            }
            for &Window {
                others: [a, b],
                count,
            } in third.get(pair)
            {
                add(2, finger(a, b), finger(b, p), count);
            }
            let count = index.context_counts.pair((p, o)) as f32;
            let keys = index.chars.iter().zip(&self.usage_costs);
            for (estimate, (&key, usage_cost)) in estimates.iter_mut().zip(keys) {
                *estimate += by_finger[fingers[key as usize] as usize] + count * usage_cost;
            }
        }
    }

    /// Updates the counts for [`Self::estimate`] of pairs next to these keys, by the keys' numbers.
    fn weigh_pairs_with(&mut self, keys: impl Iterator<Item = usize> + Clone) {
        let index = &self.search.index;
        let stride = self.search.key_stride();
        let [r1, r2, r3] = self.pair_weights.ratios();

        for &pair in &self.search.common_pairs {
            let pair = index.pair_number(pair);
            let with_key = &self.pairs_with_key[pair * index.size()..][..index.size()];
            for key in keys.clone() {
                let counts = &with_key[key];
                let both = |d: usize| (counts[d] + counts[4 + d]) as f32;
                let i = pair * stride + key;
                self.bigrams_with_key[i] = both(0);
                self.weighed_pairs[i] = both(0) + both(1) * r1 + both(2) * r2 + both(3) * r3;
            }
        }
    }

    /// Estimates the gain of typing a pair with a different key.
    #[inline]
    fn estimated_gain(&self, pair: Pair, new_key: u8) -> f32 {
        let index = &self.search.index;
        let estimates = &self.estimates[index.pair_number(pair) * self.search.key_stride()..];
        let old_key = self.keys.get(pair.0, pair.1);

        estimates[index.number(new_key)] - estimates[index.number(old_key)]
    }

    /// Estimates the gain of changes to rules or swaps.
    fn estimated_change(&self, changes: &[Change]) -> f32 {
        let moves = self.moves(changes);
        moves
            .iter()
            .map(|m| self.estimated_gain(m.pair, m.new_key))
            .sum()
    }

    /// Changes the rules and swaps that are estimated to be the best improvements, if they are.
    /// Returns whether anything changed.
    ///
    /// When there is no room for another rule or swap, the one that seems to be missed the least is
    /// replaced.
    fn improve_by_estimate(&mut self, max_candidates: usize) -> bool {
        self.estimate();

        let mut candidates = Candidates {
            max: max_candidates,
            changes: std::mem::take(&mut self.candidate_changes),
        };
        candidates.changes.clear();
        self.add_rule_candidates(&mut candidates);
        self.add_swap_candidates(&mut candidates);

        let mut changed = false;
        for (_, changes) in &candidates.changes {
            let changes = match changes {
                [Some(change), None] => &[*change][..],
                [Some(first), Some(second)] => &[*first, *second],
                _ => continue,
            };
            if self.are_possible(changes) && self.gain(changes) > 0 {
                self.apply(changes);
                changed = true;
            }
        }
        self.candidate_changes = candidates.changes;
        changed
    }

    fn add_rule_candidates(&self, candidates: &mut Candidates) {
        let Some(max_rules) = self.search.max_rules else {
            return;
        };
        let has_room = self.rules.non_repeat_rules() < max_rules;
        let uses_slot = |(key, from): (usize, u8)| {
            self.rules.magic[key][from as usize].is_some_and(|to| to != from)
        };
        let removals = self
            .rule_slots()
            .filter(|slot| uses_slot(*slot))
            .map(|(key, from)| {
                let removal = Change::Rule(RuleChange {
                    key,
                    from,
                    to: None,
                });
                (self.estimated_change(&[removal]), from, removal)
            })
            .collect::<Vec<_>>();
        let best_removal = |other_than: u8| {
            let others = removals.iter().filter(|(_, from, _)| *from != other_than);
            others.max_by(|a, b| a.0.total_cmp(&b.0))
        };

        for changes in self.rule_moves() {
            candidates.push(self.estimated_change(&changes), changes.map(Some));
        }

        for (key, from) in self.rule_slots() {
            let current = self.rules.magic[key][from as usize];
            let removal_gain = current.map_or(0.0, |to| {
                let without_rule = self.rules.swapped.get(from, to);
                self.estimated_gain((from, to), without_rule)
            });
            if current.is_some() {
                let to = None;
                let change = Change::Rule(RuleChange { key, from, to });
                candidates.push(removal_gain, [Some(change), None]);
            }

            for to in self.outputs(from).filter(|to| Some(*to) != current) {
                let change = RuleChange {
                    key,
                    from,
                    to: Some(to),
                };
                if !self.rules.is_unambiguous(change) {
                    continue;
                }

                let gain = removal_gain + self.estimated_gain((from, to), self.magic_key(key));
                let change = Change::Rule(change);
                if to == from || has_room || uses_slot((key, from)) {
                    candidates.push(gain, [Some(change), None]);
                } else if let Some((removal_gain, _, removal)) = best_removal(from) {
                    candidates.push(gain + removal_gain, [Some(*removal), Some(change)]);
                }
            }
        }
    }

    fn add_swap_candidates(&self, candidates: &mut Candidates) {
        let Some(max_swaps) = self.search.max_swaps else {
            return;
        };
        let has_room = self.rules.swaps.len() < max_swaps;
        let removals = self.rules.swaps.iter().map(|&swap| {
            let removal = Change::RemoveSwap(swap);
            (self.estimated_change(&[removal]), swap, removal)
        });
        let removals = removals.collect::<Vec<_>>();
        let best_removal = removals.iter().max_by(|a, b| a.0.total_cmp(&b.0));
        for (gain, _, removal) in &removals {
            candidates.push(*gain, [Some(*removal), None]);
        }

        // The most any removal can add to the gain of a swap
        let highest_removal = best_removal.map_or(0.0, |(gain, ..)| gain.max(0.0));
        let stride = self.search.key_stride();
        for possible in self.possible_swaps.iter() {
            let PossibleSwap {
                swap,
                pairs,
                keys: [a, b],
            } = *possible;
            let [first, second] = pairs.map(|pair| &self.estimates[pair as usize * stride..]);
            let (a, b) = (a as usize, b as usize);
            let gain = first[b] - first[a] + second[a] - second[b];
            // Being typed with a magic key only makes the gain different, so check that later
            let is_moved = |c: u8| self.keys.get(swap.after, c) != c;
            if !candidates.has_place(gain + highest_removal) && !swap.keys.into_iter().any(is_moved)
            {
                continue;
            }

            let gain = [0, 1]
                .into_iter()
                .filter(|i| {
                    let pair = (swap.after, swap.keys[*i]);
                    self.rules.swapped.get(pair.0, pair.1) == self.keys.get(pair.0, pair.1)
                })
                .map(|i| self.estimated_gain((swap.after, swap.keys[i]), swap.keys[1 - i]))
                .sum::<f32>();
            let change = Change::AddSwap(swap);

            let mut overlapping = removals
                .iter()
                .filter(|(_, other, _)| other.overlaps(&swap));
            match (overlapping.next(), overlapping.next()) {
                (None, _) if has_room => candidates.push(gain, [Some(change), None]),
                (None, _) => {
                    if let Some((removal_gain, _, removal)) = best_removal {
                        candidates.push(gain + removal_gain, [Some(*removal), Some(change)]);
                    }
                }
                // This doesn't have the right estimate for a key that is in both of them
                (Some((removal_gain, other, removal)), None) if *other != swap => {
                    candidates.push(gain + removal_gain, [Some(*removal), Some(change)]);
                }
                _ => {}
            }
        }
    }

    /// Whether these changes can still be made after others have been.
    fn are_possible(&self, changes: &[Change]) -> bool {
        let mut rules = self.rules.clone();

        for &change in changes {
            let is_possible = match change {
                Change::Rule(change @ RuleChange { key, from, to }) => {
                    rules.magic[key][from as usize] != to && rules.is_unambiguous(change)
                }
                Change::RemoveSwap(swap) => rules.swaps.contains(&swap),
                Change::AddSwap(swap) => !rules.swaps.iter().any(|other| other.overlaps(&swap)),
            };
            if !is_possible {
                return false;
            }
            rules.apply(change);
        }

        let max_rules = self.search.max_rules;
        let max_swaps = self.search.max_swaps;
        max_rules.is_none_or(|max| rules.non_repeat_rules() <= max)
            && max_swaps.is_none_or(|max| rules.swaps.len() <= max)
    }

    /// How much the score would improve. [`Self::measure_distances`] must have been called since
    /// the last swap.
    ///
    /// Every pair of characters in `changes` moves from one key to another. An n-gram of keys is
    /// affected if it has one of those keys in it, and how much its count changes only depends on
    /// how often the pair occurs next to the characters that the other keys stand for there.
    fn gain(&mut self, changes: &[Change]) -> i64 {
        self.gain_of_moves(&self.moves(changes))
    }

    /// See [`Self::gain`].
    fn gain_of_moves(&mut self, moves: &[Move]) -> i64 {
        if moves.is_empty() {
            return 0;
        }

        match self.trigram_gain(moves) {
            Some(gain) => gain + self.pair_gain(moves) + self.usage_gain(moves),
            None => self.gain_from_counts(moves),
        }
    }

    /// The gain from fingers being off home or on the bottom row more or less often.
    fn usage_gain(&self, moves: &[Move]) -> i64 {
        let weights = &self.search.analyzer.weights;
        let context_counts = &self.search.index.context_counts;
        let indices = &self.layout.usage_indices;
        let mut gain = 0;

        let mut is_done = [false; NO_FINGER + 1];
        is_done[NO_FINGER] = true;
        for key in moves.iter().flat_map(|m| [m.old_key, m.new_key]) {
            let finger = self.fingers[key as usize] as usize;
            if std::mem::replace(&mut is_done[finger], true) {
                continue;
            }

            let keys = indices.per_finger[finger].iter().map(|&i| {
                let key = self.layout.keys[i];
                (key, self.data.get_char_u(key), indices.is_bottom_row[i])
            });
            let after = keys.clone().map(|(key, count, is_bottom_row)| {
                let change = |m: &Move| match m.sign(key) {
                    0 => 0,
                    sign => sign * context_counts.pair(m.pair),
                };
                (count + moves.iter().map(change).sum::<i64>(), is_bottom_row)
            });
            let before = keys.map(|(_, count, is_bottom_row)| (count, is_bottom_row));

            gain += weights.finger_usage(finger, after) - weights.finger_usage(finger, before);
        }

        gain
    }

    /// The gain from finger speed, stretches and pinky-ring bigrams.
    fn pair_gain(&self, moves: &[Move]) -> i64 {
        let index = &self.search.index;
        let weights = &self.search.analyzer.config_weights;
        let size = index.size();
        let pair_amount = index.pair_amount();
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
        if !self.frequent.is_grouped {
            self.group_frequent_trigrams();
        }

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
            previous_keys,
        } = scratch;
        // Trigrams that are less frequent than this don't matter when they only become less frequent
        let needed = sorted
            .get(precision.saturating_add(spare_trigrams(precision)))
            .map_or(1, |(_, count)| *count as u32);
        let mut gain = 0;
        let mut no_longer_selected = 0;
        let mut changed_needed = 0;

        let has_scores = self.groups_have_scores;
        let mut visit = |old: &KeyTrigram, change: i64| {
            if change == 0 {
                return;
            }

            let i = trigram_index(old.keys, len) as u32;
            let score = match has_scores {
                true => old.score as i64,
                false => self.trigram_score(old.keys),
            };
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
        // by the key before it.
        let is_moved = |key: u8| moves.iter().any(|m| m.old_key == key || m.new_key == key);
        let is_new = |key: u8| moves.iter().any(|m| m.new_key == key);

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

        previous_keys.clear();
        for m in moves {
            for key in self.typing_keys(m.pair.0) {
                if !previous_keys.contains(&key) {
                    previous_keys.push(key);
                }
            }
        }
        for &previous in previous_keys.iter() {
            for_each_moved(moves, |key| {
                let pair = previous as usize * len + key as usize;

                for t in self.frequent.by_end.get(pair..pair + 1) {
                    if !is_moved(t.keys[0]) {
                        visit(t, self.count_change(t.keys, moves));
                    }
                }
                if !is_moved(previous) {
                    for t in self.frequent.by_start.get(pair..pair + 1) {
                        if !(is_moved(t.keys[2]) && previous_keys.contains(&key)) {
                            visit(t, self.count_change(t.keys, moves));
                        }
                    }
                }
            });
        }

        // Trigrams that aren't frequent now, but could be with one of the pairs added. If pairs move
        // to the same key, they can add to the same place.
        let same_key = |m: &Move| moves.iter().filter(|n| n.new_key == m.new_key).count();
        let bound = bound / moves.iter().map(same_key).max().unwrap_or(1) as i64;
        let bound = bound.max(1);

        let mut added = Vec::new();
        let mut add = |keys: [u8; 3]| {
            let i = trigram_index(keys, len);
            let count = self.data.trigrams[i];
            if count < self.frequent.bound && !added.contains(&i) {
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
        let new_typing_keys = |c: u8| {
            let moved = moves.iter().filter(move |m| m.pair.1 == c);
            self.typing_keys(c).chain(moved.map(|m| m.new_key))
        };
        for m in moves {
            let (p, o) = m.pair;
            if index.context_counts.pair(m.pair) < bound {
                continue;
            }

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
                for first in new_typing_keys(p) {
                    add([first, m.new_key, new_key((o, c))]);
                }
            }
            for &([a, ..], count) in index.trigrams[1].get(m.pair) {
                if count < bound {
                    break;
                }
                for first in new_typing_keys(a) {
                    add([first, new_key((a, p)), m.new_key]);
                }
            }
            // Keys that type multiple characters can add up while each of those is below the bound
            let with_multiple =
                (0..len as u8).filter(|key| !self.moved_to[*key as usize].is_empty());
            for first in with_multiple.chain(moves.iter().map(|m| m.new_key)) {
                for second in new_typing_keys(p) {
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
        match self.key_outputs.get(previous, key) {
            UNUSED => None,
            c => Some(c),
        }
    }

    /// All keys that type this character after some other one.
    fn typing_keys(&self, c: u8) -> impl Iterator<Item = u8> {
        let moved = self.moved_from[c as usize].iter();
        std::iter::once(c).chain(moved.map(|(_, key)| *key))
    }

    /// How often `[u, v, w]` occurs with `u` being typed with `key`.
    fn count_after_key(&self, key: u8, u: u8, v: u8, w: u8) -> i64 {
        let index = &self.search.index;
        let moved = self.moved_from[u as usize].iter();

        if key == u {
            let with_other_keys = moved.map(|&(p, _)| index.window((p, u), v, w)).sum::<i64>();
            index.trigram([u, v, w]) - with_other_keys
        } else {
            moved
                .filter(|(_, other)| *other == key)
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
        let with_own_key = match (x as usize) < index.len() && self.keys.get(x, p) == y {
            true => self.count_after_key(x, x, p, o),
            false => 0,
        };
        let with_others = self.moved_to[x as usize]
            .iter()
            .filter(|(_, a)| self.keys.get(*a, p) == y)
            .map(|&pair| index.window(pair, p, o))
            .sum::<i64>();

        with_own_key + with_others
    }

    /// Changes rules, and updates the counts.
    fn apply(&mut self, changes: &[Change]) {
        let moves = self.moves(changes);
        self.apply_moves(&moves);

        for &change in changes {
            self.rules.apply(change);
        }
    }

    /// Types pairs with different keys, and updates the counts.
    fn apply_moves(&mut self, moves: &[Move]) {
        let index = &self.search.index;
        let size = index.size();
        if self.counts_pairs {
            move_pairs(index, moves, &mut self.pairs_with_key);
        }

        if self.counts_pairs && self.candidates.is_some() {
            let keys = moves.iter().flat_map(|m| [m.old_key, m.new_key]);
            let index = &self.search.index;
            let mut numbers = keys.map(|key| index.number(key)).collect::<Vec<_>>();
            numbers.sort_unstable();
            numbers.dedup();
            self.weigh_pairs_with(numbers.into_iter());
        }

        self.change_counts(moves);

        let index = &self.search.index;
        let len = self.data.len();
        for &(c, count) in &self.changes.chars {
            self.data.chars[c as usize] += count;
        }
        for &i in &self.changes.changed_pairs {
            let change = self.changes.pairs[i as usize];
            let (a, b) = (i as usize / len, i as usize % len);
            if self.counts_pairs && index.has_number(a as u8) && index.has_number(b as u8) {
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
        let mut changed_trigrams = std::mem::take(&mut self.changes.changed_trigrams);
        changed_trigrams.retain(|&i| {
            let change = std::mem::take(&mut self.changes.trigrams[i as usize]);
            self.data.trigrams[i as usize] += change as i64;
            change != 0
        });
        self.update_frequent_trigrams(&changed_trigrams);

        self.changes.changed_trigrams = changed_trigrams;
        self.changes.clear();
    }

    /// Updates the trigrams that are frequent after the counts of these have changed.
    fn update_frequent_trigrams(&mut self, changed: &[u32]) {
        let bound = self.frequent.bound;
        let counts = &self.data.trigrams;

        let mut changed = changed
            .iter()
            .map(|&i| (i, counts[i as usize]))
            .filter(|(_, count)| *count >= bound)
            .collect::<Vec<_>>();
        changed.sort_unstable_by_key(|&(i, count)| (std::cmp::Reverse(count), i));

        let mut changed = changed.into_iter().peekable();
        let mut sorted = Vec::with_capacity(self.frequent.sorted.len() + changed.len());
        for &unchanged in &self.frequent.sorted {
            if counts[unchanged.0 as usize] == unchanged.1 {
                while let Some(t) = changed.next_if(|t| is_before(*t, unchanged)) {
                    sorted.push(t);
                }
                sorted.push(unchanged);
            }
        }
        sorted.extend(changed);
        self.frequent.sorted = sorted;

        self.frequent.is_grouped = false;

        if self.lowest_needed_count() < bound {
            self.find_frequent_trigrams();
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
        self.frequent.is_grouped = false;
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
                score: match self.groups_have_scores {
                    true => self.trigram_score(keys) as i32,
                    false => 0,
                },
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
        frequent.is_grouped = true;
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

    fn set_key(&mut self, pair: Pair, key: u8) {
        let (previous, c) = pair;
        let old_key = self.keys.get(previous, c);

        if self.key_outputs.get(previous, old_key) == c {
            self.key_outputs.set((previous, old_key), UNUSED);
        }
        self.key_outputs.set((previous, key), c);
        self.keys.set(pair, key);

        if old_key != c {
            self.moved_from[c as usize].retain(|moved| *moved != (previous, old_key));
            self.moved_to[old_key as usize].retain(|moved| *moved != pair);
        }
        if key != c {
            self.moved_from[c as usize].push((previous, key));
            self.moved_to[key as usize].push(pair);
        }
    }

    /// Changes keys and adds the effect on the counts to [`Self::changes`].
    fn change_counts(&mut self, moves: &[Move]) {
        for m in moves {
            self.set_key(m.pair, m.new_key);
            self.move_pair(m.pair, m.old_key);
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
    /// different. Much slower, but it doesn't matter how many trigrams change.
    fn gain_from_counts(&mut self, moves: &[Move]) -> i64 {
        self.change_counts(moves);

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

        let indices = &self.layout.usage_indices;
        for finger in 0..NO_FINGER {
            let usage = |changes: &[(u8, i64)]| {
                let keys = indices.per_finger[finger].iter().map(|&i| {
                    let key = self.layout.keys[i];
                    let changes = changes.iter().filter(|(c, _)| *c == key);
                    let change = changes.map(|(_, change)| change).sum::<i64>();
                    (self.data.get_char_u(key) + change, indices.is_bottom_row[i])
                });
                self.search.analyzer.weights.finger_usage(finger, keys)
            };
            gain += usage(&self.changes.chars) - usage(&[]);
        }

        let precision = self.search.analyzer.trigram_precision;
        let score = |changes: Option<&[i32]>| {
            let mut trigrams = (0..)
                .zip(&self.data.trigrams)
                .map(|(i, count)| (i, count + changes.map_or(0, |c| c[i as usize] as i64)))
                .filter(|(_, count)| *count != 0)
                .collect::<Vec<TrigramCount>>();
            if precision < trigrams.len() {
                trigrams.select_nth_unstable_by_key(precision, |&(i, count)| {
                    (std::cmp::Reverse(count), i)
                });
            }
            trigrams
                .iter()
                .take(precision)
                .map(|&(i, count)| self.trigram_score(trigram(i as usize, len)) * count)
                .sum::<i64>()
        };
        gain += score(Some(&self.changes.trigrams)) - score(None);

        for m in moves.iter().rev() {
            self.set_key(m.pair, m.old_key);
        }
        self.changes.clear();

        gain
    }
}

impl KeyTable {
    /// What has to move to turn this table into the other one.
    fn moves_to(&self, other: &Self) -> Vec<Move> {
        let keys = self.keys().iter().zip(other.keys()).enumerate();

        keys.filter(|(_, (old_key, new_key))| old_key != new_key)
            .map(|(i, (&old_key, &new_key))| Move {
                pair: ((i / self.len()) as u8, (i % self.len()) as u8),
                old_key,
                new_key,
            })
            .collect()
    }
}

/// How many trigrams after the selected ones to keep track of, for when selected ones become less
/// frequent.
fn spare_trigrams(trigram_precision: usize) -> usize {
    trigram_precision / 3 + 64
}

/// Updates how often pairs are next to each key after typing these pairs with a different one.
fn move_pairs(index: &RuleIndex, moves: &[Move], pairs_with_key: &mut [BothWays]) {
    for m in moves {
        let together = &index.pairs_together[index.pair_number(m.pair) * index.pair_amount()..];
        let (old, new) = (index.number(m.old_key), index.number(m.new_key));

        for (with_key, counts) in pairs_with_key.chunks_exact_mut(index.size()).zip(together) {
            for (i, count) in counts.iter().enumerate() {
                with_key[old][i] -= count;
                with_key[new][i] += count;
            }
        }
    }
}

/// Adds each row of the table to the totals, multiplied by the factor for that row. The length of the
/// rows has to be a multiple of 8.
///
/// Going over all rows for 8 columns at a time means those totals don't have to be written to memory
/// after every row, which is what this would be waiting for otherwise.
fn add_products(totals: &mut [f32], factors: &[f32], table: &[f32]) {
    let stride = totals.len();

    for (block, totals) in totals.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let mut sums = [0.0; 8];
        for (factor, row) in factors.iter().zip(table.chunks_exact(stride)) {
            for (sum, value) in sums.iter_mut().zip(&row.as_chunks::<8>().0[block]) {
                *sum += factor * value;
            }
        }
        for (total, sum) in totals.iter_mut().zip(sums) {
            *total += sum;
        }
    }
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

    /// Only does one round, so tests don't take too long.
    fn search(layout: &Layout, max_rules: Option<usize>, max_swaps: Option<usize>) -> MagicSearch {
        MagicSearch {
            rounds: 1,
            ..MagicSearch::new(
                test_util::monkeyracer_analyzer(),
                layout,
                max_rules,
                max_swaps,
            )
            .unwrap()
        }
    }

    fn opal_with_two_magic_keys() -> Layout {
        let mut layout = serde_json::to_value(test_util::opal()).unwrap();
        layout["layers"]["main"][2] = "q v c m x  l h &two z j".into();
        serde_json::from_value(layout).unwrap()
    }

    /// Neon with a magic key, which also types one of the chiral letters after an `a`.
    fn neon_with_magic() -> Layout {
        let mut layout = serde_json::to_value(test_util::neon()).unwrap();
        layout["layers"]["main"][2] = "p m b e &mgc  ' l , . ;".into();
        layout["magic"] = serde_json::json!({ "mgc": { "a": "y", "y": "e", "l": "l" } });
        layout["adaptive"] = serde_json::json!({ "n": ["t h"] });
        let layout = serde_json::from_value::<Layout>(layout).unwrap();
        assert_eq!(*layout.chiral, ['e', 'y']);
        layout
    }

    fn assert_matches_fresh_analysis(state: &mut State) {
        state.update_layout();
        let analyzer = test_util::monkeyracer_analyzer();
        let layout = Layout::from(state.layout.clone());
        assert_eq!(layout.chiral, state.layout.chiral);

        let context_counts = analyzer.context_counts().unwrap();
        let mapping = context_counts
            .key_mapping(&layout.magic, &layout.adaptive, &layout.chiral)
            .unwrap();
        let mut chiral = ChiralKeys::new(&mapping, &layout.chiral);
        let keys = layout.keys.iter().map(|&c| mapping.get_u(c));
        chiral.set_hands(keys.zip(layout.fingers.iter().copied()));
        chiral.defaults = state.chiral.defaults.clone();
        let keys = KeyTable::new(&mapping, &layout.magic, &layout.adaptive, &chiral);
        let mut fresh = analyzer.with_key_table(
            context_counts,
            mapping,
            &keys,
            &layout.magic,
            &layout.adaptive,
        );
        fresh.trigram_precision = state.search.analyzer.trigram_precision;
        let len = state.data.len();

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

        // Without swaps for keys that aren't in the corpus, the fresh one doesn't have those keys
        if fresh.data.len() == len {
            let mut data = fresh.data;
            data.gen_trigrams = Vec::new();
            assert!(state.data == data);
        }
    }

    fn random_change(state: &State, rng: &mut WyRand) -> Change {
        let mut pick = |chars: &[u8]| chars[rng.generate_range(0..chars.len())];
        let [from, to] = &state.rule_chars;

        loop {
            let searches_swaps = state.search.max_swaps.is_some();
            let searches_rules = state.search.max_rules.is_some();

            match pick(&[0, 1, 2, 3, 4, 5]) {
                0 if searches_swaps && !state.rules.swaps.is_empty() => {
                    let i = pick(&[0, 1, 2, 3, 4, 5, 6, 7]) as usize;
                    let swaps = &state.rules.swaps;
                    return Change::RemoveSwap(swaps[i % swaps.len()]);
                }
                1 | 2 if searches_swaps => {
                    let swap = Swap {
                        after: pick(from),
                        keys: [pick(to), pick(to)],
                    };
                    let letters = state.chiral.letters(256);
                    if swap.keys[0] != swap.keys[1]
                        && state.can_add(&swap)
                        && !swap.keys.iter().any(|key| letters.contains(key))
                    {
                        return Change::AddSwap(swap);
                    }
                }
                3.. if searches_rules => {
                    let change = RuleChange {
                        key: pick(&[0, 1, 2, 3]) as usize % state.rules.magic.len(),
                        from: pick(from),
                        to: Some(pick(to)).filter(|_| pick(&[0, 1, 2, 3]) != 0),
                    };
                    if state.rules.is_unambiguous(change)
                        && state.rules.magic[change.key][change.from as usize] != change.to
                    {
                        return Change::Rule(change);
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether these can happen at the same time.
    fn are_compatible(a: &Change, b: &Change) -> bool {
        match (a, b) {
            (Change::Rule(a), Change::Rule(b)) => a.from != b.from,
            (Change::AddSwap(a), Change::AddSwap(b)) => !a.overlaps(b),
            (Change::RemoveSwap(a), Change::RemoveSwap(b)) => a != b,
            (Change::AddSwap(_), Change::RemoveSwap(_)) => false,
            _ => true,
        }
    }

    fn check_random_changes(mut search: MagicSearch, layout: &Layout) {
        for trigram_precision in [1000, 20, 0, usize::MAX] {
            search.analyzer.trigram_precision = trigram_precision;
            let layout = search.analyzer.fast_layout(layout, &[]);
            let swaps = layout.possible_swaps.clone();
            let mut state = State::new(&search, layout);
            let mut rng = WyRand::new_seed(trigram_precision as u64);
            assert_matches_fresh_analysis(&mut state);

            for i in 0..90 {
                let first = random_change(&state, &mut rng);
                let second = random_change(&state, &mut rng);
                let changes = match i % 3 == 0 && are_compatible(&first, &second) {
                    true => vec![first, second],
                    false => vec![first],
                };

                state.measure_distances();
                let before = state.score();
                let gain = state.gain(&changes);
                let moves = state.moves(&changes);
                assert_eq!(state.gain_from_counts(&moves), gain, "{changes:?}");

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

    #[test]
    fn rule_changes_are_exact() {
        let opal = test_util::opal();
        check_random_changes(search(&opal, Some(10), None), &opal);
    }

    #[test]
    fn rule_changes_are_exact_with_two_magic_keys() {
        let layout = opal_with_two_magic_keys();
        check_random_changes(search(&layout, Some(10), None), &layout);
    }

    #[test]
    fn swap_changes_are_exact() {
        // The magic rules stay the same
        let opal = test_util::opal_adaptive();
        check_random_changes(search(&opal, None, Some(4)), &opal);

        // The swaps stay the same
        check_random_changes(search(&opal, Some(10), None), &opal);

        check_random_changes(search(&opal, Some(10), Some(4)), &opal);
    }

    #[test]
    fn changes_are_exact_with_chiral_keys() {
        let neon = test_util::neon();
        check_random_changes(search(&neon, None, Some(4)), &neon);

        let neon = neon_with_magic();
        check_random_changes(search(&neon, Some(10), None), &neon);
        check_random_changes(search(&neon, Some(10), Some(4)), &neon);
    }

    #[test]
    fn chiral_keys_stay_up_to_date() {
        for layout in [test_util::neon(), neon_with_magic()] {
            let search = search(&layout, None, None);
            let basis = search.analyzer.fast_layout(&layout, &[]);
            let swaps = basis.possible_swaps.clone();
            let mut state = State::new(&search, basis);
            let mut rng = WyRand::new_seed(1);
            assert_matches_fresh_analysis(&mut state);

            for _ in 0..40 {
                let saved = state.save();
                let score = state.score();
                let swap = swaps[rng.generate_range(0..swaps.len())];
                state.count_pairs();
                let expected = state.score_with_chiral(swap);
                // Always accepted
                state.try_swap(swap, i64::MIN);
                assert_eq!(state.score(), expected.unwrap_or(score));
                assert_matches_fresh_analysis(&mut state);
                state.improve_defaults();
                assert_matches_fresh_analysis(&mut state);

                // Never accepted
                let score_before = state.score();
                let swap = swaps[rng.generate_range(0..swaps.len())];
                assert!(!state.try_swap(swap, i64::MAX));
                assert_eq!(state.score(), score_before);
                assert_matches_fresh_analysis(&mut state);

                if rng.generate_range(0..2u32) == 0 {
                    state.restore(&saved);
                    assert_eq!(state.score(), score);
                    assert_matches_fresh_analysis(&mut state);
                }
            }
        }
    }

    #[test]
    fn chiral_layouts_end_where_no_swap_improves_the_score() {
        let analyzer = test_util::monkeyracer_analyzer();
        let score = |layout: &FastLayout| {
            let layout = Layout::from(layout.clone());
            let analyzer = analyzer.for_layout(&layout).unwrap();
            let layout = analyzer.fast_layout(&layout, &[]);
            analyzer.initialize_cache(&layout).total_score()
        };

        for (layout, max_rules, max_swaps) in [
            (test_util::neon(), None, None),
            (neon_with_magic(), None, None),
            (neon_with_magic(), Some(3), Some(2)),
        ] {
            let search = MagicSearch {
                min_rule_usage: 0.002,
                min_swap_usage: 0.002,
                rounds: if cfg!(debug_assertions) { 0 } else { 2 },
                ..search(&layout, max_rules, max_swaps)
            };
            let basis = search.analyzer().fast_layout(&layout, &[]);
            let generated = search.generate_seeded(&basis, &[], 1);
            assert_eq!(generated, search.generate_seeded(&basis, &[], 1));
            test_util::assert_valid(&basis, &generated);
            assert_eq!(Layout::from(generated.clone()).chiral, layout.chiral);
            if max_rules.is_none() {
                assert_eq!(generated.magic, layout.magic);
                assert_eq!(generated.adaptive, layout.adaptive);
            }

            let best_score = score(&generated);
            let step = if cfg!(debug_assertions) { 23 } else { 1 };
            for swap in generated.possible_swaps.iter().step_by(step) {
                let mut swapped = generated.clone();
                swapped.swap_pair(swap).unwrap();

                // Otherwise it was one of the chiral keys that moved to the other hand
                if Layout::from(swapped.clone()).chiral == layout.chiral
                    && swapped.keys != generated.keys
                {
                    let right_hand = |key: &u8| {
                        let position = swapped.keys.iter().position(|k| k == key).unwrap();
                        swapped.fingers[position].hand() == Hand::Right
                    };
                    if search
                        .chiral
                        .keys
                        .iter()
                        .all(|[left, right]| !right_hand(left) && right_hand(right))
                    {
                        assert!(score(&swapped) <= best_score, "{swap}");
                    }
                }
            }

            // The score of the search is the same as that of a fresh analysis
            let mut state = State::new(&search, generated.clone());
            if max_rules.is_none() {
                assert_eq!(state.score(), best_score);
                assert!(!state.improve_with_any_swap(&generated.possible_swaps));
            }
        }
    }

    #[test]
    fn chiral_keys_stay_on_their_hand_with_few_free_keys() {
        let neon = test_util::neon();
        let search = search(&neon, None, None);
        let basis = search.analyzer().fast_layout(&neon, &[]);
        let amount = basis.keys.len();

        // Only the y on the left and some keys on the right, and then only both y's
        for free in [vec![0, 5, 6, 7, 8, 9], vec![0, 9]] {
            let pins = (0..amount).filter(|i| !free.contains(i));
            let pins = pins.collect::<Vec<_>>();
            for seed in 0..40 {
                let generated = search.generate_seeded(&basis, &pins, seed);
                assert_eq!(generated.keys[0], basis.keys[0]);
                assert_eq!(*Layout::from(generated).chiral, ['y']);
            }
        }
    }

    #[test]
    fn letters_that_are_not_in_the_corpus_are_fine() {
        let mut layout = serde_json::to_value(neon_with_magic()).unwrap();
        layout["layers"]["main"][0] = "• w d g v  q j u o • é".into();
        layout["magic"] = serde_json::json!({ "mgc": { "é": "é", "a": "•", "•": "a", "l": "l" } });
        layout["adaptive"] = serde_json::json!({ "é": ["t h"], "n": ["é h"] });
        let layout = serde_json::from_value::<Layout>(layout).unwrap();
        assert_eq!(*layout.chiral, ['e', '•']);

        for (max_rules, max_swaps) in [(None, None), (Some(2), None), (None, Some(2))] {
            let search = MagicSearch {
                rounds: 0,
                ..search(&layout, max_rules, max_swaps)
            };
            let basis = search.analyzer().fast_layout(&layout, &[]);
            let generated = search.generate_seeded(&basis, &[], 1);
            assert_eq!(Layout::from(generated.clone()).chiral, layout.chiral);
            let mut state = State::new(&search, basis);
            assert_matches_fresh_analysis(&mut state);
        }
    }

    #[test]
    fn chiral_keys_can_be_pinned() {
        let neon = test_util::neon();
        let search = search(&neon, None, None);
        let basis = search.analyzer().fast_layout(&neon, &[]);

        for seed in 0..5 {
            let generated = search.generate_seeded(&basis, &[0, 9, 33, 34], seed);
            for pin in [0, 9, 33, 34] {
                assert_eq!(generated.keys[pin], basis.keys[pin]);
            }
            let generated = search.generate_seeded(&basis, &[9], seed);
            assert_eq!(generated.keys[9], basis.keys[9]);
            assert_eq!(*Layout::from(generated).chiral, ['y']);
        }
    }

    #[test]
    fn swap_and_rule_changes_are_exact_with_two_magic_keys() {
        let layout = opal_with_two_magic_keys();
        check_random_changes(search(&layout, Some(10), Some(4)), &layout);
    }

    /// Compares every single change, and replacing every rule and swap, with the slow version.
    #[test]
    fn all_gains_are_exact() {
        for trigram_precision in [1000, 100] {
            let mut search = MagicSearch {
                min_rule_usage: 0.0,
                min_swap_usage: 0.0,
                ..search(&test_util::opal(), Some(6), Some(3))
            };
            search.analyzer.trigram_precision = trigram_precision;
            let layout = search.analyzer.fast_layout(&test_util::opal(), &[]);
            let swaps = layout.possible_swaps.clone();
            let mut state = State::new(&search, layout);
            state.climb(&swaps);
            state.measure_distances();
            assert_eq!(state.rules.non_repeat_rules(), 6);
            assert_eq!(state.rules.swaps.len(), 3);

            let slots = state.rule_slots().collect::<Vec<_>>();
            let removed_rules = slots
                .iter()
                .filter(|(key, from)| state.rules.magic[*key][*from as usize].is_some())
                .map(|&(key, from)| RuleChange {
                    key,
                    from,
                    to: None,
                })
                .collect::<Vec<_>>();
            let removed_swaps = state.rules.swaps.clone();

            let mut fast = 0;
            let mut total = 0;
            let mut check = |changes: &[Change]| {
                let moves = state.moves(changes);
                total += 1;
                fast += state.trigram_gain(&moves).is_some() as usize;
                let expected = state.gain_from_counts(&moves);
                assert_eq!(state.gain(changes), expected, "{changes:?}");
            };

            let step = if cfg!(debug_assertions) { 41 } else { 1 };
            let outputs = search.layout_chars.iter().copied();
            let outputs = outputs
                .filter(|c| (*c as usize) < search.index.len())
                .map(Some)
                .chain([None])
                .collect::<Vec<_>>();
            for (i, &(key, from)) in slots.iter().enumerate() {
                for (j, &to) in outputs.iter().enumerate() {
                    if (i * 31 + j) % step != 0 {
                        continue;
                    }
                    let change = RuleChange { key, from, to };
                    check(&[Change::Rule(change)]);
                    let removal = removed_rules[(i + j) % removed_rules.len()];
                    if removal.from != from {
                        check(&[Change::Rule(removal), Change::Rule(change)]);
                    }
                }
            }

            let possible_swaps = {
                let state = State::new(
                    &search,
                    search.analyzer.fast_layout(&test_util::opal(), &[]),
                );
                state.possible_swaps.clone()
            };
            assert!(possible_swaps.len() > 5_000, "{}", possible_swaps.len());
            for (i, possible) in possible_swaps.iter().enumerate().step_by(step * 5) {
                let swap = possible.swap;
                let removal = removed_swaps[i % removed_swaps.len()];
                if !removed_swaps.iter().any(|other| other.overlaps(&swap)) {
                    check(&[Change::AddSwap(swap)]);
                }
                let overlaps = |other: &&Swap| **other != removal && other.overlaps(&swap);
                if removal != swap && removed_swaps.iter().find(overlaps).is_none() {
                    check(&[Change::RemoveSwap(removal), Change::AddSwap(swap)]);
                }
            }

            assert!(fast * 100 > total * 98, "{fast} of {total}");
        }
    }

    #[test]
    fn the_best_changes_have_the_best_estimates() {
        let search = search(&test_util::opal(), Some(6), Some(3));
        let basis = search.analyzer.fast_layout(&test_util::opal(), &[]);

        for seed in 0..5 {
            let layout = basis.random_with_pins_from(&[], &mut WyRand::new_seed(seed));
            let mut state = State::new(&search, layout);
            state.measure_distances();
            state.estimate();

            let new_candidates = || Candidates {
                max: DEFAULT_CANDIDATES,
                changes: Vec::new(),
            };
            let mut rules = new_candidates();
            state.add_rule_candidates(&mut rules);
            let mut swaps = new_candidates();
            state.add_swap_candidates(&mut swaps);

            let slots = state.rule_slots().collect::<Vec<_>>();
            let all_rules = slots.iter().flat_map(|&(key, from)| {
                let outputs = state.outputs(from).map(Some);
                outputs.map(move |to| Change::Rule(RuleChange { key, from, to }))
            });
            let all_rules = all_rules.collect::<Vec<_>>();
            let possible = state.possible_swaps.iter();
            let all_swaps = possible
                .map(|p| Change::AddSwap(p.swap))
                .collect::<Vec<_>>();

            for (all, candidates) in [(&all_rules, rules), (&all_swaps, swaps)] {
                let mut best = |changes: &[Change]| {
                    let gains = changes.iter().map(|change| state.gain(&[*change]));
                    gains.max().unwrap()
                };
                let candidates = candidates.changes.iter();
                let candidates = candidates
                    .flat_map(|(_, changes)| *changes)
                    .flatten()
                    .collect::<Vec<_>>();
                let (found, highest) = (best(&candidates), best(all));
                assert!(highest > 0);
                assert!(found * 10 >= highest * 9, "{found} of {highest}");
            }

            // With some rules and swaps, so characters are typed with different keys
            assert!(state.improve_by_estimate(DEFAULT_CANDIDATES));
            state.estimate();
            let (mut error, mut total) = (0.0, 0.0);
            for change in all_rules.into_iter().chain(all_swaps) {
                if matches!(change, Change::AddSwap(swap) if !state.can_add(&swap)) {
                    continue;
                }
                let gain = state.gain(&[change]) as f32;
                error += (state.estimated_change(&[change]) - gain).abs();
                total += gain.abs();
            }
            assert!(error < total * 0.06, "{}", error / total);
        }
    }

    #[test]
    fn restoring_undoes_every_change() {
        for layout in [opal_with_two_magic_keys(), test_util::opal_adaptive()] {
            let search = search(&layout, Some(10), Some(4));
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
                if let [_, _] = *state.rules.magic {
                    for from in state.rule_chars[0].clone().iter().copied() {
                        let [a, b] = [0, 1].map(|key| state.rules.magic[key][from as usize]);
                        for (key, to) in [(0, None), (1, None), (0, b), (1, a)] {
                            state.apply(&[Change::Rule(RuleChange { key, from, to })]);
                        }
                    }
                }
                for _ in 0..5 {
                    let change = random_change(&state, &mut rng);
                    state.apply(&[change]);
                }
                state.perturb(&swaps, 3, &mut rng);
                state.restore(&saved);

                assert_eq!(state.score(), score);
                assert_eq!(state.rules.swaps, saved.rules.swaps);
                assert_matches_fresh_analysis(&mut state);
            }
        }
    }

    #[test]
    fn ends_where_no_single_change_improves_the_score() {
        // Limits for rules and swaps, swaps per update and the minimum usage of rules and swaps
        for (max_rules, max_swaps, swaps_per_update, min_usage) in [
            (Some(4), None, 0, 0.0),
            (Some(4), None, 0, 0.001),
            (Some(4), None, 1, 0.001),
            (Some(4), None, 4, 0.0),
            (None, Some(3), 0, 0.002),
            (Some(4), Some(3), 0, 0.002),
        ] {
            let opal = match max_swaps {
                Some(_) => test_util::opal_adaptive(),
                None => test_util::opal(),
            };
            let search = MagicSearch {
                swaps_per_update,
                min_rule_usage: min_usage,
                min_swap_usage: min_usage,
                rounds: if cfg!(debug_assertions) { 0 } else { 1 },
                ..search(&opal, max_rules, max_swaps)
            };
            let basis = search.analyzer().fast_layout(&opal, &[]);
            let generated = search.generate_seeded(&basis, &[], 1);
            assert_eq!(generated, search.generate_seeded(&basis, &[], 1));
            test_util::assert_valid(&basis, &generated);

            let analyzer = test_util::monkeyracer_analyzer()
                .with_rules(&generated.magic, &generated.adaptive)
                .unwrap();
            let cache = analyzer.initialize_cache(&generated);
            let score = cache.total_score();
            let swaps = generated.possible_swaps.clone();
            let (swap, _) =
                analyzer.best_swap_cached(&mut generated.clone(), &cache, &swaps, Some(score));
            assert_eq!(swap, None);

            let mut state = State::new(&search, generated.clone());
            state.try_all_rules();
            let get_u = |c| analyzer.mapping.get_u(c);
            if max_rules.is_some() {
                assert_eq!(generated.magic[0].non_repeat_rules(), 4);
                for (&from, &to) in &generated.magic[0].rules {
                    state.apply(&[Change::Rule(RuleChange {
                        key: 0,
                        from: get_u(from),
                        to: Some(get_u(to)),
                    })]);
                }
            } else {
                assert_eq!(generated.magic, opal.magic);
            }
            if let Some(max_swaps) = max_swaps {
                assert_eq!(generated.adaptive.values().flatten().count(), max_swaps);
                for (&after, swaps) in generated.adaptive.iter() {
                    for swap in swaps {
                        state.apply(&[Change::AddSwap(Swap {
                            after: get_u(after),
                            keys: [get_u(swap[0]), get_u(swap[1])],
                        })]);
                    }
                }
            }
            state.update_table();
            assert_eq!(state.score(), score);

            state.measure_distances();
            for (key, from) in state.rule_slots() {
                assert_eq!(state.best_change(key, from), None);
            }
            assert!(!state.replace_rule());

            for swap in state.rules.swaps.clone() {
                assert!(state.gain(&[Change::RemoveSwap(swap)]) <= 0);
            }
            assert!(!state.replace_swap());
        }
    }

    #[test]
    fn ends_with_every_rule_on_the_best_magic_key() {
        let layout = opal_with_two_magic_keys();
        for candidates in [None, Some(DEFAULT_CANDIDATES)] {
            let search = MagicSearch {
                candidates,
                ..search(&layout, Some(5), None)
            };
            let basis = search.analyzer.fast_layout(&layout, &[]);

            for seed in 0..8 {
                let layout = basis.random_with_pins_from(&[], &mut WyRand::new_seed(seed));
                let swaps = layout.possible_swaps.clone();
                let mut state = State::new(&search, layout);
                state.climb(&swaps);
                state.finish(&swaps);
                assert_matches_fresh_analysis(&mut state);

                state.measure_distances();
                assert!(!state.rule_moves().is_empty());
                for changes in state.rule_moves() {
                    assert!(state.are_possible(&changes));
                    assert!(state.gain(&changes) <= 0, "{changes:?}");
                }
                for (key, from) in state.rule_slots() {
                    assert_eq!(state.best_change(key, from), None);
                }
            }
        }
    }

    #[test]
    fn respects_limits_and_pins() {
        for limit in [0, 1] {
            let opal = test_util::opal();
            let search = MagicSearch {
                rounds: 0,
                ..search(&opal, Some(limit), Some(limit))
            };
            let opal = search.analyzer().fast_layout(&opal, &[]);
            let generated = search.generate_seeded(&opal, &[2, 10], 3);

            assert_eq!(generated.magic[0].label, "mgc");
            assert_eq!(generated.magic[0].non_repeat_rules(), limit);
            assert_eq!(generated.adaptive.values().flatten().count(), limit);
            assert_eq!(generated.keys[2], opal.keys[2]);
            assert_eq!(generated.keys[10], opal.keys[10]);
        }
    }

    #[test]
    fn characters_that_are_not_in_the_corpus_are_fine() {
        let mut layout = serde_json::to_value(test_util::opal_adaptive()).unwrap();
        layout["layers"]["main"][2] = "q v c m x  l h , z é".into();
        layout["magic"] = serde_json::json!({ "mgc": { "é": "é", "a": "é", "l": "l" } });
        layout["adaptive"] = serde_json::json!({ "é": ["t h"], "n": ["é h"] });
        let layout = serde_json::from_value::<Layout>(layout).unwrap();

        for (max_rules, max_swaps) in [(None, Some(2)), (Some(2), None)] {
            let search = MagicSearch {
                rounds: 0,
                ..search(&layout, max_rules, max_swaps)
            };
            let basis = search.analyzer().fast_layout(&layout, &[]);
            let generated = search.generate_seeded(&basis, &[], 1);
            test_util::assert_valid(&basis, &generated);
        }
    }

    #[test]
    fn searches_swaps_without_a_magic_key() {
        let qwerty = Layout::from(test_util::qwerty().clone());
        let search = search(&qwerty, None, Some(2));
        let qwerty = search.analyzer().fast_layout(&qwerty, &[]);
        let generated = search.generate_seeded(&qwerty, &[], 1);

        assert!(generated.magic.is_empty());
        assert_eq!(generated.adaptive.values().flatten().count(), 2);
    }
}
