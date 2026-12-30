use std::{cmp::Reverse, sync::Arc};

use crate::{char_mapping::CharMapping, data::Data, weights::Weights};

/// Optimized data structure for layout analysis, containing frequency information for various n-grams.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnalyzerData {
    name: String,
    pub(crate) chars: Box<[i64]>,
    bigrams: Box<[i64]>,
    skipgrams: Box<[i64]>,
    skipgrams2: Box<[i64]>,
    skipgrams3: Box<[i64]>,
    pub(crate) trigrams: Box<[i64]>,
    pub(crate) gen_trigrams: Vec<([u8; 3], i64)>,
    pub(crate) same_finger_weighted_bigrams: Box<[i64]>,
    pub(crate) stretch_weighted_bigrams: Box<[i64]>,
    /// By character.
    pub(crate) same_key_weighted_bigrams: Box<[i64]>,
    /// Total number of characters in the corpus.
    pub char_total: i64,
    /// Total number of bigrams in the corpus.
    pub bigram_total: i64,
    /// Total number of skipgrams (1 distance) in the corpus.
    pub skipgram_total: i64,
    /// Total number of skipgrams (2 distance) in the corpus.
    pub skipgram2_total: i64,
    /// Total number of skipgrams (3 distance) in the corpus.
    pub skipgram3_total: i64,
    /// Total number of trigrams in the corpus.
    pub trigram_total: i64,
    /// Mapping between characters and their internal byte representations.
    pub mapping: Arc<CharMapping>,
}

/// N-gram counts, indexed by the characters of a [`CharMapping`].
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Counts {
    pub chars: Vec<i64>,
    pub bigrams: Vec<i64>,
    pub skipgrams: Vec<i64>,
    pub skipgrams2: Vec<i64>,
    pub skipgrams3: Vec<i64>,
    pub trigrams: Vec<i64>,
}

impl Counts {
    pub fn new(len: usize) -> Self {
        Self {
            chars: vec![0; len],
            bigrams: vec![0; len.pow(2)],
            skipgrams: vec![0; len.pow(2)],
            skipgrams2: vec![0; len.pow(2)],
            skipgrams3: vec![0; len.pow(2)],
            trigrams: vec![0; len.pow(3)],
        }
    }

    /// All trigrams that occur, most frequent first. Ties are broken by the trigram itself, so the
    /// first n are always the same ones.
    fn sorted_trigrams(&self) -> Vec<([u8; 3], i64)> {
        let len = self.chars.len();

        let mut trigrams = self
            .trigrams
            .iter()
            .enumerate()
            .filter(|(_, count)| **count != 0)
            .map(|(i, &count)| {
                let trigram = [i / (len * len), i / len % len, i % len].map(|u| u as u8);
                (trigram, count)
            })
            .collect::<Vec<_>>();

        trigrams.sort_unstable_by_key(trigram_order);
        trigrams
    }
}

/// Sorts trigrams from most to least frequent.
pub(crate) fn trigram_order(&(trigram, count): &([u8; 3], i64)) -> (Reverse<i64>, [u8; 3]) {
    (Reverse(count), trigram)
}

/// How much skipgrams count compared to bigrams, by their length.
pub(crate) struct PairWeights([f64; 3]);

impl PairWeights {
    pub fn new(weights: &Weights) -> Self {
        let dsfb_ratio = weights.sfs / weights.sfbs;

        Self([dsfb_ratio, dsfb_ratio.powi(2), dsfb_ratio.powi(3)])
    }

    pub fn ratios(&self) -> [f32; 3] {
        self.0.map(|ratio| ratio as f32)
    }

    /// Weighs the counts of a bigram and the skipgrams with the same characters.
    #[inline]
    pub fn weigh(&self, [b, s, s2, s3]: [i64; 4], weight: f64) -> i64 {
        let sfb = b as f64;
        let sfs = (s as f64) * self.0[0];
        let sfs2 = (s2 as f64) * self.0[1];
        let sfs3 = (s3 as f64) * self.0[2];
        ((sfb + sfs + sfs2 + sfs3) * weight) as i64
    }

    /// The sum of weighing the first four and the last four counts.
    #[inline]
    pub fn weigh_both(&self, &[b1, s1, s2, s3, b2, t1, t2, t3]: &[i32; 8], weight: f64) -> i64 {
        // Each step does the same as in `weigh`, for both at the same time
        let sfb = [b1 as f64, b2 as f64];
        let sfs = [s1 as f64 * self.0[0], t1 as f64 * self.0[0]];
        let sfs2 = [s2 as f64 * self.0[1], t2 as f64 * self.0[1]];
        let sfs3 = [s3 as f64 * self.0[2], t3 as f64 * self.0[2]];
        let sum: [f64; 2] = std::array::from_fn(|i| (sfb[i] + sfs[i] + sfs2[i] + sfs3[i]) * weight);
        sum[0] as i64 + sum[1] as i64
    }
}

impl AnalyzerData {
    /// Creates a new `AnalyzerData` from raw corpus data and layout weights.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    /// use oxeylyzer_core::data::Data;
    /// use oxeylyzer_core::weights::Weights;
    ///
    /// let data = Data::default();
    /// let weights = Weights::default();
    /// let analyzer_data = AnalyzerData::new(data, &weights);
    ///
    /// assert_eq!(analyzer_data.char_total, 0);
    /// ```
    pub fn new(data: Data, weights: &Weights) -> Self {
        let convert_f = |f| f / 100.0;
        let to_count = |f: f64, total: i64| (convert_f(f) * total as f64).round() as i64;

        let char_total = data.char_total;
        let bigram_total = data.bigram_total;
        let skipgram_total = data.skipgram_total;
        let skipgram2_total = data.skipgram2_total;
        let skipgram3_total = data.skipgram3_total;
        let trigram_total = data.trigram_total;

        let mut chars = vec![0; data.chars.len() + 3];
        let mut mapping = CharMapping::new();

        for (c, f) in data.chars {
            mapping.push(c);

            let i = mapping.get_u(c) as usize;
            chars[i] = to_count(f, data.char_total);
        }

        debug_assert!(chars.len() >= mapping.len());

        chars.truncate(mapping.len());

        let len = chars.len();

        let mut bigrams = vec![0; len.pow(2)];

        for ([c1, c2], f) in data.bigrams {
            let u1 = mapping.get_u(c1) as usize;
            let u2 = mapping.get_u(c2) as usize;

            let i = u1 * len + u2;
            debug_assert_eq!(bigrams[i], 0);
            bigrams[i] = to_count(f, bigram_total);
        }

        let mut skipgrams = vec![0; len.pow(2)];

        for ([c1, c2], f) in data.skipgrams {
            let u1 = mapping.get_u(c1) as usize;
            let u2 = mapping.get_u(c2) as usize;

            let i = u1 * len + u2;
            debug_assert_eq!(skipgrams[i], 0);
            skipgrams[i] = to_count(f, skipgram_total);
        }

        let mut skipgrams2 = vec![0; len.pow(2)];

        for ([c1, c2], f) in data.skipgrams2 {
            let u1 = mapping.get_u(c1) as usize;
            let u2 = mapping.get_u(c2) as usize;

            let i = u1 * len + u2;
            debug_assert_eq!(skipgrams2[i], 0);
            skipgrams2[i] = to_count(f, skipgram2_total);
        }

        let mut skipgrams3 = vec![0; len.pow(2)];

        for ([c1, c2], f) in data.skipgrams3 {
            let u1 = mapping.get_u(c1) as usize;
            let u2 = mapping.get_u(c2) as usize;

            let i = u1 * len + u2;
            debug_assert_eq!(skipgrams3[i], 0);
            skipgrams3[i] = to_count(f, skipgram3_total);
        }

        let mut trigrams = vec![0; len.pow(3)];

        for (&[c1, c2, c3], &f) in data.trigrams.iter() {
            let u1 = mapping.get_u(c1) as usize;
            let u2 = mapping.get_u(c2) as usize;
            let u3 = mapping.get_u(c3) as usize;

            let i = u1 * len.pow(2) + u2 * len + u3;
            debug_assert_eq!(trigrams[i], 0);
            trigrams[i] = to_count(f, trigram_total);
        }

        let counts = Counts {
            chars,
            bigrams,
            skipgrams,
            skipgrams2,
            skipgrams3,
            trigrams,
        };

        Self {
            name: data.name,

            char_total,
            bigram_total,
            skipgram_total,
            skipgram2_total,
            skipgram3_total,
            trigram_total,

            ..Self::from_counts(counts, mapping, weights)
        }
    }

    /// Replaces the counts, for when the same corpus is typed with different keys.
    pub(crate) fn with_counts(
        &self,
        counts: Counts,
        mapping: CharMapping,
        weights: &Weights,
    ) -> Self {
        Self {
            name: self.name.clone(),

            char_total: self.char_total,
            bigram_total: self.bigram_total,
            skipgram_total: self.skipgram_total,
            skipgram2_total: self.skipgram2_total,
            skipgram3_total: self.skipgram3_total,
            trigram_total: self.trigram_total,

            ..Self::from_counts(counts, mapping, weights)
        }
    }

    fn from_counts(counts: Counts, mapping: CharMapping, weights: &Weights) -> Self {
        let gen_trigrams = counts.sorted_trigrams();
        let Counts {
            chars,
            bigrams,
            skipgrams,
            skipgrams2,
            skipgrams3,
            trigrams,
        } = counts;
        let len = chars.len();

        let pair_weights = PairWeights::new(weights);
        let weigh_all = |weight| {
            (0..bigrams.len())
                .map(|i| {
                    let counts = [bigrams[i], skipgrams[i], skipgrams2[i], skipgrams3[i]];
                    pair_weights.weigh(counts, weight)
                })
                .collect::<Vec<_>>()
        };
        let same_key_weighted_bigrams = (0..len)
            .map(|u| u * len + u)
            .map(|i| [bigrams[i], skipgrams[i], skipgrams2[i], skipgrams3[i]])
            .map(|counts| pair_weights.weigh(counts, weights.skbs))
            .collect();
        let sfwb = weigh_all(weights.sfbs);
        let swb = weigh_all(weights.stretches);

        let same_finger_weighted_bigrams = (0..sfwb.len())
            .map(|i| {
                let u1 = i / len;
                let u2 = i % len;
                let j = u2 * len + u1;
                sfwb[i] + sfwb[j]
            })
            .collect::<Box<_>>();

        let stretch_weighted_bigrams = (0..swb.len())
            .map(|i| {
                let u1 = i / len;
                let u2 = i % len;
                let j = u2 * len + u1;
                swb[i] + swb[j]
            })
            .collect::<Box<_>>();

        Self {
            chars: chars.into(),
            bigrams: bigrams.into(),
            skipgrams: skipgrams.into(),
            skipgrams2: skipgrams2.into(),
            skipgrams3: skipgrams3.into(),
            trigrams: trigrams.into(),
            gen_trigrams,
            same_finger_weighted_bigrams,
            stretch_weighted_bigrams,
            same_key_weighted_bigrams,
            mapping: Arc::new(mapping),
            ..Self::default()
        }
    }

    /// The counts of the bigram at `index`, and of the skipgrams with the same characters.
    pub(crate) fn pair_counts(&self, index: usize) -> [i64; 4] {
        [
            self.bigrams[index],
            self.skipgrams[index],
            self.skipgrams2[index],
            self.skipgrams3[index],
        ]
    }

    /// Returns the number of unique characters in the mapping.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.len(), 0);
    /// ```
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    /// Returns true if there are no characters in the data.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert!(analyzer_data.is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// Returns the name of the corpus.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.name(), "");
    /// ```
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the character frequency data.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert!(analyzer_data.chars().is_empty());
    /// ```
    pub fn chars(&self) -> &[i64] {
        &self.chars
    }

    /// Returns the bigram frequency data.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert!(analyzer_data.bigrams().is_empty());
    /// ```
    pub fn bigrams(&self) -> &[i64] {
        &self.bigrams
    }

    /// Returns the skipgram (1 distance) frequency data.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert!(analyzer_data.skipgrams().is_empty());
    /// ```
    pub fn skipgrams(&self) -> &[i64] {
        &self.skipgrams
    }

    /// Returns the skipgram (2 distance) frequency data.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert!(analyzer_data.skipgrams2().is_empty());
    /// ```
    pub fn skipgrams2(&self) -> &[i64] {
        &self.skipgrams2
    }

    /// Returns the skipgram (3 distance) frequency data.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert!(analyzer_data.skipgrams3().is_empty());
    /// ```
    pub fn skipgrams3(&self) -> &[i64] {
        &self.skipgrams3
    }

    /// Returns the trigram frequency data.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert!(analyzer_data.trigrams().is_empty());
    /// ```
    pub fn trigrams(&self) -> &[i64] {
        &self.trigrams
    }

    /// Returns the trigram data formatted for generation, most frequent first.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert!(analyzer_data.gen_trigrams().is_empty());
    /// ```
    pub fn gen_trigrams(&self) -> &[([u8; 3], i64)] {
        &self.gen_trigrams
    }

    /// Returns the frequency of a specific character.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    /// let analyzer_data = AnalyzerData::default();
    /// let freq = analyzer_data.get_char('e');
    /// ```
    pub fn get_char(&self, c: char) -> i64 {
        let u = self.mapping.get_u(c);

        self.get_char_u(u)
    }

    /// Returns the frequency of a specific bigram.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    /// let analyzer_data = AnalyzerData::default();
    /// let freq = analyzer_data.get_bigram(['t', 'h']);
    /// ```
    pub fn get_bigram(&self, [c1, c2]: [char; 2]) -> i64 {
        let u1 = self.mapping.get_u(c1);
        let u2 = self.mapping.get_u(c2);

        self.get_bigram_u([u1, u2])
    }

    /// Returns the frequency of a specific skipgram (1 distance).
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    /// let analyzer_data = AnalyzerData::default();
    /// let freq = analyzer_data.get_skipgram(['a', 'n']);
    /// ```
    pub fn get_skipgram(&self, [c1, c2]: [char; 2]) -> i64 {
        let u1 = self.mapping.get_u(c1);
        let u2 = self.mapping.get_u(c2);

        self.get_skipgram_u([u1, u2])
    }

    /// Returns the frequency of a specific trigram.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    /// let analyzer_data = AnalyzerData::default();
    /// let freq = analyzer_data.get_trigram(['t', 'h', 'e']);
    /// ```
    pub fn get_trigram(&self, [c1, c2, c3]: [char; 3]) -> i64 {
        let u1 = self.mapping.get_u(c1);
        let u2 = self.mapping.get_u(c2);
        let u3 = self.mapping.get_u(c3);

        self.get_trigram_u([u1, u2, u3])
    }

    /// Returns the weighted frequency of a bigram for same-finger analysis.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    /// let analyzer_data = AnalyzerData::default();
    /// let weighted_freq = analyzer_data.get_same_finger_weighted_bigram(['d', 'e']);
    /// ```
    pub fn get_same_finger_weighted_bigram(&self, [c1, c2]: [char; 2]) -> i64 {
        let u1 = self.mapping.get_u(c1);
        let u2 = self.mapping.get_u(c2);

        self.get_same_finger_weighted_bigram_u([u1, u2])
    }

    /// Returns the weighted frequency of a bigram for stretch analysis.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    /// let analyzer_data = AnalyzerData::default();
    /// let weighted_freq = analyzer_data.get_stretch_weighted_bigram(['q', 'u']);
    /// ```
    pub fn get_stretch_weighted_bigram(&self, [c1, c2]: [char; 2]) -> i64 {
        let u1 = self.mapping.get_u(c1);
        let u2 = self.mapping.get_u(c2);

        self.get_stretch_weighted_bigram_u([u1, u2])
    }

    /// Returns the frequency of a character by its internal byte representation.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.get_char_u(0), 0);
    /// ```
    #[inline]
    pub fn get_char_u(&self, c: u8) -> i64 {
        self.chars.get(c as usize).copied().unwrap_or_default()
    }

    /// Returns the frequency of a bigram by its internal byte representations.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.get_bigram_u([0, 1]), 0);
    /// ```
    #[inline]
    pub fn get_bigram_u(&self, [c1, c2]: [u8; 2]) -> i64 {
        let u1 = c1 as usize;
        let u2 = c2 as usize;

        if u1 < self.len() && u2 < self.len() {
            let i = u1 * self.len() + u2;
            self.bigrams[i]
        } else {
            0
        }
    }

    /// Returns the frequency of a skipgram (1 distance) by its internal byte representations.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.get_skipgram_u([0, 1]), 0);
    /// ```
    #[inline]
    pub fn get_skipgram_u(&self, [c1, c2]: [u8; 2]) -> i64 {
        let u1 = c1 as usize;
        let u2 = c2 as usize;

        if u1 < self.len() && u2 < self.len() {
            let i = u1 * self.len() + u2;
            self.skipgrams[i]
        } else {
            0
        }
    }

    /// Returns the frequency of a trigram by its internal byte representations.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.get_trigram_u([0, 1, 2]), 0);
    /// ```
    #[inline]
    pub fn get_trigram_u(&self, [c1, c2, c3]: [u8; 3]) -> i64 {
        let u1 = c1 as usize;
        let u2 = c2 as usize;
        let u3 = c3 as usize;

        if u1 < self.len() && u2 < self.len() && u3 < self.len() {
            let i = u1 * self.len().pow(2) + u2 * self.len() + u3;
            self.trigrams[i]
        } else {
            0
        }
    }

    /// Returns the weighted frequency of a bigram for same-finger analysis by its internal byte representations.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.get_same_finger_weighted_bigram_u([0, 1]), 0);
    /// ```
    #[inline]
    pub fn get_same_finger_weighted_bigram_u(&self, [c1, c2]: [u8; 2]) -> i64 {
        let u1 = c1 as usize;
        let u2 = c2 as usize;

        if u1 < self.len() && u2 < self.len() {
            let i = u1 * self.len() + u2;
            self.same_finger_weighted_bigrams[i]
        } else {
            0
        }
    }

    /// Returns the weighted frequency of typing a character twice in a row by its internal byte
    /// representation, including skipgrams.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.get_same_key_weighted_bigram_u(0), 0);
    /// ```
    #[inline]
    pub fn get_same_key_weighted_bigram_u(&self, c: u8) -> i64 {
        self.same_key_weighted_bigrams
            .get(c as usize)
            .copied()
            .unwrap_or_default()
    }

    /// Returns the weighted frequency of a bigram for stretch analysis by its internal byte representations.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::analyzer_data::AnalyzerData;
    ///
    /// let analyzer_data = AnalyzerData::default();
    /// assert_eq!(analyzer_data.get_stretch_weighted_bigram_u([0, 1]), 0);
    /// ```
    #[inline]
    pub fn get_stretch_weighted_bigram_u(&self, [c1, c2]: [u8; 2]) -> i64 {
        let u1 = c1 as usize;
        let u2 = c2 as usize;

        if u1 < self.len() && u2 < self.len() {
            let i = u1 * self.len() + u2;
            self.stretch_weighted_bigrams[i]
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentage_frequencies_round_to_integer_counts() {
        // Create a dummy corpus so the numbers are easy to follow
        let mut data = Data::new();
        data.name = "rounding".into();

        // 33.33...% of 3 -> 0.99... gets truncated to 0
        // Rounding should store 1 instead.
        let third = 33.33333333333333;

        // Give all three characters the same percentage.
        // Each one should end up with exactly one count, not zero.
        data.chars.insert('a', third);
        data.chars.insert('b', third);
        data.chars.insert('c', third);
        data.char_total = 3;

        // Do the same for a bigram and a trigram,
        // since the previous way truncated those too.
        data.bigrams.insert(['a', 'b'], third);
        data.bigram_total = 3;
        data.trigrams.insert(['a', 'b', 'c'], third);
        data.trigram_total = 3;

        let analyzer = AnalyzerData::new(data, &Weights::default());

        // Every n-gram should keep its single count.
        // With the previous way, these would all be truncated to 0.
        assert_eq!(analyzer.get_char('a'), 1);
        assert_eq!(analyzer.get_char('b'), 1);
        assert_eq!(analyzer.get_char('c'), 1);
        assert_eq!(analyzer.get_bigram(['a', 'b']), 1);
        assert_eq!(analyzer.get_trigram(['a', 'b', 'c']), 1);
    }
}
