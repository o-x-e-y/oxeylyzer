//! Counts that are needed to find out what changing a magic rule does. These are the same for every
//! search, so they are made once for a layout and then only read.

use crate::{OxeylyzerError, Result, analyzer_data::AnalyzerData, magic::ContextCounts};
use itertools::Itertools;
use std::sync::Arc;

/// Two characters in a row. A rule `a -> b` is about the pair `(a, b)`.
pub(crate) type Pair = (u8, u8);

/// Counts for two pairs being 1 to 4 characters apart. First with the pair in question as the first
/// one, and then as the second one.
pub(crate) type BothWays = [i32; 8];

const NOT_ON_LAYOUT: u8 = u8::MAX;
const NO_PAIR: u16 = u16::MAX;

/// One in this many trigrams has to be a certain one with the same character before it for it to be
/// in [`RuleIndex::common_windows`].
const COMMON_WINDOW_FRACTION: i64 = 50_000;

/// N-grams grouped by one of the pairs in them.
pub(crate) struct Groups<const N: usize> {
    len: usize,
    starts: Box<[u32]>,
    ngrams: Box<[([u8; N], i64)]>,
}

impl<const N: usize> Groups<N> {
    fn new(mut ngrams: Vec<([u8; N], i64)>, len: usize, pair: impl Fn(&[u8; N]) -> Pair) -> Self {
        let index = |ngram: &[u8; N]| {
            let (a, b) = pair(ngram);
            a as usize * len + b as usize
        };

        // Most frequent first, so it's possible to stop early
        ngrams.sort_by_key(|(ngram, count)| (index(ngram), std::cmp::Reverse(*count)));

        let mut starts = vec![0; len * len + 1];
        for (ngram, _) in &ngrams {
            starts[index(ngram) + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }

        Self {
            len,
            starts: starts.into(),
            ngrams: ngrams.into(),
        }
    }

    pub fn get(&self, (a, b): Pair) -> &[([u8; N], i64)] {
        let i = a as usize * self.len + b as usize;
        &self.ngrams[self.starts[i] as usize..self.starts[i + 1] as usize]
    }
}

/// The other characters around a pair in a trigram and the one before it, and how often that is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Window {
    pub others: [u8; 2],
    pub count: f32,
}

pub(crate) struct CommonWindows {
    starts: Vec<u32>,
    windows: Vec<Window>,
}

impl CommonWindows {
    fn new(mut windows: Vec<(usize, Window)>, pair_amount: usize) -> Self {
        windows.sort_by_key(|(pair, _)| *pair);

        let mut starts = vec![0; pair_amount + 1];
        for (pair, _) in &windows {
            starts[pair + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }

        Self {
            starts,
            windows: windows.into_iter().map(|(_, window)| window).collect(),
        }
    }

    pub fn get(&self, pair_number: usize) -> &[Window] {
        let range = self.starts[pair_number] as usize..self.starts[pair_number + 1] as usize;
        &self.windows[range]
    }
}

/// N-grams are written as `[p, a, q, c]`, where `p` and `q` come directly before `a` and `c`.
pub(crate) struct RuleIndex {
    pub context_counts: Arc<ContextCounts>,
    /// `[p, a, b]` by `(p, a)` and by `(a, b)`.
    pub bigrams: [Groups<3>; 2],
    /// `[p, a, q, c]` by `(p, a)` and by `(q, c)`, for each distance between `a` and `c`.
    pub skipgrams: [[Groups<4>; 2]; 3],
    /// `[p, a, b, c]` by `(a, b)`.
    pub trigram_middles: Groups<4>,
    /// Trigrams `[a, b, c]` by `(a, b)` and by `(b, c)`.
    pub trigrams: [Groups<3>; 2],

    /// The amount of characters in the corpus, without magic keys.
    len: usize,
    /// How often each trigram occurs, by its three characters.
    trigram_counts: Box<[u32]>,
    /// Characters are numbered by where they are in here, for tables that only have those that are
    /// on the layout.
    pub chars: Box<[u8]>,
    numbers: [u8; 256],
    /// Pairs that a rule, swap or chiral key can be about are numbered too, by both characters.
    pair_numbers: Box<[u16]>,
    pair_amount: usize,
    /// How often `[p, a, b, c]` occurs, by the pair `(p, a)` and then `b` and `c`.
    windows: Box<[u32]>,
    /// Most of the trigrams that each pair is in, by the number of the pair. By which place the pair
    /// is typed in, so its second character is the first, second or third key of the trigram.
    pub common_windows: [CommonWindows; 3],
    /// How often two pairs occur together, by the one that is not in question and then the one that
    /// is.
    pub pairs_together: Box<[BothWays]>,
    /// How often a pair occurs together with each character, by the pair and then the character.
    pub pairs_with_char: Box<[BothWays]>,
}

impl RuleIndex {
    /// `chars` are all characters that keys, rules or swaps on the layout are about including magic
    /// keys, without duplicates.
    ///
    /// `chiral` are the letters of which the key can change after every other character.
    pub fn new(
        context_counts: &Arc<ContextCounts>,
        chars: Box<[u8]>,
        chiral: &[u8],
    ) -> Result<Self> {
        let len = context_counts.mapping.len();
        let bigrams = context_counts.context_bigrams.to_vec();
        let contexts = [0, 1, 2].map(|i| context_counts.contexts[i].to_vec());
        let middles = contexts[0].iter().filter(|([_, _, b, _], _)| *b != 0);

        // Nothing can happen more often than there are characters
        if context_counts.char_total() > i32::MAX as i64 {
            return Err(OxeylyzerError::CorpusTooLarge);
        }

        let mut trigram_counts = vec![0u32; len.pow(3)];
        for &([_, a, b, c], count) in middles.clone() {
            trigram_counts[(a as usize * len + b as usize) * len + c as usize] += count as u32;
        }
        let trigrams = trigram_counts
            .iter()
            .enumerate()
            .filter(|(_, count)| **count != 0)
            .map(|(i, count)| {
                let trigram = [i / (len * len), i / len % len, i % len].map(|u| u as u8);
                (trigram, *count as i64)
            })
            .collect::<Vec<_>>();

        let mut numbers = [NOT_ON_LAYOUT; 256];
        for (&c, i) in chars.iter().zip(0..) {
            numbers[c as usize] = i;
        }
        let size = chars.len();
        let number = |c: u8| match numbers[c as usize] {
            NOT_ON_LAYOUT => None,
            i => Some(i as usize),
        };

        let in_corpus = chars.iter().copied().filter(|c| (*c as usize) < len);
        let between_chars = in_corpus.clone().cartesian_product(in_corpus);
        let to_chiral = (0..len as u8).cartesian_product(chiral.iter().copied());
        let mut pair_numbers = vec![NO_PAIR; len * len];
        let mut pair_amount = 0;
        for (a, b) in between_chars.chain(to_chiral) {
            let pair_number = &mut pair_numbers[a as usize * len + b as usize];
            if *pair_number == NO_PAIR {
                *pair_number = pair_amount as u16;
                pair_amount += 1;
            }
        }
        let pair_number = |a: u8, b: u8| match pair_numbers[a as usize * len + b as usize] {
            NO_PAIR => None,
            i => Some(i as usize),
        };

        let trigram_total = trigrams.iter().map(|(_, count)| count).sum::<i64>();
        let needed = (trigram_total / COMMON_WINDOW_FRACTION).max(1);
        let mut common_windows = [(); 3].map(|_| Vec::new());
        for &([p, a, b, c], count) in middles.clone().filter(|(_, count)| *count >= needed) {
            let count = count as f32;
            for (place, pair, others) in [
                (0, (p, a), [b, c]),
                (1, (a, b), [p, c]),
                (2, (b, c), [p, a]),
            ] {
                if let Some(pair) = pair_number(pair.0, pair.1) {
                    common_windows[place].push((pair, Window { others, count }));
                }
            }
        }

        let mut windows = vec![0; pair_amount * len * len];
        for &([p, a, b, c], count) in middles.clone() {
            if let Some(pair) = pair_number(p, a) {
                windows[(pair * len + b as usize) * len + c as usize] = count as u32;
            }
        }

        let mut pairs_together = vec![[0; 8]; pair_amount * pair_amount];
        let mut pairs_with_char = vec![[0; 8]; pair_amount * size];
        let mut add = |distance: usize, [p, a, q, c]: [u8; 4], count: i64| {
            let first = pair_number(p, a);
            let second = pair_number(q, c);

            if let (Some(pair), Some(c)) = (first, number(c)) {
                pairs_with_char[pair * size + c][distance] += count as i32;
            }
            if let (Some(pair), Some(a)) = (second, number(a)) {
                pairs_with_char[pair * size + a][4 + distance] += count as i32;
            }
            if let (Some(first), Some(second)) = (first, second) {
                pairs_together[second * pair_amount + first][distance] += count as i32;
                pairs_together[first * pair_amount + second][4 + distance] += count as i32;
            }
        };
        for &([p, a, b], count) in &bigrams {
            add(0, [p, a, a, b], count);
        }
        for (ngrams, distance) in contexts.iter().zip(1..) {
            for &(ngram, count) in ngrams {
                add(distance, ngram, count);
            }
        }

        Ok(Self {
            context_counts: context_counts.clone(),
            trigram_middles: Groups::new(middles.copied().collect(), len, |&[_, a, b, _]| (a, b)),
            bigrams: [
                Groups::new(bigrams.clone(), len, |&[p, a, _]| (p, a)),
                Groups::new(bigrams, len, |&[_, a, b]| (a, b)),
            ],
            skipgrams: contexts.map(|ngrams| {
                [
                    Groups::new(ngrams.clone(), len, |&[p, a, _, _]| (p, a)),
                    Groups::new(ngrams, len, |&[_, _, q, c]| (q, c)),
                ]
            }),
            trigrams: [
                Groups::new(trigrams.clone(), len, |&[a, b, _]| (a, b)),
                Groups::new(trigrams, len, |&[_, b, c]| (b, c)),
            ],
            len,
            trigram_counts: trigram_counts.into(),
            chars,
            numbers,
            pair_numbers: pair_numbers.into(),
            pair_amount,
            windows: windows.into(),
            common_windows: common_windows.map(|w| CommonWindows::new(w, pair_amount)),
            pairs_together: pairs_together.into(),
            pairs_with_char: pairs_with_char.into(),
        })
    }

    /// The amount of characters on the layout.
    pub fn size(&self) -> usize {
        self.chars.len()
    }

    /// The amount of characters in the corpus, without magic keys.
    pub fn len(&self) -> usize {
        self.len
    }

    /// The number of a character that is on the layout.
    #[inline]
    pub fn number(&self, c: u8) -> usize {
        self.numbers[c as usize] as usize
    }

    pub fn has_number(&self, c: u8) -> bool {
        self.numbers[c as usize] != NOT_ON_LAYOUT
    }

    /// See `State::key_pairs`.
    pub fn count_key_pairs(&self, data: &AnalyzerData) -> Box<[BothWays]> {
        let counts = |a: u8, b: u8| data.pair_counts(a as usize * data.len() + b as usize);
        let pairs = self.chars.iter().cartesian_product(self.chars.iter());

        pairs
            .map(|(&a, &b)| {
                let (after, before) = (counts(a, b), counts(b, a));
                std::array::from_fn(|i| if i < 4 { after[i] } else { before[i - 4] } as i32)
            })
            .collect()
    }

    /// All pairs that have a number, in order.
    pub fn numbered_pairs(&self) -> Vec<Pair> {
        let mut pairs = vec![(0, 0); self.pair_amount];
        for (i, &number) in self.pair_numbers.iter().enumerate() {
            if number != NO_PAIR {
                pairs[number as usize] = ((i / self.len) as u8, (i % self.len) as u8);
            }
        }
        pairs
    }

    /// How many pairs have a number.
    pub fn pair_amount(&self) -> usize {
        self.pair_amount
    }

    /// The number of a pair that a rule, swap or chiral key can be about.
    #[inline]
    pub fn pair_number(&self, (a, b): Pair) -> usize {
        self.pair_numbers[a as usize * self.len + b as usize] as usize
    }

    /// How often `[p, a, b, c]` occurs. `(p, a)` must have a number.
    #[inline]
    pub fn window(&self, pair: Pair, b: u8, c: u8) -> i64 {
        let i = (self.pair_number(pair) * self.len + b as usize) * self.len + c as usize;
        self.windows[i] as i64
    }

    #[inline]
    pub fn trigram(&self, [a, b, c]: [u8; 3]) -> i64 {
        let i = (a as usize * self.len + b as usize) * self.len + c as usize;
        self.trigram_counts[i] as i64
    }
}
