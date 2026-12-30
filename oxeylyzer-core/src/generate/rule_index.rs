//! Counts that are needed to find out what changing a magic rule does. These are the same for every
//! search, so they are made once for a layout and then only read.

use crate::{
    OxeylyzerError, Result, analyzer_data::AnalyzerData, generate::trigram_counts::CHUNK,
    magic::ContextCounts,
};
use itertools::Itertools;
use std::{ops::Range, sync::Arc};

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

/// A trigram with the character before it, seen from one of the three pairs in that, and how often it
/// occurs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Window {
    /// The other two pairs in order, as the index of the first character times the amount of
    /// characters plus the second one.
    pub others: [u16; 2],
    pub count: f32,
}

/// Lists with something for each numbered pair.
pub(crate) struct ByPair<T> {
    starts: Box<[u32]>,
    items: Box<[T]>,
}

impl<T> ByPair<T> {
    fn new(mut items: Vec<(usize, T)>, pair_amount: usize) -> Self {
        items.sort_by_key(|(pair, _)| *pair);

        let mut starts = vec![0; pair_amount + 1];
        for (pair, _) in &items {
            starts[pair + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }

        Self {
            starts: starts.into(),
            items: items.into_iter().map(|(_, item)| item).collect(),
        }
    }

    pub fn get(&self, pair_number: usize) -> &[T] {
        let range = self.starts[pair_number] as usize..self.starts[pair_number + 1] as usize;
        &self.items[range]
    }
}

/// N-grams are written as `[p, a, q, c]`, where `p` and `q` come directly before `a` and `c`.
pub(crate) struct RuleIndex {
    pub context_counts: Arc<ContextCounts>,
    /// Which characters come directly after each pair, with another one after that. Also the highest of
    /// [`Self::windows_with`] for those.
    pub followers: ByPair<(u8, i32)>,
    /// How often each character comes directly after a pair, by the number of the pair and then the
    /// character.
    after: Box<[i32]>,
    /// How often each character comes directly before a pair.
    pub before: ByPair<(u8, i32)>,

    /// The amount of characters in the corpus, without magic keys.
    len: usize,
    /// Characters are numbered by where they are in here, for tables that only have those that are
    /// on the layout.
    pub chars: Box<[u8]>,
    numbers: [u8; 256],
    /// Pairs that a rule, swap or chiral key can be about are numbered too, by both characters.
    pair_numbers: Box<[u16]>,
    pair_amount: usize,
    /// The first ones are the common ones, in order of their second character.
    pub common_amount: usize,
    /// The common pairs with each second character.
    common_with_second: Vec<Range<usize>>,
    /// How often `[p, a, b, c]` occurs, by the pair `(p, a)` and then `b` and `c`.
    windows: Box<[i32]>,
    /// How long the part of `windows` for each `b` is.
    row_len: usize,
    /// Most of the trigrams that each pair is in, by the number of the pair. By which place the pair
    /// is typed in, so its second character is the first, second or third key of the trigram.
    pub common_windows: [ByPair<Window>; 3],
    /// Which common pairs have a window with each other pair in it, by the index of that pair in
    /// [`Window::others`]. As a bit for each common pair.
    window_users: Box<[u64]>,
    /// How often two pairs occur together, by the one that is not in question and then the one that
    /// is.
    pub pairs_together: Box<[BothWays]>,
    /// How often a pair occurs together with each character, by the character and then the pair.
    pub pairs_with_char: Box<[BothWays]>,
}

impl RuleIndex {
    /// `chars` are all characters that keys, rules or swaps on the layout are about including magic
    /// keys, without duplicates.
    ///
    /// `chiral` are the letters of which the key can change after every other character. Pairs that
    /// occur at least `common_count` times are the first ones in every table.
    pub fn new(
        context_counts: &Arc<ContextCounts>,
        chars: Box<[u8]>,
        chiral: &[u8],
        common_count: i64,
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
        let is_common = |&(a, b): &Pair| context_counts.pair((a, b)) >= common_count;
        let (mut common, others) = between_chars
            .chain(to_chiral)
            .unique()
            .partition::<Vec<_>, _>(is_common);
        common.sort_by_key(|(a, b)| (*b, *a));
        let pair_amount = common.len() + others.len();
        let mut pair_numbers = vec![NO_PAIR; len * len];
        for (&(a, b), number) in common.iter().chain(&others).zip(0..) {
            pair_numbers[a as usize * len + b as usize] = number;
        }
        let pair_number = |a: u8, b: u8| match pair_numbers[a as usize * len + b as usize] {
            NO_PAIR => None,
            i => Some(i as usize),
        };

        let mut common_with_second = vec![0..0; len];
        for (number, (_, b)) in common.iter().enumerate() {
            let range = &mut common_with_second[*b as usize];
            if range.end == 0 {
                range.start = number;
            }
            range.end = number + 1;
        }

        let trigram_total = middles.clone().map(|(_, count)| count).sum::<i64>();
        let needed = (trigram_total / COMMON_WINDOW_FRACTION).max(1);
        let mut common_windows = [(); 3].map(|_| Vec::new());
        let user_words = common.len().div_ceil(64);
        let mut window_users = vec![0; len * len * user_words];
        for &([p, a, b, c], count) in middles.clone().filter(|(_, count)| *count >= needed) {
            let count = count as f32;
            let pairs = [(p, a), (a, b), (b, c)];
            let [first, second, third] = pairs.map(|(a, b)| a as u16 * len as u16 + b as u16);
            let others = [[second, third], [first, third], [first, second]];
            for ((windows, (a, b)), others) in common_windows.iter_mut().zip(pairs).zip(others) {
                if let Some(pair) = pair_number(a, b) {
                    windows.push((pair, Window { others, count }));
                    if pair < common.len() {
                        for i in others {
                            window_users[i as usize * user_words + pair / 64] |= 1 << (pair % 64);
                        }
                    }
                }
            }
        }

        let row_len = len.next_multiple_of(CHUNK);
        let mut windows = vec![0; pair_amount * len * row_len];
        for &([p, a, b, c], count) in middles.clone() {
            if let Some(pair) = pair_number(p, a) {
                windows[(pair * len + b as usize) * row_len + c as usize] = count as i32;
            }
        }

        let rows = windows.chunks_exact(row_len).enumerate();
        let highest = rows.map(|(i, row)| (i, row.iter().copied().max().unwrap_or(0)));
        let followers = highest
            .filter(|(_, highest)| *highest != 0)
            .map(|(i, highest)| (i / len, ((i % len) as u8, highest)))
            .collect();

        let mut after = vec![0; pair_amount * row_len];
        let mut before = Vec::new();
        for (i, &count) in trigram_counts.iter().enumerate().filter(|(_, n)| **n != 0) {
            let [a, b, c] = [i / (len * len), i / len % len, i % len].map(|u| u as u8);
            if let Some(pair) = pair_number(a, b) {
                after[pair * row_len + c as usize] = count as i32;
            }
            if let Some(pair) = pair_number(b, c) {
                before.push((pair, (a, count as i32)));
            }
        }

        let mut pairs_together = vec![[0; 8]; pair_amount * pair_amount];
        let mut pairs_with_char = vec![[0; 8]; pair_amount * size];
        let mut add = |distance: usize, [p, a, q, c]: [u8; 4], count: i64| {
            let first = pair_number(p, a);
            let second = pair_number(q, c);

            if let (Some(pair), Some(c)) = (first, number(c)) {
                pairs_with_char[c * pair_amount + pair][distance] += count as i32;
            }
            if let (Some(pair), Some(a)) = (second, number(a)) {
                pairs_with_char[a * pair_amount + pair][4 + distance] += count as i32;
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
            followers: ByPair::new(followers, pair_amount),
            after: after.into(),
            before: ByPair::new(before, pair_amount),
            len,
            chars,
            numbers,
            pair_numbers: pair_numbers.into(),
            pair_amount,
            common_amount: common.len(),
            common_with_second,
            window_users: window_users.into(),
            windows: windows.into(),
            row_len,
            common_windows: common_windows.map(|w| ByPair::new(w, pair_amount)),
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

    /// The numbers of the common pairs with this second character.
    pub fn common_with_second(&self, c: u8) -> Range<usize> {
        self.common_with_second[c as usize].clone()
    }

    /// Which common pairs have a window with this other pair in it, as a bit for each of them.
    pub fn window_users(&self, other: usize) -> &[u64] {
        let words = self.common_amount.div_ceil(64);
        &self.window_users[other * words..][..words]
    }

    /// The common pairs, in order of their numbers.
    pub fn common_pairs(&self) -> Vec<Pair> {
        let mut pairs = vec![(0, 0); self.common_amount];
        for (i, &number) in self.pair_numbers.iter().enumerate() {
            if let Some(pair) = pairs.get_mut(number as usize) {
                *pair = ((i / self.len) as u8, (i % self.len) as u8);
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
    pub fn window(&self, pair: Pair, b: u8, c: u8) -> i32 {
        self.windows_with(self.pair_number(pair), b)[c as usize]
    }

    /// How often each character comes directly after a pair.
    #[inline]
    pub fn after(&self, pair_number: usize) -> &[i32] {
        &self.after[pair_number * self.row_len..][..self.row_len]
    }

    /// How often `[p, a, b, c]` occurs by `c`, for the number of the pair `(p, a)`.
    #[inline]
    pub fn windows_with(&self, pair_number: usize, b: u8) -> &[i32] {
        let start = (pair_number * self.len + b as usize) * self.row_len;
        &self.windows[start..start + self.row_len]
    }
}
