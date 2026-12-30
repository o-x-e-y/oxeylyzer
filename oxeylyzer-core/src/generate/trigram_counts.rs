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

/// How many trigrams with the same first two keys are looked at together. Rows are padded to a
/// multiple of this.
pub(crate) const CHUNK: usize = 16;

/// How many trigrams on either side of the last selected one to keep in order at first.
const RADIUS: usize = 512;

#[inline]
fn entry(index: usize, count: i32) -> Entry {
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

#[inline]
fn chunk(table: &[i32], start: usize) -> &[i32; CHUNK] {
    let chunk = table[start..].first_chunk();
    chunk.expect("rows are padded")
}

/// Which of these trigrams change while being frequent enough to be near the cutoff or selected,
/// before or after that.
#[inline]
fn changes_that_matter(
    counts: &[i32; CHUNK],
    changes: &[i32; CHUNK],
    lowest_count: i32,
) -> impl Iterator<Item = usize> + use<> {
    let mut matters = 0u32;
    for (i, (count, change)) in counts.iter().zip(changes).enumerate() {
        let is_frequent = (*count >= lowest_count) | (count.wrapping_add(*change) >= lowest_count);
        matters |= ((is_frequent & (*change != 0)) as u32) << i;
    }

    std::iter::from_fn(move || {
        let next = matters.trailing_zeros() as usize;
        matters &= matters.wrapping_sub(1);
        (next < CHUNK).then_some(next)
    })
}

/// What trigrams are worth, by the fingers that keys are on.
pub(crate) struct Worth<'a> {
    /// The finger of each key.
    pub fingers: &'a [u8],
    /// The score for each combination of three fingers.
    pub scores: &'a [i64],
    pub finger_count: usize,
}

/// The same for trigrams with a certain first and second key.
struct WorthOfRow<'a> {
    fingers: &'a [u8],
    scores: &'a [i64],
}

impl<'a> Worth<'a> {
    #[inline]
    fn row(&self, first: u8, second: u8) -> WorthOfRow<'a> {
        let [first, second] = [first, second].map(|key| self.fingers[key as usize] as usize);
        let start = (first * self.finger_count + second) * self.finger_count;

        WorthOfRow {
            fingers: self.fingers,
            scores: &self.scores[start..][..self.finger_count],
        }
    }
}

impl WorthOfRow<'_> {
    #[inline]
    fn of(&self, third: usize) -> i64 {
        self.scores[self.fingers[third] as usize]
    }
}

#[derive(Clone)]
pub(crate) struct TrigramCounts {
    /// How many bits an index has for each key.
    bits: u32,
    len: usize,
    /// How many trigrams to select.
    precision: usize,
    /// Never negative, but comparing is faster with a sign.
    counts: Box<[i32]>,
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
    /// The first two keys of the trigrams that can have changed, as the index with 0 for the third
    /// key.
    changed_rows: Vec<u32>,
    is_changed_row: Box<[bool]>,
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
        let bits = len.max(CHUNK).next_power_of_two().ilog2();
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
            changed_rows: Vec::new(),
            is_changed_row: vec![false; 1 << (2 * bits)].into(),
            selected: Vec::new(),
            not_selected: Vec::new(),
        };
        for (keys, count) in trigrams {
            let i = counts.index(keys);
            counts.counts[i] = count as i32;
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

    /// The changes for all trigrams with these first two keys.
    #[inline]
    fn row_to_change(&mut self, first: u8, second: u8) -> &mut [i32] {
        let row = (first as usize) << self.bits | second as usize;
        let start = row << self.bits;
        if !self.is_changed_row[row] {
            self.is_changed_row[row] = true;
            self.changed_rows.push(start as u32);
        }
        &mut self.changes[start..][..self.len.next_multiple_of(CHUNK)]
    }

    /// Changes how often a trigram occurs, until [`Self::gain`] or [`Self::apply`].
    #[inline]
    pub fn change(&mut self, [first, second, third]: [u8; 3], count: i32) {
        let change = &mut self.row_to_change(first, second)[third as usize];
        // Only the final change is sure to fit
        *change = change.wrapping_add(count);
    }

    /// Makes trigrams with these first two keys occur more often, by the third key.
    #[inline]
    pub fn add_row(&mut self, first: u8, second: u8, counts: &[i32]) {
        let row = self.row_to_change(first, second);
        for (change, count) in row.iter_mut().zip(counts) {
            *change = change.wrapping_add(*count);
        }
    }

    /// Makes trigrams with these first two keys occur less often, by the third key.
    #[inline]
    pub fn subtract_row(&mut self, first: u8, second: u8, counts: &[i32]) {
        let row = self.row_to_change(first, second);
        for (change, count) in row.iter_mut().zip(counts) {
            *change = change.wrapping_sub(*count);
        }
    }

    /// How much the changes add to the score. Forgets the changes.
    pub fn gain(&mut self, worth: &Worth) -> i64 {
        let gain = loop {
            // How many more trigrams are selected without changing the cutoff
            let (gain, added) = self.gain_with_same_cutoff(worth);
            if let Some(correction) = self.cutoff_gain(added, worth) {
                break gain + correction;
            }
            self.sort_near_cutoff(2 * self.near.len());
        };

        self.forget_changes();
        gain
    }

    /// The gain when everything above the current cutoff is selected, and how many more trigrams
    /// that is.
    fn gain_with_same_cutoff(&mut self, worth: &Worth) -> (i64, isize) {
        let mut gain = 0;
        let mut added = 0;
        self.selected.clear();
        self.not_selected.clear();
        let lowest_count = (self.lowest >> 32) as i32;

        for row in &self.changed_rows {
            let row = *row as usize;
            let [first, second, _] = keys_of(row, self.bits);
            let worth = worth.row(first, second);

            for start in (0..self.len).step_by(CHUNK) {
                let counts = chunk(&self.counts, row + start);
                let changes = chunk(&self.changes, row + start);
                for i in changes_that_matter(counts, changes, lowest_count) {
                    let (old_count, new_count) = (counts[i], counts[i] + changes[i]);
                    let third = start + i;
                    let old = entry(row + third, old_count);
                    let new = entry(row + third, new_count);
                    let was_selected = old >= self.cutoff;
                    let is_selected = new >= self.cutoff;

                    let old_count = if was_selected { old_count as i64 } else { 0 };
                    let new_count = if is_selected { new_count as i64 } else { 0 };
                    gain += worth.of(third) * (new_count - old_count);
                    added += is_selected as isize - was_selected as isize;

                    // The others are too far from the cutoff to be needed there
                    if (self.lowest..=self.highest).contains(&new) {
                        match is_selected {
                            true => self.selected.push(new),
                            false => self.not_selected.push(new),
                        }
                    }
                }
            }
        }

        (gain, added)
    }

    fn forget_changes(&mut self) {
        let len = self.len.next_multiple_of(CHUNK);
        for start in self.changed_rows.drain(..) {
            self.changes[start as usize..][..len].fill(0);
            self.is_changed_row[start as usize >> self.bits] = false;
        }
    }

    /// The gain from selecting the right amount of trigrams again after `added` more are selected.
    /// Returns nothing if that needs more of them to be in order.
    fn cutoff_gain(&mut self, added: isize, worth: &Worth) -> Option<i64> {
        let old_amount = self.precision.min(self.total);
        let amount = old_amount.strict_add_signed(added);
        let first_not_selected = old_amount - self.before;
        let (bits, changes) = (self.bits, &self.changes);
        let is_unchanged = |entry: &&Entry| changes[index_of(**entry)] == 0;
        let score = |entry: Entry| {
            let [first, second, third] = keys_of(index_of(entry), bits);
            worth.row(first, second).of(third as usize) * count_of(entry)
        };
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
        let is_near = |entry: Entry| (self.lowest..=self.highest).contains(&entry);
        let mut any_removed = false;
        self.selected.clear();

        let lowest_count = (self.lowest >> 32) as i32;
        for &row in &self.changed_rows {
            for start in (row as usize..row as usize + self.len).step_by(CHUNK) {
                let counts = chunk(&self.counts, start);
                let changes = chunk(&self.changes, start);
                for i in changes_that_matter(counts, changes, lowest_count) {
                    let old = entry(start + i, counts[i]);
                    let new = entry(start + i, counts[i] + changes[i]);
                    self.before += (new > self.highest) as usize;
                    self.before -= (old > self.highest) as usize;
                    any_removed |= is_near(old);
                    if is_near(new) {
                        self.selected.push(new);
                    }
                }

                let changes = *changes;
                let (mut old_total, mut new_total) = (0, 0);
                for (count, change) in self.counts[start..][..CHUNK].iter_mut().zip(changes) {
                    old_total += (*count != 0) as u32;
                    *count += change;
                    new_total += (*count != 0) as u32;
                }
                self.total += new_total as usize;
                self.total -= old_total as usize;
            }
        }

        if any_removed {
            let changes = &self.changes;
            self.near.retain(|entry| changes[index_of(*entry)] == 0);
        }
        self.insert_selected();
        self.forget_changes();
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
        let lowest_count = (self.cutoff >> 32) as i64;
        let pairs = keys.iter().flat_map(|a| keys.iter().map(|b| [*a, *b]));

        let with_any = pairs.filter_map(move |[a, b]| {
            let start = self.index([a, b, 0]);
            let row = &self.counts[start..start + self.len];
            let any = row
                .iter()
                .fold(false, |any, count| any | (*count as i64 >= lowest_count));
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
        let scores = (0..LEN.pow(3)).map(|i| worth(keys(i))).collect::<Vec<_>>();
        let all_keys = (0..LEN as u8).collect::<Vec<_>>();
        // Every key has its own finger
        let all_worths = Worth {
            fingers: &all_keys,
            scores: &scores,
            finger_count: LEN,
        };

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
                assert_eq!(counts.gain(&all_worths), gain);
                assert_eq!(counts.gain(&all_worths), 0);

                if round % 3 == 0 {
                    for &(keys, change) in &changes {
                        counts.change(keys, change);
                    }
                    counts.apply();
                    expected = changed;

                    let selected = counts.selected(&all_keys);
                    let selected = selected.map(|(keys, count)| worth(keys) * count);
                    assert_eq!(selected.sum::<i64>(), score(&expected, precision));
                }
            }
        }
    }
}
