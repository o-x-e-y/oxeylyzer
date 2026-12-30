//! Magic keys: keys whose output depends on the previous output character.
//!
//! A rule always applies when it can: if a magic key has the rule `a -> b`, every `b` after an `a`
//! is typed with that magic key. The key that types a character therefore only depends on the
//! character and the one before it, so n-gram counts can be rewritten into counts of key presses
//! once per rule set. Everything after that treats a magic key as just another character.

use std::collections::BTreeMap;
use std::sync::Arc;

use libdof::magic::{Magic, MagicKey as DofMagicKey};

use crate::{
    OxeylyzerError, REPEAT_KEY, REPLACEMENT_CHAR, Result, SHIFT_CHAR, SPACE_CHAR,
    adaptive::{AdaptiveSwaps, swapped_keys},
    analyzer_data::Counts,
    char_mapping::CharMapping,
    chiral::{ChiralKeys, right_key},
    data::Data,
};

/// Characters that stand for the magic keys of a layout, in order.
pub const MAGIC_CHARS: [char; 8] = ['★', '☆', '✦', '✧', '◆', '◇', '●', '○'];

/// A magic key and its rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MagicKey {
    /// The name of the key in the `.dof` file, without the `&`.
    pub label: String,
    /// What the key types after a certain character.
    pub rules: BTreeMap<char, char>,
}

impl MagicKey {
    /// The amount of rules that do something other than repeating the last character.
    pub fn non_repeat_rules(&self) -> usize {
        self.rules.iter().filter(|(from, to)| from != to).count()
    }
}

/// Collects the magic keys with these labels, in the order of [`MAGIC_CHARS`].
pub(crate) fn from_dof<'a>(
    labels: impl Iterator<Item = &'a str>,
    magic: &Magic,
) -> Result<Arc<[MagicKey]>> {
    let mut keys = Vec::<MagicKey>::new();

    for label in labels.collect::<std::collections::BTreeSet<_>>() {
        let mut key = MagicKey {
            label: label.to_string(),
            rules: BTreeMap::new(),
        };

        for (from, to) in magic.key(label).into_iter().flat_map(DofMagicKey::rules) {
            let (Some(from), Some(to)) = (single_char(from), single_char(to)) else {
                return Err(OxeylyzerError::UnsupportedMagicRule {
                    label: label.to_string(),
                    from: from.clone(),
                    to: to.clone(),
                });
            };

            if let Some(other) = keys.iter().find(|k| k.rules.get(&from) == Some(&to)) {
                return Err(OxeylyzerError::AmbiguousMagicRule {
                    labels: [other.label.clone(), label.to_string()],
                    from,
                    to,
                });
            }

            key.rules.insert(from, to);
        }

        keys.push(key);
    }

    if keys.len() > MAGIC_CHARS.len() {
        return Err(OxeylyzerError::TooManyMagicKeys(keys.len()));
    }

    Ok(keys.into())
}

pub(crate) fn to_dof(keys: &[MagicKey]) -> Magic {
    let to_string = |c| match c {
        SPACE_CHAR => " ".to_string(),
        c => c.to_string(),
    };

    let keys = keys
        .iter()
        .map(|key| {
            let mut dof_key = DofMagicKey::new(&key.label);
            for (&from, &to) in &key.rules {
                dof_key.add_rule(&to_string(from), &to_string(to));
            }
            dof_key
        })
        .collect::<Vec<_>>();

    Magic::new(&keys)
}

pub(crate) fn single_char(s: &str) -> Option<char> {
    let mut chars = s.chars();

    match (chars.next()?, chars.next()) {
        (' ', None) => Some(SPACE_CHAR),
        (c, None) => Some(c),
        _ => None,
    }
}

/// The key that types each character, given the character before it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KeyTable {
    len: usize,
    keys: Box<[u8]>,
}

impl KeyTable {
    /// When both a magic rule and a swap could type a character, the magic rule is used.
    pub fn new(
        mapping: &CharMapping,
        magic: &[MagicKey],
        adaptive: &AdaptiveSwaps,
        chiral: &ChiralKeys,
    ) -> Self {
        let Self { len, mut keys } = Self::unchanged(mapping.len());

        for (i, [letter, _]) in chiral.keys.iter().enumerate() {
            for previous in 0..len {
                keys[previous * len + *letter as usize] = chiral.key(i, previous as u8);
            }
        }

        for (&after, swaps) in adaptive {
            let after = mapping.get_u(after);
            for (key, output) in swaps.iter().flat_map(|swap| swapped_keys(swap)) {
                if after != 0 {
                    keys[after as usize * len + mapping.get_u(output) as usize] =
                        mapping.get_u(key);
                }
            }
        }

        for (key, magic_char) in magic.iter().zip(MAGIC_CHARS) {
            for (&from, &to) in &key.rules {
                let (from, to) = (mapping.get_u(from), mapping.get_u(to));

                // Characters that aren't in the corpus can't trigger a rule
                if from != 0 && to != 0 {
                    keys[from as usize * len + to as usize] = mapping.get_u(magic_char);
                }
            }
        }

        Self { len, keys }
    }

    /// Every character is typed with its own key.
    pub fn unchanged(len: usize) -> Self {
        let keys = (0..len).flat_map(|_| 0..len as u8).collect();

        Self { len, keys }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// The keys by the previous character and then the character they type.
    pub fn keys(&self) -> &[u8] {
        &self.keys
    }

    #[inline]
    pub fn get(&self, previous: u8, c: u8) -> u8 {
        self.keys[previous as usize * self.len + c as usize]
    }

    pub fn set(&mut self, (previous, c): (u8, u8), key: u8) {
        self.keys[previous as usize * self.len + c as usize] = key;
    }
}

type NgramCounts<const N: usize> = Box<[([u8; N], i64)]>;

/// Exact counts of the corpus, with everything needed to turn them into counts of key presses.
#[derive(Debug, Clone)]
pub(crate) struct ContextCounts {
    /// The characters in the corpus, without any magic keys.
    pub mapping: Arc<CharMapping>,
    chars: Box<[i64]>,
    /// The first character is 0 if there is none.
    bigrams: Box<[i64]>,
    /// Bigrams with the character before them, or 0 when there is none.
    pub context_bigrams: NgramCounts<3>,
    /// See [`ContextNgrams`](crate::context_ngrams::ContextNgrams).
    pub contexts: [NgramCounts<4>; 3],
}

impl ContextCounts {
    /// Returns `None` if the data was made before magic keys were supported.
    pub fn new(data: &Data, mapping: &Arc<CharMapping>) -> Option<Self> {
        let ngrams = data.context_ngrams.as_ref()?;
        let len = mapping.len();
        let to_count = |f: f64, total: i64| (f / 100.0 * total as f64).round() as i64;

        let mut chars = vec![0; len];
        for (&c, &f) in &data.chars {
            chars[mapping.get_u(c) as usize] = to_count(f, data.char_total);
        }

        let mut bigrams = vec![0; len * len];
        for (cs, &f) in &data.bigrams {
            let [u1, u2] = cs.map(|c| mapping.get_u(c) as usize);
            bigrams[u1 * len + u2] = to_count(f, data.bigram_total);
        }

        let to_u = ngrams
            .chars()
            .iter()
            .map(|&c| mapping.get_u(c))
            .collect::<Vec<_>>();
        let contexts = [2, 3, 4].map(|distance| {
            ngrams
                .counts(distance)
                .iter()
                .map(|&(cs, count)| (cs.map(|c| to_u[c as usize]), count))
                .collect::<Box<[_]>>()
        });

        // How often there isn't a known character before each one
        for c in 0..len {
            let known = (1..len).map(|previous| bigrams[previous * len + c]);
            bigrams[c] = chars[c] - known.sum::<i64>();
        }

        let mut context_bigrams = vec![0; len.pow(3)];
        context_bigrams[len..len * len].copy_from_slice(&bigrams[len..]);
        for &([_, a, b, c], count) in &contexts[0] {
            if b != 0 {
                let bigram = b as usize * len + c as usize;
                context_bigrams[a as usize * len * len + bigram] += count;
                context_bigrams[bigram] -= count;
            }
        }
        let context_bigrams = context_bigrams
            .into_iter()
            .enumerate()
            .filter(|(_, count)| *count != 0)
            .map(|(i, count)| {
                let cs = [i / (len * len), i / len % len, i % len].map(|u| u as u8);
                (cs, count)
            })
            .collect();

        Some(Self {
            mapping: mapping.clone(),
            chars: chars.into(),
            bigrams: bigrams.into(),
            context_bigrams,
            contexts,
        })
    }

    /// How often a character is in the corpus.
    pub fn char(&self, c: char) -> i64 {
        match self.mapping.get_u(c) {
            0 => 0,
            u => self.chars[u as usize],
        }
    }

    pub fn char_total(&self) -> i64 {
        self.chars.iter().sum()
    }

    /// How often `c` comes directly after `previous` in the corpus.
    pub fn bigram(&self, previous: char, c: char) -> i64 {
        match (self.mapping.get_u(previous), self.mapping.get_u(c)) {
            (0, _) | (_, 0) => 0,
            pair => self.pair(pair),
        }
    }

    pub fn pair(&self, (previous, c): (u8, u8)) -> i64 {
        self.bigrams[previous as usize * self.mapping.len() + c as usize]
    }

    /// Counts the n-grams of the keys that are pressed to type the corpus.
    pub fn key_presses(&self, keys: &KeyTable) -> Counts {
        let len = keys.len;
        let base_len = self.mapping.len();
        let mut counts = Counts::new(len);

        counts.chars[..base_len].copy_from_slice(&self.chars);
        for (i, &count) in self.bigrams.iter().enumerate() {
            let (previous, c) = ((i / base_len) as u8, (i % base_len) as u8);
            counts.chars[c as usize] -= count;
            counts.chars[keys.get(previous, c) as usize] += count;
        }

        let index = |k1: u8, k2: u8| k1 as usize * len + k2 as usize;

        for &([p, a, b], count) in &self.context_bigrams {
            counts.bigrams[index(keys.get(p, a), keys.get(a, b))] += count;
        }

        let [distance2, distance3, distance4] = &self.contexts;

        for &([p, a, b, c], count) in distance2 {
            let (k1, k3) = (keys.get(p, a), keys.get(b, c));
            counts.skipgrams[index(k1, k3)] += count;

            if b != 0 {
                counts.trigrams[index(k1, keys.get(a, b)) * len + k3 as usize] += count;
            }
        }
        for &([p, a, q, c], count) in distance3 {
            counts.skipgrams2[index(keys.get(p, a), keys.get(q, c))] += count;
        }
        for &([p, a, q, c], count) in distance4 {
            counts.skipgrams3[index(keys.get(p, a), keys.get(q, c))] += count;
        }

        counts
    }

    /// The characters of the corpus followed by the magic keys and the right keys of chiral letters,
    /// and then by the keys in adaptive swaps that aren't in the corpus.
    pub fn key_mapping(
        &self,
        magic: &[MagicKey],
        adaptive: &AdaptiveSwaps,
        chiral: &[char],
    ) -> Result<CharMapping> {
        let mut mapping = self.mapping.as_ref().clone();
        let magic_keys = MAGIC_CHARS[..magic.len()].iter().copied();

        for c in magic_keys.chain((0..chiral.len()).map(right_key)) {
            if mapping.get_u(c) != 0 {
                return Err(OxeylyzerError::ReservedCharacter(c));
            }
            mapping.push(c);
        }
        for &c in adaptive.values().flatten().flatten().chain(chiral) {
            mapping.push(c);
        }

        Ok(mapping)
    }
}

/// Whether a rule that is searched for can use this character. Shift and repeat are key presses, but not
/// output.
pub(crate) fn can_be_in_rule(c: char) -> bool {
    ![REPLACEMENT_CHAR, SHIFT_CHAR, REPEAT_KEY].contains(&c) && !MAGIC_CHARS.contains(&c)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::Path;

    use libdof::prelude::Key;

    use nanorand::{Rng, WyRand};

    use super::*;
    use crate::{
        analyzer_data::AnalyzerData,
        corpus_cleaner::{CleanCorpus, CorpusCleaner},
        generate::Oxeylyzer,
        layout::Layout,
        weights::Config,
    };

    pub(crate) fn repo_file(path: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
    }

    fn opal() -> Layout {
        Layout::load(repo_file("static/layouts/opal.dof")).unwrap()
    }

    pub(crate) fn magic_key(label: &str, rules: &str) -> MagicKey {
        MagicKey {
            label: label.into(),
            rules: rules
                .split_whitespace()
                .map(|rule| {
                    let mut chars = rule.chars();
                    (chars.next().unwrap(), chars.next().unwrap())
                })
                .collect(),
        }
    }

    pub(crate) fn cleaned(text: &str) -> Vec<char> {
        let cleaner = CorpusCleaner::builder()
            .with_chars('a'..='z')
            .qwerty_punctuation_mappings(true)
            .normalize_misc_punctuation(true)
            .build();

        text.chars().clean_corpus(&cleaner).flatten().collect()
    }

    pub(crate) fn monkeyracer() -> Vec<char> {
        let path = repo_file("../static/text/monkeyracer/mr.txt");
        cleaned(&std::fs::read_to_string(path).unwrap())
    }

    /// Types the text one character at a time, by trying what each key would do.
    pub(crate) fn press_keys(
        text: &[char],
        magic: &[MagicKey],
        adaptive: &AdaptiveSwaps,
    ) -> Vec<char> {
        let swaps = crate::adaptive::to_dof(adaptive);
        let swapped = adaptive.values().flatten().flatten().copied();
        let keys = text.iter().copied().chain(swapped).collect::<HashSet<_>>();
        let mut known = HashMap::new();

        let press = |previous: Option<char>, c: char| {
            let Some(previous) = previous else {
                return c;
            };
            for (m, magic_char) in magic.iter().zip(MAGIC_CHARS) {
                if m.rules.get(&previous) == Some(&c) {
                    return magic_char;
                }
            }

            let types_c = |key: &&char| {
                swaps.output(&previous.to_string(), &Key::Char(**key)) == &Key::Char(c)
            };
            let matching = keys.iter().filter(types_c).collect::<Vec<_>>();
            assert_eq!(matching.len(), 1, "{previous}{c}");
            *matching[0]
        };

        (0..text.len())
            .map(|i| {
                let pair = (i.checked_sub(1).map(|i| text[i]), text[i]);
                *known.entry(pair).or_insert_with(|| press(pair.0, pair.1))
            })
            .collect()
    }

    /// Asserts that every table of the analyzer matches n-grams counted directly on the pressed
    /// keys. This includes n-grams that should not occur.
    pub(crate) fn assert_matches_pressed_keys(
        text: &[char],
        magic: Vec<MagicKey>,
        adaptive: AdaptiveSwaps,
    ) {
        let base = Oxeylyzer::new(text.iter().collect(), Config::with_defaults());
        let pressed = press_keys(text, &magic, &adaptive);
        let data = base
            .with_rules(&magic.into(), &adaptive.into())
            .unwrap()
            .data;

        assert_matches_counts(&data, &pressed);
    }

    /// Asserts that the data has exactly the n-grams of these keys.
    pub(crate) fn assert_matches_counts(data: &AnalyzerData, pressed: &[char]) {
        let len = data.len();

        let count = |offsets: &[usize]| {
            let mut counts = HashMap::<Vec<char>, i64>::new();
            for i in 0..pressed.len() {
                let keys = offsets.iter().map(|o| pressed.get(i + o).copied());
                if let Some(keys) = keys.collect::<Option<Vec<_>>>()
                    && !keys.contains(&REPLACEMENT_CHAR)
                {
                    *counts.entry(keys).or_default() += 1;
                }
            }

            let mut table = vec![0; len.pow(offsets.len() as u32)];
            for (keys, count) in counts {
                let us = keys.iter().map(|&c| data.mapping.get_u(c) as usize);
                table[us.fold(0, |i, u| i * len + u)] = count;
            }
            table
        };

        assert!(data.chars() == count(&[0]), "chars");
        assert!(data.bigrams() == count(&[0, 1]), "bigrams");
        assert!(data.skipgrams() == count(&[0, 2]), "skipgrams");
        assert!(data.skipgrams2() == count(&[0, 3]), "skipgrams2");
        assert!(data.skipgrams3() == count(&[0, 4]), "skipgrams3");
        assert!(data.trigrams() == count(&[0, 1, 2]), "trigrams");

        let listed = data.gen_trigrams();
        assert!(listed.is_sorted_by_key(|(_, count)| std::cmp::Reverse(*count)));
        assert_eq!(
            listed.len(),
            data.trigrams().iter().filter(|c| **c > 0).count()
        );
        for (trigram, count) in listed {
            assert_eq!(data.get_trigram_u(*trigram), *count);
        }
    }

    #[test]
    fn opal_matches_pressed_keys() {
        assert_matches_pressed_keys(&monkeyracer(), opal().magic.to_vec(), AdaptiveSwaps::new());
    }

    #[test]
    fn random_rules_match_pressed_keys() {
        let text = &monkeyracer()[..200_000];
        let mut rng = WyRand::new_seed(1);
        let letters = ('a'..='z').chain(".,'-".chars()).collect::<Vec<_>>();

        for amount in [1, 5, 30, 60] {
            let mut magic = vec![MagicKey::default(); 1 + amount % 3];
            for _ in 0..amount {
                let from = letters[rng.generate_range(0..letters.len())];
                let to = letters[rng.generate_range(0..letters.len())];
                let key = rng.generate_range(0..magic.len());
                if magic.iter().all(|k| k.rules.get(&from) != Some(&to)) {
                    magic[key].rules.insert(from, to);
                }
            }
            assert_matches_pressed_keys(text, magic, AdaptiveSwaps::new());
        }
    }

    #[test]
    fn chains_and_text_edges_match_pressed_keys() {
        let rules = [
            "ee",
            "ee ab ba",
            "ab bc cd de ea",
            "ab bb",
            "⇑t te",
            "ae ee ea",
        ];

        for text in [
            "",
            "e",
            "ee",
            "eee",
            "eeeeeeee",
            "ab",
            "abababab",
            "abcdeabcde",
            "ee eee  eeee e",
            "Eee eE The tee",
            "aee aeea eae",
        ] {
            for rules in rules {
                assert_matches_pressed_keys(
                    &cleaned(text),
                    vec![magic_key("a", rules)],
                    AdaptiveSwaps::new(),
                );
            }
            let two = vec![magic_key("a", "ee ab"), magic_key("b", "ae ea bb")];
            assert_matches_pressed_keys(&cleaned(text), two, AdaptiveSwaps::new());
        }
    }

    #[test]
    fn rules_apply_to_output_not_to_pressed_keys() {
        // the second e is typed with magic, and the third one still repeats that e
        assert_eq!(
            press_keys(
                &['e', 'e', 'e'],
                &[magic_key("a", "ee")],
                &AdaptiveSwaps::new()
            ),
            ['e', '★', '★']
        );
        assert_matches_pressed_keys(
            &['e', 'e', 'e'],
            vec![magic_key("a", "ee")],
            AdaptiveSwaps::new(),
        );
    }

    #[test]
    fn no_rules_changes_nothing() {
        let text = monkeyracer();
        assert_matches_pressed_keys(&text, vec![magic_key("a", "")], AdaptiveSwaps::new());
        assert_matches_pressed_keys(&text, vec![], AdaptiveSwaps::new());
    }

    #[test]
    fn trigram_precision_applies_after_rewriting() {
        let text = monkeyracer();
        let config = Config {
            trigram_precision: 50,
            ..Config::with_defaults()
        };
        let base = Oxeylyzer::new(text.iter().collect(), config);
        let analyzer = base.with_magic(&opal().magic).unwrap();
        let layout = analyzer.fast_layout(&opal(), &[]);

        let top = analyzer.data.gen_trigrams()[..50].to_vec();
        assert!(top.iter().any(|(t, _)| t.contains(&layout.keys[2])));

        // only the 50 most frequent rewritten trigrams are part of the score
        let everything = analyzer.score_with_precision(&layout, usize::MAX);
        assert_ne!(analyzer.score_with_precision(&layout, 50), everything);
        assert_eq!(
            analyzer.initialize_cache(&layout).total_score(),
            analyzer.score_with_precision(&layout, 50)
        );
    }

    #[test]
    fn old_data_gives_a_clear_error() {
        let path = repo_file("static/language_data/english.json");
        let data = crate::data::Data::load(path).unwrap();
        let analyzer = Oxeylyzer::new(data, Config::with_defaults());

        let Err(err) = analyzer.with_magic(&opal().magic) else {
            panic!("data without context n-grams can't be used for magic")
        };
        assert!(err.to_string().contains("load shai"), "{err}");
    }

    fn dof(row: &str, magic: &str) -> Result<Layout> {
        let json = format!(
            r#"{{
                "name": "test", "board": "ortho", "fingering": "traditional",
                "layers": {{ "main": ["{row}"] }}, "magic": {magic}
            }}"#
        );
        serde_json::from_str::<libdof::Dof>(&json)
            .unwrap()
            .try_into()
    }

    #[test]
    fn unsupported_magic_gives_a_clear_error() {
        let row = "a b &m1 &m2 c  d e f g h";

        for magic in [
            r#"{"m1": {"ab": "c"}}"#,
            r#"{"m1": {"a": "bc"}}"#,
            r#"{"m1": {"a": ""}}"#,
        ] {
            let err = dof(row, magic).unwrap_err();
            assert!(matches!(err, OxeylyzerError::UnsupportedMagicRule { .. }));
            assert!(err.to_string().contains("'m1'"), "{err}");
        }

        let twice = dof(row, r#"{"m1": {"a": "b"}, "m2": {"a": "b"}}"#).unwrap_err();
        assert!(matches!(twice, OxeylyzerError::AmbiguousMagicRule { .. }));

        let reserved = dof("★ b &m1 d e  f g h i j", r#"{"m1": {"a": "b"}}"#).unwrap_err();
        assert!(matches!(reserved, OxeylyzerError::ReservedCharacter('★')));

        let too_many = dof("&1x &2x &3x &4x &5x  &6x &7x &8x &9x a", "{}").unwrap_err();
        assert!(matches!(too_many, OxeylyzerError::TooManyMagicKeys(9)));
    }

    #[test]
    fn magic_survives_saving() {
        let magic = r#"{"m1": {"a": "b", "é": "é", " ": "t"}, "m2": {"a": "c"}}"#;
        let layout = dof("a b &m2 &m1 c  d e f g &m3", magic).unwrap();

        assert_eq!(layout.keys[2..4], ['☆', '★']);
        assert_eq!(layout.keys[9], '✦');
        assert_eq!(layout.magic[0].rules[&SPACE_CHAR], 't');
        assert_eq!(layout.magic[0].non_repeat_rules(), 2);

        let json = serde_json::to_string(&layout).unwrap();
        assert!(json.contains("&m2"), "{json}");
        assert_eq!(serde_json::from_str::<Layout>(&json).unwrap(), layout);
    }

    #[test]
    fn magic_survives_a_fast_layout() {
        let base = Oxeylyzer::new(monkeyracer().iter().collect(), Config::with_defaults());
        let layout = opal();
        let analyzer = base.with_magic(&layout.magic).unwrap();
        let mut fast = analyzer.fast_layout(&layout, &[]);

        fast.swap(2, 3).unwrap();
        let swapped = Layout::from(fast);

        assert_eq!(swapped.magic, layout.magic);
        assert_eq!(swapped.keys[3], '★');
        assert_eq!(swapped.keys[2], layout.keys[3]);
    }
}
