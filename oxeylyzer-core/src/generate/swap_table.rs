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
struct PatternScores {
    places: [PlaceScores; 3],
    /// Trigrams that have one key twice, by the place of the key that is there once. First for when
    /// the key itself is the repeated one, and then for when it's the other one. By the finger of
    /// the key itself, with a score for each finger of the other one.
    repeated: [Box<[f64]>; REPEATED_KINDS],
    /// Trigrams with a single key.
    single: Box<[f64]>,
}

impl PatternScores {
    /// `fingers` are the ones on the layout, in the order they are numbered.
    fn new(analyzer: &Oxeylyzer, fingers: &[usize]) -> Self {
        let len = fingers.len();
        let trigrams = || {
            let fingers = move || 0..len;
            fingers()
                .flat_map(move |a| fingers().flat_map(move |b| fingers().map(move |c| [a, b, c])))
        };
        let scores = trigrams()
            .map(|trigram| {
                let [a, b, c] = trigram.map(|f| fingers[f]);
                let pattern = analyzer.trigram_patterns[a * 100 + b * 10 + c];
                analyzer.pattern_weight(pattern) as f64
            })
            .collect::<Vec<_>>();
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
        }
    }
}

/// A trigram of three different keys, listed for one of them.
#[derive(Clone, Copy, Default)]
struct DistinctTrigram {
    /// The other two keys, in order.
    others: [u8; 2],
    count: f64,
}

/// A trigram with one key twice, listed for one of the two keys.
#[derive(Clone, Copy, Default)]
struct RepeatedTrigram {
    other: u8,
    /// Which of [`PatternScores::repeated`] it is.
    kind: u8,
    count: f64,
}

/// Lists of trigrams, one for each key.
#[derive(Default)]
struct ByKey<T> {
    starts: Vec<u32>,
    trigrams: Vec<T>,
}

impl<T: Copy + Default> ByKey<T> {
    fn update(&mut self, keys: usize, trigrams: impl Iterator<Item = (u8, T)> + Clone) {
        self.starts.clear();
        self.starts.resize(keys + 2, 0);
        for (key, _) in trigrams.clone() {
            self.starts[key as usize + 2] += 1;
        }
        for i in 2..self.starts.len() {
            self.starts[i] += self.starts[i - 1];
        }

        self.trigrams
            .resize(self.starts[keys + 1] as usize, T::default());
        for (key, trigram) in trigrams {
            let next = &mut self.starts[key as usize + 1];
            self.trigrams[*next as usize] = trigram;
            *next += 1;
        }
    }

    fn get(&self, key: usize) -> &[T] {
        &self.trigrams[self.starts[key] as usize..self.starts[key + 1] as usize]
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
    neighbors: [ByKey<(u8, f64)>; COSTS],
    /// How often a pair of keys is used, weighted, by both keys.
    pairs: [Box<[f64]>; COSTS],
    /// How often each key is used.
    counts: Box<[f64]>,
    /// The cost of each press of the key at each position.
    press_costs: Box<[f64]>,
    patterns: PatternScores,
    /// Trigrams of three different keys, by the key at each place.
    distinct: [ByKey<DistinctTrigram>; 3],
    /// Trigrams with one key twice, by both of the keys.
    repeated: ByKey<RepeatedTrigram>,
    /// Trigrams with a single key.
    single: Vec<(u8, f64)>,
    /// Memory for sorting trigrams.
    unsorted: Unsorted,
    /// Changes when the counts do.
    counts_version: u64,
}

#[derive(Default)]
struct Unsorted {
    distinct: Vec<([u8; 3], f64)>,
    repeated: Vec<(u8, RepeatedTrigram)>,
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
}

impl Clone for Arrangement {
    fn clone(&self) -> Self {
        Self {
            keys: self.keys.clone(),
            fingers: self.fingers.clone(),
            costs: self.costs.clone(),
            trigrams: self.trigrams.clone(),
            score: self.score,
        }
    }

    fn clone_from(&mut self, other: &Self) {
        self.keys.clone_from(&other.keys);
        self.fingers.clone_from(&other.fingers);
        self.costs.clone_from(&other.costs);
        self.trigrams.clone_from(&other.trigrams);
        self.score = other.score;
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
    counts_version: Option<u64>,
}

impl Clone for TrigramScores {
    fn clone(&self) -> Self {
        Self {
            fingers: self.fingers.clone(),
            moved: self.moved.clone(),
            swapped: self.swapped.clone(),
            total: self.total,
            counts_version: self.counts_version,
        }
    }

    fn clone_from(&mut self, other: &Self) {
        self.fingers.clone_from(&other.fingers);
        self.moved.clone_from(&other.moved);
        self.swapped.clone_from(&other.swapped);
        self.total = other.total;
        self.counts_version = other.counts_version;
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
            let mut neighbors = ByKey::default();
            neighbors.update(
                len,
                pairs.iter().flat_map(|&(PosPair(a, b), distance)| {
                    [(a, (b, distance)), (b, (a, distance))]
                }),
            );
            neighbors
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
            counts: vec![0.0; len].into(),
            press_costs: press_costs(analyzer, layout).map(|c| c as f64).collect(),
            patterns: PatternScores::new(analyzer, &used_fingers),
            distinct: Default::default(),
            repeated: Default::default(),
            single: Vec::new(),
            unsorted: Default::default(),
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
                counts_version: None,
            },
            score: 0,
        };
        // This isn't needed, but moving keys is faster when trigrams with the same keys are together
        let mut trigrams = data
            .gen_trigrams()
            .iter()
            .take(analyzer.trigram_precision)
            .collect::<Vec<_>>();
        trigrams.sort_unstable();
        table.update_counts(
            |c| data.get_char_u(c),
            |a, b| {
                [
                    data.get_same_finger_weighted_bigram_u([a, b]),
                    data.get_stretch_weighted_bigram_u([a, b]),
                    data.get_bigram_u([a, b]) + data.get_bigram_u([b, a]),
                ]
            },
            trigrams.into_iter().copied(),
            &mut arrangement,
        );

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
        let presses = highest(&mut press_costs(analyzer, layout)) * chars;

        // No sum has everything in it more than 16 times
        16.0 * (pairs.sum::<f64>() + trigrams + presses) < (1u64 << f64::MANTISSA_DIGITS) as f64
    }

    /// Changes the counts that the score is based on: how often each character is used, how often two
    /// are used together for each kind of cost, and the trigrams that count.
    pub fn update_counts(
        &mut self,
        char_count: impl Fn(u8) -> i64,
        pair_counts: impl Fn(u8, u8) -> [i64; COSTS],
        trigrams: impl Iterator<Item = ([u8; 3], i64)>,
        arrangement: &mut Arrangement,
    ) {
        let len = self.len;
        self.counts_version += 1;

        for (i, &c) in self.chars.iter().enumerate() {
            let count = char_count(c);
            self.counts[i] = count as f64;
            self.is_used[i] = count != 0;
        }

        for (i, &a) in self.chars.iter().enumerate() {
            for (j, &b) in self.chars.iter().enumerate() {
                let i = i * len + j;
                for (pairs, count) in self.pairs.iter_mut().zip(pair_counts(a, b)) {
                    pairs[i] = count as f64;
                }
            }
        }

        let Unsorted { distinct, repeated } = &mut self.unsorted;
        distinct.clear();
        repeated.clear();
        self.single.clear();

        for (trigram, count) in trigrams {
            // Trigrams with keys that aren't on the layout never count
            let [Some(a), Some(b), Some(c)] = trigram.map(|c| self.key_of[c as usize]) else {
                continue;
            };
            let count = count as f64;
            let mut push_repeated = |twice, once, place: u8| {
                for (key, other, kind) in [(twice, once, place * 2), (once, twice, place * 2 + 1)] {
                    repeated.push((key, RepeatedTrigram { other, kind, count }));
                }
            };

            match (a == b, a == c, b == c) {
                (true, true, _) => self.single.push((a, count)),
                (true, ..) => push_repeated(a, c, 2),
                (_, true, _) => push_repeated(a, b, 1),
                (.., true) => push_repeated(b, a, 0),
                _ => distinct.push(([a, b, c], count)),
            }
        }

        self.repeated.update(len, repeated.iter().copied());
        for (place, by_key) in self.distinct.iter_mut().enumerate() {
            by_key.update(
                len,
                distinct.iter().map(|&([a, b, c], count)| {
                    let (key, others) = match place {
                        0 => (a, [b, c]),
                        1 => (b, [a, c]),
                        _ => (c, [a, b]),
                    };
                    (key, DistinctTrigram { others, count })
                }),
            );
        }

        self.update_costs(arrangement);
        self.update_score(arrangement);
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

    fn update_costs(&self, arrangement: &mut Arrangement) {
        let len = self.len;
        let Arrangement { keys, costs, .. } = arrangement;

        for (position, costs) in costs.chunks_exact_mut(len).enumerate() {
            for (cost, count) in costs.iter_mut().zip(&self.counts) {
                *cost = self.press_costs[position] * count;
            }
            for (distances, pairs) in self.distances.iter().zip(&self.pairs) {
                for (other, &key) in keys.iter().enumerate() {
                    let distance = distances[position * len + other];
                    if distance != 0.0 {
                        let pairs = &pairs[key as usize * len..][..len];
                        for (cost, pair) in costs.iter_mut().zip(pairs) {
                            *cost += distance * pair;
                        }
                    }
                }
            }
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
                for &(position, distance) in neighbors.get(near) {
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

    /// Calls the function with the score after each swap that could change anything.
    pub fn score_swaps(
        &self,
        arrangement: &mut Arrangement,
        scratch: &mut Scratch,
        swaps: &[PosPair],
        mut f: impl FnMut(PosPair, i64),
    ) {
        self.calculate_gains(arrangement, scratch);

        for &swap in swaps {
            let (gain, a, b) = self.gain(arrangement, scratch, swap);
            if self.can_swap(swap, a, b) {
                f(swap, arrangement.score + gain as i64);
            }
        }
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

        if trigrams.counts_version != Some(self.counts_version) {
            trigrams.fingers.copy_from_slice(fingers);
            self.count_trigram_scores::<F>(trigrams);
            trigrams.counts_version = Some(self.counts_version);
            return;
        }
        for (key, &finger) in fingers.iter().enumerate() {
            if trigrams.fingers[key] != finger {
                self.move_key::<F>(trigrams, key, finger as usize);
            }
        }
    }

    /// Calculates the trigram scores from all trigrams.
    fn count_trigram_scores<const F: usize>(&self, scores: &mut TrigramScores) {
        let len = self.len;
        let TrigramScores {
            fingers,
            moved,
            swapped,
            total,
            ..
        } = scores;
        let moved = moved.as_chunks_mut::<F>().0;
        let finger = |key: u8| fingers[key as usize] as usize;

        moved.fill([0.0; F]);
        swapped.fill(0.0);
        *total = 0.0;

        for (place, (patterns, by_key)) in
            self.patterns.places.iter().zip(&self.distinct).enumerate()
        {
            let own_scores = patterns.own.as_chunks::<F>().0;
            for (key, moved) in moved.iter_mut().enumerate() {
                let own = finger(key as u8);
                let mut scores = [0.0; F];
                for &DistinctTrigram {
                    others: [first, second],
                    count,
                } in by_key.get(key)
                {
                    let others = finger(first) * F + finger(second);
                    add(&mut scores, &own_scores[others], count);

                    if place == 0 {
                        let (first, second) = (first as usize, second as usize);
                        let [with_first, with_second, others, _] =
                            patterns.swapped[own * F * F + others];
                        swapped[key * len + first] += with_first * count;
                        swapped[key * len + second] += with_second * count;
                        swapped[first * len + second] += others * count;
                    }
                }
                if place == 0 {
                    *total += scores[own];
                }
                add(moved, &scores, 1.0);
            }
        }

        for (key, moved) in moved.iter_mut().enumerate() {
            let own = finger(key as u8);
            for &RepeatedTrigram { other, kind, count } in self.repeated.get(key) {
                // From the side of the other key this is a row, instead of a column
                let scores = &self.patterns.repeated[kind as usize ^ 1];
                let scores = &scores.as_chunks::<F>().0[finger(other)];
                add(moved, scores, count);
                if kind % 2 == 0 {
                    *total += scores[own] * count;
                    swapped[key * len + other as usize] +=
                        self.repeated_correction::<F>(kind, own, finger(other)) * count;
                }
            }
        }

        for &(key, count) in &self.single {
            let scores = &self.patterns.single;
            add(&mut moved[key as usize], &scores.as_chunks().0[0], count);
            *total += scores[finger(key)] * count;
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
            ..
        } = scores;
        let moved = moved.as_chunks_mut::<F>().0;
        let old = std::mem::replace(&mut fingers[key], new as u8) as usize;
        let finger = |key: u8| fingers[key as usize] as usize;

        // The scores of the key itself only depend on where the others are
        *total += moved[key][new] - moved[key][old];

        let mut swapped_own = [0.0; 256];
        let sign = if new > old { 1.0 } else { -1.0 };
        for (patterns, by_key) in self.patterns.places.iter().zip(&self.distinct) {
            let changes = patterns.changes::<F>(old.min(new), old.max(new));

            for trigrams in by_key.get(key).chunk_by(|a, b| a.others[0] == b.others[0]) {
                let first = trigrams[0].others[0];
                let first_finger = finger(first);
                let first = first as usize;
                let second_changes = &changes.second[first_finger];
                let swapped_changes = &changes.swapped[first_finger];
                let swapped = &mut swapped[first * len..][..len];
                let mut moved_first = [0.0; F];
                let mut swapped_first = 0.0;

                for &DistinctTrigram {
                    others: [_, second],
                    count,
                } in trigrams
                {
                    let second_finger = finger(second);
                    let second = second as usize;
                    let count = count * sign;
                    add(&mut moved_first, &changes.first[second_finger], count);
                    add(&mut moved[second], second_changes, count);

                    let [with_first, with_second, others, _] = swapped_changes[second_finger];
                    swapped_first += with_first * count;
                    swapped_own[second] += with_second * count;
                    swapped[second] += others * count;
                }
                add(&mut moved[first], &moved_first, 1.0);
                swapped_own[first] += swapped_first;
            }
        }

        for (total, change) in swapped[key * len..][..len].iter_mut().zip(swapped_own) {
            *total += change;
        }

        for &RepeatedTrigram { other, kind, count } in self.repeated.get(key) {
            let scores = self.patterns.repeated[kind as usize].as_chunks::<F>().0;
            let moved = &mut moved[other as usize];
            add(moved, &scores[new], count);
            add(moved, &scores[old], -count);

            let correction = |own| self.repeated_correction::<F>(kind, own, finger(other));
            swapped[key * len + other as usize] += (correction(new) - correction(old)) * count;
        }
    }

    /// How much swapping the two keys of a trigram differs from moving each of them to the finger of
    /// the other.
    #[inline]
    fn repeated_correction<const F: usize>(&self, kind: u8, own: usize, other: usize) -> f64 {
        let scores = self.patterns.repeated[kind as usize].as_chunks::<F>().0;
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

        let presses = keys
            .iter()
            .zip(&self.press_costs)
            .map(|(key, cost)| self.counts[*key as usize] * cost)
            .sum::<f64>();
        let costs = keys
            .iter()
            .enumerate()
            .map(|(position, key)| costs[position * self.len + *key as usize])
            .sum::<f64>();
        // This has every pair twice, once from each side
        let pairs = (costs - presses) / 2.0;

        arrangement.score = (pairs + presses + arrangement.trigrams.total) as i64;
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

/// The cost of each press of the key at each position.
fn press_costs(analyzer: &Oxeylyzer, layout: &FastLayout) -> impl Iterator<Item = i64> {
    let fingers = layout.fingers.iter().enumerate();

    fingers.map(|(i, &finger)| {
        let usage = &layout.usage_indices;
        analyzer.weights.press_cost(usage, finger as usize, i)
    })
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
    use crate::generate::test_util;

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
