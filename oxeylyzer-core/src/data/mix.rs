//! Mixing languages, and scaling down data with too many characters.

use std::hash::Hash;

use super::{Data, HashMap, IntermediateData};
use crate::{
    OxeylyzerError, REPLACEMENT_CHAR, Result,
    context_ngrams::{ContextMaps, ContextNgrams},
};

/// The rule search stores counts as `i32`, and no count is higher than the amount of characters.
pub(crate) const MAX_CHARS: i64 = 2_000_000_000;
const MIXED_CHARS: f64 = 1e9;
/// The highest share a language in a mix can have.
pub const MAX_SHARE: f64 = 1e6;

impl Data {
    /// Mixes languages, where each number is that language's share of the typed characters. Shares
    /// are relative to each other, so they don't have to add up to anything.
    ///
    /// If any of the languages has no [`ContextNgrams`], the result doesn't either.
    ///
    /// # Examples:
    /// ```
    /// use oxeylyzer_core::data::Data;
    ///
    /// let mix = Data::mix(&[(Data::from("aaaa"), 3.0), (Data::from("bb"), 1.0)]).unwrap();
    /// assert!((mix.get_char('a').unwrap() - 75.0).abs() < 1e-6);
    /// ```
    pub fn mix(languages: &[(Data, f64)]) -> Result<Self> {
        for (data, share) in languages {
            if !(*share > 0.0 && *share <= MAX_SHARE) {
                return Err(OxeylyzerError::InvalidShare(data.name.clone(), *share));
            }
            if data.char_total == 0 {
                return Err(OxeylyzerError::EmptyData(data.name.clone()));
            }
        }

        let shares = languages.iter().map(|(_, share)| share).sum::<f64>();
        let scaled = languages
            .iter()
            .map(|(data, share)| (data, share / shares * MIXED_CHARS / data.char_total as f64))
            .collect::<Vec<_>>();
        let names = languages
            .iter()
            .map(|(data, share)| format!("{}:{share}", data.name))
            .collect::<Vec<_>>();

        Ok(Self {
            name: names.join(" "),
            ..combine(&scaled)
        })
    }

    /// Scales everything down if there are more than [`MAX_CHARS`] characters.
    pub(crate) fn capped(self) -> Self {
        if self.char_total <= MAX_CHARS {
            return self;
        }

        Self {
            name: self.name.clone(),
            ..combine(&[(&self, MAX_CHARS as f64 / self.char_total as f64)])
        }
    }
}

/// Adds up all counts, after multiplying those of each language by its factor.
fn combine(languages: &[(&Data, f64)]) -> Data {
    let contexts = languages
        .iter()
        .map(|(data, factor)| Some((*data, data.context_ngrams.as_ref()?, *factor)))
        .collect::<Option<Vec<_>>>();

    match contexts {
        Some(languages) => combine_parts(&languages),
        None => combine_tables(languages),
    }
}

/// Only scales and rounds counts that don't overlap, and adds those up to get all others. Rounding
/// every table separately could make a bigram less frequent than the trigrams it's in.
fn combine_parts(languages: &[(&Data, &ContextNgrams, f64)]) -> Data {
    // The ones without a known character before them
    let mut first_chars = Vec::new();
    let mut first_bigrams = Vec::new();
    let mut contexts = [const { Vec::new() }; 3];

    for &(data, ngrams, factor) in languages {
        let mut chars = to_counts(&data.chars, data.char_total);
        let mut bigrams = to_counts(&data.bigrams, data.bigram_total);

        for (&[_, c], count) in &bigrams {
            *chars.entry(c).or_insert(0) -= count;
        }

        for (distance, context) in (2..).zip(&mut contexts) {
            for &(indices, count) in ngrams.counts(distance) {
                let ngram = indices.map(|i| ngrams.chars()[i as usize]);
                context.push((ngram, count as f64 * factor));

                let [_, _, b, c] = ngram;
                if distance == 2 && b != REPLACEMENT_CHAR {
                    *bigrams.entry([b, c]).or_insert(0) -= count;
                }
            }
        }

        first_chars.extend(chars.into_iter().map(|(c, n)| (c, n as f64 * factor)));
        first_bigrams.extend(bigrams.into_iter().map(|(b, n)| (b, n as f64 * factor)));
    }

    let mut result = IntermediateData::default();
    let mut typed = Rounder::default();

    for (c, count) in add_up(first_chars) {
        add(&mut result.chars, c, typed.round(count));
    }
    for ([b, c], count) in add_up(first_bigrams) {
        let count = typed.round(count);
        add(&mut result.chars, c, count);
        add(&mut result.bigrams, [b, c], count);
    }

    let [distance2, distance3, distance4] = contexts;
    let mut maps = ContextMaps::default();
    let mut after_unknown = Rounder::default();

    for (ngram, count) in add_up(distance2) {
        let [_, a, b, c] = ngram;
        let count = if b == REPLACEMENT_CHAR {
            after_unknown.round(count)
        } else {
            let count = typed.round(count);
            add(&mut result.chars, c, count);
            add(&mut result.bigrams, [b, c], count);
            add(&mut result.trigrams, [a, b, c], count);
            count
        };
        add(&mut result.skipgrams, [a, c], count);
        add(&mut maps[0], ngram, count);
    }

    let longer = [
        (distance3, &mut result.skipgrams2),
        (distance4, &mut result.skipgrams3),
    ];
    for ((context, skipgrams), map) in longer.into_iter().zip(&mut maps[1..]) {
        let mut rounder = Rounder::default();
        for (ngram, count) in add_up(context) {
            let count = rounder.round(count);
            add(skipgrams, [ngram[1], ngram[3]], count);
            add(map, ngram, count);
        }
    }

    // A rare character can be rounded away while it's still part of an n-gram
    for c in languages.iter().flat_map(|(data, ..)| data.chars.keys()) {
        result.chars.entry(*c).or_insert(1);
    }

    result.contexts = maps;
    result.into()
}

/// For data that only has percentages, where the tables don't have to match exactly.
fn combine_tables(languages: &[(&Data, f64)]) -> Data {
    let (chars, char_total) = combine_table(languages, |d| (&d.chars, d.char_total));
    let (bigrams, bigram_total) = combine_table(languages, |d| (&d.bigrams, d.bigram_total));
    let (skipgrams, skipgram_total) =
        combine_table(languages, |d| (&d.skipgrams, d.skipgram_total));
    let (skipgrams2, skipgram2_total) =
        combine_table(languages, |d| (&d.skipgrams2, d.skipgram2_total));
    let (skipgrams3, skipgram3_total) =
        combine_table(languages, |d| (&d.skipgrams3, d.skipgram3_total));
    let (trigrams, trigram_total) = combine_table(languages, |d| (&d.trigrams, d.trigram_total));

    Data {
        name: String::new(),

        chars,
        bigrams,
        skipgrams,
        skipgrams2,
        skipgrams3,
        trigrams,

        char_total,
        bigram_total,
        skipgram_total,
        skipgram2_total,
        skipgram3_total,
        trigram_total,

        context_ngrams: None,
        missing_context: languages
            .iter()
            .filter(|(data, _)| data.context_ngrams.is_none())
            .map(|(data, _)| data.name.clone())
            .collect(),
    }
}

fn combine_table<K: Copy + Eq + Hash>(
    languages: &[(&Data, f64)],
    table: impl Fn(&Data) -> (&HashMap<K, f64>, i64),
) -> (HashMap<K, f64>, i64) {
    let mut combined = HashMap::default();
    for (data, factor) in languages {
        let (percentages, total) = table(data);
        for (&ngram, percentage) in percentages {
            *combined.entry(ngram).or_insert(0.0) += percentage / 100.0 * total as f64 * factor;
        }
    }

    let total = combined.values().sum::<f64>();
    for count in combined.values_mut() {
        *count *= 100.0 / total;
    }

    (combined, total.round() as i64)
}

fn to_counts<K: Copy + Eq + Hash>(percentages: &HashMap<K, f64>, total: i64) -> HashMap<K, i64> {
    percentages
        .iter()
        .map(|(&ngram, f)| (ngram, (f / 100.0 * total as f64).round() as i64))
        .collect()
}

/// Sorts n-grams, and adds up the counts of those that are in there more than once.
fn add_up<K: Copy + Ord>(mut counts: Vec<(K, f64)>) -> Vec<(K, f64)> {
    counts.sort_unstable_by_key(|(ngram, _)| *ngram);
    counts.dedup_by(|(ngram, count), (previous, total)| {
        let is_same = ngram == previous;
        if is_same {
            *total += *count;
        }
        is_same
    });
    counts
}

fn add<K: Eq + Hash>(counts: &mut HashMap<K, i64>, ngram: K, count: i64) {
    if count != 0 {
        *counts.entry(ngram).or_insert(0) += count;
    }
}

/// Rounds the running total instead of each count, so that a lot of rare n-grams together still
/// count for as much as they should.
#[derive(Default)]
struct Rounder {
    exact: f64,
    rounded: i64,
}

impl Rounder {
    fn round(&mut self, count: f64) -> i64 {
        self.exact += count;
        let rounded = self.exact.round() as i64 - self.rounded;
        self.rounded += rounded;
        rounded
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rayon::prelude::*;

    use super::*;
    use crate::{
        char_mapping::CharMapping,
        corpus_cleaner::{CleanCorpus, CorpusCleaner},
        generate::{Oxeylyzer, magic_search::MagicSearch, test_util},
        magic::ContextCounts,
        weights::Config,
    };

    fn repo_file(path: &str) -> PathBuf {
        PathBuf::from(concat!(std::env!("CARGO_MANIFEST_DIR"), "/..")).join(path)
    }

    fn config() -> Config {
        Config::with_loaded_weights(repo_file("config.toml")).unwrap()
    }

    /// The text of monkeyracer, and a part of it with other letters that's 50 times as small.
    fn texts() -> [Vec<char>; 2] {
        let cleaner = CorpusCleaner::builder()
            .with_chars('a'..='z')
            .qwerty_punctuation_mappings(true)
            .build();
        let text = std::fs::read_to_string(repo_file("static/text/monkeyracer/mr.txt")).unwrap();
        let large = text
            .chars()
            .clean_corpus(&cleaner)
            .flatten()
            .collect::<Vec<_>>();
        let small = large[1000..large.len() / 50]
            .iter()
            .map(|c| match c {
                'e' => 'é',
                't' => 'e',
                c => *c,
            })
            .collect();

        [large, small]
    }

    fn languages() -> [Data; 2] {
        let mut names = ["large", "small"].into_iter();
        texts().map(|text| Data {
            name: names.next().unwrap().to_string(),
            ..text.into_iter().collect()
        })
    }

    fn without_context(data: Data) -> Data {
        Data {
            context_ngrams: None,
            ..data
        }
    }

    /// Every table and total, with counts instead of percentages.
    fn counts(data: &Data) -> impl PartialEq + std::fmt::Debug + use<> {
        let pairs = [
            (&data.bigrams, data.bigram_total),
            (&data.skipgrams, data.skipgram_total),
            (&data.skipgrams2, data.skipgram2_total),
            (&data.skipgrams3, data.skipgram3_total),
        ];
        (
            (to_counts(&data.chars, data.char_total), data.char_total),
            pairs.map(|(table, total)| (to_counts(table, total), total)),
            (
                to_counts(&data.trigrams, data.trigram_total),
                data.trigram_total,
            ),
            data.context_ngrams.clone(),
        )
    }

    /// The largest difference between two tables of percentages.
    fn difference<K: Eq + Hash>(a: &HashMap<K, f64>, b: &HashMap<K, f64>) -> f64 {
        let differences = a.iter().map(|(k, f)| (f - b.get(k).unwrap_or(&0.0)).abs());
        let missing = b.iter().filter(|(k, _)| !a.contains_key(k));
        differences
            .chain(missing.map(|(_, f)| *f))
            .fold(0.0, f64::max)
    }

    fn assert_same_percentages(a: &Data, b: &Data, tolerance: f64) {
        assert!(difference(&a.chars, &b.chars) < tolerance);
        assert!(difference(&a.bigrams, &b.bigrams) < tolerance);
        assert!(difference(&a.skipgrams, &b.skipgrams) < tolerance);
        assert!(difference(&a.skipgrams2, &b.skipgrams2) < tolerance);
        assert!(difference(&a.skipgrams3, &b.skipgrams3) < tolerance);
        assert!(difference(&a.trigrams, &b.trigrams) < tolerance);
    }

    /// The same percentages, but as if the corpus was `factor` times as large.
    fn repeated(data: &Data, factor: i64) -> Data {
        let mut data = data.clone();
        for total in [
            &mut data.char_total,
            &mut data.bigram_total,
            &mut data.skipgram_total,
            &mut data.skipgram2_total,
            &mut data.skipgram3_total,
            &mut data.trigram_total,
        ] {
            *total *= factor;
        }
        if let Some(ngrams) = data.context_ngrams.take() {
            let mut distances = 2..;
            let maps = ContextMaps::default().map(|_| {
                let entries = ngrams.counts(distances.next().unwrap()).iter();
                entries
                    .map(|&(cs, n)| (cs.map(|c| ngrams.chars()[c as usize]), n * factor))
                    .collect()
            });
            data.context_ngrams = Some(ContextNgrams::new(maps));
        }
        data
    }

    #[test]
    fn unscaled_mix_is_the_same_as_counting_both_texts() {
        let [large, small] = languages();
        let together = texts().to_vec().into_par_iter().collect::<Data>();

        let mix = combine(&[(&large, 1.0), (&small, 1.0)]);

        assert_eq!(counts(&mix), counts(&together));
    }

    #[test]
    fn mixing_a_language_with_itself_changes_nothing() {
        let [large, _] = languages();

        let mix = Data::mix(&[(large.clone(), 10.0), (large.clone(), 45.0)]).unwrap();

        assert_eq!(mix.char_total, 1_000_000_000);
        assert_same_percentages(&mix, &large, 1e-5);
    }

    #[test]
    fn shares_are_of_typed_characters() {
        let [large, small] = languages();
        let expected = |c| {
            let [large, small] = [&large, &small].map(|d| d.get_char(c).copied().unwrap_or(0.0));
            (large * 10.0 + small * 45.0) / 55.0
        };

        for mix in [
            [large.clone(), small.clone()],
            [large.clone(), without_context(small.clone())],
        ] {
            let [large, small] = mix;
            let mix = Data::mix(&[(large, 10.0), (small, 45.0)]).unwrap();
            assert_eq!(mix.name, "large:10 small:45");
            for (&c, f) in &mix.chars {
                assert!((f - expected(c)).abs() < 1e-5, "{c}: {f}");
            }
            assert!(mix.chars.contains_key(&'é'));
        }
    }

    #[test]
    fn tables_agree_with_and_without_context() {
        let [large, small] = languages();
        let parts = [(large, 1.0), (small, 1.0)];

        let mix = Data::mix(&parts).unwrap();
        let tables = Data::mix(&parts.map(|(data, n)| (without_context(data), n))).unwrap();

        assert_same_percentages(&mix, &tables, 1e-5);
        assert_eq!(tables.missing_context, ["large", "small"]);
    }

    #[test]
    fn rare_ngrams_keep_their_total_share() {
        let mut rounder = Rounder::default();
        let rounded = (0..1000).map(|_| rounder.round(0.3)).collect::<Vec<_>>();

        assert_eq!(rounded.iter().sum::<i64>(), 300);
        assert!(rounded.iter().all(|count| [0, 1].contains(count)));
    }

    #[test]
    fn saving_a_mix_keeps_its_counts() {
        let mut mix = Data::mix(&languages().map(|data| (data, 1.0))).unwrap();
        mix.name = "mix".to_string();
        let dir = std::env::temp_dir().join(format!("oxeylyzer-mix-{}", std::process::id()));

        mix.save(&dir).unwrap();
        let loaded = Data::load(dir.join("mix.json")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();

        assert_eq!(counts(&loaded), counts(&mix));
        assert_eq!(counts(&loaded.clone().capped()), counts(&loaded));
    }

    #[test]
    fn scaled_counts_fit_together() {
        let [large, small] = languages();
        for data in [
            Data::mix(&[(large.clone(), 1.0), (small, 1.0)]).unwrap(),
            combine(&[(&large, 0.37)]),
        ] {
            let mut mapping = CharMapping::new();
            data.chars.keys().for_each(|c| mapping.push(*c));
            let counts = ContextCounts::new(&data, &mapping.into()).unwrap();

            let len = counts.mapping.len() as u8;
            assert!((0..len).all(|c| counts.pair((0, c)) >= 0));
            assert!(counts.context_bigrams.iter().all(|(_, count)| *count >= 0));
        }
    }

    #[test]
    fn large_corpora_are_scaled_down() {
        let [data, _] = languages();
        let large = repeated(&data, 2000);
        assert!(large.char_total > i32::MAX as i64);

        for large in [large.clone(), without_context(large)] {
            let capped = large.clone().capped();
            assert_eq!(capped.char_total, MAX_CHARS);
            assert_eq!(capped.name, "large");
            assert_same_percentages(&capped, &data, 1e-5);

            let analyzer = Oxeylyzer::new(large, config());
            assert_eq!(analyzer.data.char_total, MAX_CHARS);
        }

        let analyzer = Oxeylyzer::new(repeated(&data, 2000), config());
        assert!(MagicSearch::new(&analyzer, &test_util::opal(), Some(5), Some(2)).is_ok());
    }

    #[test]
    fn every_character_stays_in_a_mix() {
        let [large, _] = languages();
        let mut rare = Data::from("ab".repeat(100_000) + "éaébéa");
        rare.name = "rare".to_string();

        let mix = Data::mix(&[(rare, 1.0), (large, 1e6)]).unwrap();

        assert!(mix.chars.contains_key(&'é'));
        assert!(mix.char_total <= MAX_CHARS);
    }

    #[test]
    fn a_mix_needs_shares_and_text() {
        let [large, small] = languages();

        for share in [0.0, -1.0, 1e308, f64::NAN, f64::INFINITY] {
            let mix = Data::mix(&[(large.clone(), 1.0), (small.clone(), share)]);
            assert!(matches!(mix, Err(OxeylyzerError::InvalidShare(name, _)) if name == "small"));
        }
        let mix = Data::mix(&[(large, 1.0), (Data::new(), 1.0)]);
        assert!(matches!(mix, Err(OxeylyzerError::EmptyData(_))));
    }

    #[test]
    fn magic_error_names_the_language_without_context() {
        let [large, small] = languages();
        let mix = Data::mix(&[(large, 1.0), (without_context(small), 1.0)]).unwrap();
        let analyzer = Oxeylyzer::new(mix, config());

        let Err(err) = analyzer.with_magic(&test_util::opal().magic) else {
            panic!("a mix can't have context n-grams that one of its languages doesn't have")
        };
        let err = err.to_string();
        assert!(
            err.contains("load small") && !err.contains("large"),
            "{err}"
        );
    }
}
