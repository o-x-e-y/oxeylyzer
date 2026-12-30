use indexmap::IndexMap;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{serde_as, serde_conv};

// fxhash seems to be much faster than ahash for this purpose
use fxhash::FxHashMap as HashMap;

use crate::{
    context_ngrams::{ContextMaps, ContextNgrams},
    corpus_cleaner::CorpusCleanerIterator,
    *,
};

pub(crate) mod mix;

#[cfg(not(target_arch = "wasm32"))]
mod exclude_wasm {
    pub use std::{
        fs::{File, OpenOptions},
        io::Write,
        path::Path,
    };

    pub use file_chunker::FileChunker;
    pub use rayon::prelude::*;
    pub use serde_json::ser::PrettyFormatter;

    pub use crate::corpus_cleaner::{CleanCorpus, CorpusCleaner};

    pub const CHUNK_SIZE: usize = 1024 * 1024;
}

#[cfg(not(target_arch = "wasm32"))]
use exclude_wasm::*;

#[cfg(target_arch = "wasm32")]
use gloo_net::http::Request;

serde_conv!(
    BigramAsStr,
    [char; 2],
    |trigram: &[char; 2]| String::from_iter(trigram),
    |value: String| -> Result<_> {
        value
            .chars()
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|v: Vec<_>| OxeylyzerError::InvalidBigramLength(v.len()))
    }
);

serde_conv!(
    TrigramAsStr,
    [char; 3],
    |trigram: &[char; 3]| String::from_iter(trigram),
    |value: String| -> Result<_> {
        value
            .chars()
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|v: Vec<_>| OxeylyzerError::InvalidTrigramLength(v.len()))
    }
);

// type BigramAsStr = DisplayFromStr;
// type TrigramAsStr = DisplayFromStr;

/// Frequency data for a specific language or corpus.
///
/// # Examples:
/// ```
/// use oxeylyzer_core::data::Data;
///
/// let data = Data::new();
/// assert_eq!(data.char_total, 0);
/// ```
#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(into = "SaveData")]
pub struct Data {
    /// The name of the corpus or language.
    pub name: String,

    /// Frequencies of individual characters.
    pub chars: HashMap<char, f64>,
    /// Frequencies of bigrams (two consecutive characters).
    #[serde_as(as = "HashMap<BigramAsStr, _>")]
    pub bigrams: HashMap<[char; 2], f64>,
    /// Frequencies of skipgrams with 1 character between them (e.g., "a.b").
    #[serde_as(as = "HashMap<BigramAsStr, _>")]
    pub skipgrams: HashMap<[char; 2], f64>,
    /// Frequencies of skipgrams with 2 characters between them (e.g., "a..b").
    #[serde_as(as = "HashMap<BigramAsStr, _>")]
    pub skipgrams2: HashMap<[char; 2], f64>,
    /// Frequencies of skipgrams with 3 characters between them (e.g., "a...b").
    #[serde_as(as = "HashMap<BigramAsStr, _>")]
    pub skipgrams3: HashMap<[char; 2], f64>,
    /// Frequencies of trigrams (three consecutive characters).
    #[serde_as(as = "HashMap<TrigramAsStr, _>")]
    pub trigrams: HashMap<[char; 3], f64>,

    /// Total count of characters in the corpus.
    pub char_total: i64,
    /// Total count of bigrams in the corpus.
    pub bigram_total: i64,
    /// Total count of 1-distance skipgrams in the corpus.
    pub skipgram_total: i64,
    /// Total count of 2-distance skipgrams in the corpus.
    pub skipgram2_total: i64,
    /// Total count of 3-distance skipgrams in the corpus.
    pub skipgram3_total: i64,
    /// Total count of trigrams in the corpus.
    pub trigram_total: i64,

    /// N-grams including the characters before them, needed to analyze magic keys. Data files
    /// from before magic keys were supported don't have these.
    #[serde(default)]
    pub context_ngrams: Option<ContextNgrams>,
    /// The languages in a mix because of which it has no `context_ngrams`.
    #[serde(skip)]
    pub missing_context: Vec<String>,
}

impl Data {
    /// Creates a new, empty `Data` instance.
    ///
    /// # Examples:
    /// ```
    /// use oxeylyzer_core::data::Data;
    ///
    /// let data = Data::new();
    /// assert_eq!(data.char_total, 0);
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the frequency of a specific character if it exists.
    ///
    /// # Examples:
    /// ```
    /// use oxeylyzer_core::data::Data;
    ///
    /// let mut data = Data::new();
    /// data.chars.insert('e', 12.0);
    /// assert_eq!(data.get_char('e'), Some(&12.0));
    /// ```
    pub fn get_char(&self, c: char) -> Option<&f64> {
        self.chars.get(&c)
    }

    /// Returns the frequency of a specific bigram if it exists.
    ///
    /// # Examples:
    /// ```
    /// use oxeylyzer_core::data::Data;
    ///
    /// let mut data = Data::new();
    /// data.bigrams.insert(['t', 'h'], 3.5);
    /// assert_eq!(data.get_bigram(['t', 'h']), Some(&3.5));
    /// ```
    pub fn get_bigram(&self, bigram: [char; 2]) -> Option<&f64> {
        self.bigrams.get(&bigram)
    }

    /// Returns the frequency of a specific 1-distance skipgram if it exists.
    pub fn get_skipgram(&self, skipgram: [char; 2]) -> Option<&f64> {
        self.skipgrams.get(&skipgram)
    }

    /// Returns the frequency of a specific 2-distance skipgram if it exists.
    pub fn get_skipgram2(&self, skipgram2: [char; 2]) -> Option<&f64> {
        self.skipgrams2.get(&skipgram2)
    }

    /// Returns the frequency of a specific 3-distance skipgram if it exists.
    pub fn get_skipgram3(&self, skipgram3: [char; 2]) -> Option<&f64> {
        self.skipgrams3.get(&skipgram3)
    }

    /// Returns the frequency of a specific trigram if it exists.
    ///
    /// # Examples:
    /// ```
    /// use oxeylyzer_core::data::Data;
    ///
    /// let mut data = Data::new();
    /// data.trigrams.insert(['t', 'h', 'e'], 1.2);
    /// assert_eq!(data.get_trigram(['t', 'h', 'e']), Some(&1.2));
    /// ```
    pub fn get_trigram(&self, trigram: [char; 3]) -> Option<&f64> {
        self.trigrams.get(&trigram)
    }
}

impl Data {
    /// Loads layout data from a JSON file.
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self> {
        let content = std::fs::read_to_string(&path).path_context(&path)?;
        let data = serde_json::from_str::<Self>(&content).path_context(path)?;
        Ok(data)
    }

    /// Generates frequency data from a set of paths (files or directories).
    pub fn from_paths<P: AsRef<Path>>(
        paths: &[P],
        name: &str,
        cleaner: &CorpusCleaner,
    ) -> Result<Self> {
        let paths = paths
            .iter()
            .map(|p| p.as_ref().to_path_buf())
            .collect::<Vec<_>>();

        let result = paths
            .into_par_iter()
            .map(|path| {
                if path.is_file() {
                    let f = std::fs::File::open(&path).path_context(path)?;
                    IntermediateData::from_file(f, name, cleaner)
                } else if path.is_dir() {
                    let mut new = std::fs::read_dir(&path)
                        .path_context(path)?
                        .flatten()
                        .par_bridge()
                        .filter(|entry| entry.path().is_file())
                        .flat_map(|entry| {
                            let f = std::fs::File::open(entry.path()).path_context(entry.path())?;
                            IntermediateData::from_file(f, name, cleaner)
                        })
                        .reduce(IntermediateData::default, |a, b| a + b);

                    new.name = name.to_string();

                    Ok(new)
                } else if path.exists() {
                    Err(OxeylyzerError::NotAFile(path))
                } else {
                    Err(OxeylyzerError::PathDoesNotExist(path))
                }
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(result
            .into_iter()
            .reduce(|a, b| a + b)
            .unwrap_or_default()
            .into())
    }

    /// Generates frequency data from a single open file.
    pub fn from_file(file: File, name: &str, cleaner: &CorpusCleaner) -> Result<Data> {
        IntermediateData::from_file(file, name, cleaner).map(Into::into)
    }

    /// Saves the frequency data to a JSON file in the specified folder.
    pub fn save<P: AsRef<Path>>(&self, folder: P) -> Result<()> {
        if self.name.is_empty() {
            return Err(OxeylyzerError::MissingDataName);
        }

        std::fs::create_dir_all(&folder).path_context(&folder)?;

        let path = folder.as_ref().join(&self.name).with_extension("json");

        let mut f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .create(true)
            .open(&path)
            .path_context(&path)?;

        let formatter = PrettyFormatter::with_indent(b"\t");
        let mut ser = serde_json::ser::Serializer::with_formatter(vec![], formatter);
        self.serialize(&mut ser)
            .map_err(|_| OxeylyzerError::CouldNotSerializeData(self.name.clone()))?;

        f.write_all(ser.into_inner().as_slice())
            .path_context(path)?;

        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
impl Data {
    /// Loads layout data from a URL (WASM only).
    pub async fn load(url: &str) -> Result<Self, OxeylyzerError> {
        let data = Request::get(url).send().await?.json::<Self>().await?;
        Ok(data)
    }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SaveData {
    pub name: String,

    pub char_total: i64,
    pub bigram_total: i64,
    pub skipgram_total: i64,
    pub skipgram2_total: i64,
    pub skipgram3_total: i64,
    pub trigram_total: i64,

    pub chars: IndexMap<char, f64>,
    pub bigrams: IndexMap<String, f64>,
    pub skipgrams: IndexMap<String, f64>,
    pub skipgrams2: IndexMap<String, f64>,
    pub skipgrams3: IndexMap<String, f64>,
    pub trigrams: IndexMap<String, f64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_ngrams: Option<ContextNgrams>,
}

impl From<Data> for SaveData {
    fn from(data: Data) -> Self {
        let chars = data
            .chars
            .into_iter()
            .sorted_by(|(c1, f1), (c2, f2)| f2.total_cmp(f1).then_with(|| c1.cmp(c2)))
            .collect();

        let bigrams = data
            .bigrams
            .into_iter()
            .sorted_by(|(b1, f1), (b2, f2)| f2.total_cmp(f1).then_with(|| b1.cmp(b2)))
            .map(|(b, f)| (String::from_iter(b), f))
            .collect();

        let skipgrams = data
            .skipgrams
            .into_iter()
            .sorted_by(|(s1, f1), (s2, f2)| f2.total_cmp(f1).then_with(|| s1.cmp(s2)))
            .map(|(b, f)| (String::from_iter(b), f))
            .collect();

        let skipgrams2 = data
            .skipgrams2
            .into_iter()
            .sorted_by(|(s1, f1), (s2, f2)| f2.total_cmp(f1).then_with(|| s1.cmp(s2)))
            .map(|(b, f)| (String::from_iter(b), f))
            .collect();

        let skipgrams3 = data
            .skipgrams3
            .into_iter()
            .sorted_by(|(s1, f1), (s2, f2)| f2.total_cmp(f1).then_with(|| s1.cmp(s2)))
            .map(|(b, f)| (String::from_iter(b), f))
            .collect();

        let trigrams = data
            .trigrams
            .into_iter()
            .sorted_by(|(t1, f1), (t2, f2)| f2.total_cmp(f1).then_with(|| t1.cmp(t2)))
            .map(|(b, f)| (String::from_iter(b), f))
            .collect();

        Self {
            name: data.name,

            char_total: data.char_total,
            bigram_total: data.bigram_total,
            skipgram_total: data.skipgram_total,
            skipgram2_total: data.skipgram2_total,
            skipgram3_total: data.skipgram3_total,
            trigram_total: data.trigram_total,

            chars,
            bigrams,
            skipgrams,
            skipgrams2,
            skipgrams3,
            trigrams,

            context_ngrams: data.context_ngrams,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct IntermediateData {
    pub name: String,
    pub chars: HashMap<char, i64>,
    pub bigrams: HashMap<[char; 2], i64>,
    pub skipgrams: HashMap<[char; 2], i64>,
    pub skipgrams2: HashMap<[char; 2], i64>,
    pub skipgrams3: HashMap<[char; 2], i64>,
    pub trigrams: HashMap<[char; 3], i64>,
    pub contexts: ContextMaps,
}

impl IntermediateData {
    fn add_char(&mut self, c: char) {
        // Adding this check for characters but not the others seems to boost performance. My best
        // guess is that since data is random, for multiple characters this can lead to cache misses
        // whereas not accessing the hashmap for single characters is worth a cache miss. It might
        // also be that since the hashmap is much smaller for single characters, it can be kept
        // inside the cache at all times.
        if c == REPLACEMENT_CHAR {
            return;
        }

        self.chars.entry(c).and_modify(|f| *f += 1).or_insert(1);
    }

    fn add_bigram(&mut self, c1: char, c2: char) {
        self.bigrams
            .entry([c1, c2])
            .and_modify(|f| *f += 1)
            .or_insert(1);
    }

    fn add_skipgram(&mut self, c1: char, c2: char) {
        self.skipgrams
            .entry([c1, c2])
            .and_modify(|f| *f += 1)
            .or_insert(1);
    }

    fn add_skipgram2(&mut self, c1: char, c2: char) {
        self.skipgrams2
            .entry([c1, c2])
            .and_modify(|f| *f += 1)
            .or_insert(1);
    }

    fn add_skipgram3(&mut self, c1: char, c2: char) {
        self.skipgrams3
            .entry([c1, c2])
            .and_modify(|f| *f += 1)
            .or_insert(1);
    }

    fn add_trigram(&mut self, c1: char, c2: char, c3: char) {
        self.trigrams
            .entry([c1, c2, c3])
            .and_modify(|f| *f += 1)
            .or_insert(1);
    }

    fn add_context(&mut self, table: usize, ngram: [char; 4]) {
        if ngram[1] == REPLACEMENT_CHAR || ngram[3] == REPLACEMENT_CHAR {
            return;
        }

        *self.contexts[table].entry(ngram).or_insert(0) += 1;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl IntermediateData {
    fn from_file(file: File, name: &str, cleaner: &CorpusCleaner) -> Result<Self> {
        let chunker = FileChunker::new(&file).map_err(|_| OxeylyzerError::ChunkerInitError)?;

        let file_len = file.metadata().str_context(name)?.len() as usize;
        let chunk_count = (file_len / CHUNK_SIZE).clamp(1, num_cpus::get() - 1);

        let chunks = chunker
            .chunks(chunk_count, Some(' '))
            .map_err(|_| OxeylyzerError::ChunkerChunkError)?;

        let mut intermediate = chunks
            .into_par_iter()
            .flat_map(|chunk| std::str::from_utf8(chunk))
            .map(|s| {
                s.chars()
                    .clean_corpus(cleaner)
                    .flatten()
                    .collect::<IntermediateData>()
            })
            .reduce(IntermediateData::default, |a, b| a + b);

        intermediate.name = name.into();

        Ok(intermediate)
    }
}

impl std::ops::Add for IntermediateData {
    type Output = Self;

    fn add(mut self, rhs: Self) -> Self::Output {
        for (c, freq) in rhs.chars.into_iter() {
            self.chars
                .entry(c)
                .and_modify(|f| *f += freq)
                .or_insert(freq);
        }

        for (bigram, freq) in rhs.bigrams.into_iter() {
            self.bigrams
                .entry(bigram)
                .and_modify(|f| *f += freq)
                .or_insert(freq);
        }

        for (skipgram, freq) in rhs.skipgrams.into_iter() {
            self.skipgrams
                .entry(skipgram)
                .and_modify(|f| *f += freq)
                .or_insert(freq);
        }

        for (skipgram2, freq) in rhs.skipgrams2.into_iter() {
            self.skipgrams2
                .entry(skipgram2)
                .and_modify(|f| *f += freq)
                .or_insert(freq);
        }

        for (skipgram3, freq) in rhs.skipgrams3.into_iter() {
            self.skipgrams3
                .entry(skipgram3)
                .and_modify(|f| *f += freq)
                .or_insert(freq);
        }

        for (trigram, freq) in rhs.trigrams.into_iter() {
            self.trigrams
                .entry(trigram)
                .and_modify(|f| *f += freq)
                .or_insert(freq);
        }

        for (context, rhs) in self.contexts.iter_mut().zip(rhs.contexts) {
            for (ngram, freq) in rhs {
                *context.entry(ngram).or_insert(0) += freq;
            }
        }

        self
    }
}

impl From<IntermediateData> for Data {
    fn from(data: IntermediateData) -> Self {
        let char_total = data.chars.values().sum::<i64>();
        let bigram_total = data.bigrams.values().sum::<i64>();
        let skipgram_total = data.skipgrams.values().sum::<i64>();
        let skipgram2_total = data.skipgrams2.values().sum::<i64>();
        let skipgram3_total = data.skipgrams3.values().sum::<i64>();
        let trigram_total = data.trigrams.values().sum::<i64>();

        let char_total_f = char_total as f64 / 100.0;
        let bigram_total_f = bigram_total as f64 / 100.0;
        let skipgram_total_f = skipgram_total as f64 / 100.0;
        let skipgram2_total_f = skipgram2_total as f64 / 100.0;
        let skipgram3_total_f = skipgram3_total as f64 / 100.0;
        let trigram_total_f = trigram_total as f64 / 100.0;

        let chars = data
            .chars
            .into_iter()
            .map(|(c, f)| (c, f as f64 / char_total_f))
            .collect();

        let bigrams = data
            .bigrams
            .into_iter()
            .map(|(c, f)| (c, f as f64 / bigram_total_f))
            .collect();

        let skipgrams = data
            .skipgrams
            .into_iter()
            .map(|(c, f)| (c, f as f64 / skipgram_total_f))
            .collect();

        let skipgrams2 = data
            .skipgrams2
            .into_iter()
            .map(|(c, f)| (c, f as f64 / skipgram2_total_f))
            .collect();

        let skipgrams3 = data
            .skipgrams3
            .into_iter()
            .map(|(c, f)| (c, f as f64 / skipgram3_total_f))
            .collect();

        let trigrams = data
            .trigrams
            .into_iter()
            .map(|(c, f)| (c, f as f64 / trigram_total_f))
            .collect();

        Self {
            name: data.name,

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

            context_ngrams: Some(ContextNgrams::new(data.contexts)),
            missing_context: Vec::new(),
        }
    }
}

impl FromIterator<char> for IntermediateData {
    fn from_iter<T: IntoIterator<Item = char>>(iter: T) -> Self {
        let mut res = Self::default();

        // The five characters before the current one. Everything containing a `REPLACEMENT_CHAR`
        // is left out below, which also takes care of the start of the text.
        let mut last = [REPLACEMENT_CHAR; 5];

        for c in iter {
            let [c5, c4, c3, c2, c1] = last;

            res.add_char(c);
            res.add_bigram(c1, c);
            res.add_skipgram(c2, c);
            res.add_skipgram2(c3, c);
            res.add_skipgram3(c4, c);
            res.add_trigram(c2, c1, c);
            res.add_context(0, [c3, c2, c1, c]);
            res.add_context(1, [c4, c3, c1, c]);
            res.add_context(2, [c5, c4, c1, c]);

            last = [c4, c3, c2, c1, c];
        }

        // No need to filter in chars as this is done in `IntermediateData::add_char()`
        res.bigrams.retain(|b, _| !b.contains(&REPLACEMENT_CHAR));
        res.skipgrams.retain(|s, _| !s.contains(&REPLACEMENT_CHAR));
        res.skipgrams2.retain(|s, _| !s.contains(&REPLACEMENT_CHAR));
        res.skipgrams3.retain(|s, _| !s.contains(&REPLACEMENT_CHAR));
        res.trigrams.retain(|t, _| !t.contains(&REPLACEMENT_CHAR));

        res
    }
}

impl FromIterator<char> for Data {
    fn from_iter<T: IntoIterator<Item = char>>(iter: T) -> Self {
        iter.into_iter().collect::<IntermediateData>().into()
    }
}

impl<'a> FromIterator<&'a char> for Data {
    fn from_iter<T: IntoIterator<Item = &'a char>>(iter: T) -> Self {
        iter.into_iter().copied().collect()
    }
}

impl FromIterator<Vec<char>> for Data {
    fn from_iter<T: IntoIterator<Item = Vec<char>>>(iter: T) -> Self {
        iter.into_iter().flatten().collect()
    }
}

impl From<String> for Data {
    fn from(src: String) -> Self {
        src.chars().collect()
    }
}

impl From<&str> for Data {
    fn from(src: &str) -> Self {
        src.chars().collect()
    }
}

impl<'a, I> From<CorpusCleanerIterator<'a, I>> for Data
where
    I: Iterator<Item = char>,
{
    fn from(iter: CorpusCleanerIterator<'a, I>) -> Self {
        iter.flatten().collect()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl FromParallelIterator<Vec<char>> for Data {
    fn from_par_iter<I>(par_iter: I) -> Self
    where
        I: IntoParallelIterator<Item = Vec<char>>,
    {
        par_iter
            .into_par_iter()
            .map(|v| v.into_iter().collect::<IntermediateData>())
            .reduce(IntermediateData::default, |a, b| a + b)
            .into()
    }
}
