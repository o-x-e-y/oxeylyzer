//! Dead keys: keys that output nothing themselves, but change what the next key types.
//!
//! The corpus has the characters as they are, like `è`, and the layout says which keys type them. A
//! character that isn't typed with a magic key or its own key takes up to three presses. The counts of
//! the corpus are rewritten into counts of those presses, so everything after that treats a dead key as
//! just another character.
//!
//! With shift, the dead key is pressed first: `È` is `&acc`, shift, `e`. In the corpus the shift comes
//! before the character. To keep that at one press for each shift, the shift is replaced by the first
//! key of the sequence, and the character by the rest of it with shift before the last key.

use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use libdof::{Dof, Keyboard, dead::Dead, prelude::Key};

use crate::{
    OxeylyzerError, Result, SHIFT_CHAR, SPACE_CHAR,
    analyzer_data::Counts,
    char_mapping::CharMapping,
    magic::{ContextCounts, KeyTable},
};

/// Characters that stand for the dead keys of a layout, in order.
pub const DEAD_CHARS: [char; 8] = ['▲', '△', '▼', '▽', '■', '□', '▶', '▷'];

/// The most keys that a character can be typed with. Longer sequences are never used.
const MAX_PRESSES: usize = 3;

/// The dead keys of a layout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeadKeys {
    /// The names of the dead keys on the layout in the `.dof` file, without the `&`, in the order of
    /// [`DEAD_CHARS`].
    pub labels: Vec<String>,
    /// The keys to press for each character that doesn't have a key of its own. The first one is
    /// always a dead key.
    pub sequences: BTreeMap<char, Vec<char>>,
    rules: Dead,
}

impl DeadKeys {
    /// Whether the layout has no dead keys.
    pub fn is_empty(&self) -> bool {
        self.labels.is_empty()
    }

    pub(crate) fn from_dof(dof: &Dof) -> Result<Self> {
        let main = dof.main_layer();
        let labels = main
            .keys()
            .filter_map(Key::magic_label)
            .filter(|label| dof.dead().key(label).is_some())
            .collect::<BTreeSet<_>>();
        if labels.len() > DEAD_CHARS.len() {
            return Err(OxeylyzerError::TooManyDeadKeys(labels.len()));
        }

        let dead_char = |label| {
            let i = labels.iter().position(|other| *other == label)?;
            Some(DEAD_CHARS[i])
        };
        // Sequences that need shift are for the uppercase version of another output
        let key_char = |key: &Key| match key.char_output() {
            Some(c) => main.keys().contains(key).then_some(c),
            None => Some(SPACE_CHAR),
        };
        let outputs = dof
            .dead()
            .keys()
            .values()
            .flat_map(|key| key.rules().values())
            .filter(|output| !main.keys().contains(output))
            .filter_map(Key::char_output)
            .collect::<BTreeSet<_>>();

        let mut sequences = BTreeMap::new();
        for output in outputs {
            let shortest = dof
                .dead_sequences(output)
                .into_iter()
                .filter_map(|(label, keys)| {
                    let keys = keys.iter().map(key_char);
                    std::iter::once(dead_char(label))
                        .chain(keys)
                        .collect::<Option<Vec<_>>>()
                })
                .filter(|keys| keys.len() <= MAX_PRESSES)
                .min_set_by_key(Vec::len);

            match shortest.as_slice() {
                [] => {}
                [keys] => {
                    sequences.insert(output, keys.clone());
                }
                [a, b, ..] => {
                    let show = |keys: &[char]| {
                        let name = |c: &char| match DEAD_CHARS.iter().position(|d| d == c) {
                            Some(i) => format!("&{}", labels.iter().nth(i).expect("has a label")),
                            None => c.to_string(),
                        };
                        keys.iter().map(name).join(" ")
                    };
                    return Err(OxeylyzerError::AmbiguousDeadKey {
                        output,
                        sequences: [show(a), show(b)],
                    });
                }
            }
        }

        Ok(Self {
            labels: labels.into_iter().map(str::to_string).collect(),
            sequences,
            rules: dof.dead().clone(),
        })
    }

    pub(crate) fn to_dof(&self) -> Dead {
        self.rules.clone()
    }

    /// The characters that stand for the dead keys on the layout.
    pub fn chars(&self) -> &'static [char] {
        &DEAD_CHARS[..self.labels.len()]
    }

    /// Adds the keys that aren't in the corpus to the mapping.
    pub(crate) fn add_to(&self, mapping: &mut CharMapping) -> Result<()> {
        for &c in self.chars() {
            if mapping.get_u(c) != 0 {
                return Err(OxeylyzerError::ReservedCharacter(c));
            }
            mapping.push(c);
        }
        for &c in self.sequences.values().flatten() {
            mapping.push(c);
        }

        Ok(())
    }
}

/// The keys that are pressed for one character of the corpus.
#[derive(Debug, Clone, Copy, Default)]
struct Presses {
    keys: [u8; MAX_PRESSES],
    len: usize,
}

impl Presses {
    fn new(keys: &[u8]) -> Self {
        let mut presses = Self {
            len: keys.len(),
            ..Self::default()
        };
        presses.keys[..keys.len()].copy_from_slice(keys);
        presses
    }

    fn keys(&self) -> &[u8] {
        &self.keys[..self.len]
    }

    /// How many presses it takes more than one.
    fn extra(&self) -> usize {
        self.len - 1
    }
}

/// The keys that type each character, given the one before it. A shift also depends on the character
/// after it.
struct PressTable {
    len: usize,
    shift: u8,
    presses: Box<[Presses]>,
    /// For each character, the index of the dead key that replaces a shift before it.
    replaces_shift: Box<[Option<usize>]>,
    dead: Box<[u8]>,
}

impl PressTable {
    /// `len` is the amount of characters in the corpus, which come first in the mapping.
    fn new(len: usize, mapping: &CharMapping, table: &KeyTable, dead: &DeadKeys) -> Self {
        let shift = mapping.get_u(SHIFT_CHAR);
        let mut presses = (0..len * len)
            .map(|i| Presses::new(&[table.get((i / len) as u8, (i % len) as u8)]))
            .collect::<Box<[_]>>();
        let mut replaces_shift = vec![None; len].into_boxed_slice();

        for (&output, keys) in &dead.sequences {
            let c = mapping.get_u(output) as usize;
            if c == 0 || c >= len {
                continue;
            }

            let keys = keys.iter().map(|&k| mapping.get_u(k)).collect::<Vec<_>>();
            let mut shifted = keys[1..].to_vec();
            shifted.insert(shifted.len() - 1, shift);

            for previous in (0..len).filter(|p| table.get(*p as u8, c as u8) == c as u8) {
                let is_shifted = previous == shift as usize;
                if is_shifted {
                    replaces_shift[c] = dead
                        .chars()
                        .iter()
                        .position(|k| mapping.get_u(*k) == keys[0]);
                }
                presses[previous * len + c] =
                    Presses::new(if is_shifted { &shifted } else { &keys });
            }
        }

        Self {
            len,
            shift,
            presses,
            replaces_shift,
            dead: dead.chars().iter().map(|&c| mapping.get_u(c)).collect(),
        }
    }

    fn get(&self, previous: u8, c: u8) -> Presses {
        self.presses[previous as usize * self.len + c as usize]
    }

    /// The key that is pressed instead of a shift before this character, if that's not shift itself.
    fn instead_of_shift(&self, next: u8) -> Option<Presses> {
        let i = self.replaces_shift[next as usize]?;
        Some(Presses::new(&[self.dead[i]]))
    }
}

/// How often each n-gram is typed. These aren't integers because some are estimated.
struct Counter {
    len: usize,
    chars: Vec<f64>,
    /// By the distance between the keys, minus one.
    pairs: [Vec<f64>; 4],
    trigrams: Vec<f64>,
}

impl Counter {
    fn trigram(&mut self, [a, b, c]: [u8; 3], count: f64) {
        if a != 0 && b != 0 && c != 0 {
            let i = (a as usize * self.len + b as usize) * self.len + c as usize;
            self.trigrams[i] += count;
        }
    }

    fn pair(&mut self, distance: usize, a: u8, b: u8, count: f64) {
        if a != 0 && b != 0 && distance <= self.pairs.len() {
            self.pairs[distance - 1][a as usize * self.len + b as usize] += count;
        }
    }

    /// Counts everything within one character.
    fn one(&mut self, presses: Presses, count: f64) {
        for (i, &a) in presses.keys().iter().enumerate() {
            self.chars[a as usize] += count;
            for (j, &b) in presses.keys().iter().enumerate().skip(i + 1) {
                self.pair(j - i, a, b, count);
            }
        }
        if let &[a, b, c] = presses.keys() {
            self.trigram([a, b, c], count);
        }
    }

    /// Counts all pairs of a key of the first and a key of the second, with `between` other presses
    /// between them.
    fn pairs(&mut self, first: Presses, between: usize, second: Presses, count: f64) {
        for (i, &a) in first.keys().iter().rev().enumerate() {
            for (j, &b) in second.keys().iter().enumerate() {
                self.pair(i + between + j + 1, a, b, count);
            }
        }
    }

    /// Counts everything that needs both of two characters in a row.
    fn two(&mut self, first: Presses, second: Presses, count: f64) {
        self.pairs(first, 0, second, count);

        let (first, second) = (first.keys(), second.keys());
        if let [.., a, b] = *first {
            self.trigram([a, b, second[0]], count);
        }
        if let [b, c, ..] = *second {
            self.trigram([first[first.len() - 1], b, c], count);
        }
    }

    /// Counts everything that needs all of three characters in a row.
    fn three(&mut self, first: Presses, middle: Presses, last: Presses, count: f64) {
        self.pairs(first, middle.len, last, count);

        if let &[b] = middle.keys() {
            let a = first.keys()[first.len - 1];
            self.trigram([a, b, last.keys()[0]], count);
        }
    }

    fn into_counts(self) -> Counts {
        let round = |counts: Vec<f64>| counts.into_iter().map(|c| c.round() as i64).collect();
        let [bigrams, skipgrams, skipgrams2, skipgrams3] = self.pairs.map(round);

        Counts {
            chars: round(self.chars),
            bigrams,
            skipgrams,
            skipgrams2,
            skipgrams3,
            trigrams: round(self.trigrams),
        }
    }
}

/// How often each dead key replaces a shift, by the characters before the shift.
struct ShiftCounts {
    counts: Vec<[f64; DEAD_CHARS.len()]>,
    totals: Vec<f64>,
}

impl ShiftCounts {
    fn new(len: usize) -> Self {
        Self {
            counts: vec![[0.0; DEAD_CHARS.len()]; len],
            totals: vec![0.0; len],
        }
    }

    /// The possible keys for a shift after `previous`, and how likely they are.
    fn options(&self, table: &PressTable, previous: usize) -> Vec<(Presses, f64)> {
        let total = self.totals[previous].max(1.0);
        let dead = table.dead.iter().zip(self.counts[previous]);
        let mut options = dead
            .map(|(&key, count)| (Presses::new(&[key]), (count / total).clamp(0.0, 1.0)))
            .filter(|(_, share)| *share > 0.0)
            .collect::<Vec<_>>();

        let rest = 1.0 - options.iter().map(|(_, share)| share).sum::<f64>();
        options.push((Presses::new(&[table.shift]), rest));
        options
    }
}

impl ContextCounts {
    /// [`Self::key_presses`] for layouts with dead keys. `mapping` has all keys of the layout.
    ///
    /// Everything up to skipgrams of distance 2 is exact, except that the data doesn't say what comes
    /// before both an `a` and an `È` in `aÈ`. The longer skipgrams depend on how many presses the
    /// characters in between take, which is estimated from the shorter n-grams that overlap.
    pub fn key_presses_with_dead_keys(
        &self,
        mapping: &CharMapping,
        keys: &KeyTable,
        dead: &DeadKeys,
    ) -> Counts {
        let base = self.mapping.len();
        let table = PressTable::new(base, mapping, keys, dead);
        let shift = table.shift;
        let [distance2, distance3, distance4] = &self.contexts;

        let len = keys.len();
        let mut counter = Counter {
            len,
            chars: vec![0.0; len],
            pairs: [(); 4].map(|_| vec![0.0; len * len]),
            trigrams: vec![0.0; len.pow(3)],
        };

        let characters = 0..base as u8;
        for (previous, c) in characters.clone().cartesian_product(1..base as u8) {
            counter.one(table.get(previous, c), self.pair((previous, c)) as f64);
        }

        let mut after_one = ShiftCounts::new(base);
        for &([p, a, b], count) in &self.context_bigrams {
            let count = count as f64;
            counter.two(table.get(p, a), table.get(a, b), count);

            if a == shift
                && let Some(i) = table.replaces_shift[b as usize]
            {
                after_one.counts[p as usize][i] += count;

                let (key, usual) = (Presses::new(&[table.dead[i]]), table.get(p, a));
                counter.one(key, count);
                counter.one(usual, -count);
                counter.two(key, table.get(a, b), count);
                counter.two(usual, table.get(a, b), -count);
            }
        }
        for p in characters.clone() {
            after_one.totals[p as usize] = self.pair((p, shift)) as f64;
        }

        // The same by the two characters before the shift, of which the last one can be unknown
        let mut after_two = ShiftCounts::new(base * base);
        for &([p, a, b, c], count) in distance2 {
            if c == shift {
                after_two.totals[a as usize * base + b as usize] += count as f64;
            }
            if b == shift
                && let Some(i) = table.replaces_shift[c as usize]
            {
                after_two.counts[p as usize * base + a as usize][i] += count as f64;
                after_two.counts[p as usize * base][i] -= count as f64;
            }
        }
        for &([_, a, b, c], count) in distance3 {
            if b == shift
                && let Some(i) = table.replaces_shift[c as usize]
            {
                after_two.counts[a as usize * base][i] += count as f64;
            }
        }

        for &([p, a, b, c], count) in distance2 {
            let count = count as f64;
            let middle = table.get(a, b);
            let mut first = table.get(p, a);

            if a == shift
                && let Some(key) = table.instead_of_shift(b)
            {
                first = key;
            }
            if b == shift
                && let Some(key) = table.instead_of_shift(c)
            {
                counter.two(first, key, count);
                counter.two(first, middle, -count);
                counter.three(first, key, table.get(b, c), count);
            } else if c == shift {
                for (key, share) in after_two.options(&table, a as usize * base + b as usize) {
                    counter.three(first, middle, key, count * share);
                }
            } else {
                counter.three(first, middle, table.get(b, c), count);
            }
        }

        let last = |q: u8, c: u8| match c == shift {
            true => after_one.options(&table, q as usize),
            false => vec![(table.get(q, c), 1.0)],
        };
        let index = |a: u8, q: u8, c: u8| (a as usize * base + q as usize) * base + c as usize;
        let between = Between::new(self, &table);

        for &([p, a, q, c], count) in distance3 {
            let shares = between.shares(index(a, q, c));
            for (key, share) in last(q, c) {
                for (extra, extra_share) in shares.into_iter().enumerate() {
                    let count = count as f64 * share * extra_share;
                    counter.pairs(table.get(p, a), 2 + extra, key, count);
                }
            }
        }
        for &([a, b, q, c], count) in distance2 {
            if a == shift
                && let Some(key) = table.instead_of_shift(b)
            {
                let extra = table.get(a, b).extra() + table.get(b, q).extra();
                for (last_key, share) in last(q, c) {
                    counter.pairs(key, 2 + extra, last_key, count as f64 * share);
                }
            }
        }

        // The first of the three characters in between, with how often no character takes extra presses
        let mut totals = vec![0.0; base.pow(3)];
        let mut single = vec![0.0; base.pow(3)];
        let mut known = vec![0.0; base.pow(3)];
        for &([_, a, q, c], count) in distance4 {
            totals[index(a, q, c)] += count as f64;
        }
        for &([a, b, q, c], count) in distance3 {
            known[index(a, q, c)] += count as f64;
            if table.get(a, b).extra() == 0 {
                single[index(a, q, c)] += count as f64 * between.shares(index(b, q, c))[0];
            }
        }
        for &([p, a, q, c], count) in distance4 {
            let i = index(a, q, c);
            let unknown = (totals[i] - known[i]).max(0.0) * between.shares(index(0, q, c))[0];
            let count = count as f64 * ((single[i] + unknown) / totals[i]).min(1.0);
            for (key, share) in last(q, c) {
                counter.pairs(table.get(p, a), 3, key, count * share);
            }
        }

        counter.into_counts()
    }
}

/// How many presses the characters between `a` and `c` take in `a ? q c`, by `a`, `q` and `c`.
struct Between {
    totals: Box<[f64]>,
    /// How often they take no extra press, and how often one.
    counts: [Box<[f64]>; 2],
}

impl Between {
    fn new(counts: &ContextCounts, table: &PressTable) -> Self {
        let base = table.len;
        let index = |a: u8, q: u8, c: u8| (a as usize * base + q as usize) * base + c as usize;
        let [distance2, distance3, _] = &counts.contexts;
        let mut totals = vec![0.0; base.pow(3)].into_boxed_slice();

        // `a` is unknown when it isn't one of the others
        for q in 0..base as u8 {
            for c in 1..base as u8 {
                totals[index(0, q, c)] = counts.pair((q, c)) as f64;
            }
        }
        for &([_, a, q, c], count) in distance3 {
            totals[index(a, q, c)] += count as f64;
            totals[index(0, q, c)] -= count as f64;
        }

        let mut unknown = totals.clone();
        let mut by_extra = [(); 2].map(|_| vec![0.0; base.pow(3)].into_boxed_slice());
        for &([a, b, q, c], count) in distance2 {
            unknown[index(a, q, c)] -= count as f64;

            // The shift is another key then, so that's counted separately
            if a == table.shift && table.instead_of_shift(b).is_some() {
                continue;
            }
            let extra = table.get(a, b).extra() + table.get(b, q).extra();
            if let Some(counts) = by_extra.get_mut(extra) {
                counts[index(a, q, c)] += count as f64;
            }
        }
        for (i, count) in unknown.into_iter().enumerate() {
            let q = (i / base % base) as u8;
            if let Some(counts) = by_extra.get_mut(table.get(0, q).extra()) {
                counts[i] += count.max(0.0);
            }
        }

        Self {
            totals,
            counts: by_extra,
        }
    }

    fn shares(&self, index: usize) -> [f64; 2] {
        let total = self.totals[index].max(1.0);
        self.counts
            .each_ref()
            .map(|counts| (counts[index] / total).clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::{
        REPLACEMENT_CHAR,
        adaptive::AdaptiveSwaps,
        generate::{Oxeylyzer, engine::Engine, ils::IteratedLocalSearch},
        layout::Layout,
        magic::{
            MagicKey,
            tests::{magic_key, monkeyracer, press_keys},
        },
        weights::Config,
    };

    fn layout(rows: [&str; 3], dead: &str) -> Result<Layout> {
        let rows = rows.map(|row| format!("{row:?}")).join(",");
        let json = format!(
            r#"{{
                "name": "test", "board": "ortho", "fingering": "traditional",
                "layers": {{ "main": [{rows}] }}, "dead": {dead}
            }}"#
        );
        serde_json::from_str::<Dof>(&json).unwrap().try_into()
    }

    /// Has common letters on dead keys, so that a mistake can't go unnoticed.
    fn common_letters() -> Layout {
        layout(
            [
                "x w &acc r y  u i o p '",
                "a s d f g  h j k l ;",
                "z = c v b  n m , . &two",
            ],
            r#"{
                "acc": { "a": "e", "n": "&nested", " ": "/" },
                "nested": { "o": "t", "n": "-" },
                "two": { "h": "é", "s": "&other" },
                "other": { "s": "q" }
            }"#,
        )
        .unwrap()
    }

    /// Types the text one character at a time.
    fn press(
        text: &[char],
        magic: &[MagicKey],
        swaps: &AdaptiveSwaps,
        dead: &DeadKeys,
    ) -> Vec<char> {
        let single = press_keys(text, magic, swaps);
        let sequence = |i: usize| {
            let has_own_key = single.get(i)? != text.get(i)?;
            dead.sequences.get(&text[i]).filter(|_| !has_own_key)
        };

        let mut pressed = Vec::new();
        let mut i = 0;
        while i < text.len() {
            let shifted = sequence(i + 1).filter(|_| text[i] == SHIFT_CHAR);
            if let Some(keys) = shifted {
                let (last, before) = keys.split_last().unwrap();
                pressed.extend(before);
                pressed.extend([SHIFT_CHAR, *last]);
                i += 2;
            } else {
                match sequence(i) {
                    Some(keys) => pressed.extend(keys),
                    None => pressed.push(single[i]),
                }
                i += 1;
            }
        }
        pressed
    }

    /// How much each table differs from counting the pressed keys, as a fraction of its total.
    fn errors(
        text: &[char],
        magic: Vec<MagicKey>,
        adaptive: AdaptiveSwaps,
        layout: &Layout,
    ) -> [f64; 6] {
        let base = Oxeylyzer::new(text.iter().collect(), Config::with_defaults());
        let pressed = press(text, &magic, &adaptive, &layout.dead);
        let layout = Layout {
            magic: magic.into(),
            adaptive: adaptive.into(),
            ..layout.clone()
        };
        let data = base.for_layout(&layout).unwrap().data;
        let len = data.len();

        let tables = [
            (data.chars(), vec![0]),
            (data.bigrams(), vec![0, 1]),
            (data.skipgrams(), vec![0, 2]),
            (data.trigrams(), vec![0, 1, 2]),
            (data.skipgrams2(), vec![0, 3]),
            (data.skipgrams3(), vec![0, 4]),
        ];
        tables.map(|(table, offsets)| {
            let mut counts = HashMap::<usize, i64>::new();
            for i in 0..pressed.len() {
                let keys = offsets.iter().map(|o| pressed.get(i + o).copied());
                if let Some(keys) = keys.collect::<Option<Vec<_>>>()
                    && !keys.contains(&REPLACEMENT_CHAR)
                {
                    let us = keys.iter().map(|&c| data.mapping.get_u(c) as usize);
                    *counts.entry(us.fold(0, |i, u| i * len + u)).or_default() += 1;
                }
            }

            let total = counts.values().sum::<i64>().max(1);
            let difference = (0..table.len())
                .map(|i| (table[i] - counts.get(&i).copied().unwrap_or(0)).abs())
                .sum::<i64>();
            difference as f64 / total as f64
        })
    }

    #[test]
    fn matches_pressed_keys() {
        let text = monkeyracer();
        let errors = errors(&text, vec![], AdaptiveSwaps::new(), &common_letters());
        assert_eq!(errors[..4], [0.0; 4]);
        // The longer skipgrams are estimates, here with a fifth of all letters on dead keys
        assert!(errors[4] < 0.002 && errors[5] < 0.02, "{errors:?}");
    }

    #[test]
    fn matches_pressed_keys_with_rules() {
        let layout = common_letters();
        let text = monkeyracer();
        let magic = || vec![magic_key("a", "he th ee is"), magic_key("b", "nt re")];
        let swaps = AdaptiveSwaps::from([('a', vec![vec!['n', 'r']]), ('t', vec![vec!['o', 'i']])]);

        for (magic, swaps) in [
            (magic(), AdaptiveSwaps::new()),
            (vec![], swaps.clone()),
            (magic(), swaps),
        ] {
            let errors = errors(&text, magic, swaps, &layout);
            assert_eq!(errors[..2], [0.0; 2]);
            // Which key typed the character before `aÈ` isn't in the data
            assert!(errors[2] < 0.001 && errors[3] < 0.001, "{errors:?}");
        }
    }

    #[test]
    fn short_texts_match_pressed_keys() {
        for text in [
            "", "e", "E", "ee", "Ee", "EE", "eee", "t", "T", "Tt", "tt", "TT", "a e", "a E", " E",
            "E ", "aE", "aT", "Te", "eT", "tE", "é", "É", "éa", "É-", "/", "the Tea", "x T-e",
        ] {
            let text = cleaned_with_accents(text);
            let errors = errors(&text, vec![], AdaptiveSwaps::new(), &common_letters());
            assert_eq!(errors[..4], [0.0; 4], "{text:?} {errors:?}");
        }
    }

    #[test]
    fn longer_skipgrams_are_exact_when_there_is_only_one_option() {
        for text in [
            "Eab", "Tabc", "aEbc", "abEcd", "abcdE", "eab", "abte", "Eabcd ab",
        ] {
            let text = cleaned_with_accents(text);
            let errors = errors(&text, vec![], AdaptiveSwaps::new(), &common_letters());
            assert_eq!(errors, [0.0; 6], "{text:?}");
        }
    }

    #[test]
    fn dead_keys_survive_saving_and_swapping() {
        let layout = common_letters();
        assert_eq!(layout.keys[2], '▲');
        assert_eq!(layout.keys[29], '△');
        assert_eq!(layout.dead.labels, ["acc", "two"]);
        assert_eq!(layout.dead.sequences[&'e'], ['▲', 'a']);
        assert_eq!(layout.dead.sequences[&'t'], ['▲', 'n', 'o']);
        assert_eq!(layout.dead.sequences[&'/'], ['▲', SPACE_CHAR]);
        assert!(layout.magic.is_empty());

        let json = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<Layout>(&json).unwrap(), layout);

        // Also with an analyzer that wasn't made for this layout
        let base = Oxeylyzer::new(monkeyracer().iter().collect(), Config::with_defaults());
        let mut fast = base.fast_layout(&layout, &[]);
        fast.swap(2, 3).unwrap();
        let swapped = Layout::from(fast);
        assert_eq!(swapped.dead, layout.dead);
        assert_eq!(swapped.keys[2..4], ['r', '▲']);
    }

    #[test]
    fn its_own_key_and_magic_go_before_dead_keys() {
        let rows = [
            "a é &acc d e  f g h i j",
            "k l m n o  p q r s t",
            "u v w x y  z , . ' &mgc",
        ];
        let layout = layout(rows, r#"{ "acc": { "e": "é", "a": "à" } }"#).unwrap();
        assert_eq!(layout.dead.sequences.keys().collect::<Vec<_>>(), [&'à']);
        assert_eq!(layout.magic.len(), 1);
        assert_eq!(layout.keys[29], '★');

        let magic = vec![magic_key("mgc", "là")];
        let text = "là à".chars().collect::<Vec<_>>();
        let pressed = press(&text, &magic, &AdaptiveSwaps::new(), &layout.dead);
        assert_eq!(pressed, ['l', '★', ' ', '▲', 'a']);
        let errors = errors(&text, magic, AdaptiveSwaps::new(), &layout);
        assert_eq!(errors, [0.0; 6]);
    }

    #[test]
    fn unsupported_dead_keys_give_a_clear_error() {
        let bottom = "z x c v b  n m , . /";
        let rows = |home| ["q w e r t  y u i o p", home, bottom];

        let err = layout(
            rows("a s d f g  h j k &one &two"),
            r#"{ "one": { "e": "é" }, "two": { "a": "é" } }"#,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "'é' can be typed with both '&one e' and '&two a', so it's unclear which one should be used."
        );

        let reserved = layout(
            rows("a s d f g  h j k ▲ &one"),
            r#"{ "one": { "e": "é" } }"#,
        );
        assert!(matches!(
            reserved,
            Err(OxeylyzerError::ReservedCharacter('▲'))
        ));

        let labels = (0..9).map(|i| format!("&d{i}")).collect::<Vec<_>>();
        let rules = labels
            .iter()
            .map(|l| format!(r#""{}": {{}}"#, &l[1..]))
            .join(",");
        let home = labels.join(" ") + " a";
        let too_many = layout(rows(&home), &format!("{{ {rules} }}"));
        assert!(matches!(too_many, Err(OxeylyzerError::TooManyDeadKeys(9))));

        let base = Oxeylyzer::new("a▲".chars().collect(), Config::with_defaults());
        assert!(matches!(
            base.for_layout(&common_letters()),
            Err(OxeylyzerError::ReservedCharacter('▲'))
        ));

        let base = Oxeylyzer::new(monkeyracer().iter().collect(), Config::with_defaults());
        let both_hands = layout(
            rows("a s d f g  h j a k &one"),
            r#"{ "one": { "e": "é" } }"#,
        );
        assert!(matches!(
            base.for_layout(&both_hands.unwrap()),
            Err(OxeylyzerError::UnsupportedWithDeadKeys(_))
        ));
    }

    #[test]
    fn longer_sequences_and_words_are_not_used() {
        let rows = [
            "q w e r t  y u i o p",
            "a s d f g  h j k l &one",
            "z x c v b  n m , . /",
        ];
        let dead = r#"{
            "one": { "n": "&two", "w": "word" },
            "two": { "n": "&three", "e": "é" },
            "three": { "e": "è", "a": "é" }
        }"#;

        let layout = layout(rows, dead).unwrap();
        assert_eq!(layout.dead.sequences, [('é', vec!['▲', 'n', 'e'])].into());
    }

    #[test]
    fn an_extra_press_costs_the_best_trigram() {
        let text = monkeyracer();
        let base = Oxeylyzer::new(text.iter().collect(), Config::with_defaults());
        let layout = common_letters();
        let analyzer = base.for_layout(&layout).unwrap();
        let fast = analyzer.fast_layout(&layout, &[]);

        let pressed = press(&text, &[], &AdaptiveSwaps::new(), &layout.dead);
        let extra = (pressed.len() - text.len()) as i64;
        assert!(extra > 0);
        assert_eq!(
            analyzer.extra_presses_score,
            -extra * analyzer.weights.inrolls
        );

        let mut without_cost = analyzer.clone();
        without_cost.extra_presses_score = 0;
        assert_eq!(
            analyzer.score_with_precision(&fast, 1000),
            without_cost.score_with_precision(&fast, 1000) + analyzer.extra_presses_score
        );
        assert_eq!(
            analyzer.score(&fast),
            without_cost.score(&fast) + analyzer.extra_presses_score
        );
    }

    #[test]
    fn generated_layouts_keep_the_rules() {
        let base = Oxeylyzer::new(monkeyracer().iter().collect(), Config::with_defaults());
        let layout = common_letters();
        let analyzer = base.for_layout(&layout).unwrap();
        let basis = analyzer.fast_layout(&layout, &[]);

        let ils = IteratedLocalSearch::tuned(&analyzer);
        let generated = ils.generate_seeded(&basis, &[2], 1);
        assert_eq!(generated.keys[2], basis.keys[2]);

        let score = analyzer.initialize_cache(&generated).total_score();
        assert!(score > analyzer.initialize_cache(&basis).total_score());
        assert_eq!(
            score,
            analyzer.score_with_precision(&generated, analyzer.trigram_precision)
        );

        let generated = Layout::from(generated);
        assert_eq!(generated.dead, layout.dead);
        let fresh = base.for_layout(&generated).unwrap();
        let again = fresh.fast_layout(&generated, &[]);
        assert_eq!(fresh.initialize_cache(&again).total_score(), score);
    }

    #[test]
    fn shows_what_is_typed_with_dead_keys_or_not_at_all() {
        let text = cleaned_with_accents("eEé a- ü-eq");
        let base = Oxeylyzer::new(text.iter().collect(), Config::with_defaults());
        let layout = Layout {
            magic: vec![magic_key("mgc", "ee")].into(),
            ..common_letters()
        };
        let analyzer = base.for_layout(&layout).unwrap();
        let total = analyzer.data.char_total as f64;

        // The second `e` comes after shift, so none of them is typed with magic
        assert_eq!(analyzer.typed_with_dead_key('e').unwrap(), 3.0 / total);
        assert_eq!(analyzer.typed_with_dead_key('-').unwrap(), 2.0 / total);
        assert_eq!(analyzer.dead_usage(1), 2.0 / total);
        assert_eq!(analyzer.untypable(&analyzer.fast_layout(&layout, &[])), []);

        let mut keys = layout.keys.to_vec();
        keys[10] = REPLACEMENT_CHAR;
        let without_a = Layout {
            keys: keys.into(),
            dead: Default::default(),
            ..layout
        };
        let analyzer = base.with_magic(&without_a.magic).unwrap();
        let untypable = analyzer.untypable(&analyzer.fast_layout(&without_a, &[]));
        let shown = untypable.iter().map(|(c, _)| c).collect::<String>();
        assert_eq!(shown, "e-aqé");
    }

    fn cleaned_with_accents(text: &str) -> Vec<char> {
        use crate::corpus_cleaner::{CleanCorpus, CorpusCleaner};

        let cleaner = CorpusCleaner::builder()
            .with_chars(('a'..='z').chain("é/-".chars()))
            .build();
        text.chars().clean_corpus(&cleaner).flatten().collect()
    }
}
