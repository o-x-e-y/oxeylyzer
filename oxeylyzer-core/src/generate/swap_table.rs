//! Scores all swaps of a layout at once.
//!
//! [`Oxeylyzer::score_swap_cached`] looks at every bigram and trigram that a swap affects, for each
//! swap again. Most of that work is the same between swaps, so it can be shared:
//!
//! * Finger speed, stretches and pinky-ring bigrams are sums over pairs of keys. With the cost of
//!   every key in every position given where the others are, a swap is a sum of four such costs.
//! * For trigrams, the same goes for every key on every finger. That assumes the other keys stay in
//!   place, so trigrams with both swapped keys are corrected for separately.
//!
//! All of this is exact: the scores are the same integers as those from `score_swap_cached`.

use crate::{
    analyzer_data::AnalyzerData,
    fast_layout::{BigramPair, FastLayout},
    generate::{Oxeylyzer, SMALLEST_SCORE},
    layout::PosPair,
};

const FINGERS: usize = 10;

/// The kinds of pair costs: finger speed, stretches and pinky-ring bigrams.
const COSTS: usize = 3;

/// Trigram scores for each finger that one of the keys could be on.
type PerFinger = [i64; FINGERS];

/// Everything about trigram patterns that swaps need, for one set of weights.
struct PatternScores {
    /// The score of the fingers `a * 100 + b * 10 + c`.
    score: Box<[i64]>,
    /// The score with a different finger for the first, second or third key, by the other two.
    moved: [Box<[PerFinger]>; 3],
    /// For trigrams with the keys on fingers a, b and c, how much swapping two of the keys differs
    /// from moving each of them to the finger of the other. By which key is not swapped.
    swapped: [Box<[i64]>; 3],
    /// The same for trigrams that have one key twice, by which key is the other one. First for
    /// moving the repeated key, then for moving the other one.
    moved_repeated: [[Box<[PerFinger]>; 2]; 3],
    swapped_repeated: [Box<[i64]>; 3],
    /// Trigrams with a single key.
    moved_all: PerFinger,
}

impl PatternScores {
    fn new(analyzer: &Oxeylyzer) -> Self {
        let score = analyzer
            .trigram_patterns
            .iter()
            .map(|pattern| analyzer.pattern_weight(*pattern))
            .collect::<Box<[_]>>();
        let get = |[a, b, c]: [usize; 3]| score[a * 100 + b * 10 + c];
        let fingers = |amount: u32| 0..FINGERS.pow(amount);

        // Puts the finger of the key at `place` between those of the others
        let place = |place: usize, own: usize, first: usize, second: usize| match place {
            0 => [own, first, second],
            1 => [first, own, second],
            _ => [first, second, own],
        };

        Self {
            moved: [0, 1, 2].map(|i| {
                fingers(2)
                    .map(|others| {
                        std::array::from_fn(|f| {
                            get(place(i, f, others / FINGERS, others % FINGERS))
                        })
                    })
                    .collect()
            }),
            swapped: [0, 1, 2].map(|i| {
                fingers(3)
                    .map(|abc| {
                        let abc = [abc / 100, abc / 10 % 10, abc % 10];
                        let (first, second) = match i {
                            0 => (abc[1], abc[2]),
                            1 => (abc[0], abc[2]),
                            _ => (abc[0], abc[1]),
                        };
                        let with = |f1, f2| get(place(i, abc[i], f1, f2));

                        with(second, first) - with(second, second) - with(first, first)
                            + with(first, second)
                    })
                    .collect()
            }),
            moved_repeated: [0, 1, 2].map(|i| {
                [
                    fingers(1)
                        .map(|other| std::array::from_fn(|f| get(place(i, other, f, f))))
                        .collect(),
                    fingers(1)
                        .map(|repeated| {
                            std::array::from_fn(|f| get(place(i, f, repeated, repeated)))
                        })
                        .collect(),
                ]
            }),
            swapped_repeated: [0, 1, 2].map(|i| {
                fingers(2)
                    .map(|fingers| {
                        let (repeated, other) = (fingers / FINGERS, fingers % FINGERS);
                        let with = |repeated, other| get(place(i, other, repeated, repeated));

                        with(other, repeated) - with(other, other) - with(repeated, repeated)
                            + with(repeated, other)
                    })
                    .collect()
            }),
            moved_all: std::array::from_fn(|f| get([f, f, f])),
            score,
        }
    }
}

/// A trigram of three different keys.
struct DistinctTrigram {
    keys: [u8; 3],
    /// Indices into the pairs of keys, by which key is not in the pair.
    pairs: [u16; 3],
    count: i64,
}

/// A trigram with one key twice.
struct RepeatedTrigram {
    repeated: u8,
    other: u8,
    /// Which of the three is `other`.
    place: u8,
    pair: u16,
    count: i64,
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
    distances: [Box<[i64]>; COSTS],
    /// How often a pair of keys is used, weighted, by both keys.
    pairs: [Box<[i64]>; COSTS],
    /// How often each key is used.
    counts: Box<[i64]>,
    /// The cost of using a key at each position, see [`WeightPerFinger`](crate::weights::WeightPerFinger).
    bottom_row: Box<[i64]>,
    off_home: PerFinger,
    patterns: PatternScores,
    distinct: Vec<DistinctTrigram>,
    repeated: Vec<RepeatedTrigram>,
    /// Trigrams with a single key.
    single: Vec<(u8, i64)>,
    /// The part of the score that is the same for every arrangement.
    constant: i64,
    /// Changes when the counts do.
    counts_version: u64,
}

/// Which key is where, and what depends on that.
#[derive(Clone)]
pub(crate) struct Arrangement {
    /// The key at each position.
    keys: Box<[u8]>,
    /// The finger of each key.
    fingers: Box<[u8]>,
    /// The cost of every key at every position, by position and then key.
    costs: Box<[i64]>,
    pub score: i64,
}

impl Arrangement {
    /// The key at each position.
    pub fn keys(&self) -> &[u8] {
        &self.keys
    }
}

/// Working memory for [`SwapTable::best_swap`].
pub(crate) struct Scratch {
    moved: Box<[PerFinger]>,
    swapped: Box<[i64]>,
    without: Box<[WithoutKey]>,
    /// What the others are for.
    fingers: Box<[u8]>,
    counts_version: Option<u64>,
}

/// The finger that a key is on, if it didn't have that key.
#[derive(Clone, Copy, Default)]
struct WithoutKey {
    /// How much the off home cost changes.
    off_home: i64,
    /// How often the most used key that is left is used.
    most_used: i64,
}

impl SwapTable {
    /// Returns `None` for layouts with multiple keys for the same character, because the finger
    /// that types it then depends on earlier swaps.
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

        let mut distances = [(); COSTS].map(|_| vec![0; len * len].into_boxed_slice());
        let mut set = |cost: usize, PosPair(a, b): PosPair, distance: i64| {
            let (a, b) = (a as usize, b as usize);
            distances[cost][a * len + b] = distance;
            distances[cost][b * len + a] = distance;
        };
        for &BigramPair { pair, dist } in &layout.fspeed_indices.all {
            set(0, pair, dist);
        }
        for &BigramPair { pair, dist } in &layout.stretch_indices.all_pairs {
            set(1, pair, dist);
        }
        for &pair in &layout.pinky_ring_indices.pairs {
            set(2, pair, analyzer.weights.pinky_ring_bigrams);
        }

        let bottom_row = layout
            .fingers
            .iter()
            .zip(&layout.usage_indices.is_bottom_row)
            .map(|(finger, is_bottom_row)| match is_bottom_row {
                true => analyzer.weights.bottom_row[*finger as usize],
                false => 0,
            })
            .collect();

        let mut table = Self {
            len,
            chars: layout.keys.clone(),
            key_of,
            is_used,
            fingers: layout.fingers.iter().map(|f| *f as u8).collect(),
            one_handed: Vec::new(),
            distances,
            pairs: [(); COSTS].map(|_| vec![0; len * len].into()),
            counts: vec![0; len].into(),
            bottom_row,
            off_home: analyzer.weights.off_home,
            patterns: PatternScores::new(analyzer),
            distinct: Vec::new(),
            repeated: Vec::new(),
            single: Vec::new(),
            constant: 0,
            counts_version: 0,
        };

        let mut arrangement = Arrangement {
            fingers: table.fingers.clone(),
            costs: vec![0; len * len].into(),
            keys: (0..len as u8).collect(),
            score: 0,
        };
        let trigrams = data.gen_trigrams().iter().take(analyzer.trigram_precision);
        table.update_counts(data, trigrams.copied(), &mut arrangement);
        table.constant = analyzer.initialize_cache(layout).total_score() - arrangement.score;
        table.update_score(&mut arrangement);

        Some((table, arrangement))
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
            self.counts[i] = data.get_char_u(c);
            self.is_used[i] = self.counts[i] != 0;
        }

        for (i, &a) in self.chars.iter().enumerate() {
            for (j, &b) in self.chars.iter().enumerate() {
                let i = i * len + j;
                self.pairs[0][i] = data.get_same_finger_weighted_bigram_u([a, b]);
                self.pairs[1][i] = data.get_stretch_weighted_bigram_u([a, b]);
                self.pairs[2][i] = data.get_bigram_u([a, b]) + data.get_bigram_u([b, a]);
            }
        }

        let pair_index = |a: u8, b: u8| (a.min(b) as usize * len + a.max(b) as usize) as u16;
        self.distinct.clear();
        self.repeated.clear();
        self.single.clear();

        for (trigram, count) in trigrams {
            // Trigrams with keys that aren't on the layout never count
            let [Some(a), Some(b), Some(c)] = trigram.map(|c| self.key_of[c as usize]) else {
                continue;
            };
            let mut push_repeated = |repeated, other, place| {
                self.repeated.push(RepeatedTrigram {
                    repeated,
                    other,
                    place,
                    pair: pair_index(repeated, other),
                    count,
                })
            };

            match (a == b, a == c, b == c) {
                (true, true, _) => self.single.push((a, count)),
                (true, ..) => push_repeated(a, c, 2),
                (_, true, _) => push_repeated(a, b, 1),
                (.., true) => push_repeated(b, a, 0),
                _ => self.distinct.push(DistinctTrigram {
                    keys: [a, b, c],
                    pairs: [pair_index(b, c), pair_index(a, c), pair_index(a, b)],
                    count,
                }),
            }
        }

        self.update_costs(arrangement);
        self.update_score(arrangement);
    }

    pub fn scratch(&self) -> Scratch {
        Scratch {
            moved: vec![[0; FINGERS]; self.len].into(),
            swapped: vec![0; self.len * self.len].into(),
            without: vec![WithoutKey::default(); self.len].into(),
            fingers: vec![0; self.len].into(),
            counts_version: None,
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
        costs.fill(0);

        for (position, costs) in costs.chunks_exact_mut(len).enumerate() {
            for (distances, pairs) in self.distances.iter().zip(&self.pairs) {
                for (other, &key) in keys.iter().enumerate() {
                    let distance = distances[position * len + other];
                    if distance != 0 {
                        let pairs = &pairs[key as usize * len..][..len];
                        for (cost, pair) in costs.iter_mut().zip(pairs) {
                            *cost += distance * pair;
                        }
                    }
                }
            }
        }
    }

    /// The score of the whole arrangement.
    fn score(&self, arrangement: &Arrangement) -> i64 {
        let Arrangement {
            keys,
            fingers,
            costs,
            ..
        } = arrangement;

        // This has every pair twice, once from each side
        let pairs = keys
            .iter()
            .enumerate()
            .map(|(position, key)| costs[position * self.len + *key as usize])
            .sum::<i64>()
            / 2;

        let score = &self.patterns.score;
        let finger = |key: u8| fingers[key as usize] as usize;
        let distinct = self
            .distinct
            .iter()
            .map(|t| {
                let [a, b, c] = t.keys.map(finger);
                score[a * 100 + b * 10 + c] * t.count
            })
            .sum::<i64>();
        let repeated = self
            .repeated
            .iter()
            .map(|t| {
                let moved = &self.patterns.moved_repeated[t.place as usize][0];
                moved[finger(t.other)][finger(t.repeated)] * t.count
            })
            .sum::<i64>();
        let single = self
            .single
            .iter()
            .map(|&(key, count)| self.patterns.moved_all[finger(key)] * count)
            .sum::<i64>();

        let bottom_row = keys
            .iter()
            .zip(&self.bottom_row)
            .map(|(key, cost)| self.counts[*key as usize] * cost)
            .sum::<i64>();
        let mut total = [0; FINGERS];
        let mut most_used = [0; FINGERS];
        for (&finger, &count) in fingers.iter().zip(&self.counts) {
            total[finger as usize] += count;
            most_used[finger as usize] = count.max(most_used[finger as usize]);
        }
        let off_home = (0..FINGERS)
            .map(|f| self.off_home[f] * (total[f] - most_used[f]))
            .sum::<i64>();

        self.constant + pairs + distinct + repeated + single + bottom_row + off_home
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
                if distance != 0 {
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
        arrangement: &Arrangement,
        scratch: &mut Scratch,
        swaps: &[PosPair],
        mut best_score: i64,
    ) -> Option<(PosPair, i64)> {
        let mut best = None;

        self.score_swaps(arrangement, scratch, swaps, |swap, score| {
            if score > best_score {
                best_score = score;
                best = Some((swap, score));
            }
        });

        best
    }

    /// Calls the function with the score after each swap that could change anything.
    #[inline]
    pub fn score_swaps(
        &self,
        arrangement: &Arrangement,
        scratch: &mut Scratch,
        swaps: &[PosPair],
        mut f: impl FnMut(PosPair, i64),
    ) {
        self.prepare(arrangement, scratch);

        for &swap in swaps {
            if let Some(score) = self.score_prepared(arrangement, scratch, swap) {
                f(swap, score);
            }
        }
    }

    /// The score after a swap, if it could change anything. This is only fast when scoring multiple
    /// swaps without accepting one.
    pub fn score_swap(
        &self,
        arrangement: &Arrangement,
        scratch: &mut Scratch,
        swap: PosPair,
    ) -> Option<i64> {
        self.prepare(arrangement, scratch);
        self.score_prepared(arrangement, scratch, swap)
    }

    /// Updates the scratch memory if it isn't for this arrangement.
    fn prepare(&self, arrangement: &Arrangement, scratch: &mut Scratch) {
        let is_same = scratch.counts_version == Some(self.counts_version)
            && scratch.fingers == arrangement.fingers;

        if !is_same {
            self.score_trigram_moves(&arrangement.fingers, scratch);
            self.score_without_keys(&arrangement.fingers, scratch);
            scratch.fingers.copy_from_slice(&arrangement.fingers);
            scratch.counts_version = Some(self.counts_version);
        }
    }

    #[inline]
    fn score_prepared(
        &self,
        arrangement: &Arrangement,
        scratch: &Scratch,
        swap: PosPair,
    ) -> Option<i64> {
        let len = self.len;
        let Arrangement {
            keys,
            costs,
            score: current,
            ..
        } = arrangement;
        let (p1, p2) = (swap.0 as usize, swap.1 as usize);
        let (a, b) = (keys[p1] as usize, keys[p2] as usize);

        if !self.can_swap(swap, a as u8, b as u8) {
            return None;
        }

        let costs1 = &costs[p1 * len..][..len];
        let costs2 = &costs[p2 * len..][..len];
        let mut score = current + costs1[b] - costs1[a] + costs2[a] - costs2[b];

        for (distances, pairs) in self.distances.iter().zip(&self.pairs) {
            let distance = distances[p1 * len + p2];
            if distance != 0 {
                score -=
                    distance * (pairs[a * len + a] + pairs[b * len + b] - 2 * pairs[a * len + b]);
            }
        }

        let (count_a, count_b) = (self.counts[a], self.counts[b]);
        score += (self.bottom_row[p2] - self.bottom_row[p1]) * (count_a - count_b);

        let (f1, f2) = (self.fingers[p1] as usize, self.fingers[p2] as usize);
        if f1 != f2 {
            // Adding a key adds either that key or the one that was used the most to what's off home
            let (without_a, without_b) = (scratch.without[a], scratch.without[b]);
            score += without_a.off_home + self.off_home[f1] * count_b.min(without_a.most_used);
            score += without_b.off_home + self.off_home[f2] * count_a.min(without_b.most_used);

            let (moved_a, moved_b) = (&scratch.moved[a], &scratch.moved[b]);
            score += moved_a[f2] - moved_a[f1] + moved_b[f1] - moved_b[f2];
            score += scratch.swapped[a.min(b) * len + a.max(b)];
        }

        Some(score)
    }

    /// Calculates what is left of the finger of each key without that key.
    fn score_without_keys(&self, fingers: &[u8], scratch: &mut Scratch) {
        // The key that each finger uses the most, and how often that and the next one are used
        let mut most_used = [(0, 0, 0); FINGERS];
        for (key, (&finger, &count)) in fingers.iter().zip(&self.counts).enumerate() {
            let (most_used_key, most, second) = &mut most_used[finger as usize];
            if count > *most {
                (*most_used_key, *most, *second) = (key, count, *most);
            } else {
                *second = count.max(*second);
            }
        }

        for (key, without) in scratch.without.iter_mut().enumerate() {
            let finger = fingers[key] as usize;
            let (most_used_key, most, second) = most_used[finger];
            // Without its most used key, the next one becomes the home key
            let (most_used, less_off_home) = match key == most_used_key {
                true => (second, second),
                false => (most, self.counts[key]),
            };
            *without = WithoutKey {
                off_home: -self.off_home[finger] * less_off_home,
                most_used,
            };
        }
    }

    /// Calculates the trigram score for each key on each finger, and the correction for each pair
    /// of keys that is swapped.
    fn score_trigram_moves(&self, fingers: &[u8], scratch: &mut Scratch) {
        let Scratch { moved, swapped, .. } = scratch;
        let patterns = &self.patterns;
        let finger = |key: u8| fingers[key as usize] as usize;

        moved.fill([0; FINGERS]);
        swapped.fill(0);

        let mut add = |key: u8, scores: &PerFinger, count: i64| {
            for (total, score) in moved[key as usize].iter_mut().zip(scores) {
                *total += score * count;
            }
        };

        for t in &self.distinct {
            let [a, b, c] = t.keys.map(finger);
            add(t.keys[0], &patterns.moved[0][b * 10 + c], t.count);
            add(t.keys[1], &patterns.moved[1][a * 10 + c], t.count);
            add(t.keys[2], &patterns.moved[2][a * 10 + b], t.count);

            let index = a * 100 + b * 10 + c;
            for (pair, scores) in t.pairs.iter().zip(&patterns.swapped) {
                swapped[*pair as usize] += scores[index] * t.count;
            }
        }

        for t in &self.repeated {
            let (repeated, other) = (finger(t.repeated), finger(t.other));
            let [moved_repeated, moved_other] = &patterns.moved_repeated[t.place as usize];
            add(t.repeated, &moved_repeated[other], t.count);
            add(t.other, &moved_other[repeated], t.count);

            let scores = &patterns.swapped_repeated[t.place as usize];
            swapped[t.pair as usize] += scores[repeated * 10 + other] * t.count;
        }

        for &(key, count) in &self.single {
            add(key, &patterns.moved_all, count);
        }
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
        arrangement.score = self.score(arrangement);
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
                let scored = table.best_swap(&arrangement, &mut scratch, &swap, SMALLEST_SCORE);
                assert_eq!(scored.map(|(_, score)| score), expected);
            }

            let best_score = Some(SMALLEST_SCORE);
            let expected = analyzer.best_swap_cached(&mut layout, &cache, &swaps, best_score);
            let best = table.best_swap(&arrangement, &mut scratch, &swaps, SMALLEST_SCORE);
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
        let (table, arrangement) = SwapTable::new(analyzer, layout).unwrap();
        let mut layout = layout.clone();
        let cache = analyzer.initialize_cache(&layout);

        for &swap in layout.possible_swaps.clone().iter() {
            let expected = analyzer.score_swap_cached(&mut layout, &swap, &cache);
            let scored =
                table.best_swap(&arrangement, &mut table.scratch(), &[swap], SMALLEST_SCORE);
            assert_eq!(scored.map(|(_, score)| score), expected);
        }
    }
}
