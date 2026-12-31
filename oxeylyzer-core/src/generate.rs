use std::sync::{Arc, OnceLock};

use ahash::AHashMap as HashMap;
use itertools::Itertools;
use libdof::prelude::{Finger, Hand};
use nanorand::WyRand;
use rayon::iter::{IntoParallelIterator, ParallelIterator};

use crate::adaptive::AdaptiveSwaps;
use crate::analyzer_data::{AnalyzerData, Counts};
use crate::char_mapping::CharMapping;
use crate::chiral::{ChiralKeys, right_key};
use crate::data::Data;
use crate::dead::{DEAD_CHARS, DeadKeys};
use crate::fast_layout::*;
use crate::generate::climber::Climber;
use crate::generate::swap_table::PatternScores;
use crate::layout::{Layout, PosPair};
use crate::magic::{ContextCounts, KeyTable, MAGIC_CHARS, MagicKey};
use crate::trigram_patterns::{TrigramPattern, get_trigram_combinations};
use crate::utility::random_seed;
use crate::weights::{AnalyzerWeights, Config, Weights};
use crate::{OxeylyzerError, REPEAT_KEY, Result, SHIFT_CHAR, SPACE_CHAR};

/// Data structure for holding character frequencies.
///
/// # Examples:
/// ```
/// # use oxeylyzer_core::generate::CharacterData;
/// let data: CharacterData = Box::new([0.0; 60]);
/// ```
pub type CharacterData = Box<[f64]>;

/// Data structure for holding bigram frequencies.
///
/// # Examples:
/// ```
/// # use oxeylyzer_core::generate::BigramData;
/// let data: BigramData = Box::new([0.0; 3600]);
/// ```
pub type BigramData = Box<[f64]>;

/// Data structure for holding trigram frequencies.
///
/// # Examples:
/// ```
/// # use oxeylyzer_core::generate::TrigramData;
/// let data: TrigramData = Box::new([]);
/// ```
pub type TrigramData = Box<[([u8; 3], i64)]>;

pub(crate) const SMALLEST_SCORE: i64 = i64::MIN;

#[cfg(test)]
static ANALYZED_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Default)]
/// Accumulates frequencies for different trigram patterns during analysis.
pub struct TrigramAccumulator {
    alternates: i64,
    alternates_sfs: i64,
    inrolls: i64,
    outrolls: i64,
    onehands: i64,
    redirects: i64,
    redirects_sfs: i64,
    bad_redirects: i64,
    bad_redirects_sfs: i64,
    sfbs: i64,
    bad_sfbs: i64,
    sfts: i64,
    thumbs: i64,
    other: i64,
    invalid: i64,
}

impl TrigramAccumulator {
    fn to_stats(&self, trigram_total: i64) -> TrigramStats {
        let div_total = |stat| ((stat as f64) / (trigram_total as f64)) * 100.0;

        TrigramStats {
            alternates: div_total(self.alternates),
            alternates_sfs: div_total(self.alternates_sfs),
            inrolls: div_total(self.inrolls),
            outrolls: div_total(self.outrolls),
            onehands: div_total(self.onehands),
            redirects: div_total(self.redirects),
            redirects_sfs: div_total(self.redirects_sfs),
            bad_redirects: div_total(self.bad_redirects),
            bad_redirects_sfs: div_total(self.bad_redirects_sfs),
            sfbs: div_total(self.sfbs),
            bad_sfbs: div_total(self.bad_sfbs),
            sfts: div_total(self.sfts),
            thumbs: div_total(self.thumbs),
            other: div_total(self.other),
            invalid: div_total(self.invalid),
        }
    }
}

#[derive(Clone, Default)]
/// Statistics for different trigram patterns in a layout.
pub struct TrigramStats {
    /// Alternating hand trigrams.
    pub alternates: f64,
    /// Alternating hand trigrams with same-finger skip.
    pub alternates_sfs: f64,
    /// Inward rolling trigrams.
    pub inrolls: f64,
    /// Outward rolling trigrams.
    pub outrolls: f64,
    /// Trigrams typed entirely on one hand.
    pub onehands: f64,
    /// Trigrams with a change of direction on the same hand.
    pub redirects: f64,
    /// Redirects with a same-finger skip.
    pub redirects_sfs: f64,
    /// Uncomfortable redirect trigrams.
    pub bad_redirects: f64,
    /// Uncomfortable redirects with same-finger skip.
    pub bad_redirects_sfs: f64,
    /// Same-finger bigrams.
    pub sfbs: f64,
    /// Uncomfortable same-finger bigrams.
    pub bad_sfbs: f64,
    /// Same-finger trigrams.
    pub sfts: f64,
    /// Trigrams involving the thumb.
    pub thumbs: f64,
    /// Other trigram patterns not explicitly categorized.
    pub other: f64,
    /// Invalid trigram sequences.
    pub invalid: f64,
}

#[derive(Clone)]
/// Comprehensive statistics for a keyboard layout's performance.
pub struct LayoutStats {
    /// Total same-finger bigram penalty.
    pub sfb: f64,
    /// How often the same key is pressed twice in a row.
    pub skb: f64,
    /// Disjoint same-finger bigram penalty (distance 1).
    pub dsfb: f64,
    /// Disjoint same-finger bigram penalty (distance 2).
    pub dsfb2: f64,
    /// Disjoint same-finger bigram penalty (distance 3).
    pub dsfb3: f64,
    /// Penalty for scissor motions.
    pub scissors: f64,
    /// Penalty for lateral stretch bigrams.
    pub lsbs: f64,
    /// Penalty for excessive stretches.
    pub stretches: f64,
    /// Penalty for uncomfortable pinky-ring combinations.
    pub pinky_ring: f64,
    /// Detailed statistics for trigram patterns.
    pub trigram_stats: TrigramStats,
    /// Penalty for finger speed issues.
    pub fspeed: f64,
    /// Finger speed penalties for each finger.
    pub finger_speed: [f64; 10],
    /// How often each finger presses another key than the one it rests on.
    pub off_home: [f64; 10],
    /// How often each finger presses a key that is lower than where it rests.
    pub bottom_row: [f64; 10],
    /// The total score for the layout.
    pub score: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
/// Cache for partial layout scores to speed up generation.
///
/// # Examples:
/// ```
/// # use oxeylyzer_core::generate::LayoutCache;
/// let cache: LayoutCache = Default::default();
/// assert_eq!(cache.total_score(), 0);
/// ```
pub struct LayoutCache {
    pinky_ring: i64,

    usage: [i64; 10],
    usage_total: i64,

    fspeed: [i64; 10],
    fspeed_total: i64,

    stretch_total: i64,
    trigrams_total: i64,
}

impl LayoutCache {
    /// Calculates the total score from the cache.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::generate::LayoutCache;
    /// let cache: LayoutCache = Default::default();
    /// assert_eq!(cache.total_score(), 0);
    /// ```
    pub fn total_score(&self) -> i64 {
        self.trigrams_total
            + self.pinky_ring
            + self.stretch_total
            + self.usage_total
            + self.fspeed_total
    }
}

type PerCharTrigrams = HashMap<[u8; 2], TrigramData>;

/// The main entry point for layout generation and analysis.
///
/// It holds the necessary data and weights to evaluate and optimize keyboard layouts.
///
/// # Examples:
/// ```
/// # use oxeylyzer_core::{data::Data, generate::Oxeylyzer, weights::Config};
/// let data = Data::default();
/// let config = Config::with_defaults();
/// let oxeylyzer = Oxeylyzer::new(data, config);
/// assert_eq!(oxeylyzer.language, "");
/// ```
#[derive(Clone)]
pub struct Oxeylyzer {
    /// The language or corpus name being used.
    pub language: String,
    /// Optimized frequency data for the language.
    pub data: AnalyzerData,
    /// Mapping between characters and internal byte representations.
    pub mapping: Arc<CharMapping>,
    /// Precision used for trigram calculations.
    pub trigram_precision: usize,
    /// Pre-calculated trigram patterns.
    pub trigram_patterns: Arc<[TrigramPattern; 1000]>,

    per_char_trigrams: PerCharTrigrams,

    /// Weights used for scoring layouts.
    pub weights: AnalyzerWeights,
    config_weights: Weights,
    /// What swapping keys needs to know about trigrams, without and with keys on thumbs.
    pattern_scores: [OnceLock<Arc<PatternScores>>; 2],

    /// The magic keys and swaps that `data` is typed with.
    magic: Arc<[MagicKey]>,
    adaptive: Arc<AdaptiveSwaps>,
    chiral_defaults: Vec<Hand>,
    dead: Arc<DeadKeys>,
    /// The score for all presses that dead keys add, see [`Self::with_dead_keys`].
    pub(crate) extra_presses_score: i64,
    context_counts: Option<Arc<ContextCounts>>,
    /// The languages in a mix because of which there are no `context_counts`.
    missing_context: Vec<String>,
}

impl Oxeylyzer {
    /// Creates a new `Oxeylyzer` instance with the provided data and configuration.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::{data::Data, generate::Oxeylyzer, weights::Config};
    /// let data = Data::new();
    /// let config = Config::default();
    /// let oxeylyzer = Oxeylyzer::new(data, config);
    /// assert_eq!(oxeylyzer.language, "");
    /// ```
    pub fn new(data: Data, config: Config) -> Self
where {
        let mut data = data.capped();
        let missing_context = std::mem::take(&mut data.missing_context);
        let context_data = Data {
            chars: data.chars.clone(),
            bigrams: data.bigrams.clone(),
            char_total: data.char_total,
            bigram_total: data.bigram_total,
            context_ngrams: data.context_ngrams.take(),
            ..Default::default()
        };
        let data = AnalyzerData::new(data, &config.weights);
        let context_counts = ContextCounts::new(&context_data, &data.mapping).map(Arc::new);

        Self {
            missing_context,
            ..Self::from_analyzer_data(
                data,
                config.weights,
                config.trigram_precision,
                Default::default(),
                Default::default(),
                context_counts,
            )
        }
    }

    fn from_analyzer_data(
        data: AnalyzerData,
        weights: Weights,
        trigram_precision: usize,
        magic: Arc<[MagicKey]>,
        adaptive: Arc<AdaptiveSwaps>,
        context_counts: Option<Arc<ContextCounts>>,
    ) -> Self {
        Self {
            language: data.name().to_string(),
            per_char_trigrams: Self::per_char_trigrams(
                data.gen_trigrams(),
                0..data.len() as u8,
                trigram_precision,
            ),
            mapping: data.mapping.clone(),
            trigram_precision,
            trigram_patterns: get_trigram_combinations(),
            data,

            weights: weights.clone().into(),
            config_weights: weights,
            pattern_scores: Default::default(),

            magic,
            adaptive,
            chiral_defaults: Vec::new(),
            dead: Default::default(),
            extra_presses_score: 0,
            context_counts,
            missing_context: Vec::new(),
        }
    }

    /// Creates an `Oxeylyzer` for layouts with these magic keys and adaptive swaps, by rewriting the
    /// corpus into the keys that are pressed to type it. Layouts with other rules need their own.
    ///
    /// `trigram_precision` applies to the rewritten trigrams, most frequent first.
    pub fn with_rules(
        &self,
        magic: &Arc<[MagicKey]>,
        adaptive: &Arc<AdaptiveSwaps>,
    ) -> Result<Self> {
        let context_counts = self.context_counts()?;
        let mapping = context_counts.key_mapping(magic, adaptive, &[])?;
        let chiral = ChiralKeys::new(&mapping, &[]);
        let keys = KeyTable::new(&mapping, magic, adaptive, &chiral);

        Ok(self.with_key_table(context_counts, mapping, &keys, magic, adaptive))
    }

    /// Creates an `Oxeylyzer` for this layout, by rewriting the corpus into the keys that are pressed
    /// to type it.
    ///
    /// When the layout has chiral letters, this also depends on which hand every other key is on. For
    /// characters that don't come after a key on either hand, it uses the key that gives the layout
    /// the best score.
    pub fn for_layout(&self, layout: &Layout) -> Result<Self> {
        if !layout.dead.is_empty() {
            return self.with_dead_keys(layout);
        }
        if layout.chiral.is_empty() {
            return self.with_rules(&layout.magic, &layout.adaptive);
        }

        let context_counts = self.context_counts()?;
        let Layout {
            magic,
            adaptive,
            chiral,
            ..
        } = layout;
        let mapping = context_counts.key_mapping(magic, adaptive, chiral)?;
        let mut chiral = ChiralKeys::new(&mapping, chiral);
        let keys = layout.keys.iter().map(|&c| mapping.get_u(c));
        chiral.set_hands(keys.zip(layout.fingers.iter().copied()));

        let mut best = None;
        for defaults in chiral.possible_defaults() {
            chiral.defaults = defaults;
            let keys = KeyTable::new(&mapping, magic, adaptive, &chiral);
            let mut analyzer =
                self.with_key_table(context_counts, mapping.clone(), &keys, magic, adaptive);
            analyzer.chiral_defaults = chiral.defaults.clone();

            let fast_layout = analyzer.fast_layout(layout, &[]);
            let score = analyzer.score_with_precision(&fast_layout, analyzer.trigram_precision);
            if best
                .as_ref()
                .is_none_or(|(best_score, _)| score > *best_score)
            {
                best = Some((score, analyzer));
            }
        }

        Ok(best.expect("there is always at least one combination").1)
    }

    /// The analyzer for the rules of a layout, and the layout for that analyzer.
    pub fn prepare(self: &Arc<Self>, layout: &Layout) -> Result<(Arc<Self>, FastLayout)> {
        // Layouts with a letter on both hands also have to work with language data from before
        // chiral keys were supported
        if !layout.chiral.is_empty() && !self.supports_rules() {
            return self.prepare(&layout.without_chiral());
        }

        let analyzer = match layout.has_rules() {
            false => self.clone(),
            true => Arc::new(self.for_layout(layout)?),
        };
        let fast_layout = analyzer.fast_layout(layout, &[]);

        Ok((analyzer, fast_layout))
    }

    /// [`Self::for_layout`] for layouts with dead keys.
    ///
    /// An extra press also adds a trigram. All of those count as if they subtract the best possible
    /// trigram, so that pressing more keys never makes a score better because of the added trigram.
    fn with_dead_keys(&self, layout: &Layout) -> Result<Self> {
        let Layout {
            magic,
            adaptive,
            dead,
            ..
        } = layout;
        if !layout.chiral.is_empty() {
            return Err(OxeylyzerError::UnsupportedWithDeadKeys(
                "a letter that has a key on both hands",
            ));
        }

        let context_counts = self.context_counts()?;
        let mut mapping = context_counts.key_mapping(magic, adaptive, &[])?;
        dead.add_to(&mut mapping)?;
        let chiral = ChiralKeys::new(&mapping, &[]);
        let keys = KeyTable::new(&mapping, magic, adaptive, &chiral);

        let counts = context_counts.key_presses_with_dead_keys(&mapping, &keys, dead);
        let extra_presses = counts.chars.iter().sum::<i64>() - context_counts.char_total();
        let patterns = self.trigram_patterns.iter();
        let best_trigram = patterns.map(|p| self.pattern_weight(*p)).max();

        Ok(Self {
            dead: dead.clone(),
            extra_presses_score: -extra_presses * best_trigram.unwrap_or(0).max(0),
            ..self.with_counts(counts, mapping, magic, adaptive)
        })
    }

    pub(crate) fn with_key_table(
        &self,
        context_counts: &ContextCounts,
        mapping: CharMapping,
        keys: &KeyTable,
        magic: &Arc<[MagicKey]>,
        adaptive: &Arc<AdaptiveSwaps>,
    ) -> Self {
        let counts = context_counts.key_presses(keys);

        self.with_counts(counts, mapping, magic, adaptive)
    }

    fn with_counts(
        &self,
        counts: Counts,
        mapping: CharMapping,
        magic: &Arc<[MagicKey]>,
        adaptive: &Arc<AdaptiveSwaps>,
    ) -> Self {
        let data = self.data.with_counts(counts, mapping, &self.config_weights);

        Self::from_analyzer_data(
            data,
            self.config_weights.clone(),
            self.trigram_precision,
            magic.clone(),
            adaptive.clone(),
            self.context_counts.clone(),
        )
    }

    /// [`Self::with_rules`] for layouts without adaptive swaps.
    pub fn with_magic(&self, magic: &Arc<[MagicKey]>) -> Result<Self> {
        self.with_rules(magic, &Default::default())
    }

    /// Whether the language data has what is needed for magic keys, adaptive swaps and chiral keys.
    pub fn supports_rules(&self) -> bool {
        self.context_counts.is_some()
    }

    pub(crate) fn context_counts(&self) -> Result<&Arc<ContextCounts>> {
        self.context_counts.as_ref().ok_or_else(|| {
            OxeylyzerError::MissingContextNgrams(match self.missing_context.as_slice() {
                [] => vec![self.language.clone()],
                languages => languages.to_vec(),
            })
        })
    }

    /// How many of all bigrams are the same character twice.
    pub fn sfr(&self) -> f64 {
        let total = (0..self.data.len() as u8)
            .map(|u| self.data.get_bigram_u([u, u]))
            .sum::<i64>();

        total as f64 / self.data.bigram_total as f64
    }

    /// The magic keys this analyzer was made for.
    pub fn magic(&self) -> &Arc<[MagicKey]> {
        &self.magic
    }

    /// The adaptive swaps this analyzer was made for.
    pub fn adaptive(&self) -> &Arc<AdaptiveSwaps> {
        &self.adaptive
    }

    /// For each chiral letter of the layout this analyzer was made for, the hand that types it when
    /// the previous character isn't on either hand.
    pub fn chiral_defaults(&self) -> &[Hand] {
        &self.chiral_defaults
    }

    /// The dead keys this analyzer was made for.
    pub fn dead(&self) -> &Arc<DeadKeys> {
        &self.dead
    }

    /// How often the dead key at `index` is pressed, as a fraction of all typed characters.
    pub fn dead_usage(&self, index: usize) -> f64 {
        self.data.get_char(DEAD_CHARS[index]) as f64 / self.data.char_total as f64
    }

    /// How often a character is typed with a dead key, as a fraction of all typed characters.
    pub fn typed_with_dead_key(&self, c: char) -> Result<f64> {
        let context_counts = self.context_counts()?;
        let magic_rules = self.magic.iter().flat_map(|key| &key.rules);
        let with_magic = magic_rules
            .filter(|(_, to)| **to == c)
            .map(|(from, _)| context_counts.bigram(*from, c))
            .sum::<i64>();
        let count = context_counts.char(c) - with_magic;

        Ok(count as f64 / self.data.char_total as f64)
    }

    /// The characters that the layout has no way to type, with how often they are used as a fraction
    /// of all typed characters. Most used first, and without space and shift.
    pub fn untypable(&self, layout: &FastLayout) -> Vec<(char, f64)> {
        let known = [SPACE_CHAR, SHIFT_CHAR, REPEAT_KEY];
        let counts = (1..self.data.len() as u8)
            .filter(|u| !layout.keys.contains(u))
            .map(|u| (self.mapping.get_c(u), self.data.get_char_u(u)))
            .filter(|(c, count)| *count > 0 && !known.contains(c));

        counts
            .sorted_by_key(|(c, count)| (std::cmp::Reverse(*count), *c))
            .map(|(c, count)| (c, count as f64 / self.data.char_total as f64))
            .collect()
    }

    /// How often the magic key at `index` is pressed, as a fraction of all key presses.
    pub fn magic_usage(&self, index: usize) -> f64 {
        self.data.get_char(MAGIC_CHARS[index]) as f64 / self.data.char_total as f64
    }

    /// How often `to` is typed right after `from`, as a fraction of all key presses.
    pub fn usage_after(&self, from: char, to: char) -> Result<f64> {
        let count = self.context_counts()?.bigram(from, to);

        Ok(count as f64 / self.data.char_total as f64)
    }

    /// Converts a standard [`Layout`] to a [`FastLayout`].
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::{data::Data, generate::Oxeylyzer, layout::Layout, weights::Config};
    /// let config = Config::with_defaults();
    /// let data = Data::default();
    /// let oxeylyzer = Oxeylyzer::new(data, config);
    ///
    /// let stronk = serde_json::from_str::<Layout>(include_str!(
    ///     concat!(std::env!("CARGO_MANIFEST_DIR"), "/static/layouts/gust.dof")
    /// )).unwrap();
    ///
    /// let fast_layout = oxeylyzer.fast_layout(&stronk, &[]);
    ///
    /// assert_eq!(fast_layout.char(0), Some(oxeylyzer.mapping.get_u(';')));
    /// ```
    pub fn fast_layout(&self, layout: &Layout, pins: &[usize]) -> FastLayout {
        // Only an analyzer that was made for them knows which key is used when
        if !layout.chiral.is_empty() && self.mapping.get_u(right_key(0)) == 0 {
            return self.fast_layout(&layout.without_chiral(), pins);
        }

        let name = Some(layout.name.clone());
        let mapping = self.mapping_for(layout);

        let matrix = layout
            .keys
            .iter()
            .map(|&c| mapping.get_u(c))
            .collect::<Box<_>>();

        let matrix_fingers = layout.fingers.clone();
        let shape = layout.shape.clone();
        let matrix_physical = layout.keyboard.clone();
        let metadata = layout.metadata.clone();

        let possible_swaps = (0..(matrix.len() as u8))
            .filter(|v| !pins.contains(&(*v as usize)))
            .tuple_combinations::<(_, _)>()
            .map(Into::into)
            .collect();

        let mut char_to_finger = vec![None; mapping.len().max(60)].into_boxed_slice();
        matrix
            .iter()
            .enumerate()
            .for_each(|(i, &c)| char_to_finger[c as usize] = Some(matrix_fingers[i]));

        let fspeed_indices = FSpeedIndices::new(
            &matrix_fingers,
            &matrix_physical,
            &self.weights.finger_weights,
        );
        let scissor_indices = ScissorIndices::new(&matrix_fingers, &matrix_physical);
        let lsb_indices = LsbIndices::new(&matrix_fingers, &matrix_physical);
        let pinky_ring_indices = PinkyRingIndices::new(&matrix_fingers);
        let stretch_indices = StretchIndices::new(&layout.keys, &matrix_fingers, &matrix_physical);
        let usage_indices = UsageIndices::new(&matrix_fingers, &matrix_physical);

        FastLayout {
            name,
            keys: matrix,
            char_to_finger,
            fingers: matrix_fingers,
            keyboard: matrix_physical,
            fspeed_indices,
            scissor_indices,
            lsb_indices,
            pinky_ring_indices,
            stretch_indices,
            usage_indices,
            possible_swaps,
            metadata,
            mapping,
            shape,
            magic: layout.magic.clone(),
            adaptive: layout.adaptive.clone(),
            chiral: layout.chiral.clone(),
            dead: layout.dead.clone(),
        }
    }

    /// The mapping with the magic, swapped and dead keys of the layout. If this analyzer wasn't made
    /// for them, they would be lost when turning the layout back into a [`Layout`] otherwise.
    fn mapping_for(&self, layout: &Layout) -> Arc<CharMapping> {
        let magic_chars = MAGIC_CHARS[..layout.magic.len()].iter().copied();
        let swapped = layout.adaptive.values().flatten().flatten().copied();
        let dead = layout.dead.chars().iter().copied();
        let missing = magic_chars
            .chain(swapped)
            .chain(dead)
            .filter(|c| self.mapping.get_u(*c) == 0)
            .collect::<Vec<_>>();

        if missing.is_empty() {
            return self.mapping.clone();
        }

        let mut mapping = self.mapping.as_ref().clone();
        missing.into_iter().for_each(|c| mapping.push(c));
        Arc::new(mapping)
    }

    /// Gathers all statistics for a given layout.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::{data::Data, generate::Oxeylyzer, layout::Layout, weights::Config};
    /// # let stronk = serde_json::from_str::<Layout>(include_str!(
    /// #     concat!(std::env!("CARGO_MANIFEST_DIR"), "/static/layouts/gust.dof")
    /// # )).unwrap();
    /// let config = Config::with_defaults();
    /// let data = Data::default();
    /// let oxeylyzer = Oxeylyzer::new(data, config);
    /// let fast_layout = oxeylyzer.fast_layout(&stronk /* <-- Layout */, &[]);
    ///
    /// let stats = oxeylyzer.get_layout_stats(&fast_layout);
    /// ```
    pub fn get_layout_stats(&self, layout: &FastLayout) -> LayoutStats {
        let sfb = self.bigram_percent(layout, self.data.bigrams(), self.data.bigram_total);
        let same_key_bigrams = layout.keys.iter().unique();
        let same_key_bigrams = same_key_bigrams.map(|&c| self.data.get_bigram_u([c, c]));
        let skb = same_key_bigrams.sum::<i64>() as f64 / self.data.bigram_total as f64 * 100.0;
        let dsfb = self.bigram_percent(layout, self.data.skipgrams(), self.data.skipgram_total);
        let dsfb2 = self.bigram_percent(layout, self.data.skipgrams2(), self.data.skipgram2_total);
        let dsfb3 = self.bigram_percent(layout, self.data.skipgrams3(), self.data.skipgram3_total);

        let cache = self.initialize_cache(layout);
        let fspeed = (cache.fspeed_total as f64 / self.data.bigram_total as f64) / 10.0;
        let finger_speed = cache
            .fspeed
            .map(|v| (v as f64 / self.data.bigram_total as f64) / 10.0);

        let char_percent = |count: i64| count as f64 / self.data.char_total as f64 * 100.0;
        let usage = &layout.usage_indices;
        let usage_of = |keys: &[bool]| {
            Finger::FINGERS.map(|f| {
                let positions = usage.get(f).iter().filter(|&&i| keys[i]);
                char_percent(
                    positions
                        .map(|&i| self.data.get_char_u(layout.keys[i]))
                        .sum(),
                )
            })
        };
        let off_home = usage_of(&usage.is_off_home);
        let bottom_row = usage_of(&usage.is_bottom_row);

        let stretches = (self.stretch_score(layout) as f64 / self.data.bigram_total as f64) * 10.0;
        let scissors =
            ((self.scissor_percent(layout) as f64) / self.data.bigram_total as f64) * 100.0;
        let lsbs = ((self.lsb_percent(layout) as f64) / self.data.bigram_total as f64) * 100.0;
        let pinky_ring = ((self.pinky_ring_score(layout) as f64
            / self.weights.pinky_ring_bigrams as f64)
            / self.data.bigram_total as f64)
            * 100.0;
        let trigram_stats = self
            .trigram_stats(layout, usize::MAX)
            .to_stats(self.data.trigram_total);
        let score = self.score_with_precision(layout, usize::MAX);

        LayoutStats {
            sfb,
            skb,
            dsfb,
            dsfb2,
            dsfb3,
            fspeed,
            finger_speed,
            off_home,
            bottom_row,
            stretches,
            scissors,
            lsbs,
            pinky_ring,
            trigram_stats,
            score,
        }
    }

    fn bigram_percent(&self, layout: &FastLayout, data: &[i64], total: i64) -> f64 {
        let mut res = 0;
        let len = self.data.len();

        for BigramPair { pair, .. } in &layout.fspeed_indices.all {
            let c1 = layout.char(pair.0).unwrap() as usize;
            let c2 = layout.char(pair.1).unwrap() as usize;

            res += data.get(c1 * len + c2).copied().unwrap_or_default();
            res += data.get(c2 * len + c1).copied().unwrap_or_default();
        }

        (res as f64 / (total as f64)) * 100.0
    }

    /// Gets the trigram pattern for three positions.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::{data::Data, generate::Oxeylyzer, layout::Layout, weights::Config};
    /// # fn thing() -> Option<()> {
    /// # let stronk = serde_json::from_str::<Layout>(include_str!(
    /// #     concat!(std::env!("CARGO_MANIFEST_DIR"), "/static/layouts/gust.dof")
    /// # )).unwrap();
    /// let config = Config::with_defaults();
    /// let data = Data::default();
    /// let oxeylyzer = Oxeylyzer::new(data, config);
    /// let fast_layout = oxeylyzer.fast_layout(&stronk /* <-- Layout */, &[]);
    ///
    /// let trigram = [
    ///     fast_layout.char(0)?,
    ///     fast_layout.char(1)?,
    ///     fast_layout.char(2)?
    /// ];
    /// let pattern = oxeylyzer.get_trigram_pattern(&fast_layout, &trigram);
    /// # Some(())
    /// # }
    /// # fn main() {
    /// #   thing().unwrap();
    /// # }
    /// ```
    pub fn get_trigram_pattern(
        &self,
        layout: &FastLayout,
        &[t1, t2, t3]: &[u8; 3],
    ) -> TrigramPattern {
        let a = match layout.char_to_finger.get(t1 as usize) {
            Some(&Some(f)) => f as usize,
            _ => return TrigramPattern::Invalid,
        };
        let b = match layout.char_to_finger.get(t2 as usize) {
            Some(&Some(f)) => f as usize,
            _ => return TrigramPattern::Invalid,
        };
        let c = match layout.char_to_finger.get(t3 as usize) {
            Some(&Some(f)) => f as usize,
            _ => return TrigramPattern::Invalid,
        };

        let index = a * 100 + b * 10 + c;
        self.trigram_patterns[index]
    }

    /// Computes trigram statistics for a layout.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::{data::Data, generate::Oxeylyzer, layout::Layout, weights::Config};
    /// # let stronk = serde_json::from_str::<Layout>(include_str!(
    /// #     concat!(std::env!("CARGO_MANIFEST_DIR"), "/static/layouts/gust.dof")
    /// # )).unwrap();
    /// let config = Config::with_defaults();
    /// let data = Data::default();
    /// let oxeylyzer = Oxeylyzer::new(data, config);
    /// let fast_layout = oxeylyzer.fast_layout(&stronk /* <-- Layout */, &[]);
    ///
    /// let stats = oxeylyzer.trigram_stats(&fast_layout, 1000);
    /// ```
    pub fn trigram_stats(
        &self,
        layout: &FastLayout,
        trigram_precision: usize,
    ) -> TrigramAccumulator {
        use TrigramPattern::*;

        let mut freqs = TrigramAccumulator::default();

        for (trigram, freq) in self.data.gen_trigrams().iter().take(trigram_precision) {
            match self.get_trigram_pattern(layout, trigram) {
                Alternate => freqs.alternates += freq,
                AlternateSfs => freqs.alternates_sfs += freq,
                Inroll => freqs.inrolls += freq,
                Outroll => freqs.outrolls += freq,
                Onehand => freqs.onehands += freq,
                Redirect => freqs.redirects += freq,
                RedirectSfs => freqs.redirects_sfs += freq,
                BadRedirect => freqs.bad_redirects += freq,
                BadRedirectSfs => freqs.bad_redirects_sfs += freq,
                Sfb => freqs.sfbs += freq,
                BadSfb => freqs.bad_sfbs += freq,
                Sft => freqs.sfts += freq,
                Thumb => freqs.thumbs += freq,
                Other => freqs.other += freq,
                Invalid => freqs.invalid += freq,
            }
        }
        freqs
    }

    /// Calculates the total score for a given layout.
    ///
    /// Higher scores generally indicate better layouts according to the weights.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::{data::Data, generate::Oxeylyzer, layout::Layout, weights::Config};
    /// # let stronk = serde_json::from_str::<Layout>(include_str!(
    /// #     concat!(std::env!("CARGO_MANIFEST_DIR"), "/static/layouts/gust.dof")
    /// # )).unwrap();
    /// let config = Config::with_defaults();
    /// let data = Data::default();
    /// let oxeylyzer = Oxeylyzer::new(data, config);
    /// let fast_layout = oxeylyzer.fast_layout(&stronk /* <-- Layout */, &[]);
    ///
    /// let score = oxeylyzer.score(&fast_layout);
    /// ```
    pub fn score(&self, layout: &FastLayout) -> i64 {
        #[cfg(test)]
        ANALYZED_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let fspeed_usage = Finger::FINGERS
            .into_iter()
            .map(|f| self.finger_usage(layout, f) + self.finger_fspeed(layout, f))
            .sum::<i64>();

        let pinky_ring = self.pinky_ring_score(layout);
        let trigram_score = self.trigram_score_iter(layout, self.data.gen_trigrams());

        trigram_score + fspeed_usage + pinky_ring + self.extra_presses_score
    }

    /// Calculates the total score for a given layout.
    ///
    /// Higher scores generally indicate better layouts according to the weights.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::{data::Data, generate::Oxeylyzer, layout::Layout, weights::Config};
    /// # let stronk = serde_json::from_str::<Layout>(include_str!(
    /// #     concat!(std::env!("CARGO_MANIFEST_DIR"), "/static/layouts/gust.dof")
    /// # )).unwrap();
    /// let config = Config::with_defaults();
    /// let data = Data::default();
    /// let oxeylyzer = Oxeylyzer::new(data, config);
    /// let fast_layout = oxeylyzer.fast_layout(&stronk /* <-- Layout */, &[]);
    ///
    /// let score = oxeylyzer.score_with_precision(&fast_layout, 1000);
    /// ```
    pub fn score_with_precision(&self, layout: &FastLayout, trigram_precision: usize) -> i64 {
        let fspeed_usage = Finger::FINGERS
            .into_iter()
            .map(|f| self.finger_usage(layout, f) + self.finger_fspeed(layout, f))
            .sum::<i64>();

        let pinky_ring = self.pinky_ring_score(layout);

        let trigram_iter = self.data.gen_trigrams().iter().take(trigram_precision);
        let trigram_score = self.trigram_score_iter(layout, trigram_iter);
        let stretch_score = self.stretch_score(layout);

        trigram_score + stretch_score + fspeed_usage + pinky_ring + self.extra_presses_score
    }

    /// Groups trigrams by pairs of these characters, so a swap only has to look at the trigrams
    /// that contain either of its keys.
    fn per_char_trigrams(
        trigrams: &[([u8; 3], i64)],
        chars: impl Iterator<Item = u8> + Clone,
        trigram_precision: usize,
    ) -> PerCharTrigrams {
        let mut per_char = vec![vec![]; 256];

        for (i, (trigram, _)) in trigrams.iter().take(trigram_precision).enumerate() {
            for c in trigram.iter().unique() {
                per_char[*c as usize].push(trigrams[i]);
            }
        }

        chars
            .clone()
            .cartesian_product(chars)
            .map(|(c1, c2)| {
                let only_c2 = per_char[c2 as usize]
                    .iter()
                    .filter(|(t, _)| !t.contains(&c1));
                let pair = per_char[c1 as usize].iter().chain(only_c2).copied();

                ([c1, c2], pair.collect())
            })
            .collect()
    }

    /// How much one trigram with this pattern counts towards the score.
    fn pattern_weight(&self, pattern: TrigramPattern) -> i64 {
        use TrigramPattern::*;

        match pattern {
            Alternate => self.weights.alternates,
            AlternateSfs => self.weights.alternates_sfs,
            Inroll => self.weights.inrolls,
            Outroll => self.weights.outrolls,
            Onehand => self.weights.onehands,
            Redirect => self.weights.redirects,
            RedirectSfs => self.weights.redirects_sfs,
            BadRedirect => self.weights.bad_redirects,
            BadRedirectSfs => self.weights.bad_redirects_sfs,
            Sfb | BadSfb | Sft | Thumb | Other | Invalid => 0,
        }
    }

    #[inline]
    fn trigram_score_iter<'a, T>(&self, layout: &FastLayout, trigrams: T) -> i64
    where
        T: IntoIterator<Item = &'a ([u8; 3], i64)>,
    {
        use TrigramPattern::*;

        let mut freqs = TrigramAccumulator::default();

        for (trigram, freq) in trigrams {
            match self.get_trigram_pattern(layout, trigram) {
                Alternate => freqs.alternates += freq,
                AlternateSfs => freqs.alternates_sfs += freq,
                Inroll => freqs.inrolls += freq,
                Outroll => freqs.outrolls += freq,
                Onehand => freqs.onehands += freq,
                Redirect => freqs.redirects += freq,
                RedirectSfs => freqs.redirects_sfs += freq,
                BadRedirect => freqs.bad_redirects += freq,
                BadRedirectSfs => freqs.bad_redirects_sfs += freq,
                Sfb => {}
                BadSfb => {}
                Sft => {}
                Thumb => {}
                Other => {}
                Invalid => {}
            }
        }

        let mut score = 0;
        score += self.weights.inrolls * freqs.inrolls;
        score += self.weights.outrolls * freqs.outrolls;
        score += self.weights.onehands * freqs.onehands;
        score += self.weights.alternates * freqs.alternates;
        score += self.weights.alternates_sfs * freqs.alternates_sfs;
        score += self.weights.redirects * freqs.redirects;
        score += self.weights.redirects_sfs * freqs.redirects_sfs;
        score += self.weights.bad_redirects * freqs.bad_redirects;
        score += self.weights.bad_redirects_sfs * freqs.bad_redirects_sfs;
        score
    }

    /// Keys that this analyzer has no data for are the same as empty ones.
    fn known(&self, c: u8) -> u8 {
        match (c as usize) < self.data.len() {
            true => c,
            false => 0,
        }
    }

    fn trigram_char_score(&self, layout: &FastLayout, &PosPair(p1, p2): &PosPair) -> i64 {
        if let Some(c1) = layout.char(p1)
            && let Some(c2) = layout.char(p2)
            && let Some(t_vec) = self
                .per_char_trigrams
                .get(&[c1, c2])
                .or_else(|| self.per_char_trigrams.get(&[c1, c2].map(|c| self.known(c))))
        {
            self.trigram_score_iter(layout, t_vec)
        } else {
            0
        }
    }

    #[inline]
    fn scissor_percent(&self, layout: &FastLayout) -> i64 {
        layout
            .scissor_indices
            .pairs
            .iter()
            .map(|&pair| self.pair_sfb(layout, &BigramPair { pair, dist: 1 }))
            .sum()
    }

    #[inline]
    fn lsb_percent(&self, layout: &FastLayout) -> i64 {
        layout
            .lsb_indices
            .pairs
            .iter()
            .map(|&pair| self.pair_sfb(layout, &BigramPair { pair, dist: 1 }))
            .sum()
    }

    fn pinky_ring_score(&self, layout: &FastLayout) -> i64 {
        let mut res = 0;

        for &PosPair(p1, p2) in layout.pinky_ring_indices.pairs.iter() {
            if let Some(c1) = layout.char(p1)
                && let Some(c2) = layout.char(p2)
            {
                res += self.data.get_bigram_u([c1, c2]);
                res += self.data.get_bigram_u([c2, c1]);
            }
        }

        res * self.weights.pinky_ring_bigrams
    }

    fn stretch_score(&self, layout: &FastLayout) -> i64 {
        layout
            .stretch_indices
            .all_pairs
            .iter()
            .map(
                |BigramPair {
                     dist,
                     pair: PosPair(a, b),
                 }| {
                    let u1 = layout.keys[*a as usize];
                    let u2 = layout.keys[*b as usize];

                    self.data.get_stretch_weighted_bigram_u([u1, u2]) * dist
                },
            )
            .sum()
    }

    fn finger_usage(&self, layout: &FastLayout, finger: Finger) -> i64 {
        let usage = &layout.usage_indices;
        let skb_distance = self.weights.skb_distances[finger as usize];
        let positions = usage.get(finger).iter();
        positions
            .map(|&i| {
                let c = layout.keys[i];
                let cost = self.weights.press_cost(usage, finger as usize, i);
                cost * self.data.get_char_u(c)
                    + skb_distance * self.data.get_same_key_weighted_bigram_u(c)
            })
            .sum()
    }

    /// Computes the same-finger bigram penalty for a pair.
    pub fn pair_sfb(&self, layout: &FastLayout, bigram_pair: &BigramPair) -> i64 {
        let BigramPair {
            pair: PosPair(p1, p2),
            ..
        } = bigram_pair;

        if let Some(c1) = layout.char(*p1)
            && let Some(c2) = layout.char(*p2)
        {
            self.data.get_bigram_u([c1, c2]) + self.data.get_bigram_u([c2, c1])
        } else {
            0
        }
    }

    #[inline]
    /// Computes the finger speed penalty for a pair.
    pub fn pair_fspeed(&self, layout: &FastLayout, bigram_pair: &BigramPair) -> i64 {
        let BigramPair {
            pair: PosPair(p1, p2),
            dist,
        } = bigram_pair;

        if let Some(c1) = layout.char(*p1)
            && let Some(c2) = layout.char(*p2)
        {
            self.data.get_same_finger_weighted_bigram_u([c1, c2]) * dist
        } else {
            0
        }
    }

    #[inline]
    fn finger_fspeed(&self, layout: &FastLayout, finger: Finger) -> i64 {
        layout
            .fspeed_indices
            .get_finger(finger)
            .iter()
            .map(|pair| self.pair_fspeed(layout, pair))
            .sum()
    }

    /// Computes the stretch penalty including a specific pair.
    pub fn stretches_including_pair(&self, layout: &FastLayout, pair: &PosPair) -> i64 {
        layout
            .stretch_indices
            .per_key_pair
            .get(pair)
            .map(|pairs| {
                pairs
                    .iter()
                    .map(|pair| self.pair_stretch(layout, pair))
                    .sum()
            })
            .unwrap_or_default()
    }

    #[inline]
    /// Computes the stretch penalty for a specific bigram pair.
    pub fn pair_stretch(&self, layout: &FastLayout, pair: &BigramPair) -> i64 {
        let BigramPair {
            pair: PosPair(p1, p2),
            dist,
        } = pair;

        if let Some(c1) = layout.char(*p1)
            && let Some(c2) = layout.char(*p2)
        {
            self.data.get_stretch_weighted_bigram_u([c1, c2]) * dist
        } else {
            0
        }
    }

    /// Initializes the score cache for a layout ([`LayoutCache`]).
    pub fn initialize_cache(&self, layout: &FastLayout) -> LayoutCache {
        #[cfg(test)]
        ANALYZED_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let mut res = LayoutCache::default();

        for finger in Finger::FINGERS {
            res.usage[finger as usize] = self.finger_usage(layout, finger);
            res.fspeed[finger as usize] = self.finger_fspeed(layout, finger);
        }
        res.usage_total = res.usage.iter().sum();
        res.fspeed_total = res.fspeed.iter().sum();

        res.pinky_ring = self.pinky_ring_score(layout);

        res.stretch_total = self.stretch_score(layout);

        res.trigrams_total = self.trigram_score_iter(
            layout,
            self.data.gen_trigrams().iter().take(self.trigram_precision),
        ) + self.extra_presses_score;

        res
    }

    /// Scores a potential key swap using the cache. This does not update the cache, but instead
    /// uses the cache to calculate the potential new score quickly.
    pub fn score_swap_cached(
        &self,
        layout: &mut FastLayout,
        swap: &PosPair,
        cache: &LayoutCache,
    ) -> Option<i64> {
        #[cfg(test)]
        ANALYZED_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let PosPair(i1, i2) = *swap;

        {
            let (c1, c2) = (layout.char(i1)?, layout.char(i2)?);
            let (f1, f2) = (self.data.get_char_u(c1), self.data.get_char_u(c2));

            if i1 == i2 || c1 == c2 || (f1 == 0 && f2 == 0) {
                return None;
            }
        }

        layout.swap_pair(swap).unwrap();

        let f1 = layout.finger(i1)?;
        let f2 = layout.finger(i2)?;

        let fspeed_score = if f1 == f2 {
            let fspeed = self.finger_fspeed(layout, f1);

            cache.fspeed_total - cache.fspeed[f1 as usize] + fspeed
        } else {
            let fspeed1 = self.finger_fspeed(layout, f1);
            let fspeed2 = self.finger_fspeed(layout, f2);

            cache.fspeed_total - cache.fspeed[f1 as usize] - cache.fspeed[f2 as usize]
                + fspeed1
                + fspeed2
        };

        let usage_score = if f1 == f2 {
            let usage = self.finger_usage(layout, f1);
            cache.usage_total - cache.usage[f1 as usize] + usage
        } else {
            let usage1 = self.finger_usage(layout, f1);
            let usage2 = self.finger_usage(layout, f2);
            cache.usage_total - cache.usage[f1 as usize] - cache.usage[f2 as usize]
                + usage1
                + usage2
        };

        let pinky_ring_score = if layout.pinky_ring_indices.affects_pinky_ring(*swap) {
            self.pinky_ring_score(layout)
        } else {
            cache.pinky_ring
        };

        let (stretch_score, trigrams_score) = {
            let stretch_new = self.stretches_including_pair(layout, swap);
            let trigrams_end = self.trigram_char_score(layout, swap);

            layout.swap_pair(swap);

            let stretch_old = self.stretches_including_pair(layout, swap);
            let trigrams_start = self.trigram_char_score(layout, swap);

            let stretch_score = cache.stretch_total - stretch_old + stretch_new;
            let trigrams_score = cache.trigrams_total - trigrams_start + trigrams_end;

            (stretch_score, trigrams_score)
        };

        Some(trigrams_score + pinky_ring_score + stretch_score + usage_score + fspeed_score)
    }

    /// Accepts a swap and updates the cache according to the new score.
    pub fn accept_swap(
        &self,
        layout: &mut FastLayout,
        swap: &PosPair,
        cache: &mut LayoutCache,
    ) -> Option<i64> {
        let PosPair(i1, i2) = *swap;

        {
            let (c1, c2) = (layout.char(i1)?, layout.char(i2)?);
            let (f1, f2) = (self.data.get_char_u(c1), self.data.get_char_u(c2));

            if i1 == i2 || c1 == c2 || (f1 == 0 && f2 == 0) {
                return None;
            }
        }

        let stretch_start = self.stretches_including_pair(layout, swap);
        let trigrams_start = self.trigram_char_score(layout, swap);

        layout.swap_pair(swap).unwrap();

        let f1 = layout.finger(i1)?;
        let f2 = layout.finger(i2)?;

        cache.fspeed_total = if f1 == f2 {
            let fspeed = self.finger_fspeed(layout, f1);
            let total = cache.fspeed_total - cache.fspeed[f1 as usize] + fspeed;

            cache.fspeed[f1 as usize] = fspeed;

            total
        } else {
            let fspeed1 = self.finger_fspeed(layout, f1);
            let fspeed2 = self.finger_fspeed(layout, f2);
            let total = cache.fspeed_total - cache.fspeed[f1 as usize] - cache.fspeed[f2 as usize]
                + fspeed1
                + fspeed2;

            cache.fspeed[f1 as usize] = fspeed1;
            cache.fspeed[f2 as usize] = fspeed2;

            total
        };

        cache.usage_total = if f1 == f2 {
            let usage = self.finger_usage(layout, f1);
            let total = cache.usage_total - cache.usage[f1 as usize] + usage;

            cache.usage[f1 as usize] = usage;

            total
        } else {
            let usage1 = self.finger_usage(layout, f1);
            let usage2 = self.finger_usage(layout, f2);
            let total = cache.usage_total - cache.usage[f1 as usize] - cache.usage[f2 as usize]
                + usage1
                + usage2;

            cache.usage[f1 as usize] = usage1;
            cache.usage[f2 as usize] = usage2;

            total
        };

        let stretch_end = self.stretches_including_pair(layout, swap);
        let trigrams_end = self.trigram_char_score(layout, swap);

        cache.stretch_total = cache.stretch_total - stretch_start + stretch_end;
        cache.trigrams_total = cache.trigrams_total - trigrams_start + trigrams_end;

        if layout.pinky_ring_indices.affects_pinky_ring(*swap) {
            cache.pinky_ring = self.pinky_ring_score(layout);
        }

        Some(cache.total_score())
    }

    /// Finds the best possible swap using the cache. This uses the `.possible_swaps` field on
    /// the [`FastLayout`] that is put in. It returns the swap and the new score if it did find a
    /// swap that was better.
    pub fn best_swap_cached(
        &self,
        layout: &mut FastLayout,
        cache: &LayoutCache,
        possible_swaps: &[PosPair],
        current_best_score: Option<i64>,
    ) -> (Option<PosPair>, i64) {
        let mut best_score = current_best_score.unwrap_or(SMALLEST_SCORE);
        let mut best_swap: Option<PosPair> = None;

        for swap in possible_swaps {
            if let Some(score) = self.score_swap_cached(layout, swap, cache)
                && score > best_score
            {
                best_score = score;
                best_swap = Some(*swap);
            }
        }

        (best_swap, best_score)
    }

    /// Greedily applies the best available swap until no swap improves the score,
    /// or `max_swaps` swaps have been applied. The layout and cache are updated in place.
    /// `cache` must have been created from `layout` via [`Self::initialize_cache`] (or kept in sync through [`Self::accept_swap`]).
    /// A `max_swaps` of 0 is treated as unlimited.
    pub fn climb(
        &self,
        layout: &mut FastLayout,
        cache: &mut LayoutCache,
        possible_swaps: &[PosPair],
        mut max_swaps: usize,
    ) {
        if max_swaps == 0 {
            max_swaps = usize::MAX;
        }

        let mut current_best_score = SMALLEST_SCORE;

        while let (Some(best_swap), new_score) =
            self.best_swap_cached(layout, cache, possible_swaps, Some(current_best_score))
        {
            current_best_score = new_score;
            let accepted_score = self.accept_swap(layout, &best_swap, cache);
            debug_assert_eq!(Some(current_best_score), accepted_score);

            max_swaps -= 1;
            if max_swaps == 0 {
                return;
            }
        }
    }

    fn optimize(&self, mut layout: FastLayout) -> FastLayout {
        let possible_swaps = std::mem::take(&mut layout.possible_swaps);
        let (mut climber, mut position) = Climber::new(self, layout);

        climber.climb(&mut position, &possible_swaps.to_vec().into(), 200);

        let mut layout = climber.into_layout(position);
        layout.possible_swaps = possible_swaps;
        layout
    }

    /// Generates an optimized layout starting from a basis.
    pub fn generate(&self, basis: &FastLayout) -> FastLayout {
        self.generate_with_pins(basis, &[])
    }

    /// Generates an optimized layout keeping specific keys pinned to specific positions, starting
    /// from a basis. The finger map, number of keys and their contents and such are used to create
    /// the new layout. Returns the optimized [`FastLayout`].
    pub fn generate_with_pins(&self, based_on: &FastLayout, pins: &[usize]) -> FastLayout {
        self.generate_seeded(based_on, pins, random_seed())
    }

    /// [`Self::generate_with_pins`] with a given seed. The same seed always gives the same layout.
    pub fn generate_seeded(&self, based_on: &FastLayout, pins: &[usize], seed: u64) -> FastLayout {
        let mut layout = based_on.clone();

        if !pins.is_empty() {
            layout.possible_swaps = engine::filtered_swaps(&layout, pins).into();
        }

        self.optimize(layout.random_with_pins_from(pins, &mut WyRand::new_seed(seed)))
    }

    /// Generates multiple optimized layouts in parallel. Returns the
    /// [`ParallelIterator`](rayon::prelude::ParallelIterator) that yields those optimized layouts.
    pub fn generate_n_iter<'a>(
        &'a self,
        amount: usize,
        based_on: &FastLayout,
    ) -> impl ParallelIterator<Item = FastLayout> + 'a {
        self.generate_n_with_pins_iter(amount, based_on, &[])
    }

    /// Generates multiple optimized layouts in parallel with pinned keys. Returns the
    /// [`ParallelIterator`](rayon::prelude::ParallelIterator) that yields those optimized layouts.
    pub fn generate_n_with_pins_iter<'a>(
        &'a self,
        amount: usize,
        based_on: &FastLayout,
        pins: &'a [usize],
    ) -> impl ParallelIterator<Item = FastLayout> + 'a {
        let mut layout = based_on.clone();

        if !pins.is_empty() {
            layout.possible_swaps = engine::filtered_swaps(&layout, pins).into();
        }

        (0..amount)
            .into_par_iter()
            .map(move |_| self.optimize(layout.random_with_pins(pins)))
    }
}

/// The [`Engine`](engine::Engine) trait implemented by all search algorithms.
pub mod engine;

/// The baseline hill climbing search algorithm.
pub mod hill_climber;

/// Simulated annealing search algorithm.
pub mod annealing;

/// Iterated local search algorithm.
pub mod ils;

/// Late acceptance hill climbing search algorithm.
pub mod lahc;

/// Depth-2 swap search algorithm.
pub mod depth;

/// Searches for magic rules and key positions at the same time.
pub mod magic_search;

pub mod search;

mod climber;
mod rule_index;
mod swap_gains;
mod swap_table;
mod trigram_counts;
mod visited;

mod obsolete;

#[cfg(test)]
pub(crate) mod test_util;

#[cfg(test)]
mod tests {
    use super::*;

    use once_cell::sync::Lazy;
    use rayon::iter::ParallelIterator;
    use std::{collections::HashSet, path::PathBuf, sync::atomic::Ordering};

    static GEN: Lazy<Oxeylyzer> = Lazy::new(|| {
        let base = PathBuf::from(concat!(std::env!("CARGO_MANIFEST_DIR"), "/.."));
        let config = Config::with_loaded_weights(base.join("config.toml")).unwrap();
        let data = Data::load(base.join(&config.corpus)).unwrap();

        Oxeylyzer::new(data, config)
    });

    static QWERTY: Lazy<FastLayout> = Lazy::new(|| {
        let dof_str = r#"
            {
                "name": "Qwerty",
                "board": "ansi",
                "layers": {
                    "main": [
                        "q w e r t  y u i o p",
                        "a s d f g  h j k l ;",
                        "z x c v b  n m , . /"
                    ]
                },
                "fingering": "traditional"
            }
        "#;

        let layout = serde_json::from_str::<Layout>(dof_str).unwrap();

        GEN.fast_layout(&layout, &[])
    });

    #[test]
    fn per_char_trigrams_symmetry() {
        let per_chars = |maybe_pc: Option<&Box<[_]>>| {
            maybe_pc
                .cloned()
                .unwrap_or_else(|| Box::new([]))
                .into_iter()
                .collect::<Vec<_>>()
        };

        let chars = GEN
            .per_char_trigrams
            .keys()
            .flatten()
            .copied()
            .collect::<HashSet<_>>();

        chars
            .iter()
            .copied()
            .cartesian_product(chars.iter().copied())
            .for_each(|(c1, c2)| {
                let bg = per_chars(GEN.per_char_trigrams.get(&[c1, c2]));
                let rv = per_chars(GEN.per_char_trigrams.get(&[c2, c1]));

                let bg_hs = bg.iter().copied().collect::<HashSet<_>>();
                let rv_hs = rv.iter().copied().collect::<HashSet<_>>();

                assert_eq!(bg.len(), bg_hs.len());
                assert_eq!(rv.len(), rv_hs.len());

                assert_eq!(bg_hs, rv_hs);
            });
    }

    #[test]
    fn trigram_precision_uses_the_most_frequent() {
        let mut counts = GEN.data.trigrams().to_vec();
        counts.sort_unstable_by(|a, b| b.cmp(a));

        let used = GEN.data.gen_trigrams().iter().take(GEN.trigram_precision);
        assert!(
            used.map(|(_, count)| count)
                .eq(&counts[..GEN.trigram_precision])
        );
    }

    #[test]
    fn generate() {
        let qwerty = QWERTY.clone();

        time_this::time!(GEN.generate_n_iter(100, &qwerty).collect::<Vec<_>>());

        println!("{}", ANALYZED_COUNT.load(Ordering::Relaxed));
    }

    #[allow(dead_code)]
    fn fspeed_per_pair() {
        for BigramPair { pair, dist } in &QWERTY.fspeed_indices.all {
            println!(
                "({}, {}) <-> ({}, {}): {dist}",
                pair.0 % 10,
                pair.0 / 10,
                pair.1 % 10,
                pair.1 / 10
            );
        }
    }

    #[test]
    fn cached_totals() {
        let mut qwerty = QWERTY.clone();
        let mut cache = GEN.initialize_cache(&qwerty);

        for swap in QWERTY
            .possible_swaps
            .iter()
            .permutations(2)
            .flatten()
            .take(25_000)
        {
            let accepted_score = GEN.accept_swap(&mut qwerty, swap, &mut cache);

            assert_eq!(cache.usage_total, GEN.usage_score(&qwerty));
            assert_eq!(cache.fspeed_total, GEN.fspeed_score(&qwerty));
            assert_eq!(cache.stretch_total, GEN.stretch_score(&qwerty));
            assert_eq!(
                cache.trigrams_total,
                GEN.trigram_score_iter(
                    &qwerty,
                    GEN.data.gen_trigrams().iter().take(GEN.trigram_precision)
                )
            );
            assert_eq!(cache.pinky_ring, GEN.pinky_ring_score(&qwerty));
            assert_eq!(
                cache.total_score(),
                GEN.score_with_precision(&qwerty, GEN.trigram_precision)
            );
            assert_eq!(Some(cache.total_score()), accepted_score);
            assert_eq!(GEN.initialize_cache(&qwerty), cache);
        }
    }

    #[test]
    fn cached_totals_with_rules() {
        use nanorand::Rng;

        for (analyzer, opal) in [
            (test_util::magic_analyzer(), test_util::opal()),
            (test_util::adaptive_analyzer(), test_util::opal_adaptive()),
            // Rules this analyzer doesn't have, so with keys it doesn't know
            (test_util::monkeyracer_analyzer(), test_util::opal()),
        ] {
            let mut layout = analyzer.fast_layout(&opal, &[]);
            let mut cache = analyzer.initialize_cache(&layout);
            let swaps = layout.possible_swaps.clone();
            let mut rng = WyRand::new_seed(1);

            for _ in 0..2_000 {
                let swap = swaps[rng.generate_range(0..swaps.len())];
                let predicted = analyzer.score_swap_cached(&mut layout, &swap, &cache);
                let accepted = analyzer.accept_swap(&mut layout, &swap, &mut cache);

                assert_eq!(predicted, accepted);
                assert_eq!(cache, analyzer.initialize_cache(&layout));
                assert_eq!(
                    cache.total_score(),
                    analyzer.score_with_precision(&layout, analyzer.trigram_precision)
                );
            }
        }
    }

    #[test]
    fn same_key_bigrams_cost_as_much_as_a_distance_of_1() {
        let base = PathBuf::from(concat!(std::env!("CARGO_MANIFEST_DIR"), "/.."));
        let mut config = Config::with_loaded_weights(base.join("config.toml")).unwrap();
        config.weights.skbs = 0.0;
        let data = Data::load(base.join(&config.corpus)).unwrap();
        let without = Oxeylyzer::new(data, config);

        let weights = &GEN.config_weights;
        assert_eq!(weights.skbs, weights.sfbs);
        let ratio = weights.sfs / weights.sfbs;
        let cost = |c: u8| {
            let i = c as usize * GEN.data.len() + c as usize;
            let [b, s, s2, s3] = GEN.data.pair_counts(i).map(|count| count as f64);
            let count = b + s * ratio + s2 * ratio.powi(2) + s3 * ratio.powi(3);
            count * weights.sfbs * 100.0
        };

        let added = |layout: &FastLayout| (GEN.score(layout) - without.score(layout)) as f64;
        let [f, a] = ['f', 'a'].map(|c| GEN.mapping.get_u(c));
        let position = |c: u8| QWERTY.keys.iter().position(|key| *key == c).unwrap() as u8;
        let mut swapped = QWERTY.clone();
        swapped.swap_pair(&PosPair(position(f), position(a)));

        // From index to pinky, and the other way around
        let pinky_penalty = weights.finger_weights.li / weights.finger_weights.lp - 1.0;
        let expected = (cost(f) - cost(a)) * pinky_penalty;
        let actual = added(&swapped) - added(&QWERTY);
        assert!(
            (actual / expected - 1.0).abs() < 0.01,
            "{actual} {expected}"
        );

        let [stats, other] = [&GEN, &without].map(|analyzer| analyzer.get_layout_stats(&QWERTY));
        assert_eq!(stats.sfb, other.sfb);
        assert_eq!(stats.fspeed, other.fspeed);
        let repeats = QWERTY.keys.iter().map(|&c| GEN.data.get_bigram_u([c, c]));
        let repeats = repeats.sum::<i64>() as f64 / GEN.data.bigram_total as f64;
        assert_eq!(stats.skb, repeats * 100.0);
    }

    #[test]
    fn best_found_swap() {
        let mut qwerty = QWERTY.clone();
        let cache = GEN.initialize_cache(&qwerty);

        if let (Some(best_swap_normal), best_score_normal) =
            GEN.best_swap(&mut qwerty, None, &QWERTY.possible_swaps)
            && let (Some(best_swap_cached), best_score_cached) =
                GEN.best_swap_cached(&mut qwerty, &cache, &QWERTY.possible_swaps, None)
        {
            if best_score_normal == best_score_cached {
                assert_eq!(best_swap_normal, best_swap_cached);
            } else {
                println!("scores not the same")
            }
        }
    }

    #[test]
    fn score_swaps_no_accept() {
        let base = QWERTY.clone();
        let mut qwerty = base.clone();
        let cache = GEN.initialize_cache(&qwerty);

        for (i, swap) in QWERTY.possible_swaps.iter().enumerate() {
            let score_normal = GEN.score_swap(&mut qwerty, swap);
            let maybe_score_cached = GEN.score_swap_cached(&mut qwerty, swap, &cache);

            assert_eq!(base, qwerty);

            if let Some(score_cached) = maybe_score_cached {
                assert!(
                    score_cached == SMALLEST_SCORE + 1000 || score_normal == score_cached,
                    "failed on iteration {i} for {}",
                    QWERTY.possible_swaps[i]
                );
            }
        }
    }

    #[test]
    fn climb_reaches_local_optimum() {
        let mut layout = QWERTY.random();
        let mut cache = GEN.initialize_cache(&layout);
        let possible_swaps = layout.possible_swaps.clone();

        GEN.climb(&mut layout, &mut cache, &possible_swaps, 200);

        // a full greedy climb must end where no single swap improves the score
        let (swap, _) = GEN.best_swap_cached(
            &mut layout,
            &cache,
            &possible_swaps,
            Some(cache.total_score()),
        );
        assert!(swap.is_none());

        // and the cache must still be consistent
        assert_eq!(cache, GEN.initialize_cache(&layout));
    }

    #[test]
    fn optimize_qwerty() {
        let qwerty = QWERTY.clone();

        let optimized_normal = GEN.optimize_normal_no_cols(qwerty.clone());
        let normal_score = GEN.score_with_precision(&optimized_normal, GEN.trigram_precision);

        let qwerty_for_cached = QWERTY.clone();

        let optimized_cached = GEN.optimize(qwerty_for_cached);
        let cached_score = GEN.initialize_cache(&optimized_cached).total_score();

        assert_eq!(normal_score, cached_score);
        assert_eq!(optimized_cached.layout_str(), optimized_normal.layout_str());
        // println!("{qwerty_for_cached}");
    }

    #[test]
    fn optimize_random_layouts() {
        for i in 0..5 {
            let layout = QWERTY.random();
            let layout_for_cached = layout.clone();

            let optimized_normal = GEN.optimize_normal_no_cols(layout);
            let normal_score = GEN.score_with_precision(&optimized_normal, GEN.trigram_precision);

            let optimized_cached = GEN.optimize(layout_for_cached);
            let cached_score = GEN.initialize_cache(&optimized_cached).total_score();

            assert_eq!(
                optimized_cached.layout_str(),
                optimized_normal.layout_str(),
                "i: {i}",
            );
            assert_eq!(normal_score, cached_score, "i: {i}");
        }
    }
}
