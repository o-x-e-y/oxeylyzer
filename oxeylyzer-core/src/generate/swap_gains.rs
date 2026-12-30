//! Calculates what adding each adaptive swap does to the score, for all of them at the same time.
//!
//! A swap after some character makes the keys for two letters trade places. For every swap after the
//! same character that is about the same few letters, so what each letter would take away from its
//! own key and add to another one is only counted once.

use crate::{
    generate::{
        rule_index::{BothWays, RuleIndex},
        trigram_counts::{CHUNK, TrigramCounts, Worth},
    },
    magic::KeyTable,
};

/// How often a letter occurs in trigrams after a certain character, by the keys that type the rest of
/// those. Rows are for a third key, unless stated otherwise.
#[derive(Default)]
struct LetterCounts {
    /// Trigrams that the letter is the first one of, by the second key.
    as_first: Vec<i32>,
    highest_as_first: Vec<i32>,
    /// Trigrams that it's the second one of, by the number of the first key.
    as_second: Vec<i32>,
    highest_as_second: Vec<i32>,
    /// Trigrams that it's the last one of, by the number of the second key and then the first key.
    as_third: Vec<i32>,
    /// How often it's next to each key.
    next_to: Vec<BothWays>,
}

/// All letters after one character.
#[derive(Default)]
pub(crate) struct LettersAfter {
    previous: u8,
    /// The keys that type the previous character, which are numbered by their place in here.
    previous_keys: Vec<u8>,
    row_len: usize,
    /// By character.
    letters: Vec<LetterCounts>,
    /// Characters that aren't typed with their own key, with what comes before them.
    moved: Vec<(u8, u8)>,
}

fn clear(counts: &mut Vec<i32>, len: usize) {
    counts.clear();
    counts.resize(len, 0);
}

fn highest(counts: &[i32], row_len: usize) -> impl Iterator<Item = i32> {
    let rows = counts.chunks_exact(row_len);
    rows.map(|row| row.iter().fold(0, |highest, count| highest.max(*count)))
}

impl LettersAfter {
    /// Prepares for swaps after a character. `moved_from` is when each character isn't typed with its
    /// own key, as what it comes after and the key.
    pub fn update(
        &mut self,
        previous: u8,
        index: &RuleIndex,
        keys: &KeyTable,
        moved_from: &[Vec<(u8, u8)>],
    ) {
        self.previous = previous;
        self.row_len = keys.len().next_multiple_of(CHUNK);
        self.previous_keys.clear();
        self.previous_keys.push(previous);
        for &(_, key) in &moved_from[previous as usize] {
            if !self.previous_keys.contains(&key) {
                self.previous_keys.push(key);
            }
        }
        self.moved.clear();
        for (c, moved) in (0..).zip(moved_from) {
            self.moved
                .extend(moved.iter().map(|(before, _)| (*before, c)));
        }
        self.letters.resize_with(index.len(), Default::default);
    }

    /// Counts everything for a letter. `next_to` is how often it's next to each key.
    pub fn count_letter(
        &mut self,
        letter: u8,
        index: &RuleIndex,
        keys: &KeyTable,
        moved_from: &[Vec<(u8, u8)>],
        next_to: &[BothWays],
    ) {
        let row_len = self.row_len;
        let previous = self.previous;
        let pair = index.pair_number((previous, letter));
        let number_of = |key: u8| {
            let number = self.previous_keys.iter().position(|k| *k == key);
            number.expect("it types the previous character") * row_len
        };
        let counts = &mut self.letters[letter as usize];
        counts.next_to.clear();
        counts.next_to.extend(next_to);

        clear(&mut counts.as_first, keys.len() * row_len);
        for &(second, _) in index.followers.get(pair) {
            let row = keys.get(letter, second) as usize * row_len;
            let row = &mut counts.as_first[row..];
            let windows = index.windows_with(pair, second);
            row[..windows.len()].copy_from_slice(windows);
        }
        for &(second, third) in &self.moved {
            let count = index.windows_with(pair, second)[third as usize];
            let row = keys.get(letter, second) as usize * row_len;
            counts.as_first[row + third as usize] -= count;
            counts.as_first[row + keys.get(second, third) as usize] += count;
        }

        // The key for the previous character depends on what comes before that
        clear(&mut counts.as_second, self.previous_keys.len() * row_len);
        let mut add_second = |key: u8, row: &[i32], sign: i32| {
            let start = number_of(key);
            for (total, count) in counts.as_second[start..].iter_mut().zip(row) {
                *total += sign * count;
            }
            for &(_, third) in self.moved.iter().filter(|(second, _)| *second == letter) {
                let count = sign * row[third as usize];
                counts.as_second[start + third as usize] -= count;
                counts.as_second[start + keys.get(letter, third) as usize] += count;
            }
        };
        add_second(previous, index.after(pair), 1);
        for &(before, key) in &moved_from[previous as usize] {
            let before = index.pair_number((before, previous));
            let row = index.windows_with(before, letter);
            add_second(previous, row, -1);
            add_second(key, row, 1);
        }

        clear(&mut counts.as_third, self.previous_keys.len() * row_len);
        for &(first, count) in index.before.get(pair) {
            let start = number_of(keys.get(first, previous));
            let mut rest = count;
            for &(before, key) in &moved_from[first as usize] {
                let count = index.window((before, first), previous, letter);
                rest -= count;
                counts.as_third[start + key as usize] += count;
            }
            counts.as_third[start + first as usize] += rest;
        }

        counts.highest_as_first.clear();
        counts
            .highest_as_first
            .extend(highest(&counts.as_first, row_len));
        counts.highest_as_second.clear();
        counts
            .highest_as_second
            .extend(highest(&counts.as_second, row_len));
    }

    /// How often a letter is next to each key.
    pub fn next_to(&self, letter: u8) -> &[BothWays] {
        &self.letters[letter as usize].next_to
    }

    /// Whether [`Self::trigram_gain`] works for swapping these letters. Otherwise some trigrams change in
    /// more ways than it knows about.
    pub fn can_swap(&self, letters: [u8; 2], keys: &KeyTable) -> bool {
        letters.iter().all(|letter| {
            keys.get(self.previous, *letter) == *letter && !self.previous_keys.contains(letter)
        })
    }

    /// The gain from trigrams when these two letters, that are typed with their own keys, are typed
    /// with each other's. Returns nothing if `trigrams` needs to put more of them in order.
    pub fn trigram_gain(
        &self,
        letters: [u8; 2],
        index: &RuleIndex,
        keys: &KeyTable,
        trigrams: &mut TrigramCounts,
        worth: &Worth,
    ) -> Option<i64> {
        let row_len = self.row_len;
        let [a, b] = letters;
        let [for_a, for_b] = letters.map(|letter| &self.letters[letter as usize]);
        let mut partial = trigrams.start_gain();
        // What changes for trigrams with the key of `a`. For that of `b` it's the opposite.
        let mut changes = [0; 256];
        let subtract = |changes: &mut [i32; 256], from: &[i32], counts: &[i32]| {
            let counts = from[..row_len].iter().zip(&counts[..row_len]);
            for (change, (from, count)) in changes.iter_mut().zip(counts) {
                *change = from - count;
            }
        };

        // As the first letter
        let highest = for_a.highest_as_first.iter().zip(&for_b.highest_as_first);
        for (second, (&highest_a, &highest_b)) in highest.enumerate() {
            let second = second as u8;
            let matters_for_a = trigrams.can_matter(a, second, highest_b);
            let matters_for_b = trigrams.can_matter(b, second, highest_a);
            if highest_a.max(highest_b) == 0
                || !(matters_for_a || matters_for_b)
                || self.previous_keys.contains(&second)
            {
                continue;
            }

            let start = second as usize * row_len;
            subtract(
                &mut changes,
                &for_b.as_first[start..],
                &for_a.as_first[start..],
            );
            let changes = &changes[..row_len];
            if matters_for_a {
                trigrams.add_row_gain::<false>(&mut partial, [a, second], changes, worth);
            }
            if matters_for_b {
                trigrams.add_row_gain::<true>(&mut partial, [b, second], changes, worth);
            }
        }

        for (number, &previous_key) in self.previous_keys.iter().enumerate() {
            let row = number * row_len..(number + 1) * row_len;

            // As the first letter, when the second one is the previous character again. Then the third
            // one can be one of these letters too.
            let start = previous_key as usize * row_len;
            subtract(
                &mut changes,
                &for_b.as_first[start..],
                &for_a.as_first[start..],
            );
            let mut changes_b = changes.map(|change: i32| -change);
            for (first, changes) in [(a, &mut changes), (b, &mut changes_b)] {
                let [from_a, from_b] =
                    [for_a, for_b].map(|l| l.as_third[row.clone()][first as usize]);
                changes[a as usize] += from_b - from_a;
                changes[b as usize] -= from_b - from_a;
            }
            for (first, other) in [(a, b), (b, a)] {
                if keys.get(first, self.previous) != previous_key {
                    continue;
                }
                for (third, other_third) in [(a, b), (b, a)] {
                    // This was counted for both letters separately
                    let count = index.window((self.previous, first), self.previous, third);
                    for (key, sign) in [(first, 1), (other, -1)] {
                        let changes = if key == a {
                            &mut changes
                        } else {
                            &mut changes_b
                        };
                        changes[third as usize] += sign * count;
                        changes[other_third as usize] -= sign * count;
                    }
                }
            }
            for (first, changes) in [(a, &changes), (b, &changes_b)] {
                let keys = [first, previous_key];
                trigrams.add_row_gain::<false>(&mut partial, keys, &changes[..row_len], worth);
            }

            // As the second letter
            let [highest_a, highest_b] = [for_a, for_b].map(|l| l.highest_as_second[number]);
            let matters_for_a = trigrams.can_matter(previous_key, a, highest_b);
            let matters_for_b = trigrams.can_matter(previous_key, b, highest_a);
            if matters_for_a || matters_for_b {
                let [from_a, from_b] = [for_a, for_b].map(|l| &l.as_second[row.clone()]);
                subtract(&mut changes, from_b, from_a);
                let changes = &changes[..row_len];
                trigrams.add_row_gain::<false>(&mut partial, [previous_key, a], changes, worth);
                trigrams.add_row_gain::<true>(&mut partial, [previous_key, b], changes, worth);
            }

            // As the third letter
            let [from_a, from_b] = [for_a, for_b].map(|l| &l.as_third[row.clone()]);
            for (first, (from_a, from_b)) in (0..).zip(from_a.iter().zip(from_b)) {
                let change = from_b - from_a;
                if change != 0
                    && first != a
                    && first != b
                    && trigrams.can_matter(first, previous_key, change.abs())
                {
                    let mut add = |third: u8, change: i32| {
                        let keys = [first, previous_key, third];
                        trigrams.add_single_gain(&mut partial, keys, change, worth);
                    };
                    add(a, change);
                    add(b, -change);
                }
            }
        }

        trigrams.finish_gain(partial, worth)
    }
}
