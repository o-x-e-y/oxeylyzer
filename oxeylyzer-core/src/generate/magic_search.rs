//! Iterated local search over key positions, magic rules and adaptive swaps at the same time.
//!
//! Good rules depend on where the keys are and the other way around. Positions are improved one
//! swap at a time, and after a number of swaps the rules are updated to fit the new positions.
//!
//! Changing a rule changes the n-gram counts, so every search has its own copy of those. What a
//! change does to the score is looked up from counts in [`RuleIndex`], see [`State::gain`].

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use itertools::Itertools;
use libdof::prelude::{Finger, Hand};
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
        swap_gains::LettersAfter,
        swap_table::{Arrangement, Climbed, Scratch, SwapTable, Swaps},
        trigram_counts::{TrigramCounts, Worth},
        visited::Visited,
    },
    layout::{Layout, PosPair},
    magic::{KeyTable, MagicKey, can_be_in_rule},
};

/// The default limit for magic rules.
pub const DEFAULT_MAX_RULES: usize = 10;
/// The default limit for adaptive swaps.
pub const DEFAULT_MAX_SWAPS: usize = 8;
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

/// How many pairs are estimated at the same time.
const PAIR_CHUNK: usize = 16;

/// The fingers that can have different estimates, for layouts that don't have keys on thumbs.
const COLUMNS_WITHOUT_THUMBS: usize = 8;
/// The same for layouts that do. Two of these are never used, but this is a faster size.
const COLUMNS: usize = 16;

/// Stands for the finger of keys that aren't on the layout.
const NO_FINGER: usize = 10;

/// Searches for key positions, magic rules and adaptive swaps at the same time.
///
/// Layouts to generate from must be made with [`Self::analyzer`]. The generated layouts have the rules
/// and swaps that were found for them.
pub struct MagicSearch {
    analyzer: Oxeylyzer,
    char_total: i64,
    /// See [`State::trigrams`].
    trigrams: TrigramCounts,
    /// See [`State::weighed_key_pairs`].
    weighed_key_pairs: [Box<[i64]>; 2],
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
    /// Which column of [`Self::scores_by_finger`] each finger has. The one for [`NO_FINGER`] is always 0
    /// and comes after the others, so it's not in there.
    columns: [usize; NO_FINGER + 1],
    column_amount: usize,
    /// Trigram scores for each finger that one of the keys can be on, by the place of that key and the
    /// fingers of the other two.
    scores_by_finger: Vec<f32>,
    /// How often each common pair occurs, which are the ones to estimate changes for.
    common_pair_counts: Vec<f32>,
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
    /// Once this is set, a search returns the best layout it found so far.
    pub cancelled: Arc<AtomicBool>,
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
        if !layout.dead.is_empty() {
            return Err(OxeylyzerError::UnsupportedWithDeadKeys(
                "a search for magic rules or adaptive swaps",
            ));
        }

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

        let fast_layout = analyzer.fast_layout(layout, &[]);
        if !SwapTable::is_exact(&analyzer, &fast_layout) {
            return Err(OxeylyzerError::CorpusTooLarge);
        }
        let mut layout_chars = fast_layout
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
        let has_thumbs = fast_layout.fingers.iter().any(|finger| finger.is_thumb());
        let column_amount = match has_thumbs {
            true => COLUMNS,
            false => COLUMNS_WITHOUT_THUMBS,
        };
        let mut columns = [column_amount; NO_FINGER + 1];
        let used_fingers = Finger::FINGERS.into_iter();
        let used_fingers = used_fingers.filter(|finger| has_thumbs || !finger.is_thumb());
        for (column, finger) in used_fingers.enumerate() {
            columns[finger as usize] = column;
        }
        let mut scores_by_finger = vec![0.0; 3 * fingers * fingers * column_amount];
        for (i, row) in scores_by_finger.chunks_exact_mut(column_amount).enumerate() {
            let (place, a, b) = (i / (fingers * fingers), i / fingers % fingers, i % fingers);
            for (own, &column) in columns[..NO_FINGER].iter().enumerate() {
                let [x, y, z] = match place {
                    0 => [own, a, b],
                    1 => [a, own, b],
                    _ => [a, b, own],
                };
                if let Some(score) = row.get_mut(column) {
                    *score = trigram_scores[(x * fingers + y) * fingers + z] as f32;
                }
            }
        }

        let data = &analyzer.data;
        let common_count = data.char_total / RARE_PAIR_FRACTION;
        let letters = chiral.letters(len);
        let index = RuleIndex::new(&context_counts, chars.into(), &letters, common_count);
        let common_pairs = index.common_pairs();
        let common_pair_counts = common_pairs
            .iter()
            .map(|pair| context_counts.pair(*pair) as f32)
            .collect();
        let key_pairs = index.count_key_pairs(data);
        let weighed_key_pairs = weigh_key_pairs(&index, data);
        let trigrams = TrigramCounts::new(
            data.len(),
            data.gen_trigrams.iter().copied(),
            analyzer.trigram_precision,
        );

        Ok(Self {
            index,
            key_pairs,
            char_total: data.char_total,
            trigrams,
            weighed_key_pairs,
            analyzer,
            trigram_scores,
            columns,
            column_amount,
            scores_by_finger,
            common_pair_counts,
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
            cancelled: Arc::default(),
        })
    }

    /// The analyzer to make layouts with. It has the right magic keys, but none of their rules.
    pub fn analyzer(&self) -> &Oxeylyzer {
        &self.analyzer
    }

    /// Whether it looks for better rules or swaps.
    fn can_change_rules(&self) -> bool {
        self.max_rules.is_some() || self.max_swaps.is_some()
    }

    /// How long rows with something for each pair are. They are padded to add up to
    /// [`PAIR_CHUNK`] of them at the same time.
    fn pair_stride(&self) -> usize {
        self.index.pair_amount().next_multiple_of(PAIR_CHUNK)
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
        let swaps = Swaps::from(filtered_swaps(based_on, pins));
        let mut rng = WyRand::new_seed(seed);
        let mut layout = based_on.random_with_pins_from(pins, &mut rng);
        self.put_on_right_hands(&mut layout, pins, &mut rng);

        let mut state = State::new(self, layout);
        state.climb_to_new(&swaps);

        if swaps.is_empty() {
            state.finish(&swaps);
            return state.into_layout();
        }

        let mut best = state.save();
        for _ in 0..self.rounds {
            if state.is_cancelled() {
                return state.into_layout();
            }
            state.perturb(&swaps, self.perturb_swaps, &mut rng);
            // Every state that a climb has been in leads to one that wasn't better than the best
            let is_new = state.climb_to_new(&swaps);

            if is_new && state.score() > best.arrangement.score {
                best = state.save();
            } else {
                state.restore(&best);
            }
        }

        state.finish(&swaps);
        state.into_layout()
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

/// A layout and its rules, with everything that depends on them.
struct State<'a> {
    search: &'a MagicSearch,
    layout: FastLayout,
    table: SwapTable,
    scratch: Scratch,
    arrangement: Arrangement,

    /// How often each key is used with the current rules.
    chars: Box<[i64]>,
    trigrams: TrigramCounts,
    /// The keys for which counts have changed since the last [`Self::update_table`].
    changed_keys: Vec<u8>,
    /// How often pairs of keys are used, weighed for finger speed and stretches, by the numbers of
    /// both keys.
    weighed_key_pairs: [Box<[i64]>; 2],
    /// See [`RuleIndex::pairs_with_char`], but with the keys that characters are typed with. Only up
    /// to date for the first `tracked_pairs`, see [`Self::update_pair_rows`] for the others.
    pairs_with_key: Box<[BothWays]>,
    tracked_pairs: usize,
    /// How often some pairs are next to each key, by the pair and then the key.
    pair_rows: Vec<BothWays>,
    /// See [`Self::find_highest_additions`].
    highest_additions: Box<[i32; 256]>,
    letters_after: LettersAfter,
    /// How often each pair of keys occurs together, by [`RuleIndex::number`].
    key_pairs: Box<[BothWays]>,
    rules: Rules,
    chiral: ChiralKeys,
    /// The key that types each character after each other one, because of `rules`.
    keys: KeyTable,
    /// When each character is not typed with its own key, as what it comes after and the key.
    moved_from: Box<[Vec<(u8, u8)>]>,
    /// All of those pairs.
    moved_pairs: Vec<Pair>,
    /// The characters that rules can start with, and the ones they can type.
    rule_chars: [Arc<[u8]>; 2],
    /// The characters worth trying after each character, a subset of `rule_chars`.
    outputs: Box<[Arc<[u8]>]>,
    /// The swaps worth trying.
    possible_swaps: Arc<[PossibleSwap]>,

    /// Every state that [`Self::climb_to_new`] has been in.
    visited: Visited,
    visited_state: Vec<u8>,

    /// The key positions for which no rule change improves the score, with the current rules.
    settled: Option<Box<[u8]>>,

    pair_weights: PairWeights,
    /// These two are for the key positions at the last [`Self::measure_distances`].
    neighbors: Box<[Vec<Neighbor>]>,
    fingers: Box<[u8]>,
    candidates: Option<usize>,
    /// How much being next to other keys costs for each key, by their numbers. Without those that
    /// don't cost anything.
    key_costs: Vec<Vec<(usize, f32)>>,
    pinky_ring_costs: Vec<Vec<(usize, f32)>>,
    /// How much using each key costs for being off home or on the bottom row, by its number.
    usage_costs: Vec<f32>,
    /// How often each common pair is next to each key, by the numbers of the key and then the pair.
    /// Skipgrams are weighed and added up.
    weighed_pairs: Vec<f32>,
    bigrams_with_key: Vec<f32>,
    typing_fingers: Box<[u8]>,
    /// The common pairs for which `estimates_by_finger` has to be updated, as a bit for each of them.
    outdated_estimates: Vec<u64>,
    /// The trigram scores of each common pair for each finger, by the finger and then the pair.
    estimates_by_finger: Vec<f32>,
    /// See [`Self::estimate`].
    estimates: Vec<f32>,
    candidate_changes: Vec<(f32, [Option<Change>; 2])>,
}

impl<'a> State<'a> {
    fn new(search: &'a MagicSearch, layout: FastLayout) -> Self {
        let analyzer = &search.analyzer;
        let len = analyzer.data.len();
        let size = search.index.size();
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
            SwapTable::new(analyzer, &layout).expect("MagicSearch::new checks if this is possible");

        let mut state = Self {
            search,
            scratch: table.scratch(),
            table,
            arrangement,
            chars: search.analyzer.data.chars.clone(),
            trigrams: search.trigrams.clone(),
            changed_keys: Vec::new(),
            weighed_key_pairs: search.weighed_key_pairs.clone(),
            pairs_with_key: search.index.pairs_with_char.clone(),
            tracked_pairs: match search.candidates {
                // Only a few of them ever move then
                _ if !search.can_change_rules() => 0,
                Some(_) => search.index.common_amount,
                None => search.index.pair_amount(),
            },
            pair_rows: Vec::new(),
            highest_additions: Box::new([0; 256]),
            letters_after: LettersAfter::default(),
            key_pairs: search.key_pairs.clone(),
            rules: search.fixed_rules.clone(),
            chiral: search.chiral.clone(),
            keys: KeyTable::unchanged(len),
            moved_from: vec![Vec::new(); len].into(),
            moved_pairs: Vec::new(),
            possible_swaps: Arc::new([]),
            outputs: vec![Arc::new([]) as Arc<[u8]>; len].into(),
            rule_chars: [from, to],
            visited: Visited::default(),
            visited_state: Vec::new(),
            settled: None,
            pair_weights: PairWeights::new(&analyzer.config_weights),
            neighbors: vec![Vec::new(); len].into(),
            fingers: vec![NO_FINGER as u8; len].into(),
            candidates: search.candidates,
            key_costs: vec![Vec::new(); size],
            pinky_ring_costs: vec![Vec::new(); size],
            usage_costs: Vec::new(),
            weighed_pairs: vec![0.0; size * search.pair_stride()],
            bigrams_with_key: vec![0.0; size * search.pair_stride()],
            typing_fingers: vec![NO_FINGER as u8; search.index.len().pow(2)].into(),
            // Everything is 0 without any fingers
            outdated_estimates: vec![0; search.index.common_amount.div_ceil(64)],
            estimates_by_finger: vec![0.0; (search.column_amount + 1) * search.pair_stride()],
            estimates: vec![0.0; size * search.pair_stride()],
            candidate_changes: Vec::new(),
            layout,
        };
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
        let needed = |usage: f64| (usage * self.search.char_total as f64) as i64;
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

    /// Keeps the counts for all pairs up to date from now on.
    fn track_all_pairs(&mut self) {
        let index = &self.search.index;
        self.tracked_pairs = index.pair_amount();
        self.pairs_with_key.copy_from_slice(&index.pairs_with_char);

        for &(previous, c) in &self.moved_pairs {
            let m = Move {
                pair: (previous, c),
                old_key: c,
                new_key: self.keys.get(previous, c),
            };
            move_pairs(index, &m, &mut self.pairs_with_key, self.tracked_pairs);
        }
    }

    fn try_all_rules(&mut self) {
        if self.candidates.take().is_some() {
            if self.search.can_change_rules() {
                self.track_all_pairs();
            }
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

        self.rules.clone_from(&saved.rules);
        self.chiral.clone_from(&saved.chiral);
        if !moves.is_empty() {
            self.apply_moves(&moves);
            self.change_table_counts(false);
        }
        self.arrangement.clone_from(&saved.arrangement);
        self.table.set_up_to_date(&mut self.arrangement);
        // Climbing always ends with rules that can't be improved
        self.settled = Some(self.arrangement.keys().into());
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

    fn perturb(&mut self, swaps: &Swaps, amount: usize, rng: &mut WyRand) {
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
    fn finish(&mut self, swaps: &Swaps) {
        self.try_all_rules();
        self.climb(swaps);

        while !self.is_cancelled()
            && (self.improve_with_any_swap(swaps) || self.improve_with_other_defaults(swaps))
        {
            self.climb(swaps);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.search.cancelled.load(Ordering::Relaxed)
    }

    /// Tries changing rules and swaps with every default for chiral keys. Returns whether that
    /// improved the score.
    fn improve_with_other_defaults(&mut self, swaps: &Swaps) -> bool {
        if self.chiral.keys.is_empty() || !self.search.can_change_rules() {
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
                self.climb_swaps(swaps, |_, _| true);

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
    fn improve_with_any_swap(&mut self, swaps: &Swaps) -> bool {
        if self.chiral.keys.is_empty() {
            return false;
        }
        let score = self.score();
        let current = self.chiral.defaults.clone();

        for defaults in self.chiral.possible_defaults() {
            self.chiral.defaults = defaults;
            self.update_chiral_keys();

            for &swap in swaps.iter() {
                let new_score = self.score_with_chiral(swap);
                if new_score.is_some_and(|new| new > score) && self.try_swap(swap, score) {
                    self.settled = None;
                    return true;
                }
            }
        }

        self.chiral.defaults = current;
        self.update_chiral_keys();
        false
    }

    /// The score after a swap, including the effect on chiral keys. Nothing if it doesn't change
    /// anything.
    fn score_with_chiral(&mut self, swap: PosPair) -> Option<i64> {
        let table = &self.table;
        let score = table.score_swap(&mut self.arrangement, swap)?;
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
    fn climb_swaps_with_chiral(
        &mut self,
        swaps: &Swaps,
        mut should_continue: impl FnMut(&mut Self, usize) -> bool,
    ) -> Climbed {
        let mut accepted = 0;

        loop {
            let score = self.score();
            let mut better_swaps =
                self.table
                    .better_swaps(&mut self.arrangement, &mut self.scratch, swaps);
            better_swaps.sort_by_key(|(score, _)| std::cmp::Reverse(*score));

            let mut better_swaps = better_swaps.into_iter();
            if !better_swaps.any(|(_, swap)| self.try_swap(swap, score)) {
                return Climbed::ToTop;
            }

            accepted += 1;
            if accepted == self.search.swaps_per_update {
                return Climbed::MaxSwaps;
            }
            if !should_continue(self, accepted) {
                return Climbed::Stopped;
            }
        }
    }

    /// Improves the layout until no single swap and no single rule change improves it further.
    fn climb(&mut self, swaps: &Swaps) {
        self.climb_while(swaps, |_, _| true);
    }

    /// The same as [`Self::climb`], but stops when it gets to a state that it was in before, since
    /// it would end in the same place from there. Returns whether it didn't.
    fn climb_to_new(&mut self, swaps: &Swaps) -> bool {
        let is_new = self.climb_while(swaps, Self::visit);
        if is_new {
            // Also the end, where the rules can't be improved anymore
            self.visit(0);
        }
        is_new
    }

    /// Remembers the current state of a climb, with how many swaps were accepted since the last time
    /// that the rules were updated. Returns whether it wasn't in this state yet.
    fn visit(&mut self, accepted: usize) -> bool {
        let state = &mut self.visited_state;
        state.clear();
        // Without a limit it doesn't matter how many there were
        let accepted = accepted.min(self.search.swaps_per_update) as u32;
        state.extend(accepted.to_le_bytes());
        state.extend(self.arrangement.keys());
        state.extend(self.chiral.defaults.iter().map(|hand| *hand as u8));

        if let Some(max_swaps) = self.search.max_swaps {
            let end = state.len() + 3 * max_swaps;
            for swap in &self.rules.swaps {
                state.extend([swap.after, swap.keys[0], swap.keys[1]]);
            }
            state.resize(end, 0);
        }
        if self.search.max_rules.is_some() {
            let outputs = self.rules.magic.iter().flatten();
            state.extend(outputs.map(|output| output.unwrap_or(0)));
        }
        if self.search.can_change_rules() {
            // Decides when updating the rules is skipped
            match &self.settled {
                Some(keys) => state.extend(keys),
                None => state.resize(state.len() + self.arrangement.keys().len(), u8::MAX),
            }
        }

        self.visited.insert(state)
    }

    /// Climbs for as long as the function returns true, which is called for every new state with how
    /// many swaps were accepted since the last time that the rules were updated. Returns whether it
    /// got to the end.
    fn climb_while(
        &mut self,
        swaps: &Swaps,
        mut should_continue: impl FnMut(&mut Self, usize) -> bool,
    ) -> bool {
        loop {
            if self.is_cancelled() || !should_continue(self, 0) {
                return false;
            }
            let no_better_swap = match self.climb_swaps(swaps, &mut should_continue) {
                Climbed::Stopped => return false,
                Climbed::ToTop => true,
                Climbed::MaxSwaps => false,
            };
            let no_better_rule = !self.update_rules();
            let no_better_default = self.chiral.keys.is_empty() || !self.improve_defaults();

            if no_better_swap && no_better_rule && no_better_default {
                return true;
            }
        }
    }

    /// Accepts swaps until the rules should be updated, for as long as the function returns true for
    /// the amount of swaps.
    fn climb_swaps(
        &mut self,
        swaps: &Swaps,
        mut should_continue: impl FnMut(&mut Self, usize) -> bool,
    ) -> Climbed {
        if !self.chiral.keys.is_empty() {
            return self.climb_swaps_with_chiral(swaps, should_continue);
        }
        let mut accepted = 0;

        while let Some((swap, score)) = {
            let score = self.score();
            self.table
                .best_swap(&mut self.arrangement, &mut self.scratch, swaps, score)
        } {
            self.table.swap(&mut self.arrangement, swap);
            self.arrangement.score = score;
            accepted += 1;

            if accepted == self.search.swaps_per_update {
                return Climbed::MaxSwaps;
            }
            if !should_continue(self, accepted) {
                return Climbed::Stopped;
            }
        }

        Climbed::ToTop
    }

    /// Changes rules and swaps until none can be improved by changing a single one. Returns whether
    /// anything changed.
    fn update_rules(&mut self) -> bool {
        if !self.search.can_change_rules() {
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
            while !self.is_cancelled()
                && (self.improve_rules()
                    || self.move_rule()
                    || self.replace_rule()
                    || self.improve_swaps())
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
            self.gains_of_swaps(|swap, gain| {
                if gain > 0 {
                    improvements.push((gain, swap));
                }
            });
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
            if self.is_cancelled() {
                return false;
            }
            let removal = [Change::RemoveSwap(swap)];
            let loss = self.gain(&removal);

            self.apply(&removal);
            self.gains_of_swaps(|new, gain| {
                if new != swap && loss + gain > best.0 {
                    best = (loss + gain, Some((swap, new)));
                }
            });
            self.apply(&[Change::AddSwap(swap)]);
        }

        let Some((old, new)) = best.1 else {
            return false;
        };
        self.apply(&[Change::RemoveSwap(old)]);
        self.apply(&[Change::AddSwap(new)]);
        true
    }

    /// Calls the function with every possible swap that can be added, and how much that would improve
    /// the score.
    fn gains_of_swaps(&mut self, mut f: impl FnMut(Swap, i64)) {
        let possible_swaps = self.possible_swaps.clone();
        let mut letters = std::mem::take(&mut self.letters_after);

        for swaps in possible_swaps.chunk_by(|a, b| a.swap.after == b.swap.after) {
            let after = swaps[0].swap.after;
            let index = &self.search.index;
            letters.update(after, index, &self.keys, &self.moved_from);
            for &letter in self.rule_chars[1].clone().iter() {
                self.update_pair_rows(&[Move {
                    pair: (after, letter),
                    ..Default::default()
                }]);
                let next_to = &self.pair_rows;
                letters.count_letter(letter, index, &self.keys, &self.moved_from, next_to);
            }

            for swap in swaps.iter().map(|possible| possible.swap) {
                if self.can_add(&swap) {
                    let gain = self.swap_gain(&letters, swap);
                    f(
                        swap,
                        gain.unwrap_or_else(|| self.gain(&[Change::AddSwap(swap)])),
                    );
                }
            }
        }

        self.letters_after = letters;
    }

    /// The same as [`Self::gain`] for adding a swap, but faster. Returns nothing for the few swaps
    /// that it doesn't work for.
    fn swap_gain(&mut self, letters: &LettersAfter, swap: Swap) -> Option<i64> {
        let index = &self.search.index;
        if !letters.can_swap(swap.keys, &self.keys) {
            return None;
        }
        let worth = Worth {
            fingers: &self.fingers,
            scores: &self.search.trigram_scores,
            finger_count: NO_FINGER + 1,
        };
        let trigrams = &mut self.trigrams;
        let trigram_gain = letters.trigram_gain(swap.keys, index, &self.keys, trigrams, &worth)?;

        let [a, b] = swap.keys;
        let moves = [(a, b), (b, a)].map(|(old_key, new_key)| Move {
            pair: (swap.after, old_key),
            old_key,
            new_key,
        });
        self.pair_rows.clear();
        self.pair_rows.extend(letters.next_to(a));
        self.pair_rows.extend(letters.next_to(b));
        Some(trigram_gain + self.pair_gain(&moves) + self.usage_gain(&moves))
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
    /// numbers of the key and then the pair. The difference between two keys is an estimate for
    /// [`Self::gain`] of moving the pair from one to the other.
    ///
    /// This is a lot faster than calculating the gain of everything that can be changed. It ignores
    /// uncommon n-grams, that a change can affect the same n-gram in multiple places, and which
    /// trigrams are selected.
    fn estimate(&mut self) {
        let index = &self.search.index;
        let weights = &self.search.analyzer.config_weights;
        let stride = self.search.pair_stride();
        let len = index.len();
        let used_keys = || {
            let keys = index.chars.iter().enumerate();
            keys.map(|(number, key)| (number, *key as usize))
        };

        // How much each count of a pair of keys adds to the score
        for (number, key) in used_keys() {
            let neighbors = self.neighbors[key].iter();
            let others = neighbors.map(|neighbor| (index.number(neighbor.key), neighbor));
            for (costs, cost_of) in [
                (
                    &mut self.key_costs[number],
                    &(|neighbor: &Neighbor| {
                        weights.sfbs * neighbor.fspeed as f64
                            + weights.stretches * neighbor.stretch as f64
                    }) as &dyn Fn(&Neighbor) -> f64,
                ),
                (&mut self.pinky_ring_costs[number], &|neighbor| {
                    neighbor.pinky_ring as f64
                }),
            ] {
                let with_cost = others.clone().map(|(other, n)| (other, cost_of(n) as f32));
                costs.clear();
                costs.extend(with_cost.filter(|(_, cost)| *cost != 0.0));
                costs.sort_unstable_by_key(|(other, _)| *other);
            }

            let skb_distance = self.skb_distance(key as u8) as f64;
            let cost = (weights.skbs * skb_distance) as f32;
            if cost != 0.0 {
                let costs = &mut self.key_costs[number];
                let place = costs.partition_point(|(other, _)| *other < number);
                costs.insert(place, (number, cost));
            }
        }

        let weights = &self.search.analyzer.weights;
        let indices = &self.layout.usage_indices;
        self.usage_costs.clear();
        self.usage_costs.resize(index.size(), 0.0);
        for (finger, positions) in indices.per_finger.iter().enumerate() {
            for &i in positions.iter().filter(|&&i| self.layout.keys[i] != 0) {
                let cost = weights.press_cost(indices, finger, i);
                self.usage_costs[index.number(self.layout.keys[i])] = cost as f32;
            }
        }

        // Trigrams only have to be estimated again for pairs that are next to one that is typed with
        // another finger than the last time
        let fingers = &self.fingers;
        for previous in 0..len {
            let typing_fingers = &mut self.typing_fingers[previous * len..][..len];
            for (c, finger) in typing_fingers.iter_mut().enumerate() {
                let new = fingers[self.keys.get(previous as u8, c as u8) as usize];
                if *finger != new {
                    *finger = new;
                    let users = index.window_users(previous * len + c);
                    for (outdated, users) in self.outdated_estimates.iter_mut().zip(users) {
                        *outdated |= users;
                    }
                }
            }
        }

        match self.search.column_amount {
            COLUMNS_WITHOUT_THUMBS => self.estimate_trigrams::<COLUMNS_WITHOUT_THUMBS>(),
            _ => self.estimate_trigrams::<COLUMNS>(),
        }

        // Without swaps, a letter is only typed with its own key or a magic key
        let is_swapped = self.search.max_swaps.is_some() || !self.search.fixed_moves.is_empty();
        let needs_all = is_swapped || !self.search.chiral.keys.is_empty();
        for (number, key) in used_keys() {
            let pairs = match needs_all || key >= index.len() {
                true => 0..index.common_amount,
                false => index.common_with_second(key as u8),
            };
            let start = pairs.start / PAIR_CHUNK * PAIR_CHUNK;
            let end = pairs.end.next_multiple_of(PAIR_CHUNK);
            let estimates = &mut self.estimates[number * stride..][start..end];
            estimates.fill(0.0);
            for (costs, counts) in [
                (&self.key_costs[number], &self.weighed_pairs),
                (&self.pinky_ring_costs[number], &self.bigrams_with_key),
            ] {
                add_products(estimates, costs, &counts[start..], stride);
            }

            let column = self.search.columns[self.fingers[key] as usize];
            let by_finger = &self.estimates_by_finger[column * stride..][start..end];
            let usage_cost = self.usage_costs[number];
            let counts = &self.search.common_pair_counts[start..];
            for ((estimate, trigrams), count) in estimates.iter_mut().zip(by_finger).zip(counts) {
                *estimate += trigrams + count * usage_cost;
            }
        }
    }

    /// Updates `estimates_by_finger`, for this many columns.
    fn estimate_trigrams<const C: usize>(&mut self) {
        let index = &self.search.index;
        let stride = self.search.pair_stride();
        let scores = self.search.scores_by_finger.as_chunks::<C>().0;
        let scores = scores.as_chunks::<{ (NO_FINGER + 1).pow(2) }>().0;

        for (word, outdated) in self.outdated_estimates.iter_mut().enumerate() {
            while *outdated != 0 {
                let pair = word * 64 + outdated.trailing_zeros() as usize;
                *outdated &= *outdated - 1;

                let mut by_finger = [0.0; C];
                for (windows, scores) in index.common_windows.iter().zip(scores) {
                    let windows = windows.get(pair);
                    add_windows(&mut by_finger, windows, scores, &self.typing_fingers);
                }
                for (column, score) in by_finger.into_iter().enumerate() {
                    self.estimates_by_finger[column * stride + pair] = score;
                }
            }
        }
    }

    /// Updates the counts for [`Self::estimate`] of pairs next to these keys, by the keys' numbers.
    fn weigh_pairs_with(&mut self, keys: impl Iterator<Item = usize>) {
        let index = &self.search.index;
        let stride = self.search.pair_stride();
        let [r1, r2, r3] = self.pair_weights.ratios();

        for key in keys {
            let counts = &self.pairs_with_key[key * index.pair_amount()..][..index.common_amount];
            let bigrams = &mut self.bigrams_with_key[key * stride..];
            let weighed = &mut self.weighed_pairs[key * stride..];
            for ((counts, bigrams), weighed) in counts.iter().zip(bigrams).zip(weighed) {
                let both = |d: usize| (counts[d] + counts[4 + d]) as f32;
                *bigrams = both(0);
                *weighed = both(0) + both(1) * r1 + both(2) * r2 + both(3) * r3;
            }
        }
    }

    /// The estimate for typing a pair with this key.
    #[inline]
    fn estimate_of(&self, pair_number: usize, key_number: usize) -> f32 {
        self.estimates[key_number * self.search.pair_stride() + pair_number]
    }

    /// Estimates the gain of typing a pair with a different key.
    #[inline]
    fn estimated_gain(&self, pair: Pair, new_key: u8) -> f32 {
        let index = &self.search.index;
        let old_key = self.keys.get(pair.0, pair.1);
        let [new, old] = [new_key, old_key].map(|key| index.number(key));
        let pair = index.pair_number(pair);

        self.estimate_of(pair, new) - self.estimate_of(pair, old)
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
        for possible in self.possible_swaps.iter() {
            let PossibleSwap {
                swap,
                pairs,
                keys: [a, b],
            } = *possible;
            let [first, second] = pairs.map(|pair| pair as usize);
            let (a, b) = (a as usize, b as usize);
            let gain = self.estimate_of(first, b) - self.estimate_of(first, a)
                + self.estimate_of(second, a)
                - self.estimate_of(second, b);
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

        self.update_pair_rows(moves);
        self.pair_gain(moves) + self.usage_gain(moves) + self.trigram_gain(moves)
    }

    /// The gain from fingers being off home or on the bottom row more or less often.
    fn usage_gain(&self, moves: &[Move]) -> i64 {
        let context_counts = &self.search.index.context_counts;

        moves
            .iter()
            .map(|m| {
                let cost = self.press_cost(m.new_key) - self.press_cost(m.old_key);
                cost * context_counts.pair(m.pair)
            })
            .sum()
    }

    /// The score for each press of a key.
    fn press_cost(&self, key: u8) -> i64 {
        let indices = &self.layout.usage_indices;
        let finger = self.fingers[key as usize] as usize;
        if finger == NO_FINGER {
            return 0;
        }

        let positions = indices.per_finger[finger].iter();
        positions
            .filter(|&&i| self.layout.keys[i] == key)
            .map(|&i| self.search.analyzer.weights.press_cost(indices, finger, i))
            .sum()
    }

    /// The distance that pressing a key again counts as.
    fn skb_distance(&self, key: u8) -> i64 {
        let distances = &self.search.analyzer.weights.skb_distances;
        let finger = self.fingers[key as usize] as usize;
        distances.get(finger).copied().unwrap_or(0)
    }

    /// The gain from pressing this key multiple times in a row more or less often.
    fn same_key_gain(&self, key: u8, moves: &[Move]) -> i64 {
        let index = &self.search.index;
        let number = index.number(key);
        let old = same_key_counts(index, &self.key_pairs, key);
        let mut new = old;
        let mut add = |sign: i64, changes: [i32; 4]| {
            for (count, change) in new.iter_mut().zip(changes) {
                *count += sign * i64::from(change);
            }
        };

        for (m, with_key) in moves.iter().zip(self.pair_rows.chunks_exact(index.size())) {
            let [after, before] = halves(&with_key[number]);
            add(m.sign(key), after);
            add(m.sign(key), before);
        }
        // Both presses can be from pairs that move
        for a in moves {
            for b in moves {
                let sign = a.sign(key) * b.sign(key);
                if sign != 0 {
                    let i =
                        index.pair_number(b.pair) * index.pair_amount() + index.pair_number(a.pair);
                    let [together, _] = halves(&index.pairs_together[i]);
                    add(sign, together);
                }
            }
        }

        let weight = self.search.analyzer.config_weights.skbs;
        let [new, old] = [new, old].map(|counts| self.pair_weights.weigh(counts, weight));
        (new - old) * self.skb_distance(key)
    }

    /// Puts how often these pairs are next to each key in `pair_rows`.
    fn update_pair_rows(&mut self, moves: &[Move]) {
        let index = &self.search.index;
        let amount = index.pair_amount();
        self.pair_rows.clear();

        for m in moves {
            let number = index.pair_number(m.pair);
            let is_tracked = number < self.tracked_pairs;
            let counts = match is_tracked {
                true => &self.pairs_with_key,
                false => &index.pairs_with_char,
            };
            let start = self.pair_rows.len();
            self.pair_rows
                .extend(counts.iter().skip(number).step_by(amount));
            if is_tracked {
                continue;
            }

            let row = &mut self.pair_rows[start..];
            let together = &index.pairs_together[number * amount..][..amount];
            for &(previous, c) in &self.moved_pairs {
                let [after, before] = halves(&together[index.pair_number((previous, c))]);
                let key = self.keys.get(previous, c);
                for (key, sign) in [(c, -1), (key, 1)] {
                    let row = &mut row[index.number(key)];
                    for (count, change) in row.iter_mut().zip(before.into_iter().chain(after)) {
                        *count += sign * change;
                    }
                }
            }
        }
    }

    /// The gain from finger speed, stretches, pinky-ring bigrams and same-key bigrams.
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

        for (i, &key) in affected[..amount].iter().enumerate() {
            let number = index.number(key);
            gain += self.same_key_gain(key, moves);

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
                for (m, with_key) in moves.iter().zip(self.pair_rows.chunks_exact(size)) {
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
                let [same_finger, stretches] = &self.weighed_key_pairs;
                let i = number * size + other_number;

                if neighbor.fspeed != 0 {
                    let old = same_finger[i];
                    gain += (weigh(weights.sfbs) - old) * neighbor.fspeed;
                }
                if neighbor.stretch != 0 {
                    let old = stretches[i];
                    gain += (weigh(weights.stretches) - old) * neighbor.stretch;
                }
            }
        }

        gain
    }

    /// The gain from trigrams. A trigram can also start or stop being one of the
    /// `trigram_precision` most frequent ones, which decides whether others are in there.
    fn trigram_gain(&mut self, moves: &[Move]) -> i64 {
        self.find_highest_additions(moves);
        loop {
            for m in moves {
                self.set_key(m.pair, m.new_key);
                self.change_trigrams(m, true);
            }
            for m in moves.iter().rev() {
                self.set_key(m.pair, m.old_key);
            }

            let worth = Worth {
                fingers: &self.fingers,
                scores: &self.search.trigram_scores,
                finger_count: NO_FINGER + 1,
            };
            if let Some(gain) = self.trigrams.gain(&worth) {
                return gain;
            }
        }
    }

    /// Finds out how much trigrams can increase with each second key, for [`Self::change_trigrams`].
    fn find_highest_additions(&mut self, moves: &[Move]) {
        let index = &self.search.index;
        self.highest_additions.fill(0);

        for m in moves {
            for &(b, highest) in index.followers.get(index.pair_number(m.pair)) {
                let second = self.keys.get(m.pair.1, b);
                let addition = &mut self.highest_additions[second as usize];
                *addition = addition.saturating_add(highest);
            }
        }
        // These keys can be the second one because of something else as well
        for m in moves {
            let previous = m.pair.0;
            let keys = self.moved_from[previous as usize]
                .iter()
                .map(|(_, key)| *key);
            for key in keys.chain([previous, m.old_key, m.new_key]) {
                self.highest_additions[key as usize] = i32::MAX;
            }
        }
    }

    /// Updates the trigram counts for a pair that is typed with a different key now. With
    /// `only_important`, that can leave out trigrams that never become frequent enough to matter for
    /// the gain, given what [`Self::find_highest_additions`] was called for.
    fn change_trigrams(
        &mut self,
        &Move {
            pair,
            old_key,
            new_key,
        }: &Move,
        only_important: bool,
    ) {
        let index = &self.search.index;
        let keys = &self.keys;
        let trigrams = &mut self.trigrams;
        let can_skip = |trigrams: &TrigramCounts, first: u8, second: u8| {
            let added = self.highest_additions[second as usize];
            only_important && !trigrams.can_matter(first, second, added)
        };
        let number = index.pair_number(pair);
        let (p, o) = pair;
        // The keys that type another pair in the same trigram, before and after
        let both_keys = |previous: u8, c: u8| {
            let new = keys.get(previous, c);
            let old = if (previous, c) == pair { old_key } else { new };
            (old, new)
        };

        // The first key of the trigram. Most of the others are typed with their own key, so this
        // starts as if all of the third ones are.
        for &(b, _) in index.followers.get(number) {
            let counts = index.windows_with(number, b);
            let (old_second, new_second) = both_keys(o, b);
            if !can_skip(trigrams, old_key, old_second) {
                trigrams.subtract_row(old_key, old_second, counts);
            }
            if !can_skip(trigrams, new_key, new_second) {
                trigrams.add_row(new_key, new_second, counts);
            }
        }
        let is_moved = |other: &&Pair| **other != pair;
        for &(b, c) in self.moved_pairs.iter().filter(is_moved).chain([&pair]) {
            let count = index.windows_with(number, b)[c as usize];
            if count != 0 {
                let (old_second, new_second) = both_keys(o, b);
                let (old_third, new_third) = both_keys(b, c);
                if !can_skip(trigrams, old_key, old_second) {
                    trigrams.change([old_key, old_second, c], count);
                    trigrams.change([old_key, old_second, old_third], -count);
                }
                if !can_skip(trigrams, new_key, new_second) {
                    trigrams.change([new_key, new_second, c], -count);
                    trigrams.change([new_key, new_second, new_third], count);
                }
            }
        }

        // The second key, unless it's also the first one. That one is typed with the key for the
        // first character of the pair, which depends on what comes before that.
        let mut move_second = |first: u8, counts: &[i32], sign: i32| {
            if sign > 0 {
                trigrams.subtract_row(first, old_key, counts);
                trigrams.add_row(first, new_key, counts);
            } else {
                trigrams.add_row(first, old_key, counts);
                trigrams.subtract_row(first, new_key, counts);
            }
            let after_second = self.moved_pairs.iter().filter(|(b, _)| *b == o);
            let own = (p == o).then_some(&pair);
            for &(_, c) in after_second.filter(is_moved).chain(own) {
                let count = sign * counts[c as usize];
                let (old_third, new_third) = both_keys(o, c);
                trigrams.change([first, old_key, c], count);
                trigrams.change([first, old_key, old_third], -count);
                trigrams.change([first, new_key, c], -count);
                trigrams.change([first, new_key, new_third], count);
            }
        };
        move_second(p, index.after(number), 1);
        if p == o {
            move_second(p, index.windows_with(number, o), -1);
        }
        for &(previous, first) in &self.moved_from[p as usize] {
            if (previous, p) != pair {
                let counts = index.windows_with(index.pair_number((previous, p)), o);
                move_second(p, counts, -1);
                move_second(first, counts, 1);
            }
        }

        // The third key, unless it's also one of the others
        let mut move_third = |first: u8, second: u8, count: i32| {
            if count != 0 {
                trigrams.change([first, second, old_key], -count);
                trigrams.change([first, second, new_key], count);
            }
        };
        for &(a, count) in index.before.get(number) {
            if (a, p) == pair {
                continue;
            }
            let second = keys.get(a, p);
            let mut rest = count;
            if a == o {
                rest -= index.window(pair, p, o);
            }
            for &(previous, first) in &self.moved_from[a as usize] {
                if (previous, a) != pair {
                    let count = index.window((previous, a), p, o);
                    rest -= count;
                    move_third(first, second, count);
                }
            }
            move_third(a, second, rest);
        }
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
        let keys = moves.iter().flat_map(|m| [m.old_key, m.new_key]);
        let mut numbers = keys.map(|key| index.number(key)).collect::<Vec<_>>();
        numbers.sort_unstable();
        numbers.dedup();

        for m in moves {
            self.changed_keys.extend([m.old_key, m.new_key]);
            let count = index.context_counts.pair(m.pair);
            self.chars[m.old_key as usize] -= count;
            self.chars[m.new_key as usize] += count;
            self.update_pair_rows(&[*m]);
            self.change_key_pairs(m);
            move_pairs(index, m, &mut self.pairs_with_key, self.tracked_pairs);
            self.set_key(m.pair, m.new_key);
            self.change_trigrams(m, false);
        }
        self.trigrams.apply();

        let weights = &self.search.analyzer.config_weights;
        let weights = [weights.sfbs, weights.stretches];
        for (weighed, weight) in self.weighed_key_pairs.iter_mut().zip(weights) {
            for &number in &numbers {
                for other in 0..size {
                    let counts = &self.key_pairs[number * size + other];
                    let count = self.pair_weights.weigh_both(counts, weight);
                    weighed[number * size + other] = count;
                    weighed[other * size + number] = count;
                }
            }
        }
        if self.search.can_change_rules() && self.candidates.is_some() {
            self.weigh_pairs_with(numbers.into_iter());
        }
    }

    /// Updates how often pairs of keys are used for a pair of characters that will be typed with
    /// another key.
    fn change_key_pairs(&mut self, m: &Move) {
        let index = &self.search.index;
        let size = index.size();
        let (old, new) = (index.number(m.old_key), index.number(m.new_key));
        let mut add = |first: usize, second: usize, counts: &[i32], sign: i32| {
            for (d, count) in counts.iter().enumerate() {
                self.key_pairs[first * size + second][d] += sign * count;
                self.key_pairs[second * size + first][4 + d] += sign * count;
            }
        };

        let number = index.pair_number(m.pair);
        for (other, counts) in self.pair_rows.iter().enumerate() {
            let (after, before) = counts.split_at(4);
            add(old, other, after, -1);
            add(new, other, after, 1);
            add(other, old, before, -1);
            add(other, new, before, 1);
        }

        // Together with itself both keys change
        let (twice, _) = index.pairs_together[number * index.pair_amount() + number].split_at(4);
        add(old, old, twice, 1);
        add(new, old, twice, -1);
        add(old, new, twice, -1);
        add(new, new, twice, 1);
    }

    /// Makes swaps use the current counts.
    fn update_table(&mut self) {
        self.change_table_counts(true);
    }

    fn change_table_counts(&mut self, update_arrangement: bool) {
        let index = &self.search.index;
        let [same_finger, stretches] = &self.weighed_key_pairs;
        let pair_counts = |a: u8, b: u8| {
            if !index.has_number(a) || !index.has_number(b) {
                return [0; 3];
            }
            let i = index.number(a) * index.size() + index.number(b);
            let counts = &self.key_pairs[i];
            [
                same_finger[i],
                stretches[i],
                counts[0] as i64 + counts[4] as i64,
            ]
        };

        let skb_weight = self.search.analyzer.config_weights.skbs;
        let key_counts = |c: u8| {
            let same_key = match index.has_number(c) {
                true => {
                    let counts = same_key_counts(index, &self.key_pairs, c);
                    self.pair_weights.weigh(counts, skb_weight)
                }
                false => 0,
            };
            [self.chars[c as usize], same_key]
        };

        self.changed_keys.sort_unstable();
        self.changed_keys.dedup();
        let trigrams = self
            .trigrams
            .take_selection_changes(&self.search.layout_chars);
        self.table.change_counts(
            &self.changed_keys,
            key_counts,
            pair_counts,
            trigrams.into_iter(),
            update_arrangement.then_some(&mut self.arrangement),
        );
        self.changed_keys.clear();
    }

    fn set_key(&mut self, pair: Pair, key: u8) {
        let (previous, c) = pair;
        let old_key = self.keys.get(previous, c);
        self.keys.set(pair, key);

        let moved = &mut self.moved_from[c as usize];
        if old_key != c {
            moved.retain(|moved| *moved != (previous, old_key));
            self.moved_pairs.retain(|moved| *moved != pair);
        }
        if key != c {
            moved.push((previous, key));
            self.moved_pairs.push(pair);
        }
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

/// See [`State::weighed_key_pairs`].
fn weigh_key_pairs(index: &RuleIndex, data: &AnalyzerData) -> [Box<[i64]>; 2] {
    [
        &data.same_finger_weighted_bigrams,
        &data.stretch_weighted_bigrams,
    ]
    .map(|counts| {
        let pairs = index.chars.iter().cartesian_product(&index.chars);
        pairs
            .map(|(&a, &b)| counts[a as usize * data.len() + b as usize])
            .collect()
    })
}

/// How often a key is used together with itself, given [`State::key_pairs`].
fn same_key_counts(index: &RuleIndex, key_pairs: &[BothWays], key: u8) -> [i64; 4] {
    let number = index.number(key);
    let [counts, _] = halves(&key_pairs[number * index.size() + number]);
    counts.map(i64::from)
}

/// Updates how often the first `amount` pairs are next to each key after typing a pair with a
/// different one.
fn move_pairs(index: &RuleIndex, m: &Move, pairs_with_key: &mut [BothWays], amount: usize) {
    let together = &index.pairs_together[index.pair_number(m.pair) * index.pair_amount()..];
    let rows = [m.old_key, m.new_key].map(|key| {
        let start = index.number(key) * index.pair_amount();
        start..start + amount
    });
    let Ok([old, new]) = pairs_with_key.get_disjoint_mut(rows) else {
        unreachable!("the keys are different");
    };

    for ((old, new), counts) in old.iter_mut().zip(new).zip(together) {
        for i in 0..8 {
            old[i] -= counts[i];
            new[i] += counts[i];
        }
    }
}

fn halves(&[a, b, c, d, e, f, g, h]: &BothWays) -> [[i32; 4]; 2] {
    [[a, b, c, d], [e, f, g, h]]
}

/// Adds the scores of trigrams for each finger, given what finger types each other pair.
#[inline]
fn add_windows<const C: usize>(
    by_finger: &mut [f32; C],
    windows: &[Window],
    scores: &[[f32; C]],
    typing_fingers: &[u8],
) {
    // Not writing these to memory after every trigram is a lot faster
    let mut sums = *by_finger;
    for window in windows {
        let [a, b] = window.others.map(|i| typing_fingers[i as usize] as usize);
        let scores = &scores[a * (NO_FINGER + 1) + b];
        sums = std::array::from_fn(|i| sums[i] + window.count * scores[i]);
    }
    *by_finger = sums;
}

/// Adds the rows of `counts` to the totals, multiplied by the cost for each of them. Everything is
/// padded to a multiple of [`PAIR_CHUNK`].
fn add_products(totals: &mut [f32], costs: &[(usize, f32)], counts: &[f32], stride: usize) {
    for (chunk, totals) in totals
        .as_chunks_mut::<PAIR_CHUNK>()
        .0
        .iter_mut()
        .enumerate()
    {
        let mut sums = [0.0; PAIR_CHUNK];
        for (row, cost) in costs {
            let start = row * stride + chunk * PAIR_CHUNK;
            let counts = counts[start..].first_chunk::<PAIR_CHUNK>();
            let counts = counts.expect("rows are padded");
            sums = std::array::from_fn(|i| sums[i] + counts[i] * cost);
        }
        *totals = std::array::from_fn(|i| totals[i] + sums[i]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{corpus_cleaner::CorpusCleaner, data::Data, generate::test_util, weights::Config};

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
        let len = state.keys.len();

        assert_eq!(
            state.score(),
            fresh.initialize_cache(&state.layout).total_score()
        );

        // Without swaps for keys that aren't in the corpus, the fresh one doesn't have those keys
        if fresh.data.len() != len {
            return;
        }
        for &(trigram, count) in &fresh.data.gen_trigrams {
            assert_eq!(state.trigrams.get(trigram), count);
        }

        assert_eq!(state.chars, fresh.data.chars);
        let index = &state.search.index;
        assert_eq!(state.key_pairs, index.count_key_pairs(&fresh.data));
        let weighed_key_pairs = weigh_key_pairs(index, &fresh.data);
        assert_eq!(state.weighed_key_pairs, weighed_key_pairs);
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
                        to: (pick(&[0, 1, 2, 3]) != 0).then_some(pick(to)),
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

    fn set_trigram_precision(search: &mut MagicSearch, trigram_precision: usize) {
        let data = &search.analyzer.data;
        let trigrams = data.gen_trigrams.iter().copied();
        search.trigrams = TrigramCounts::new(data.len(), trigrams, trigram_precision);
        search.analyzer.trigram_precision = trigram_precision;
    }

    fn check_random_changes(mut search: MagicSearch, layout: &Layout) {
        for trigram_precision in [1000, 20, 0, usize::MAX] {
            set_trigram_precision(&mut search, trigram_precision);
            let layout = search.analyzer.fast_layout(layout, &[]);
            let swaps = Swaps::from(layout.possible_swaps.to_vec());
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
    fn gains_of_all_swaps_are_exact() {
        for layout in [test_util::opal_adaptive(), neon_with_magic()] {
            for trigram_precision in [1000, 20, 0, usize::MAX] {
                let mut search = search(&layout, Some(10), Some(4));
                set_trigram_precision(&mut search, trigram_precision);
                let layout = search.analyzer.fast_layout(&layout, &[]);
                let swaps = Swaps::from(layout.possible_swaps.to_vec());
                let mut state = State::new(&search, layout);
                let mut rng = WyRand::new_seed(trigram_precision as u64);

                for _ in 0..if cfg!(debug_assertions) { 2 } else { 20 } {
                    for _ in 0..8 {
                        let change = random_change(&state, &mut rng);
                        state.apply(&[change]);
                    }
                    state.update_table();
                    state.perturb(&swaps, 3, &mut rng);
                    state.measure_distances();

                    let mut gains = Vec::new();
                    state.gains_of_swaps(|swap, gain| gains.push((swap, gain)));
                    let possible_swaps = state.possible_swaps.clone();
                    let can_add = |swap: &Swap| state.can_add(swap);
                    let possible_swaps = possible_swaps.iter().map(|possible| possible.swap);
                    let possible_swaps = possible_swaps.filter(can_add).collect::<Vec<_>>();
                    assert!(possible_swaps.len() > 1000, "{}", possible_swaps.len());
                    assert!(possible_swaps.iter().eq(gains.iter().map(|(swap, _)| swap)));
                    for (swap, gain) in gains {
                        assert_eq!(state.gain(&[Change::AddSwap(swap)]), gain, "{swap:?}");
                    }
                }
            }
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
            let swaps = Swaps::from(basis.possible_swaps.to_vec());
            let mut state = State::new(&search, basis);
            let mut rng = WyRand::new_seed(1);
            assert_matches_fresh_analysis(&mut state);

            for _ in 0..40 {
                let saved = state.save();
                let score = state.score();
                let swap = swaps[rng.generate_range(0..swaps.len())];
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
                let swaps = Swaps::from(generated.possible_swaps.to_vec());
                assert!(!state.improve_with_any_swap(&swaps));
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
            set_trigram_precision(&mut search, trigram_precision);
            let layout = search.analyzer.fast_layout(&test_util::opal(), &[]);
            let swaps = Swaps::from(layout.possible_swaps.to_vec());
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

            let mut check = |changes: &[Change]| {
                let moves = state.moves(changes);
                let gain = state.gain(changes);
                let score = state.score();
                state.apply_moves(&moves);
                state.update_table();
                assert_eq!(state.score() - score, gain, "{changes:?}");

                let undo = moves.iter().rev().map(|m| Move {
                    old_key: m.new_key,
                    new_key: m.old_key,
                    ..*m
                });
                state.apply_moves(&undo.collect::<Vec<_>>());
                state.update_table();
                assert_eq!(state.score(), score);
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
            assert!(error < total * 0.05, "{}", error / total);
        }
    }

    #[test]
    fn restoring_undoes_every_change() {
        for layout in [opal_with_two_magic_keys(), test_util::opal_adaptive()] {
            let search = search(&layout, Some(10), Some(4));
            let layout = search.analyzer.fast_layout(&layout, &[]);
            let swaps = Swaps::from(layout.possible_swaps.to_vec());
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
            let swaps = Swaps::from(generated.possible_swaps.to_vec());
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
                let swaps = Swaps::from(layout.possible_swaps.to_vec());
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
    fn layouts_for_a_mix_have_the_same_score_when_analyzed() {
        let text = "der schnelle braune fuchs springt über den faulen hund ".repeat(500);
        let other = text.replace(' ', "␣").as_str().into();
        let cleaner = CorpusCleaner::builder().with_chars('a'..='z').build();
        let path = concat!(
            std::env!("CARGO_MANIFEST_DIR"),
            "/../static/text/monkeyracer/mr.txt"
        );
        let monkeyracer = Data::from_paths(&[path], "monkeyracer", &cleaner).unwrap();
        let mix = Data::mix(&[(monkeyracer, 2.0), (other, 1.0)]).unwrap();
        let analyzer = Oxeylyzer::new(mix, Config::with_defaults());

        let opal = test_util::opal();
        let search = MagicSearch::new(&analyzer, &opal, Some(5), Some(2)).unwrap();
        let layout = search.analyzer.fast_layout(&opal, &[]);
        let swaps = Swaps::from(filtered_swaps(&layout, &[]));
        let mut state = State::new(&search, layout);
        state.climb_to_new(&swaps);
        state.finish(&swaps);
        let score = state.score();

        let generated = Layout::from(state.into_layout());
        let fresh = analyzer.for_layout(&generated).unwrap();
        let generated = fresh.fast_layout(&generated, &[]);
        assert_eq!(fresh.initialize_cache(&generated).total_score(), score);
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
