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

use crate::{
    analyzer_data::AnalyzerData,
    fast_layout::{BigramPair, FastLayout},
    generate::{Oxeylyzer, SMALLEST_SCORE},
    layout::PosPair,
};

const FINGERS: usize = 10;

/// The kinds of pair costs: finger speed, stretches and pinky-ring bigrams.
const COSTS: usize = 3;

/// The kinds of trigrams with one key twice, see [`PatternScores::repeated`].
const REPEATED_KINDS: usize = 6;

/// Trigram scores for each finger that one of the keys could be on.
type PerFinger = [f64; FINGERS];

/// Scores of trigrams with three different keys, seen from the key at one of the places. `first` and
/// `second` are the other two, in order.
struct PlaceScores {
    /// For each finger of the key itself, by the fingers of the others.
    own: Box<[PerFinger]>,
    /// For each finger of `first`, by the finger of the key itself and that of `second`.
    first: Box<[PerFinger]>,
    /// For each finger of `second`, by the finger of the key itself and that of `first`.
    second: Box<[PerFinger]>,
    /// How much swapping two of the keys differs from moving each of them to the finger of the
    /// other, by all fingers. For swapping the key itself with `first`, with `second`, and for swapping
    /// the other two.
    swapped: Box<[[f64; 4]]>,
}

/// Everything about trigram patterns that swaps need, for one set of weights.
struct PatternScores {
    places: [PlaceScores; 3],
    /// Trigrams that have one key twice, by the place of the key that is there once. First for when
    /// the key itself is the repeated one, and then for when it's the other one. By the finger of
    /// the key itself, with the scores for each finger of the other one.
    repeated: [[PerFinger; FINGERS]; REPEATED_KINDS],
    /// Trigrams with a single key.
    single: PerFinger,
}

impl PatternScores {
    fn new(analyzer: &Oxeylyzer) -> Self {
        let score = |[a, b, c]: [usize; 3]| {
            let pattern = analyzer.trigram_patterns[a * 100 + b * 10 + c];
            analyzer.pattern_weight(pattern) as f64
        };
        let fingers = |amount: u32| 0..FINGERS.pow(amount);

        let places = [0, 1, 2].map(|place| {
            let (first, second) = match place {
                0 => (1, 2),
                1 => (0, 2),
                _ => (0, 1),
            };
            let with = |own: usize, f1: usize, f2: usize| {
                let mut trigram = [own; 3];
                trigram[first] = f1;
                trigram[second] = f2;
                trigram
            };
            let swap_correction = |trigram: [usize; 3], a: usize, b: usize| {
                let with = |finger_a, finger_b| {
                    let mut trigram = trigram;
                    trigram[a] = finger_a;
                    trigram[b] = finger_b;
                    score(trigram)
                };
                let (finger_a, finger_b) = (trigram[a], trigram[b]);

                with(finger_b, finger_a) - with(finger_b, finger_b) - with(finger_a, finger_a)
                    + with(finger_a, finger_b)
            };

            PlaceScores {
                own: fingers(2)
                    .map(|i| std::array::from_fn(|own| score(with(own, i / FINGERS, i % FINGERS))))
                    .collect(),
                first: fingers(2)
                    .map(|i| std::array::from_fn(|f1| score(with(i / FINGERS, f1, i % FINGERS))))
                    .collect(),
                second: fingers(2)
                    .map(|i| std::array::from_fn(|f2| score(with(i / FINGERS, i % FINGERS, f2))))
                    .collect(),
                swapped: fingers(3)
                    .map(|i| {
                        let trigram = with(i / 100, i / 10 % 10, i % 10);
                        [
                            swap_correction(trigram, place, first),
                            swap_correction(trigram, place, second),
                            swap_correction(trigram, first, second),
                            0.0,
                        ]
                    })
                    .collect(),
            }
        });

        Self {
            places,
            repeated: std::array::from_fn(|kind| {
                std::array::from_fn(|own| {
                    std::array::from_fn(|other| {
                        let (repeated, single) = match kind % 2 {
                            0 => (own, other),
                            _ => (other, own),
                        };
                        let mut trigram = [repeated; 3];
                        trigram[kind / 2] = single;
                        score(trigram)
                    })
                })
            }),
            single: std::array::from_fn(|f| score([f; 3])),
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
    fingers: Box<[u8]>,
    /// Keys that have to stay on the hand they are on.
    one_handed: Vec<u8>,
    /// How much a pair of positions costs, by both positions.
    distances: [Box<[f64]>; COSTS],
    /// The same, but only the pairs of positions that cost anything.
    near: [Box<[(PosPair, f64)]>; COSTS],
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
    /// The part of the score that is the same for every arrangement.
    constant: i64,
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
    moved: Box<[PerFinger]>,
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

/// Working memory for [`SwapTable::best_swap`].
pub(crate) struct Scratch {
    /// The trigram scores of all keys for one finger at a time, by finger.
    by_finger: Box<[f64]>,
    /// How much putting each key at each position adds, by position and then key. The two for a
    /// swap together are the difference in score.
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

        let mut table = Self {
            len,
            chars: layout.keys.clone(),
            key_of,
            is_used,
            fingers: layout.fingers.iter().map(|f| *f as u8).collect(),
            one_handed: Vec::new(),
            distances,
            near,
            pairs: [(); COSTS].map(|_| vec![0.0; len * len].into()),
            counts: vec![0.0; len].into(),
            press_costs: press_costs(analyzer, layout).map(|c| c as f64).collect(),
            patterns: PatternScores::new(analyzer),
            distinct: Default::default(),
            repeated: Default::default(),
            single: Vec::new(),
            unsorted: Default::default(),
            constant: 0,
            counts_version: 0,
        };

        let mut arrangement = Arrangement {
            fingers: table.fingers.clone(),
            costs: vec![0.0; len * len].into(),
            keys: (0..len as u8).collect(),
            trigrams: TrigramScores {
                fingers: table.fingers.clone(),
                moved: vec![[0.0; FINGERS]; len].into(),
                swapped: vec![0.0; len * len].into(),
                total: 0.0,
                counts_version: None,
            },
            score: 0,
        };
        let trigrams = data.gen_trigrams().iter().take(analyzer.trigram_precision);
        table.update_counts(data, trigrams.copied(), &mut arrangement);
        table.constant = analyzer.initialize_cache(layout).total_score() - arrangement.score;
        table.update_score(&mut arrangement);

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

    /// Changes the counts that the score is based on. `trigrams` are the ones that count.
    pub fn update_counts(
        &mut self,
        data: &AnalyzerData,
        trigrams: impl Iterator<Item = ([u8; 3], i64)>,
        arrangement: &mut Arrangement,
    ) {
        let len = self.len;
        self.counts_version += 1;

        for (i, &c) in self.chars.iter().enumerate() {
            let count = data.get_char_u(c);
            self.counts[i] = count as f64;
            self.is_used[i] = count != 0;
        }

        for (i, &a) in self.chars.iter().enumerate() {
            for (j, &b) in self.chars.iter().enumerate() {
                let i = i * len + j;
                let pinky_ring = data.get_bigram_u([a, b]) + data.get_bigram_u([b, a]);
                self.pairs[0][i] = data.get_same_finger_weighted_bigram_u([a, b]) as f64;
                self.pairs[1][i] = data.get_stretch_weighted_bigram_u([a, b]) as f64;
                self.pairs[2][i] = pinky_ring as f64;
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
            by_finger: vec![0.0; FINGERS * self.len].into(),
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
        let is_left = |position: u8| (self.fingers[position as usize] as usize) < FINGERS / 2;
        is_left(p1) != is_left(p2)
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

        for (distances, pairs) in self.distances.iter().zip(&self.pairs) {
            let pairs_a = &pairs[a as usize * len..][..len];
            let pairs_b = &pairs[b as usize * len..][..len];

            for (costs, distances) in arrangement
                .costs
                .chunks_exact_mut(len)
                .zip(distances.chunks_exact(len))
            {
                let distance = distances[p1] - distances[p2];
                if distance != 0.0 {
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
        swaps: &[PosPair],
        best_score: i64,
    ) -> Option<(PosPair, i64)> {
        self.calculate_gains(arrangement, scratch);

        let current = arrangement.score;
        let mut best_gain = best_score as f64 - current as f64;
        let mut best = None;
        for &swap in swaps {
            let (gain, a, b) = self.gain(arrangement, scratch, swap);
            if gain > best_gain && self.can_swap(swap, a, b) {
                best_gain = gain;
                best = Some(swap);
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
        gain += moved[a][f2] - moved[a][f1] + moved[b][f1] - moved[b][f2];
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
        let gain = gains[p1 * self.len + b as usize] + gains[p2 * self.len + a as usize];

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

        for (key, moved) in moved.iter().enumerate() {
            for (finger, score) in moved.iter().enumerate() {
                by_finger[finger * len + key] = *score;
            }
        }

        for (p, gains) in gains.chunks_exact_mut(len).enumerate() {
            let key = keys[p] as usize;
            let costs = &costs[p * len..][..len];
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
                gains[p1 as usize * len + b] -= distance * swapped_pair(pairs, len, a, b);
            }
        }
    }

    /// Updates the trigram scores for keys that are on another finger than before.
    fn update_trigram_scores(&self, arrangement: &mut Arrangement) {
        let Arrangement {
            fingers, trigrams, ..
        } = arrangement;

        if trigrams.counts_version != Some(self.counts_version) {
            trigrams.fingers.copy_from_slice(fingers);
            self.count_trigram_scores(trigrams);
            trigrams.counts_version = Some(self.counts_version);
            return;
        }
        for (key, &finger) in fingers.iter().enumerate() {
            if trigrams.fingers[key] != finger {
                self.move_key(trigrams, key, finger as usize);
            }
        }
    }

    /// Calculates the trigram scores from all trigrams.
    fn count_trigram_scores(&self, scores: &mut TrigramScores) {
        let len = self.len;
        let TrigramScores {
            fingers,
            moved,
            swapped,
            total,
            ..
        } = scores;
        let finger = |key: u8| fingers[key as usize] as usize;

        moved.fill([0.0; FINGERS]);
        swapped.fill(0.0);
        *total = 0.0;

        for (place, (patterns, by_key)) in
            self.patterns.places.iter().zip(&self.distinct).enumerate()
        {
            for (key, moved) in moved.iter_mut().enumerate() {
                let own = finger(key as u8);
                let mut scores = [0.0; FINGERS];
                for &DistinctTrigram {
                    others: [first, second],
                    count,
                } in by_key.get(key)
                {
                    let others = finger(first) * FINGERS + finger(second);
                    add(&mut scores, &patterns.own[others], count);

                    if place == 0 {
                        let (first, second) = (first as usize, second as usize);
                        let [with_first, with_second, others, _] =
                            patterns.swapped[own * FINGERS * FINGERS + others];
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
                let scores = &self.patterns.repeated[kind as usize ^ 1][finger(other)];
                add(moved, scores, count);
                if kind % 2 == 0 {
                    *total += scores[own] * count;
                    swapped[key * len + other as usize] +=
                        self.repeated_correction(kind, own, finger(other)) * count;
                }
            }
        }

        for &(key, count) in &self.single {
            add(&mut moved[key as usize], &self.patterns.single, count);
            *total += self.patterns.single[finger(key)] * count;
        }
    }

    /// Updates the trigram scores for a key that moves to another finger.
    fn move_key(&self, scores: &mut TrigramScores, key: usize, new: usize) {
        let len = self.len;
        let TrigramScores {
            fingers,
            moved,
            swapped,
            total,
            ..
        } = scores;
        let old = std::mem::replace(&mut fingers[key], new as u8) as usize;
        let finger = |key: u8| fingers[key as usize] as usize;

        // The scores of the key itself only depend on where the others are
        *total += moved[key][new] - moved[key][old];

        for (patterns, by_key) in self.patterns.places.iter().zip(&self.distinct) {
            let change = |scores: &[PerFinger]| -> [PerFinger; FINGERS] {
                std::array::from_fn(|i| {
                    let (new, old) = (&scores[new * FINGERS + i], &scores[old * FINGERS + i]);
                    std::array::from_fn(|f| new[f] - old[f])
                })
            };
            let first_changes = change(&patterns.first);
            let second_changes = change(&patterns.second);
            let swapped_changes: [[f64; 4]; FINGERS * FINGERS] = std::array::from_fn(|i| {
                let [new, old] =
                    [new, old].map(|own| &patterns.swapped[own * FINGERS * FINGERS + i]);
                std::array::from_fn(|f| new[f] - old[f])
            });

            for &DistinctTrigram {
                others: [first, second],
                count,
            } in by_key.get(key)
            {
                let (first_finger, second_finger) = (finger(first), finger(second));
                let (first, second) = (first as usize, second as usize);
                add(&mut moved[first], &first_changes[second_finger], count);
                add(&mut moved[second], &second_changes[first_finger], count);

                let [with_first, with_second, others, _] =
                    swapped_changes[first_finger * FINGERS + second_finger];
                swapped[key * len + first] += with_first * count;
                swapped[key * len + second] += with_second * count;
                swapped[first * len + second] += others * count;
            }
        }

        for &RepeatedTrigram { other, kind, count } in self.repeated.get(key) {
            let scores = &self.patterns.repeated[kind as usize];
            let moved = &mut moved[other as usize];
            add(moved, &scores[new], count);
            add(moved, &scores[old], -count);

            let correction = |own| self.repeated_correction(kind, own, finger(other));
            swapped[key * len + other as usize] += (correction(new) - correction(old)) * count;
        }
    }

    /// How much swapping the two keys of a trigram differs from moving each of them to the finger of
    /// the other.
    #[inline]
    fn repeated_correction(&self, kind: u8, own: usize, other: usize) -> f64 {
        let scores = &self.patterns.repeated[kind as usize];
        scores[other][own] - scores[other][other] - scores[own][own] + scores[own][other]
    }

    /// Accepts the best swap until none improve the score or there have been `max_swaps`. The first
    /// swap is accepted even if it makes the score worse.
    pub fn climb(
        &self,
        arrangement: &mut Arrangement,
        scratch: &mut Scratch,
        swaps: &[PosPair],
        max_swaps: usize,
    ) {
        let mut best_score = SMALLEST_SCORE;

        for _ in 0..max_swaps {
            let Some((swap, score)) = self.best_swap(arrangement, scratch, swaps, best_score)
            else {
                break;
            };

            self.swap(arrangement, swap);
            arrangement.score = score;
            best_score = score;
        }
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

        arrangement.score = self.constant + (pairs + presses + arrangement.trigrams.total) as i64;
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
fn add(totals: &mut PerFinger, scores: &PerFinger, count: f64) {
    for (total, score) in totals.iter_mut().zip(scores) {
        *total += score * count;
    }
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
        let swaps = layout.possible_swaps.clone();
        let mut rng = WyRand::new_seed(1);

        for _ in 0..200 {
            let mut cache = analyzer.initialize_cache(&layout);
            assert_eq!(arrangement.score, cache.total_score());

            for &swap in swaps.iter() {
                let expected = analyzer.score_swap_cached(&mut layout, &swap, &cache);
                let swap = [swap];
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
                &[swap],
                SMALLEST_SCORE,
            );
            assert_eq!(scored.map(|(_, score)| score), expected);
        }
    }
}
