//! Trigram counts that can change, and which ones are among the most frequent.
//!
//! Only the `trigram_precision` most frequent trigrams count towards the score. After a change to the
//! counts, a trigram can only become one of those or stop being one if it's near the last one. So
//! only the ones around that are kept in order.

use std::ops::Range;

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

/// See [`TrigramCounts::start_gain`].
#[derive(Default)]
pub(crate) struct PartialGain {
    gain: i64,
    /// How many more trigrams are selected.
    added: isize,
}

/// How many trigrams of a row to look at before going over those that matter. That there are fewer
/// but longer loops is faster, because it's hard to predict when each of them ends.
const BLOCK: usize = 64;

/// The parts of a row for `len` keys to look at one by one.
#[inline]
fn blocks(len: usize) -> impl Iterator<Item = Range<usize>> {
    let len = len.next_multiple_of(CHUNK);
    (0..len.div_ceil(BLOCK)).map(move |i| i * BLOCK..((i + 1) * BLOCK).min(len))
}

/// Which of these up to [`BLOCK`] trigrams change while being frequent enough to be near the cutoff or
/// selected, before or after that.
#[inline]
fn changes_that_matter<const NEGATE: bool>(
    counts: &[i32],
    changes: &[i32],
    lowest_count: i32,
) -> impl Iterator<Item = usize> + use<NEGATE> {
    let mut matters = 0u64;
    let chunks = counts.as_chunks::<CHUNK>().0.iter();
    let chunks = chunks.zip(changes.as_chunks::<CHUNK>().0);
    for (chunk, (counts, changes)) in chunks.enumerate() {
        let mut in_chunk = 0u32;
        for (i, (count, change)) in counts.iter().zip(changes).enumerate() {
            let new_count = match NEGATE {
                true => count.wrapping_sub(*change),
                false => count.wrapping_add(*change),
            };
            let is_frequent = (*count >= lowest_count) | (new_count >= lowest_count);
            in_chunk |= ((is_frequent & (*change != 0)) as u32) << i;
        }
        matters |= (in_chunk as u64) << (chunk * CHUNK);
    }

    std::iter::from_fn(move || {
        let next = matters.trailing_zeros() as usize;
        matters &= matters.wrapping_sub(1);
        (next < BLOCK).then_some(next)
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
    /// At least the highest count of each row of `counts`.
    highest_in_row: Box<[i32]>,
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
    /// Trigrams that can have changed without that row being in there. Can have the same one
    /// multiple times.
    changed: Vec<u32>,
    /// What is in `changes` for those, without duplicates.
    single_changes: Vec<(u32, i32)>,
    /// How often trigrams are used that started or stopped being selected, or changed while they are.
    /// Nothing if that's not known. See [`Self::take_selection_changes`].
    selection_changes: Option<Vec<([u8; 3], i64)>>,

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
            highest_in_row: vec![0; 1 << (2 * bits)].into(),
            total: 0,
            near: Vec::new(),
            lowest: 0,
            highest: 0,
            before: 0,
            cutoff: 0,
            changes: vec![0; size].into(),
            changed_rows: Vec::new(),
            is_changed_row: vec![false; 1 << (2 * bits)].into(),
            changed: Vec::new(),
            single_changes: Vec::new(),
            selection_changes: Some(Vec::new()),
            selected: Vec::new(),
            not_selected: Vec::new(),
        };
        for (keys, count) in trigrams {
            let i = counts.index(keys);
            counts.counts[i] = count as i32;
            counts.total += (count != 0) as usize;
            let highest = &mut counts.highest_in_row[i >> bits];
            *highest = (*highest).max(count as i32);
        }
        counts.sort_near_cutoff(RADIUS);
        counts
    }

    #[inline]
    fn index(&self, [a, b, c]: [u8; 3]) -> usize {
        ((a as usize) << self.bits | b as usize) << self.bits | c as usize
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
    pub fn change(&mut self, keys: [u8; 3], count: i32) {
        let i = self.index(keys);
        let change = &mut self.changes[i];
        if *change == 0 && !self.is_changed_row[i >> self.bits] {
            self.changed.push(i as u32);
        }
        // Only the final change is sure to fit
        *change = change.wrapping_add(count);
    }

    /// Puts what changed outside of `changed_rows` in `single_changes`.
    fn collect_single_changes(&mut self) {
        self.single_changes.clear();
        for &i in &self.changed {
            let change = self.changes[i as usize];
            // The second time it's the marker from below
            if change != 0 && change != i32::MIN && !self.is_changed_row[i as usize >> self.bits] {
                self.single_changes.push((i, change));
                self.changes[i as usize] = i32::MIN;
            }
        }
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
    ///
    /// Trigrams have to be in `changes` when [`Self::can_matter`] is true for them. If that turns out to
    /// be too few this returns nothing, and it's true for more of them the next time.
    pub fn gain(&mut self, worth: &Worth) -> Option<i64> {
        self.collect_single_changes();
        // How many more trigrams are selected without changing the cutoff
        let (gain, added) = self.gain_with_same_cutoff(worth);
        let correction = self.cutoff_gain(added, worth);
        self.forget_changes();
        if correction.is_none() {
            self.sort_near_cutoff(2 * self.near.len());
        }
        Some(gain + correction?)
    }

    /// The gain when everything above the current cutoff is selected, and how many more trigrams
    /// that is.
    fn gain_with_same_cutoff(&mut self, worth: &Worth) -> (i64, isize) {
        let mut gain = 0;
        let mut added = 0;
        self.selected.clear();
        self.not_selected.clear();
        let lowest_count = (self.lowest >> 32) as i32;

        let mut change = |i: usize, old_count: i32, new_count: i32, worth: i64| {
            let old = entry(i, old_count);
            let new = entry(i, new_count);
            let was_selected = old >= self.cutoff;
            let is_selected = new >= self.cutoff;

            let old_count = if was_selected { old_count as i64 } else { 0 };
            let new_count = if is_selected { new_count as i64 } else { 0 };
            gain += worth * (new_count - old_count);
            added += is_selected as isize - was_selected as isize;

            // The others are too far from the cutoff to be needed there
            if (self.lowest..=self.highest).contains(&new) {
                match is_selected {
                    true => self.selected.push(new),
                    false => self.not_selected.push(new),
                }
            }
        };

        for &row in &self.changed_rows {
            let row = row as usize;
            let [first, second, _] = keys_of(row, self.bits);
            let worth = worth.row(first, second);

            for block in blocks(self.len) {
                let start = block.start;
                let counts = &self.counts[row..][block.clone()];
                let changes = &self.changes[row..][block];
                for i in changes_that_matter::<false>(counts, changes, lowest_count) {
                    let third = start + i;
                    let new_count = counts[i] + changes[i];
                    change(row + third, counts[i], new_count, worth.of(third));
                }
            }
        }
        for &(i, added) in &self.single_changes {
            let i = i as usize;
            let count = self.counts[i];
            if count.max(count + added) >= lowest_count {
                let [first, second, third] = keys_of(i, self.bits);
                let worth = worth.row(first, second).of(third as usize);
                change(i, count, count + added, worth);
            }
        }

        (gain, added)
    }

    /// Whether a trigram with these first two keys can be near the cutoff or selected, before or
    /// after occurring at most this much more often.
    #[inline]
    pub fn can_matter(&self, first: u8, second: u8, added: i32) -> bool {
        let row = (first as usize) << self.bits | second as usize;
        let highest = self.highest_in_row[row].saturating_add(added);
        highest >= (self.lowest >> 32) as i32
    }

    /// Starts adding up a gain from parts that each have different trigrams. This is faster than
    /// [`Self::gain`] when it's known where those are.
    pub fn start_gain(&mut self) -> PartialGain {
        self.selected.clear();
        self.not_selected.clear();
        PartialGain::default()
    }

    /// Adds the gain of changing trigrams with these first two keys, by the third key. With `NEGATE`,
    /// everything that is added is removed instead and the other way around.
    #[inline]
    pub fn add_row_gain<const NEGATE: bool>(
        &mut self,
        partial: &mut PartialGain,
        [first, second]: [u8; 2],
        changes: &[i32],
        worth: &Worth,
    ) {
        let row = self.index([first, second, 0]);
        let worth = worth.row(first, second);
        let lowest_count = (self.lowest >> 32) as i32;

        for (block, changes) in blocks(self.len).zip(changes.chunks(BLOCK)) {
            let start = block.start;
            let counts = &self.counts[row..][block];
            for i in changes_that_matter::<NEGATE>(counts, changes, lowest_count) {
                let third = start + i;
                let change = if NEGATE { -changes[i] } else { changes[i] };
                self.add_gain(partial, row + third, change, worth.of(third));
            }
        }
    }

    /// Adds the gain of changing a single trigram.
    #[inline]
    pub fn add_single_gain(
        &mut self,
        partial: &mut PartialGain,
        keys: [u8; 3],
        change: i32,
        worth: &Worth,
    ) {
        let i = self.index(keys);
        let count = self.counts[i];
        if change != 0 && count.max(count + change) >= (self.lowest >> 32) as i32 {
            let [first, second, third] = keys;
            let worth = worth.row(first, second).of(third as usize);
            self.add_gain(partial, i, change, worth);
        }
    }

    #[inline]
    fn add_gain(&mut self, partial: &mut PartialGain, i: usize, change: i32, worth: i64) {
        let old_count = self.counts[i];
        let new_count = old_count + change;
        let old = entry(i, old_count);
        let new = entry(i, new_count);
        let was_selected = old >= self.cutoff;
        let is_selected = new >= self.cutoff;

        let old_count = if was_selected { old_count as i64 } else { 0 };
        let new_count = if is_selected { new_count as i64 } else { 0 };
        partial.gain += worth * (new_count - old_count);
        partial.added += is_selected as isize - was_selected as isize;

        let near = self.lowest..=self.highest;
        if near.contains(&old) {
            // Only for `cutoff_gain` to know that it's not what it was
            self.changes[i] = change;
            self.changed.push(i as u32);
        }
        if near.contains(&new) {
            match is_selected {
                true => self.selected.push(new),
                false => self.not_selected.push(new),
            }
        }
    }

    /// The whole gain. Nothing if more trigrams have to be in order to know it, which
    /// [`Self::gain`] takes care of.
    pub fn finish_gain(&mut self, partial: PartialGain, worth: &Worth) -> Option<i64> {
        let correction = self.cutoff_gain(partial.added, worth);
        self.forget_changes();
        Some(partial.gain + correction?)
    }

    fn forget_changes(&mut self) {
        let len = self.len.next_multiple_of(CHUNK);
        for start in self.changed_rows.drain(..) {
            self.changes[start as usize..][..len].fill(0);
            self.is_changed_row[start as usize >> self.bits] = false;
        }
        for i in self.changed.drain(..) {
            self.changes[i as usize] = 0;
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
        self.collect_single_changes();
        let mut any_removed = false;
        let mut changed = Vec::new();
        self.selected.clear();

        let is_near = |entry: Entry| (self.lowest..=self.highest).contains(&entry);
        let mut change = |i: usize, old_count: i32, new_count: i32| {
            let old = entry(i, old_count);
            let new = entry(i, new_count);
            self.before += (new > self.highest) as usize;
            self.before -= (old > self.highest) as usize;
            any_removed |= is_near(old);
            changed.push((old, new));
            if is_near(new) {
                self.selected.push(new);
            }
        };

        let lowest_count = (self.lowest >> 32) as i32;
        for &row in &self.changed_rows {
            let row = row as usize;
            for block in blocks(self.len) {
                let start = row + block.start;
                let counts = &mut self.counts[row..][block.clone()];
                let changes = &self.changes[row..][block];
                for i in changes_that_matter::<false>(counts, changes, lowest_count) {
                    change(start + i, counts[i], counts[i] + changes[i]);
                }

                let (mut old_total, mut new_total) = (0, 0);
                for (count, change) in counts.iter_mut().zip(changes) {
                    old_total += (*count != 0) as u32;
                    *count += change;
                    new_total += (*count != 0) as u32;
                }
                self.total += new_total as usize;
                self.total -= old_total as usize;
            }
            let counts = &self.counts[row..row + self.len];
            let highest = counts.iter().fold(0, |highest, count| highest.max(*count));
            self.highest_in_row[row >> self.bits] = highest;
        }
        for &(i, added) in &self.single_changes {
            let count = &mut self.counts[i as usize];
            let new_count = *count + added;
            if new_count.max(*count) >= lowest_count {
                change(i as usize, *count, new_count);
            }
            self.total += (new_count != 0) as usize;
            self.total -= (*count != 0) as usize;
            *count = new_count;
            let highest = &mut self.highest_in_row[i as usize >> self.bits];
            *highest = (*highest).max(new_count);
        }

        if any_removed {
            let changes = &self.changes;
            self.near.retain(|entry| changes[index_of(*entry)] == 0);
        }
        self.insert_selected();

        let old_cutoff = self.cutoff;
        let old_lowest = self.lowest;
        self.update_cutoff();
        self.update_selection(&changed, old_cutoff, old_lowest);
        self.forget_changes();
    }

    /// Adds what is different to `selection_changes` after the cutoff has moved, for trigrams that
    /// have `changed` while being at least `old_lowest`.
    fn update_selection(
        &mut self,
        changed: &[(Entry, Entry)],
        old_cutoff: Entry,
        old_lowest: Entry,
    ) {
        let cutoff = self.cutoff;
        let [lowest_cutoff, highest_cutoff] = [cutoff.min(old_cutoff), cutoff.max(old_cutoff)];
        let is_known = lowest_cutoff == highest_cutoff
            || (lowest_cutoff >= self.lowest.max(old_lowest) && highest_cutoff <= self.highest);
        let Some(changes) = self.selection_changes.as_mut().filter(|_| is_known) else {
            self.selection_changes = None;
            return;
        };

        let count_if_selected = |entry| match entry >= cutoff {
            true => count_of(entry),
            false => 0,
        };
        let keys = |entry| keys_of(index_of(entry), self.bits);
        changes.extend(
            changed
                .iter()
                .filter(|(old, new)| *old >= old_cutoff || *new >= cutoff)
                .map(|&(_, new)| (keys(new), count_if_selected(new))),
        );

        // Others that the cutoff moved past
        let start = self.near.partition_point(|entry| *entry >= highest_cutoff);
        let passed = self.near[start..].iter().copied();
        changes.extend(
            passed
                .take_while(|entry| *entry >= lowest_cutoff)
                .filter(|entry| self.changes[index_of(*entry)] == 0)
                .map(|entry| (keys(entry), count_if_selected(entry))),
        );
    }

    /// How often trigrams of these keys are used now, for every one where the amount of times that
    /// it counts has changed since the last time. Those that aren't selected count 0 times.
    pub fn take_selection_changes(&mut self, keys: &[u8]) -> Vec<([u8; 3], i64)> {
        self.selection_changes
            .replace(Vec::new())
            .unwrap_or_else(|| {
                let pairs = keys.iter().flat_map(|a| keys.iter().map(|b| [*a, *b]));
                let trigrams = pairs.flat_map(|[a, b]| keys.iter().map(move |c| [a, b, *c]));
                let with_count = trigrams.map(|trigram| {
                    let i = self.index(trigram);
                    let is_selected = entry(i, self.counts[i]) >= self.cutoff;
                    (
                        trigram,
                        if is_selected {
                            self.counts[i] as i64
                        } else {
                            0
                        },
                    )
                });
                with_count.collect()
            })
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

    #[cfg(test)]
    pub fn get(&self, keys: [u8; 3]) -> i64 {
        self.counts[self.index(keys)] as i64
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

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
            let mut selection = HashMap::new();
            counts.selection_changes = None;

            for round in 0..100 {
                if round % 4 == 3 {
                    // Without what was put in order for earlier changes
                    let trigrams = expected.iter().enumerate();
                    let trigrams = trigrams.map(|(i, count)| (keys(i), *count));
                    counts = TrigramCounts::new(LEN, trigrams, precision);
                    counts.selection_changes = None;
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
                let calculated = loop {
                    for &(keys, change) in &changes {
                        counts.change(keys, change);
                    }
                    if let Some(gain) = counts.gain(&all_worths) {
                        break gain;
                    }
                };
                assert_eq!(calculated, gain);
                assert_eq!(counts.gain(&all_worths), Some(0));

                if round % 3 == 0 {
                    for &(keys, change) in &changes {
                        counts.change(keys, change);
                    }
                    counts.apply();
                    expected = changed;

                    for (keys, count) in counts.take_selection_changes(&all_keys) {
                        selection.insert(keys, count);
                    }
                    let selected = selection.iter().map(|(keys, count)| worth(*keys) * count);
                    assert_eq!(selected.sum::<i64>(), score(&expected, precision));
                }
            }
        }
    }
}
