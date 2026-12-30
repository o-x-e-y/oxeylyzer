//! Trigram counts that can change, and which ones are among the most frequent.
//!
//! Only the `trigram_precision` most frequent trigrams count towards the score. After a change to the
//! counts, a trigram can only become one of those or stop being one if it's near the last one. So
//! only the ones around that are kept in order.

/// A trigram with its count, as the count and then the inverted index. Higher is more frequent, or
/// earlier for the same count.
type Entry = u64;

/// Lower than every trigram that occurs, and higher than those that don't.
const ANY: Entry = 1 << 32;

/// How many trigrams on either side of the last selected one to keep in order at first.
const RADIUS: usize = 512;

#[inline]
fn entry(index: usize, count: u32) -> Entry {
    (count as u64) << 32 | !(index as u32) as u64
}

#[inline]
fn index_of(entry: Entry) -> usize {
    !(entry as u32) as usize
}

fn count_of(entry: Entry) -> i64 {
    (entry >> 32) as i64
}

#[inline]
fn keys_of(index: usize, bits: u32) -> [u8; 3] {
    let mask = (1 << bits) - 1;
    [index >> (2 * bits), index >> bits & mask, index & mask].map(|key| key as u8)
}

#[derive(Clone)]
pub(crate) struct TrigramCounts {
    /// How many bits an index has for each key.
    bits: u32,
    len: usize,
    /// How many trigrams to select.
    precision: usize,
    counts: Box<[u32]>,
    /// How many trigrams occur at all.
    total: usize,

    /// All trigrams from `highest` to `lowest`, from most to least frequent. `lowest` is [`ANY`] if
    /// there are none after these.
    near: Vec<Entry>,
    lowest: Entry,
    highest: Entry,
    /// How many trigrams are more frequent than `highest`.
    before: usize,
    /// Trigrams that are at least this are selected.
    cutoff: Entry,

    /// How much the count of each trigram changes. All zeros when not in use.
    changes: Box<[i32]>,
    /// The trigrams that have changed. Can have the same one multiple times, also if it doesn't
    /// change in the end.
    changed: Vec<u32>,
    /// What is in `changes`, without those duplicates.
    net_changes: Vec<(u32, i32)>,
    /// Changed trigrams that are now on each side of the cutoff.
    selected: Vec<Entry>,
    not_selected: Vec<Entry>,
}

impl TrigramCounts {
    pub fn new(
        len: usize,
        trigrams: impl Iterator<Item = ([u8; 3], i64)>,
        precision: usize,
    ) -> Self {
        let bits = len.next_power_of_two().ilog2();
        let size = 1 << (3 * bits);
        let mut counts = Self {
            bits,
            len,
            precision,
            counts: vec![0; size].into(),
            total: 0,
            near: Vec::new(),
            lowest: 0,
            highest: 0,
            before: 0,
            cutoff: 0,
            changes: vec![0; size].into(),
            changed: Vec::new(),
            net_changes: Vec::new(),
            selected: Vec::new(),
            not_selected: Vec::new(),
        };
        for (keys, count) in trigrams {
            let i = counts.index(keys);
            counts.counts[i] = count as u32;
            counts.total += (count != 0) as usize;
        }
        counts.sort_near_cutoff(RADIUS);
        counts
    }

    #[inline]
    fn index(&self, [a, b, c]: [u8; 3]) -> usize {
        ((a as usize) << self.bits | b as usize) << self.bits | c as usize
    }

    #[inline]
    fn keys(&self, index: usize) -> [u8; 3] {
        keys_of(index, self.bits)
    }

    /// Changes how often a trigram occurs, until [`Self::gain`] or [`Self::apply`].
    #[inline]
    pub fn change(&mut self, keys: [u8; 3], count: i32) {
        let i = self.index(keys);
        let change = &mut self.changes[i];
        if *change == 0 {
            self.changed.push(i as u32);
        }
        // Only the final change is sure to fit
        *change = change.wrapping_add(count);
    }

    /// How much the changes add to the score, if this is what trigrams are worth. Forgets the
    /// changes.
    pub fn gain(&mut self, score: impl Fn([u8; 3]) -> i64) -> i64 {
        self.collect_changes();

        let mut gain = 0;
        // How many more trigrams are selected without changing the cutoff
        let mut added = 0;
        self.selected.clear();
        self.not_selected.clear();
        for &(i, change) in &self.net_changes {
            let i = i as usize;
            let old_count = self.counts[i];
            let new_count = old_count.wrapping_add_signed(change);
            let new = entry(i, new_count);
            let was_selected = entry(i, old_count) >= self.cutoff;
            let is_selected = new >= self.cutoff;

            if was_selected || is_selected {
                let old_count = if was_selected { old_count as i64 } else { 0 };
                let new_count = if is_selected { new_count as i64 } else { 0 };
                gain += score(self.keys(i)) * (new_count - old_count);
                added += is_selected as isize - was_selected as isize;
            }
            if is_selected {
                self.selected.push(new);
            } else if new >= ANY {
                self.not_selected.push(new);
            }
        }

        loop {
            if let Some(correction) = self.cutoff_gain(added, &score) {
                gain += correction;
                break;
            }
            self.sort_near_cutoff(2 * self.near.len());
        }

        for (i, _) in self.net_changes.drain(..) {
            self.changes[i as usize] = 0;
        }
        gain
    }

    /// The gain from selecting the right amount of trigrams again after `added` more are selected.
    /// Returns nothing if that needs more of them to be in order.
    fn cutoff_gain(&mut self, added: isize, score: impl Fn([u8; 3]) -> i64) -> Option<i64> {
        let old_amount = self.precision.min(self.total);
        let amount = old_amount.strict_add_signed(added);
        let first_not_selected = old_amount - self.before;
        let (bits, changes) = (self.bits, &self.changes);
        let is_unchanged = |entry: &&Entry| changes[index_of(**entry)] == 0;
        let score = |entry: Entry| score(keys_of(index_of(entry), bits)) * count_of(entry);
        let mut gain = 0;

        if amount < self.precision {
            let missing = self.precision - amount;
            let not_selected = &mut self.not_selected;
            if missing < not_selected.len() {
                not_selected.select_nth_unstable_by(missing, |a, b| b.cmp(a));
                not_selected.truncate(missing);
            }
            not_selected.sort_unstable_by(|a, b| b.cmp(a));

            let mut changed = not_selected.iter().copied().peekable();
            let unchanged = self.near[first_not_selected..].iter();
            let mut unchanged = unchanged.filter(is_unchanged).copied().peekable();
            for _ in 0..missing {
                let next = match (changed.peek(), unchanged.peek()) {
                    (Some(a), Some(b)) if a > b => changed.next(),
                    (Some(a), None) if self.lowest == ANY || *a > self.lowest => changed.next(),
                    (_, None) if self.lowest > ANY => return None,
                    _ => unchanged.next(),
                };
                let Some(next) = next else {
                    break;
                };
                gain += score(next);
            }
        } else {
            let extra = amount - self.precision;
            let selected = &mut self.selected;
            if extra < selected.len() {
                selected.select_nth_unstable(extra);
                selected.truncate(extra);
            }
            selected.sort_unstable();

            let mut changed = selected.iter().copied().peekable();
            let unchanged = self.near[..first_not_selected].iter().rev();
            let mut unchanged = unchanged.filter(is_unchanged).copied().peekable();
            for _ in 0..extra {
                let last = match (changed.peek(), unchanged.peek()) {
                    (Some(a), Some(b)) if a < b => changed.next(),
                    (Some(a), None) if self.before == 0 || *a < self.highest => changed.next(),
                    (_, None) if self.before > 0 => return None,
                    _ => unchanged.next(),
                };
                gain -= score(last.expect("this many are selected"));
            }
        }

        Some(gain)
    }

    /// Makes the changes permanent.
    pub fn apply(&mut self) {
        self.collect_changes();

        let is_near = |entry: Entry| (self.lowest..=self.highest).contains(&entry);
        let mut any_removed = false;
        self.selected.clear();
        for &(i, change) in &self.net_changes {
            let i = i as usize;
            let old_count = self.counts[i];
            let new_count = old_count.wrapping_add_signed(change);
            self.counts[i] = new_count;
            self.total += (new_count != 0) as usize;
            self.total -= (old_count != 0) as usize;

            let (old, new) = (entry(i, old_count), entry(i, new_count));
            self.before += (new > self.highest) as usize;
            self.before -= (old > self.highest) as usize;
            any_removed |= is_near(old);
            if is_near(new) {
                self.selected.push(new);
            }
        }

        if any_removed {
            let changes = &self.changes;
            self.near.retain(|entry| changes[index_of(*entry)] == 0);
        }
        self.insert_selected();
        for (i, _) in self.net_changes.drain(..) {
            self.changes[i as usize] = 0;
        }
        self.update_cutoff();
    }

    /// Adds `selected` to the trigrams near the cutoff.
    fn insert_selected(&mut self) {
        self.selected.sort_unstable();
        let mut old_len = self.near.len();
        let mut end = old_len + self.selected.len();
        self.near.resize(end, 0);

        // From least to most frequent, so nothing is overwritten that still has to move
        for &new in &self.selected {
            while old_len > 0 && self.near[old_len - 1] < new {
                old_len -= 1;
                end -= 1;
                self.near[end] = self.near[old_len];
            }
            end -= 1;
            self.near[end] = new;
        }
    }

    /// Puts what changed in `net_changes`.
    fn collect_changes(&mut self) {
        self.net_changes.clear();
        for i in self.changed.drain(..) {
            let change = self.changes[i as usize];
            // The second time it's the marker from below
            if change != 0 && change != i32::MIN {
                self.net_changes.push((i, change));
                self.changes[i as usize] = i32::MIN;
            }
        }
    }

    /// Finds the last selected trigram, after the ones around it have changed.
    fn update_cutoff(&mut self) {
        // Enough to usually not need more of them for calculating gains
        let margin = RADIUS / 4;
        let amount = self.precision.min(self.total);
        let has_enough = |amount: usize, is_everything: bool| is_everything || amount >= margin;

        if amount < self.before
            || amount > self.before + self.near.len()
            || !has_enough(amount - self.before, self.before == 0)
            || !has_enough(self.before + self.near.len() - amount, self.lowest == ANY)
        {
            self.sort_near_cutoff(RADIUS);
            return;
        }

        self.cutoff = match amount {
            0 => Entry::MAX,
            _ if amount < self.precision => ANY,
            _ => self.near[amount - self.before - 1],
        };
    }

    /// Puts at least this many trigrams on both sides of the cutoff in order.
    fn sort_near_cutoff(&mut self, radius: usize) {
        let descending = |a: &Entry, b: &Entry| b.cmp(a);
        let amount = self.precision.min(self.total);
        let start = amount.saturating_sub(radius);
        let end = amount.saturating_add(radius);

        let near = &mut self.near;
        near.clear();
        let counts = self.counts.iter().enumerate();
        near.extend(
            counts
                .filter(|(_, count)| **count != 0)
                .map(|(i, count)| entry(i, *count)),
        );
        self.lowest = ANY;
        if end < near.len() {
            near.select_nth_unstable_by(end, descending);
            near.truncate(end + 1);
            self.lowest = near[end];
        }
        self.highest = Entry::MAX;
        if start > 0 {
            near.select_nth_unstable_by(start, descending);
            near.drain(..start);
            self.highest = near[0];
        }
        near.sort_unstable_by(descending);
        self.before = start;

        self.cutoff = match amount {
            0 => Entry::MAX,
            _ if amount < self.precision => ANY,
            _ => near[amount - start - 1],
        };
    }

    /// The selected trigrams that are made of these keys, and their counts.
    pub fn selected<'a>(&'a self, keys: &'a [u8]) -> impl Iterator<Item = ([u8; 3], i64)> + 'a {
        let lowest_count = (self.cutoff >> 32) as u32;
        let pairs = keys.iter().flat_map(|a| keys.iter().map(|b| [*a, *b]));

        let with_any = pairs.filter_map(move |[a, b]| {
            let start = self.index([a, b, 0]);
            let row = &self.counts[start..start + self.len];
            let any = row
                .iter()
                .fold(false, |any, count| any | (*count >= lowest_count));
            any.then_some((start, row))
        });
        with_any.flat_map(move |(start, row)| {
            let counts = (start..).zip(row);
            counts
                .filter(|&(i, count)| entry(i, *count) >= self.cutoff)
                .map(|(i, count)| (self.keys(i), *count as i64))
        })
    }

    #[cfg(test)]
    pub fn get(&self, keys: [u8; 3]) -> i64 {
        self.counts[self.index(keys)] as i64
    }
}

#[cfg(test)]
mod tests {
    use nanorand::{Rng, WyRand};

    use super::*;

    const LEN: usize = 16;

    /// The score of the selected trigrams, by sorting all of them.
    fn score(counts: &[i64], precision: usize) -> i64 {
        let mut trigrams = (0..)
            .zip(counts)
            .filter(|(_, c)| **c != 0)
            .collect::<Vec<_>>();
        trigrams.sort_by_key(|&(i, count)| (std::cmp::Reverse(*count), i));
        let selected = trigrams.iter().take(precision);
        selected.map(|&(i, count)| worth(keys(i)) * count).sum()
    }

    fn keys(i: usize) -> [u8; 3] {
        [i / (LEN * LEN), i / LEN % LEN, i % LEN].map(|key| key as u8)
    }

    fn worth([a, b, c]: [u8; 3]) -> i64 {
        a as i64 * 7 - b as i64 * 5 + (c as i64 - 4) * 11
    }

    #[test]
    fn gains_are_the_same_as_sorting_everything() {
        for (seed, precision) in (0..).zip([0, 1, 20, 1000, 2000, LEN.pow(3), usize::MAX]) {
            let mut rng = WyRand::new_seed(seed);
            // Lots of trigrams have the same count
            let mut expected = (0..LEN.pow(3))
                .map(|_| rng.generate_range(0..60i64).saturating_sub(20).max(0))
                .collect::<Vec<_>>();
            let trigrams = expected
                .iter()
                .enumerate()
                .map(|(i, count)| (keys(i), *count));
            let mut counts = TrigramCounts::new(LEN, trigrams, precision);

            for round in 0..100 {
                if round % 4 == 3 {
                    // Without what was put in order for earlier changes
                    let trigrams = expected.iter().enumerate();
                    let trigrams = trigrams.map(|(i, count)| (keys(i), *count));
                    counts = TrigramCounts::new(LEN, trigrams, precision);
                }
                let mut changed = expected.clone();
                let amount = [1, 5, 40, 2500][round % 4];
                let changes = (0..amount)
                    .map(|_| {
                        let i = rng.generate_range(0..changed.len());
                        // A lot of changes in the same direction move the cutoff very far
                        let new = match (round % 4, round % 8) {
                            (3, 3) => 0,
                            (3, _) => 60,
                            _ => rng.generate_range(0..60i64).saturating_sub(20).max(0),
                        };
                        let change = new - std::mem::replace(&mut changed[i], new);
                        (keys(i), change as i32)
                    })
                    .collect::<Vec<_>>();

                let gain = score(&changed, precision) - score(&expected, precision);
                for &(keys, change) in &changes {
                    counts.change(keys, change);
                }
                assert_eq!(counts.gain(worth), gain);
                assert_eq!(counts.gain(worth), 0);

                if round % 3 == 0 {
                    for &(keys, change) in &changes {
                        counts.change(keys, change);
                    }
                    counts.apply();
                    expected = changed;

                    let all_keys = (0..LEN as u8).collect::<Vec<_>>();
                    let selected = counts.selected(&all_keys);
                    let selected = selected.map(|(keys, count)| worth(keys) * count);
                    assert_eq!(selected.sum::<i64>(), score(&expected, precision));
                }
            }
        }
    }
}
