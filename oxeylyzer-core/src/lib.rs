//! Core logic for the oxeylyzer keyboard layout analyzer.
//!
//! This crate provides the necessary tools to analyze and generate keyboard layouts,
//! including data structures for bigrams, trigrams, and layout evaluation.

#![warn(missing_docs)]

pub mod adaptive;
/// Data structures for analyzing layout performance.
pub mod analyzer_data;
/// Mapping between characters and internal byte representations.
pub mod char_mapping;
pub mod chiral;
pub mod context_ngrams;
/// Tools for cleaning and processing corpus data.
pub mod corpus_cleaner;
/// Basic data structures for corpus information.
pub mod data;
pub mod dead;
/// Fast layout representation for optimization.
pub mod fast_layout;
/// Layout generation algorithms.
pub mod generate;
/// Layout representation and evaluation.
pub mod layout;
pub mod magic;
pub mod rule_usage;
/// Trigram pattern analysis.
pub mod trigram_patterns;
/// Miscellaneous utility functions.
pub mod utility;
/// Weights for different layout metrics.
pub mod weights;

use std::path::{Path, PathBuf};

pub use rayon;
pub use serde;

use thiserror::Error;

/// Character used to replace unknown or invalid characters in a corpus.
pub const REPLACEMENT_CHAR: char = char::REPLACEMENT_CHARACTER;
/// Internal representation of a space character.
pub const SPACE_CHAR: char = '␣';
/// Internal representation of a shift key press.
pub const SHIFT_CHAR: char = '⇑';
/// Internal representation of a repeat key.
pub const REPEAT_KEY: char = '↻';

/// Errors that can occur within the oxeylyzer-core crate.
#[derive(Debug, Error)]
pub enum OxeylyzerError {
    /// Encountered a bigram that does not have a length of 2.
    #[error("Bigrams should contain 2 characters, bigram with length {0} encountered.")]
    InvalidBigramLength(usize),
    /// Encountered a trigram that does not have a length of 3.
    #[error("Trigrams should contain 3 characters, trigram with length {0} encountered.")]
    InvalidTrigramLength(usize),
    /// Failed to initialize the file chunker for corpus processing.
    #[error("Failed to create a file chunker")]
    ChunkerInitError,
    /// Failed to split the corpus into valid chunks.
    #[error("Failed to create appropriate chunks")]
    ChunkerChunkError,
    /// The provided path is not a file or directory.
    #[error("Path must be either a directory or a file, '{}' is neither", .0.display())]
    NotAFile(PathBuf),
    /// The specified path does not exist on the file system.
    #[error("Cannot load data for '{}' as it does not exist.", .0.display())]
    PathDoesNotExist(PathBuf),
    /// No name was provided for the corpus data.
    #[error("Specifying a name for the corpus is required")]
    MissingDataName,
    /// Could not serialize the processed data to JSON.
    #[error("Failed to serialize data for language '{0}'")]
    CouldNotSerializeData(String),
    /// The corpus output path is invalid (usually missing .json extension).
    #[error("Corpus path '{}' is invalid as it does not end in a (.json) file.", .0.display())]
    InvalidCorpusPath(PathBuf),
    /// A magic rule isn't one character to one character.
    #[error(
        "Magic key '{label}' has the rule '{from}' -> '{to}', but only rules with exactly one \
        leading character and one output character are supported."
    )]
    UnsupportedMagicRule {
        /// The magic key.
        label: String,
        /// The leading characters of the rule.
        from: String,
        /// The output of the rule.
        to: String,
    },
    /// The adaptive swaps don't come after exactly one character.
    #[error(
        "Adaptive swaps after '{0}' are not supported, there has to be exactly one leading \
        character."
    )]
    UnsupportedAdaptiveSwap(String),
    /// Two magic keys can type the same character in the same place.
    #[error(
        "Magic keys '{}' and '{}' both have the rule '{from}' -> '{to}', so it's unclear which one \
        should be used.",
        .labels[0], .labels[1]
    )]
    AmbiguousMagicRule {
        /// The two magic keys.
        labels: [String; 2],
        /// The leading character of the rule.
        from: char,
        /// The output of the rule.
        to: char,
    },
    /// A layout has more magic keys than there are characters for.
    #[error("Layouts can have at most {max} magic keys, found {0}.", max = magic::MAGIC_CHARS.len())]
    TooManyMagicKeys(usize),
    /// A layout has more dead keys than there are characters for.
    #[error("Layouts can have at most {max} dead keys, found {0}.", max = dead::DEAD_CHARS.len())]
    TooManyDeadKeys(usize),
    /// Two sequences with a dead key type the same character and are equally short.
    #[error(
        "'{output}' can be typed with both '{}' and '{}', so it's unclear which one should be used.",
        .sequences[0], .sequences[1]
    )]
    AmbiguousDeadKey {
        /// What both sequences type.
        output: char,
        /// The keys of both sequences.
        sequences: [String; 2],
    },
    /// Dead keys together with something that doesn't support them.
    #[error("Dead keys can't be used together with {0} yet.")]
    UnsupportedWithDeadKeys(&'static str),
    /// The corpus or layout uses a character that represents a magic or dead key.
    #[error(
        "'{0}' is used to represent a magic or dead key, so it can't be a normal character as well."
    )]
    ReservedCharacter(char),
    /// The corpus is too large to search for magic rules with.
    #[error("The corpus is too large to search for magic rules with.")]
    CorpusTooLarge,
    /// A layout has multiple keys for the same character, which the rule search doesn't support.
    #[error("Searching for magic rules needs a layout with only one key for '{0}'.")]
    RepeatedKey(char),
    /// The layout has no magic key to search rules for.
    #[error("This layout has no magic key to search rules for. Add one to its .dof as `&name`.")]
    NoMagicKeys,
    /// The data of these languages is too old to analyze magic keys with.
    #[error(
        "The data for language '{}' doesn't contain what is needed to analyze magic keys, \
        adaptive swaps and dead keys. \
        Run `load {}` to generate it again from the corpus.",
        .0.join("' and '"), .0.join("` and `load ")
    )]
    MissingContextNgrams(Vec<String>),
    /// The share of a language in a mix is too low or too high.
    #[error("The share of '{0}' has to be above 0 and at most {max}, not {1}.", max = data::mix::MAX_SHARE)]
    InvalidShare(String, f64),
    /// A language without any characters can't be part of a mix.
    #[error("The data for language '{0}' is empty.")]
    EmptyData(String),

    /// Wrapper for general anyhow errors.
    #[error("{0:#}")]
    AnyhowError(#[from] anyhow::Error),

    /// Wrapper for errors occurring in a WASM environment.
    #[cfg(target_arch = "wasm32")]
    #[error("{0}")]
    GlooError(#[from] gloo_net::Error),
}

/// Result type used throughout the oxeylyzer-core crate.
pub type Result<T> = std::result::Result<T, OxeylyzerError>;

/// Extension trait to provide context to Result types, converting foreign errors to [`OxeylyzerError`].
pub trait OxeylyzerResultExt<T> {
    /// Adds a path as context to the error.
    fn path_context<P: AsRef<Path>>(self, path: P) -> Result<T>;

    /// Adds a string as context to the error.
    fn str_context<S: ToString>(self, s: S) -> Result<T>;
}

impl<T, E> OxeylyzerResultExt<T> for std::result::Result<T, E>
where
    E: std::error::Error + Send + Sync + 'static,
{
    fn path_context<P: AsRef<Path>>(self, path: P) -> Result<T> {
        use anyhow::Context;

        self.context(path.as_ref().display().to_string())
            .map_err(OxeylyzerError::AnyhowError)
    }

    fn str_context<S: ToString>(self, s: S) -> Result<T> {
        use anyhow::Context;

        self.context(s.to_string())
            .map_err(OxeylyzerError::AnyhowError)
    }
}
