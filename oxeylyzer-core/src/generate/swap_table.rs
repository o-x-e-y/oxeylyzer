//! Scores all swaps of a layout at once.
//!
//! [`Oxeylyzer::score_swap_cached`] looks at every bigram and trigram that a swap affects, for each
//! swap again. Most of that work is the same between swaps, so it can be shared:
//!
//! * Finger speed, stretches and pinky-ring bigrams are sums over pairs of keys. With the cost of
//!   every key in every position given where the others are, a swap is a sum of four such costs.
//! * For trigrams, the same goes for every key on every finger. That assumes the other keys stay in
//!   place, so trigrams with both swapped keys are corrected for separately. When keys move to
//!   another finger, only the trigrams with those keys are looked at again.
//!
//! All of this is exact: the scores are the same integers as those from `score_swap_cached`. They are
//! added up as `f64`, which is exact for integers up to 2^53 and a lot faster to multiply than `i64`.

use std::sync::Arc;

use libdof::prelude::{Finger, Hand};

use crate::{
    fast_layout::{BigramPair, FastLayout},
    generate::{Oxeylyzer, SMALLEST_SCORE},
    layout::PosPair,
};

const FINGERS: usize = 10;

/// How many fingers there are without thumbs. Leaving those out for the layouts that don't use them
/// makes everything that is stored for each finger smaller.
const FINGERS_WITHOUT_THUMBS: usize = 8;

const THUMBS: [usize; 2] = [Finger::LT as usize, Finger::RT as usize];

/// The kinds of pair costs: finger speed, stretches and pinky-ring bigrams.
const COSTS: usize = 3;
/// The kinds of costs that only depend on where a single key is: presses and same-key bigrams.
const KEY_COSTS: usize = 2;

/// The kinds of trigrams with one key twice, see [`PatternScores::repeated`].
const REPEATED_KINDS: usize = 6;

/// Scores of trigrams with three different keys, seen from the key at one of the places. `first` and
/// `second` are the other two, in order.
///
/// Everything is by the finger of the key itself first.
struct PlaceScores {
    /// By the fingers of `first` and `second`, with a score for each finger of the key itself.
    own: Box<[f64]>,
    /// How much swapping two of the keys differs from moving each of them to the finger of the
    /// other, by all fingers. For swapping the key itself with `first`, with `second`, and for swapping
    /// the other two.
    swapped: Box<[[f64; 4]]>,
    /// How the scores for the other two keys change when the key itself moves from one finger to a
    /// higher one, by those two fingers. See [`Changes`] for what's in each of them.
    changes: Box<[f64]>,
}

/// A part of [`PlaceScores::changes`] for `F` fingers.
struct Changes<'a, const F: usize> {
    /// By the finger of `second`, with the change for each finger of `first`.
    first: &'a [[f64; F]],
    /// By the finger of `first`, with the change for each finger of `second`.
    second: &'a [[f64; F]],
    /// The changes of [`PlaceScores::swapped`], by the fingers of `first` and `second`.
    swapped: &'a [[[f64; 4]; F]],
}

impl PlaceScores {
    fn changes<const F: usize>(&self, lowest: usize, highest: usize) -> Changes<'_, F> {
        let changes = &self.changes[(lowest * F + highest) * 6 * F * F..][..6 * F * F];
        let (first, changes) = changes.split_at(F * F);
        let (second, swapped) = changes.split_at(F * F);

        Changes {
            first: first.as_chunks().0,
            second: second.as_chunks().0,
            swapped: swapped.as_chunks().0.as_chunks().0,
        }
    }
}

/// Everything about trigram patterns that swaps need, for one set of weights.
pub(crate) struct PatternScores {
    /// The score for each combination of three fingers, which the rest is made from.
    scores: Vec<f64>,
    places: [PlaceScores; 3],
    /// Trigrams that have one key twice, by the place of the key that is there once. First for when
    /// the key itself is the repeated one, and then for when it's the other one. By the finger of
    /// the key itself, with a score for each finger of the other one.
    repeated: [Box<[f64]>; REPEATED_KINDS],
    /// Trigrams with a single key.
    single: Box<[f64]>,
}

impl PatternScores {
    /// Takes the ones that `analyzer` already has if possible, so all threads use the same memory.
    /// `fingers` are the ones on the layout, in the order they are numbered.
    fn get(analyzer: &Oxeylyzer, fingers: &[usize]) -> Arc<Self> {
        let scores = combinations(fingers.len())
            .map(|trigram| {
                let [a, b, c] = trigram.map(|f| fingers[f]);
                let pattern = analyzer.trigram_patterns[a * 100 + b * 10 + c];
                analyzer.pattern_weight(pattern) as f64
            })
            .collect::<Vec<_>>();
        let new = || Arc::new(Self::new(scores.clone(), fingers.len()));

        let has_thumbs = fingers.len() == FINGERS;
        let shared = analyzer.pattern_scores[has_thumbs as usize].get_or_init(new);
        // Weights can be changed after making the analyzer
        match shared.scores == scores {
            true => shared.clone(),
            false => new(),
        }
    }

    fn new(scores: Vec<f64>, len: usize) -> Self {
        let trigrams = || combinations(len);
        let score = |[a, b, c]: [usize; 3]| scores[(a * len + b) * len + c];

        let pairs = || (0..len).flat_map(|a| (0..len).map(move |b| (a, b)));

        let places = [0, 1, 2].map(|place| {
            let with = |own: usize, first: usize, second: usize| match place {
                0 => [own, first, second],
                1 => [first, own, second],
                _ => [first, second, own],
            };

            let swapped = |own, first, second| {
                let current = score(with(own, first, second));
                [
                    current + score(with(first, own, second))
                        - score(with(first, first, second))
                        - score(with(own, own, second)),
                    current + score(with(second, first, own))
                        - score(with(second, first, second))
                        - score(with(own, first, own)),
                    current + score(with(own, second, first))
                        - score(with(own, second, second))
                        - score(with(own, first, first)),
                    0.0,
                ]
            };
            let swapped = trigrams()
                .map(|[own, first, second]| swapped(own, first, second))
                .collect::<Box<_>>();

            let mut changes = Vec::with_capacity(6 * len.pow(4));
            for (old, new) in pairs() {
                let change = |a, b| score(with(new, a, b)) - score(with(old, a, b));
                changes.extend(pairs().map(|(second, first)| change(first, second)));
                changes.extend(pairs().map(|(first, second)| change(first, second)));
                let [old, new] = [old, new].map(|own| &swapped[own * len * len..][..len * len]);
                let old_and_new = old.as_flattened().iter().zip(new.as_flattened());
                changes.extend(old_and_new.map(|(old, new)| new - old));
            }

            PlaceScores {
                own: trigrams()
                    .map(|[first, second, own]| score(with(own, first, second)))
                    .collect(),
                swapped,
                changes: changes.into(),
            }
        });
        Self {
            places,
            repeated: std::array::from_fn(|kind| {
                pairs()
                    .map(|(own, other)| {
                        let (repeated, single) = match kind % 2 {
                            0 => (own, other),
                            _ => (other, own),
                        };
                        let mut trigram = [repeated; 3];
                        trigram[kind / 2] = single;
                        score(trigram)
                    })
                    .collect()
            }),
            single: (0..len).map(|f| score([f; 3])).collect(),
            scores,
        }
    }
}

/// All combinations of three fingers.
fn combinations(fingers: usize) -> impl Iterator<Item = [usize; 3]> {
    (0..fingers.pow(3)).map(move |i| [i / (fingers * fingers), i / fingers % fingers, i % fingers])
}

/// Counts in a table that is mostly empty, where rows can be read without looking at the zeros.
struct SparseTable {
    row_len: usize,
    /// Half as large as `f64`, since this doesn't fit in the cache with everything else.
    counts: Box<[u32]>,
    /// A bit for each count that isn't zero, with this many numbers for each row.
    is_used: Box<[u64]>,
    words: usize,
}

impl SparseTable {
    fn new(rows: usize, row_len: usize) -> Self {
        let words = row_len.div_ceil(64);

        Self {
            row_len,
            counts: vec![0; rows * row_len].into(),
            is_used: vec![0; rows * words].into(),
            words,
        }
    }

    fn set(&mut self, row: usize, column: usize, count: f64) {
        self.counts[row * self.row_len + column] = count as u32;
        let used = &mut self.is_used[row * self.words + column / 64];
        let bit = 1 << (column % 64);
        if count == 0.0 {
            *used &= !bit;
        } else {
            *used |= bit;
        }
    }

    fn get(&self, row: usize, column: usize) -> f64 {
        self.counts[row * self.row_len + column] as f64
    }

    fn is_empty(&self, row: usize) -> bool {
        let used = &self.is_used[row * self.words..][..self.words];
        used.iter().all(|used| *used == 0)
    }

    /// Everything in a row that isn't zero, with its column.
    #[inline]
    fn row(&self, row: usize) -> impl Iterator<Item = (usize, f64)> {
        let counts = &self.counts[row * self.row_len..][..self.row_len];
        let used = &self.is_used[row * self.words..][..self.words];

        used.iter().enumerate().flat_map(move |(word, &used)| {
            let mut used = used;
            std::iter::from_fn(move || {
                if used == 0 {
                    return None;
                }
                let column = word * 64 + used.trailing_zeros() as usize;
                used &= used - 1;
                Some((column, counts[column] as f64))
            })
        })
    }
}

/// For each position, those that a pair with it costs something for, and how much.
type Neighbors = Box<[Vec<(u8, f64)>]>;

/// For each key, the other two keys of trigrams with it and how often those are used. Those with the
/// same first key are together.
type TrigramLists = Box<[Vec<([u8; 2], f64)>]>;

/// A trigram by what kind it is.
#[derive(Clone, Copy)]
enum Trigram {
    /// Three different keys.
    Distinct([usize; 3]),
    /// The key that is there twice, the other one, and the place of that one.
    Repeated(usize, usize, usize),
    Single(usize),
}

impl Trigram {
    fn new([a, b, c]: [u8; 3]) -> Self {
        let [a, b, c] = [a, b, c].map(|key| key as usize);
        match (a == b, a == c, b == c) {
            (true, true, _) => Self::Single(a),
            (true, ..) => Self::Repeated(a, c, 2),
            (_, true, _) => Self::Repeated(a, b, 1),
            (.., true) => Self::Repeated(b, a, 0),
            _ => Self::Distinct([a, b, c]),
        }
    }
}

/// What doesn't change when keys are swapped. Keys are numbered by their position in the layout
/// this was made for.
pub(crate) struct SwapTable {
    len: usize,
    /// The character of each key.
    chars: Box<[u8]>,
    /// The key of each character.
    key_of: [Option<u8>; 256],
    /// Whether the corpus has each key at all.
    is_used: Box<[bool]>,
    /// The number of the finger for each position. These are only for fingers that are counted.
    fingers: Box<[u8]>,
    finger_count: usize,
    is_left: Box<[bool]>,
    /// Keys that have to stay on the hand they are on.
    one_handed: Vec<u8>,
    /// How much a pair of positions costs, by both positions.
    distances: [Box<[f64]>; COSTS],
    /// The same, but only the pairs of positions that cost anything.
    near: [Box<[(PosPair, f64)]>; COSTS],
    /// And all other positions that are near one of them.
    neighbors: [Neighbors; COSTS],
    /// How often a pair of keys is used, weighted, by both keys.
    pairs: [Box<[f64]>; COSTS],
    /// How often each key is used, and how often twice in a row, weighted.
    counts: [Box<[f64]>; KEY_COSTS],
    /// What each of those costs for the key at each position.
    key_costs: [Box<[f64]>; KEY_COSTS],
    patterns: Arc<PatternScores>,
    /// Trigrams of three different keys, by the key at each place and then the other two in order.
    distinct: [SparseTable; 3],
    /// The same, but faster to read. Only for as long as the counts don't change.
    lists: Option<[TrigramLists; 3]>,
    /// Trigrams with one key twice, for each of [`PatternScores::repeated`].
    repeated: [SparseTable; REPEATED_KINDS],
    /// Trigrams with a single key.
    single: Box<[f64]>,
    /// Changes when the counts do.
    counts_version: u64,
}

/// Which key is where, and what depends on that.
pub(crate) struct Arrangement {
    /// The key at each position.
    keys: Box<[u8]>,
    /// The finger of each key.
    fingers: Box<[u8]>,
    /// The cost of every key at every position, by position and then key.
    costs: Box<[f64]>,
    trigrams: TrigramScores,
    pub score: i64,
    /// The [`SwapTable::counts_version`] that everything above is for.
    counts_version: u64,
}

impl Clone for Arrangement {
    fn clone(&self) -> Self {
        Self {
            keys: self.keys.clone(),
            fingers: self.fingers.clone(),
            costs: self.costs.clone(),
            trigrams: self.trigrams.clone(),
            score: self.score,
            counts_version: self.counts_version,
        }
    }

    fn clone_from(&mut self, other: &Self) {
        self.keys.clone_from(&other.keys);
        self.fingers.clone_from(&other.fingers);
        self.costs.clone_from(&other.costs);
        self.trigrams.clone_from(&other.trigrams);
        self.score = other.score;
        self.counts_version = other.counts_version;
    }
}

impl Arrangement {
    /// The key at each position.
    pub fn keys(&self) -> &[u8] {
        &self.keys
    }
}

/// The trigram scores for moving keys to other fingers.
struct TrigramScores {
    /// The finger of each key that this is for.
    fingers: Box<[u8]>,
    /// The score of the trigrams with each key, if that key was on each finger.
    moved: Box<[f64]>,
    /// How much swapping two keys differs from moving both of them, by the two keys. The sum of both
    /// ways around is what counts.
    swapped: Box<[f64]>,
    /// The score of all trigrams.
    total: f64,
}

impl Clone for TrigramScores {
    fn clone(&self) -> Self {
        Self {
            fingers: self.fingers.clone(),
            moved: self.moved.clone(),
            swapped: self.swapped.clone(),
            total: self.total,
        }
    }

    fn clone_from(&mut self, other: &Self) {
        self.fingers.clone_from(&other.fingers);
        self.moved.clone_from(&other.moved);
        self.swapped.clone_from(&other.swapped);
        self.total = other.total;
    }
}

/// Swaps to choose from.
pub(crate) struct Swaps {
    swaps: Vec<PosPair>,
    /// Whether each position is in any of them, if these are all swaps between those positions.
    is_free: Option<Box<[bool; 256]>>,
}

impl From<Vec<PosPair>> for Swaps {
    fn from(swaps: Vec<PosPair>) -> Self {
        let mut is_free = Box::new([false; 256]);
        for &PosPair(a, b) in &swaps {
            is_free[a as usize] = true;
            is_free[b as usize] = true;
        }
        let amount = is_free.iter().filter(|is_free| **is_free).count();
        let is_in_order =
            swaps.is_sorted_by(|a, b| a < b) && swaps.iter().all(|PosPair(a, b)| a < b);
        let is_complete = is_in_order && swaps.len() == amount * amount.saturating_sub(1) / 2;

        Self {
            swaps,
            is_free: is_complete.then_some(is_free),
        }
    }
}

impl std::ops::Deref for Swaps {
    type Target = [PosPair];

    fn deref(&self) -> &[PosPair] {
        &self.swaps
    }
}

/// Why a climb ended.
pub(crate) enum Climbed {
    /// No swap improves the score.
    ToTop,
    MaxSwaps,
    Stopped,
}

/// What changes for the trigrams with a key that moves to another finger, for one of the places that
/// the key can have in them.
struct KeyMove<'a, const F: usize> {
    changes: Changes<'a, F>,
    /// Whether the key moves to the higher finger of those that `changes` is for, as 1 or -1.
    sign: f64,
    fingers: &'a [u8],
    moved: &'a mut [[f64; F]],
    swapped: &'a mut [f64],
    /// The row of `swapped` for the key itself, to add to it later.
    swapped_own: &'a mut [f64; 256],
}

impl<const F: usize> KeyMove<'_, F> {
    /// Updates the scores for trigrams with this other key, by the third one.
    #[inline]
    fn add(&mut self, first: usize, trigrams: impl Iterator<Item = (usize, f64)>) {
        let len = self.fingers.len();
        let first_finger = self.fingers[first] as usize;
        let second_changes = &self.changes.second[first_finger];
        let swapped_changes = &self.changes.swapped[first_finger];
        let swapped = &mut self.swapped[first * len..][..len];
        let mut moved_first = [0.0; F];
        let mut swapped_first = 0.0;

        for (second, count) in trigrams {
            let second_finger = self.fingers[second] as usize;
            let count = count * self.sign;
            add(&mut moved_first, &self.changes.first[second_finger], count);
            add(&mut self.moved[second], second_changes, count);

            let [with_first, with_second, others, _] = swapped_changes[second_finger];
            swapped_first += with_first * count;
            self.swapped_own[second] += with_second * count;
            swapped[second] += others * count;
        }
        add(&mut self.moved[first], &moved_first, 1.0);
        self.swapped_own[first] += swapped_first;
    }
}

/// Working memory for [`SwapTable::best_swap`].
pub(crate) struct Scratch {
    /// The trigram scores of all keys for one finger at a time, by finger.
    by_finger: Box<[f64]>,
    /// How much putting a key where another one is adds, by the other key and then the one that
    /// moves. The two for a swap together are the difference in score.
    gains: Box<[f64]>,
}

impl SwapTable {
    /// Returns `None` for layouts with multiple keys for the same character, because the finger
    /// that types it then depends on earlier swaps. Also if scores don't fit in what's used here.
    pub fn new(analyzer: &Oxeylyzer, layout: &FastLayout) -> Option<(Self, Arrangement)> {
        let len = layout.keys.len();
        let data = &analyzer.data;
        let is_used = layout
            .keys
            .iter()
            .map(|&c| data.get_char_u(c) != 0)
            .collect::<Box<[_]>>();

        let mut key_of = [None; 256];
        for (i, &c) in layout.keys.iter().enumerate() {
            if key_of[c as usize].replace(i as u8).is_some() && is_used[i] {
                return None;
            }
        }
        if !Self::is_exact(analyzer, layout) {
            return None;
        }

        let near = pair_distances(analyzer, layout).map(|mut pairs| {
            pairs.retain(|(_, distance)| *distance != 0);
            let pairs = pairs.into_iter();
            pairs.map(|(pair, d)| (pair, d as f64)).collect::<Box<_>>()
        });
        let distances = near.each_ref().map(|pairs| {
            let mut distances = vec![0.0; len * len];
            for &(PosPair(a, b), distance) in pairs {
                let (a, b) = (a as usize, b as usize);
                distances[a * len + b] = distance;
                distances[b * len + a] = distance;
            }
            distances.into()
        });

        let neighbors = near.each_ref().map(|pairs| {
            let mut neighbors = vec![Vec::new(); len];
            for &(PosPair(a, b), distance) in pairs {
                neighbors[a as usize].push((b, distance));
                neighbors[b as usize].push((a, distance));
            }
            neighbors.into()
        });

        let has_thumbs = layout.fingers.iter().any(|f| f.is_thumb());
        let used_fingers = (0..FINGERS)
            .filter(|&f| has_thumbs || !THUMBS.contains(&f))
            .collect::<Vec<_>>();
        let finger_count = used_fingers.len();
        let number = |f: Finger| used_fingers.iter().position(|used| *used == f as usize);

        let mut table = Self {
            len,
            chars: layout.keys.clone(),
            key_of,
            is_used,
            fingers: layout
                .fingers
                .iter()
                .map(|f| number(*f).expect("this finger is used") as u8)
                .collect(),
            finger_count,
            is_left: layout
                .fingers
                .iter()
                .map(|f| f.hand() == Hand::Left)
                .collect(),
            one_handed: Vec::new(),
            distances,
            near,
            neighbors,
            pairs: [(); COSTS].map(|_| vec![0.0; len * len].into()),
            counts: [(); KEY_COSTS].map(|_| vec![0.0; len].into()),
            key_costs: key_costs(analyzer, layout)
                .map(|costs| costs.into_iter().map(|c| c as f64).collect()),
            patterns: PatternScores::get(analyzer, &used_fingers),
            distinct: [(); 3].map(|_| SparseTable::new(len * len, len)),
            lists: None,
            repeated: [(); REPEATED_KINDS].map(|_| SparseTable::new(len, len)),
            single: vec![0.0; len].into(),
            counts_version: 0,
        };

        let mut arrangement = Arrangement {
            fingers: table.fingers.clone(),
            costs: vec![0.0; len * len].into(),
            keys: (0..len as u8).collect(),
            trigrams: TrigramScores {
                fingers: table.fingers.clone(),
                moved: vec![0.0; len * finger_count].into(),
                swapped: vec![0.0; len * len].into(),
                total: 0.0,
            },
            score: 0,
            counts_version: 0,
        };
        let chars = table.chars.clone();
        table.change_counts(
            &chars,
            |c| [data.get_char_u(c), data.get_same_key_weighted_bigram_u(c)],
            |a, b| {
                [
                    data.get_same_finger_weighted_bigram_u([a, b]),
                    data.get_stretch_weighted_bigram_u([a, b]),
                    data.get_bigram_u([a, b]) + data.get_bigram_u([b, a]),
                ]
            },
            data.gen_trigrams()
                .iter()
                .copied()
                .take(analyzer.trigram_precision),
            Some(&mut arrangement),
        );
        table.lists = Some(table.distinct.each_ref().map(|trigrams| {
            let keys = (0..len).map(|key| {
                let rows = (0..len).flat_map(|first| {
                    let row = trigrams.row(key * len + first);
                    row.map(move |(second, count)| ([first as u8, second as u8], count))
                });
                rows.collect()
            });
            keys.collect()
        }));

        Some((table, arrangement))
    }

    /// Whether everything that gets added up is an integer that `f64` is exact for.
    pub fn is_exact(analyzer: &Oxeylyzer, layout: &FastLayout) -> bool {
        let data = &analyzer.data;
        let highest = |scores: &mut dyn Iterator<Item = i64>| {
            scores.map(i64::unsigned_abs).max().unwrap_or(0) as f64
        };
        let sum = |counts: &[i64]| counts.iter().map(|c| c.unsigned_abs() as f64).sum::<f64>();

        let chars = sum(&data.chars);
        let pairs = [
            sum(&data.same_finger_weighted_bigrams),
            sum(&data.stretch_weighted_bigrams),
            2.0 * chars,
        ];
        let distances = pair_distances(analyzer, layout);
        let pairs = distances.iter().zip(pairs).map(|(distances, count)| {
            highest(&mut distances.iter().map(|(_, distance)| *distance)) * count
        });
        let patterns = analyzer.trigram_patterns.iter();
        let trigrams = highest(&mut patterns.map(|p| analyzer.pattern_weight(*p))) * chars;
        let key_counts = [chars, sum(&data.same_key_weighted_bigrams)];
        let keys = key_costs(analyzer, layout)
            .into_iter()
            .zip(key_counts)
            .map(|(costs, count)| highest(&mut costs.into_iter()) * count);

        // No sum has everything in it more than 16 times
        let fits_in_table = highest(&mut data.trigrams.iter().copied()) <= u32::MAX as f64;
        fits_in_table
            && 16.0 * (pairs.sum::<f64>() + trigrams + keys.sum::<f64>())
                < (1u64 << f64::MANTISSA_DIGITS) as f64
    }

    /// Changes the counts that the score is based on: how often each of these characters is used for
    /// each kind of cost, how often any other one is used together with them, and how often trigrams
    /// are used. Trigrams that don't count anymore have a count of 0.
    ///
    /// Without an arrangement to update, use [`Self::set_up_to_date`] with one that already is.
    pub fn change_counts(
        &mut self,
        changed_chars: &[u8],
        key_counts: impl Fn(u8) -> [i64; KEY_COSTS],
        pair_counts: impl Fn(u8, u8) -> [i64; COSTS],
        trigrams: impl Iterator<Item = ([u8; 3], i64)>,
        mut arrangement: Option<&mut Arrangement>,
    ) {
        if let Some(arrangement) = &arrangement {
            assert_eq!(arrangement.counts_version, self.counts_version);
        }
        self.counts_version += 1;
        self.lists = None;

        for &c in changed_chars {
            // Empty keys can be there more than once, but are never used
            let Some(key) = self.key_of[c as usize] else {
                continue;
            };
            let counts = key_counts(c);
            self.is_used[key as usize] = counts[0] != 0;
            self.change_pairs(
                key as usize,
                counts,
                &pair_counts,
                arrangement.as_deref_mut(),
            );
        }
        for (trigram, count) in trigrams {
            // Trigrams with keys that aren't on the layout never count
            if let [Some(a), Some(b), Some(c)] = trigram.map(|c| self.key_of[c as usize]) {
                let scores = arrangement.as_deref_mut().map(|a| &mut a.trigrams);
                self.set_trigram(Trigram::new([a, b, c]), count as f64, scores);
            }
        }

        if let Some(arrangement) = arrangement {
            self.set_up_to_date(arrangement);
            self.update_score(arrangement);
        }
    }

    /// Marks an arrangement as being for the current counts.
    pub fn set_up_to_date(&self, arrangement: &mut Arrangement) {
        arrangement.counts_version = self.counts_version;
    }

    /// Updates how often a key is used, also together with every other one.
    fn change_pairs(
        &mut self,
        key: usize,
        counts: [i64; KEY_COSTS],
        pair_counts: impl Fn(u8, u8) -> [i64; COSTS],
        mut arrangement: Option<&mut Arrangement>,
    ) {
        let len = self.len;
        let kinds = self.counts.iter_mut().zip(&self.key_costs).zip(counts);
        for ((counts, key_costs), count) in kinds {
            let added = count as f64 - std::mem::replace(&mut counts[key], count as f64);
            if let Some(arrangement) = arrangement.as_deref_mut() {
                let costs = arrangement.costs.chunks_exact_mut(len);
                for (costs, key_cost) in costs.zip(key_costs) {
                    costs[key] += added * key_cost;
                }
            }
        }

        let mut changes = [[0.0; 256]; COSTS];
        for other in 0..len {
            let counts = pair_counts(self.chars[key], self.chars[other]);
            for ((pairs, changes), count) in self.pairs.iter_mut().zip(&mut changes).zip(counts) {
                changes[other] = count as f64 - pairs[key * len + other];
                pairs[key * len + other] = count as f64;
                pairs[other * len + key] = count as f64;
            }
        }

        let Some(Arrangement { keys, costs, .. }) = arrangement else {
            return;
        };
        for (neighbors, changes) in self.neighbors.iter().zip(&changes) {
            for (position, &other) in keys.iter().enumerate() {
                let other = other as usize;
                for &(near, distance) in &neighbors[position] {
                    let costs = &mut costs[near as usize * len..][..len];
                    if other == key {
                        for (cost, change) in costs.iter_mut().zip(changes) {
                            *cost += distance * change;
                        }
                    } else {
                        costs[key] += distance * changes[other];
                    }
                }
            }
        }
    }

    /// Changes how often a trigram is used.
    fn set_trigram(&mut self, trigram: Trigram, count: f64, scores: Option<&mut TrigramScores>) {
        let len = self.len;
        let old_count = match trigram {
            Trigram::Distinct([a, b, c]) => self.distinct[0].get(a * len + b, c),
            Trigram::Repeated(twice, once, place) => self.repeated[place * 2].get(twice, once),
            Trigram::Single(key) => self.single[key],
        };
        if count == old_count {
            return;
        }
        match trigram {
            Trigram::Distinct([a, b, c]) => {
                self.distinct[0].set(a * len + b, c, count);
                self.distinct[1].set(b * len + a, c, count);
                self.distinct[2].set(c * len + a, b, count);
            }
            Trigram::Repeated(twice, once, place) => {
                self.repeated[place * 2].set(twice, once, count);
                self.repeated[place * 2 + 1].set(once, twice, count);
            }
            Trigram::Single(key) => self.single[key] = count,
        }

        if let Some(scores) = scores {
            match self.finger_count {
                FINGERS_WITHOUT_THUMBS => {
                    self.add_trigram::<FINGERS_WITHOUT_THUMBS>(scores, trigram, count - old_count)
                }
                _ => self.add_trigram::<FINGERS>(scores, trigram, count - old_count),
            }
        }
    }

    /// Updates the scores for a trigram that is used this much more often.
    fn add_trigram<const F: usize>(
        &self,
        scores: &mut TrigramScores,
        trigram: Trigram,
        count: f64,
    ) {
        let len = self.len;
        let TrigramScores {
            fingers,
            moved,
            swapped,
            total,
        } = scores;
        let moved = moved.as_chunks_mut::<F>().0;
        let finger = |key: usize| fingers[key] as usize;

        match trigram {
            Trigram::Distinct(keys) => {
                let [a, b, c] = keys;
                let [finger_a, finger_b, finger_c] = keys.map(finger);
                let places = self.patterns.places.each_ref();
                let own = |place: usize, first: usize, second: usize| {
                    &places[place].own.as_chunks::<F>().0[first * F + second]
                };
                add(&mut moved[a], own(0, finger_b, finger_c), count);
                add(&mut moved[b], own(1, finger_a, finger_c), count);
                add(&mut moved[c], own(2, finger_a, finger_b), count);

                let [with_b, with_c, others, _] =
                    places[0].swapped[(finger_a * F + finger_b) * F + finger_c];
                swapped[a * len + b] += with_b * count;
                swapped[a * len + c] += with_c * count;
                swapped[b * len + c] += others * count;
                *total += own(0, finger_b, finger_c)[finger_a] * count;
            }
            Trigram::Repeated(twice, once, place) => {
                let kind = place * 2;
                let [for_twice, for_once] = [(kind + 1, once), (kind, twice)].map(|(kind, key)| {
                    // From the side of the other key this is a row, instead of a column
                    &self.patterns.repeated[kind].as_chunks::<F>().0[finger(key)]
                });
                add(&mut moved[twice], for_twice, count);
                add(&mut moved[once], for_once, count);
                swapped[twice * len + once] +=
                    self.repeated_correction::<F>(kind, finger(twice), finger(once)) * count;
                *total += for_twice[finger(twice)] * count;
            }
            Trigram::Single(key) => {
                let scores = &self.patterns.single.as_chunks::<F>().0[0];
                add(&mut moved[key], scores, count);
                *total += scores[finger(key)] * count;
            }
        }
    }

    pub fn scratch(&self) -> Scratch {
        Scratch {
            by_finger: vec![0.0; self.finger_count * self.len].into(),
            gains: vec![0.0; self.len * self.len].into(),
        }
    }

    /// Puts the characters of this arrangement on the layout.
    pub fn write_keys(&self, arrangement: &Arrangement, layout: &mut FastLayout) {
        for (position, &key) in arrangement.keys.iter().enumerate() {
            let c = self.chars[key as usize];
            layout.keys[position] = c;
            layout.char_to_finger[c as usize] = Some(layout.fingers[position]);
        }
    }

    /// Whether swapping these positions can change anything.
    #[inline]
    fn can_swap(&self, PosPair(p1, p2): PosPair, a: u8, b: u8) -> bool {
        p1 != p2
            && self.chars[a as usize] != self.chars[b as usize]
            && (self.is_used[a as usize] || self.is_used[b as usize])
            && (self.one_handed.is_empty() || self.keeps_hands(PosPair(p1, p2), a, b))
    }

    fn keeps_hands(&self, swap: PosPair, a: u8, b: u8) -> bool {
        !self.is_between_hands(swap)
            || !(self.one_handed.contains(&a) || self.one_handed.contains(&b))
    }

    /// Whether this swap moves both keys to the other hand.
    pub fn is_between_hands(&self, PosPair(p1, p2): PosPair) -> bool {
        self.is_left[p1 as usize] != self.is_left[p2 as usize]
    }

    /// Never swaps the keys for these characters with one on the other hand.
    pub fn keep_on_hand(&mut self, chars: impl Iterator<Item = u8>) {
        self.one_handed = chars.filter_map(|c| self.key_of[c as usize]).collect();
    }

    /// The character at each position.
    pub fn chars_of<'a>(&'a self, arrangement: &'a Arrangement) -> impl Iterator<Item = u8> + 'a {
        arrangement.keys.iter().map(|&key| self.chars[key as usize])
    }

    /// Swaps two keys without updating the score. Returns whether the swap could change anything.
    pub fn swap(&self, arrangement: &mut Arrangement, swap: PosPair) -> bool {
        let len = self.len;
        let (p1, p2) = (swap.0 as usize, swap.1 as usize);
        let (a, b) = (arrangement.keys[p1], arrangement.keys[p2]);

        if !self.can_swap(swap, a, b) {
            return false;
        }

        arrangement.keys.swap(p1, p2);
        arrangement.fingers.swap(a as usize, b as usize);

        for (neighbors, pairs) in self.neighbors.iter().zip(&self.pairs) {
            let pairs_a = &pairs[a as usize * len..][..len];
            let pairs_b = &pairs[b as usize * len..][..len];

            for (near, sign) in [(p1, 1.0), (p2, -1.0)] {
                for &(position, distance) in &neighbors[near] {
                    let costs = &mut arrangement.costs[position as usize * len..][..len];
                    let distance = distance * sign;
                    for ((cost, pair_a), pair_b) in costs.iter_mut().zip(pairs_a).zip(pairs_b) {
                        *cost += distance * (pair_b - pair_a);
                    }
                }
            }
        }

        true
    }

    /// Finds the first swap with the highest score that is higher than `best_score`.
    pub fn best_swap(
        &self,
        arrangement: &mut Arrangement,
        scratch: &mut Scratch,
        swaps: &Swaps,
        best_score: i64,
    ) -> Option<(PosPair, i64)> {
        self.calculate_gains(arrangement, scratch);

        let current = arrangement.score;
        let mut best_gain = best_score as f64 - current as f64;
        let mut best = None;

        // Swaps that don't change anything have a gain of 0
        let is_any_possible = self.one_handed.is_empty()
            && (best_score >= current || self.is_used.iter().all(|is_used| *is_used));
        if let Some(is_free) = &swaps.is_free
            && is_any_possible
        {
            let len = self.len;
            let gains = &mut scratch.gains;
            let mut positions = [0; 256];
            for (position, &key) in (0..).zip(&arrangement.keys) {
                positions[key as usize] = position;
                if !is_free[position as usize] {
                    gains[key as usize * len..][..len].fill(f64::NEG_INFINITY);
                }
            }

            for a in 1..len {
                for (b, to_a) in gains[a * len..][..a].iter().enumerate() {
                    let gain = to_a + gains[b * len + a];
                    if gain >= best_gain {
                        let (p1, p2) = (positions[a], positions[b]);
                        let swap = PosPair(p1.min(p2), p1.max(p2));
                        // Keys can be in any order, but the first positions go first
                        if gain > best_gain || best.is_some_and(|best| swap < best) {
                            best_gain = gain;
                            best = Some(swap);
                        }
                    }
                }
            }
        } else {
            for &swap in swaps.iter() {
                let (gain, a, b) = self.gain(arrangement, scratch, swap);
                if gain > best_gain && self.can_swap(swap, a, b) {
                    best_gain = gain;
                    best = Some(swap);
                }
            }
        }

        Some((best?, current + best_gain as i64))
    }

    /// All swaps with a higher score than now, with that score.
    pub fn better_swaps(
        &self,
        arrangement: &mut Arrangement,
        scratch: &mut Scratch,
        swaps: &[PosPair],
    ) -> Vec<(i64, PosPair)> {
        self.calculate_gains(arrangement, scratch);

        let mut better = Vec::new();
        for &swap in swaps {
            let (gain, a, b) = self.gain(arrangement, scratch, swap);
            if gain > 0.0 && self.can_swap(swap, a, b) {
                better.push((arrangement.score + gain as i64, swap));
            }
        }
        better
    }

    /// The score after a swap, if it could change anything.
    pub fn score_swap(&self, arrangement: &mut Arrangement, swap: PosPair) -> Option<i64> {
        let len = self.len;
        let (p1, p2) = (swap.0 as usize, swap.1 as usize);
        let (a, b) = (arrangement.keys[p1] as usize, arrangement.keys[p2] as usize);
        if !self.can_swap(swap, a as u8, b as u8) {
            return None;
        }
        self.update_trigram_scores(arrangement);

        let costs1 = &arrangement.costs[p1 * len..][..len];
        let costs2 = &arrangement.costs[p2 * len..][..len];
        let mut gain = costs1[b] - costs1[a] + costs2[a] - costs2[b];
        for (distances, pairs) in self.distances.iter().zip(&self.pairs) {
            gain -= distances[p1 * len + p2] * swapped_pair(pairs, len, a, b);
        }

        let (f1, f2) = (self.fingers[p1] as usize, self.fingers[p2] as usize);
        let TrigramScores { moved, swapped, .. } = &arrangement.trigrams;
        let moved_a = &moved[a * self.finger_count..][..self.finger_count];
        let moved_b = &moved[b * self.finger_count..][..self.finger_count];
        gain += moved_a[f2] - moved_a[f1] + moved_b[f1] - moved_b[f2];
        gain += swapped[a * len + b] + swapped[b * len + a];

        Some(arrangement.score + gain as i64)
    }

    /// How much the score changes with a swap, and the keys that are swapped. Only correct if the
    /// swap can change anything.
    #[inline]
    fn gain(
        &self,
        arrangement: &Arrangement,
        scratch: &Scratch,
        PosPair(p1, p2): PosPair,
    ) -> (f64, u8, u8) {
        let (p1, p2) = (p1 as usize, p2 as usize);
        let (a, b) = (arrangement.keys[p1], arrangement.keys[p2]);
        let gains = &scratch.gains;
        let gain =
            gains[a as usize * self.len + b as usize] + gains[b as usize * self.len + a as usize];

        (gain, a, b)
    }

    /// Updates [`Scratch::gains`] for this arrangement.
    fn calculate_gains(&self, arrangement: &mut Arrangement, scratch: &mut Scratch) {
        self.update_trigram_scores(arrangement);

        let len = self.len;
        let Arrangement {
            keys,
            costs,
            trigrams: TrigramScores { moved, swapped, .. },
            ..
        } = arrangement;
        let Scratch { by_finger, gains } = scratch;

        for (key, moved) in moved.chunks_exact(self.finger_count).enumerate() {
            for (finger, score) in moved.iter().enumerate() {
                by_finger[finger * len + key] = *score;
            }
        }

        for (p, costs) in costs.chunks_exact(len).enumerate() {
            let key = keys[p] as usize;
            let gains = &mut gains[key * len..][..len];
            let moved = &by_finger[self.fingers[p] as usize * len..][..len];
            let swapped = &swapped[key * len..][..len];
            let current = costs[key] + moved[key];

            for (((gain, cost), moved), swapped) in
                gains.iter_mut().zip(costs).zip(moved).zip(swapped)
            {
                *gain = cost + moved + swapped - current;
            }
        }

        // The costs of a key assume that the other one stays
        for (near, pairs) in self.near.iter().zip(&self.pairs) {
            for &(PosPair(p1, p2), distance) in near {
                let (a, b) = (keys[p1 as usize] as usize, keys[p2 as usize] as usize);
                gains[a * len + b] -= distance * swapped_pair(pairs, len, a, b);
            }
        }
    }

    /// Updates the trigram scores for keys that are on another finger than before.
    fn update_trigram_scores(&self, arrangement: &mut Arrangement) {
        match self.finger_count {
            FINGERS_WITHOUT_THUMBS => {
                self.update_trigram_scores_for::<FINGERS_WITHOUT_THUMBS>(arrangement)
            }
            _ => self.update_trigram_scores_for::<FINGERS>(arrangement),
        }
    }

    fn update_trigram_scores_for<const F: usize>(&self, arrangement: &mut Arrangement) {
        let Arrangement {
            fingers, trigrams, ..
        } = arrangement;

        for (key, &finger) in fingers.iter().enumerate() {
            if trigrams.fingers[key] != finger {
                self.move_key::<F>(trigrams, key, finger as usize);
            }
        }
    }

    /// Updates the trigram scores for a key that moves to another finger.
    fn move_key<const F: usize>(&self, scores: &mut TrigramScores, key: usize, new: usize) {
        let len = self.len;
        let TrigramScores {
            fingers,
            moved,
            swapped,
            total,
        } = scores;
        let moved = moved.as_chunks_mut::<F>().0;
        let old = std::mem::replace(&mut fingers[key], new as u8) as usize;
        let finger = |key: usize| fingers[key] as usize;

        // The scores of the key itself only depend on where the others are
        *total += moved[key][new] - moved[key][old];

        let mut swapped_own = [0.0; 256];
        let sign = if new > old { 1.0 } else { -1.0 };
        for (place, patterns) in self.patterns.places.iter().enumerate() {
            let mut key_move = KeyMove {
                changes: patterns.changes::<F>(old.min(new), old.max(new)),
                sign,
                fingers,
                moved,
                swapped,
                swapped_own: &mut swapped_own,
            };

            if let Some(lists) = &self.lists {
                let trigrams = lists[place][key].chunk_by(|a, b| a.0[0] == b.0[0]);
                for trigrams in trigrams {
                    let first = trigrams[0].0[0] as usize;
                    let with_first = trigrams.iter();
                    key_move.add(
                        first,
                        with_first.map(|&([_, second], count)| (second as usize, count)),
                    );
                }
            } else {
                let trigrams = &self.distinct[place];
                for first in 0..len {
                    if !trigrams.is_empty(key * len + first) {
                        key_move.add(first, trigrams.row(key * len + first));
                    }
                }
            }
        }
        for (total, change) in swapped[key * len..][..len].iter_mut().zip(swapped_own) {
            *total += change;
        }

        for (kind, trigrams) in self.repeated.iter().enumerate() {
            let scores = self.patterns.repeated[kind].as_chunks::<F>().0;
            for (other, count) in trigrams.row(key) {
                add(&mut moved[other], &scores[new], count);
                add(&mut moved[other], &scores[old], -count);

                let correction = |own| self.repeated_correction::<F>(kind, own, finger(other));
                swapped[key * len + other] += (correction(new) - correction(old)) * count;
            }
        }
    }

    /// How much swapping the two keys of a trigram differs from moving each of them to the finger of
    /// the other.
    #[inline]
    fn repeated_correction<const F: usize>(&self, kind: usize, own: usize, other: usize) -> f64 {
        let scores = self.patterns.repeated[kind].as_chunks::<F>().0;
        scores[other][own] - scores[other][other] - scores[own][own] + scores[own][other]
    }

    /// Accepts the best swap until none improve the score or there have been `max_swaps`. The first
    /// swap is accepted even if it makes the score worse. Stops early if the function returns false
    /// for the keys after a swap.
    pub fn climb(
        &self,
        arrangement: &mut Arrangement,
        scratch: &mut Scratch,
        swaps: &Swaps,
        max_swaps: usize,
        mut should_continue: impl FnMut(&[u8]) -> bool,
    ) -> Climbed {
        let mut best_score = SMALLEST_SCORE;

        for _ in 0..max_swaps {
            let Some((swap, score)) = self.best_swap(arrangement, scratch, swaps, best_score)
            else {
                return Climbed::ToTop;
            };

            self.swap(arrangement, swap);
            arrangement.score = score;
            best_score = score;

            // What happens next only depends on the arrangement from here on
            if !should_continue(&arrangement.keys) {
                return Climbed::Stopped;
            }
        }

        Climbed::MaxSwaps
    }

    /// Updates the score after swapping keys with [`Self::swap`].
    pub fn update_score(&self, arrangement: &mut Arrangement) {
        self.update_trigram_scores(arrangement);
        let Arrangement { keys, costs, .. } = arrangement;

        let kinds = self.counts.iter().zip(&self.key_costs);
        let single_keys = kinds
            .flat_map(|(counts, costs)| {
                let costs = keys.iter().zip(costs);
                costs.map(|(key, cost)| counts[*key as usize] * cost)
            })
            .sum::<f64>();
        let costs = keys
            .iter()
            .enumerate()
            .map(|(position, key)| costs[position * self.len + *key as usize])
            .sum::<f64>();
        // This has every pair twice, once from each side
        let pairs = (costs - single_keys) / 2.0;

        arrangement.score = (pairs + single_keys + arrangement.trigrams.total) as i64;
    }
}

/// How much each pair of positions costs, for each kind.
fn pair_distances(analyzer: &Oxeylyzer, layout: &FastLayout) -> [Vec<(PosPair, i64)>; COSTS] {
    let with_distance = |pairs: &[BigramPair]| {
        let pairs = pairs.iter();
        pairs
            .map(|&BigramPair { pair, dist }| (pair, dist))
            .collect()
    };
    let pinky_ring = layout.pinky_ring_indices.pairs.iter();

    [
        with_distance(&layout.fspeed_indices.all),
        with_distance(&layout.stretch_indices.all_pairs),
        pinky_ring
            .map(|&pair| (pair, analyzer.weights.pinky_ring_bigrams))
            .collect(),
    ]
}

/// See [`SwapTable::key_costs`].
fn key_costs(analyzer: &Oxeylyzer, layout: &FastLayout) -> [Vec<i64>; KEY_COSTS] {
    let weights = &analyzer.weights;
    let usage = &layout.usage_indices;
    let fingers = || layout.fingers.iter().map(|finger| *finger as usize);

    [
        fingers()
            .enumerate()
            .map(|(i, finger)| weights.press_cost(usage, finger, i))
            .collect(),
        fingers().map(|f| weights.skb_distances[f]).collect(),
    ]
}

/// How much more often two keys are used at the same time as themselves than as each other, which is
/// what a swap of two keys next to each other has to be corrected for.
#[inline]
fn swapped_pair(pairs: &[f64], len: usize, a: usize, b: usize) -> f64 {
    pairs[a * len + a] + pairs[b * len + b] - 2.0 * pairs[a * len + b]
}

#[inline]
fn add<const N: usize>(totals: &mut [f64; N], scores: &[f64; N], count: f64) {
    // Reading everything before writing anything is what lets the compiler use SIMD here
    let (old, scores) = (*totals, *scores);
    *totals = std::array::from_fn(|i| old[i] + scores[i] * count);
}

#[cfg(test)]
mod tests {
    use nanorand::{Rng, WyRand};

    use super::*;
    use crate::{
        data::{Data, mix::MAX_CHARS},
        generate::test_util,
        weights::Config,
    };

    /// Compares every swap with `score_swap_cached` while making random swaps.
    fn assert_scores_match(analyzer: &Oxeylyzer, layout: &FastLayout) {
        let mut layout = layout.clone();
        let (table, mut arrangement) = SwapTable::new(analyzer, &layout).unwrap();
        let mut scratch = table.scratch();
        let swaps = Swaps::from(layout.possible_swaps.to_vec());
        let mut rng = WyRand::new_seed(1);

        for _ in 0..200 {
            let mut cache = analyzer.initialize_cache(&layout);
            assert_eq!(arrangement.score, cache.total_score());

            for &swap in swaps.iter() {
                let expected = analyzer.score_swap_cached(&mut layout, &swap, &cache);
                let swap = vec![swap].into();
                let scored = table.best_swap(&mut arrangement, &mut scratch, &swap, SMALLEST_SCORE);
                assert_eq!(scored.map(|(_, score)| score), expected);
            }

            let best_score = Some(SMALLEST_SCORE);
            let expected = analyzer.best_swap_cached(&mut layout, &cache, &swaps, best_score);
            let best = table.best_swap(&mut arrangement, &mut scratch, &swaps, SMALLEST_SCORE);
            assert_eq!(best.map(|(swap, _)| swap), expected.0);

            let swap = swaps[rng.generate_range(0..swaps.len())];
            let accepted = analyzer.accept_swap(&mut layout, &swap, &mut cache);
            assert_eq!(table.swap(&mut arrangement, swap), accepted.is_some());
            table.update_score(&mut arrangement);
        }

        let mut written = layout.random();
        table.write_keys(&arrangement, &mut written);
        assert_eq!(written.keys, layout.keys);
        assert_eq!(written.char_to_finger, layout.char_to_finger);
    }

    #[test]
    fn scores_match_the_cached_scores() {
        assert_scores_match(test_util::analyzer(), test_util::qwerty());

        let analyzer = test_util::magic_analyzer();
        let opal = analyzer.fast_layout(&test_util::opal(), &[]);
        assert_scores_match(analyzer, &opal);

        let analyzer = test_util::adaptive_analyzer();
        let opal = analyzer.fast_layout(&test_util::opal_adaptive(), &[]);
        assert_scores_match(analyzer, &opal);
    }

    #[test]
    fn scores_have_to_be_exact() {
        let mut analyzer = test_util::analyzer().clone();
        assert!(SwapTable::is_exact(&analyzer, test_util::qwerty()));

        analyzer.data.chars[1] = 1 << 50;
        assert!(SwapTable::new(&analyzer, test_util::qwerty()).is_none());
    }

    #[test]
    fn scores_are_exact_for_the_largest_corpora() {
        let base = concat!(std::env!("CARGO_MANIFEST_DIR"), "/../");
        let config = Config::with_loaded_weights(format!("{base}config.toml")).unwrap();
        let mut data = Data::load(format!("{base}static/language_data/shai.json")).unwrap();
        for total in [
            &mut data.char_total,
            &mut data.bigram_total,
            &mut data.skipgram_total,
            &mut data.skipgram2_total,
            &mut data.skipgram3_total,
            &mut data.trigram_total,
        ] {
            *total *= 100;
        }

        let analyzer = Oxeylyzer::new(data, config);
        assert_eq!(analyzer.data.char_total, MAX_CHARS);
        assert!(SwapTable::is_exact(&analyzer, test_util::qwerty()));
    }

    #[test]
    fn only_empty_keys_can_be_repeated() {
        let analyzer = test_util::analyzer();
        let mut layout =
            serde_json::to_value(crate::layout::Layout::from(test_util::qwerty().clone())).unwrap();
        layout["layers"]["main"][2] = "z x c v b  n m , . ;".into();
        let layout = serde_json::from_value::<crate::layout::Layout>(layout).unwrap();
        let layout = analyzer.fast_layout(&layout, &[]);
        assert!(SwapTable::new(analyzer, &layout).is_none());

        // Multiple empty keys are fine
        let mut empty = test_util::qwerty().clone();
        for position in [3, 17, 29] {
            empty.keys[position] = 0;
        }
        empty.char_to_finger.fill(None);
        for (position, &c) in empty.keys.iter().enumerate() {
            empty.char_to_finger[c as usize] = Some(empty.fingers[position]);
        }
        assert_scores_match_except_fingers(analyzer, &empty);
    }

    fn assert_scores_match_except_fingers(analyzer: &Oxeylyzer, layout: &FastLayout) {
        let (table, mut arrangement) = SwapTable::new(analyzer, layout).unwrap();
        let mut layout = layout.clone();
        let cache = analyzer.initialize_cache(&layout);

        for &swap in layout.possible_swaps.clone().iter() {
            let expected = analyzer.score_swap_cached(&mut layout, &swap, &cache);
            let scored = table.best_swap(
                &mut arrangement,
                &mut table.scratch(),
                &vec![swap].into(),
                SMALLEST_SCORE,
            );
            assert_eq!(scored.map(|(_, score)| score), expected);
        }
    }
}
