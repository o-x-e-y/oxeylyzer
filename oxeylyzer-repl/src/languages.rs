//! Loading, mixing and making language data.

use std::path::{Path, PathBuf};

use itertools::Itertools;
use oxeylyzer_core::OxeylyzerResultExt;
use oxeylyzer_core::data::{Data, mix::MAX_SHARE};

use crate::repl::{ReplError, Result};

/// Languages with their share, like `italian:70`. Only a language on its own can go without one.
pub fn parse_languages(languages: &[String]) -> Result<Vec<(String, f64)>> {
    if let [language] = languages
        && !language.contains(':')
    {
        return Ok(vec![(language.clone(), 1.0)]);
    }

    let languages = languages
        .iter()
        .map(|language| {
            let (name, share) = language
                .rsplit_once(':')
                .ok_or_else(|| ReplError::MissingShare(language.clone()))?;
            match share.parse::<f64>() {
                Ok(share) if share > 0.0 && share <= MAX_SHARE => Ok((name.to_string(), share)),
                _ => Err(ReplError::InvalidShare(language.clone())),
            }
        })
        .collect::<Result<Vec<_>>>()?;

    match languages.iter().map(|(name, _)| name).duplicates().next() {
        Some(name) => Err(ReplError::RepeatedLanguage(name.clone())),
        None => Ok(languages),
    }
}

/// The data of a language, or a mix if there is more than one.
pub fn load_languages(folder: &Path, languages: &[(String, f64)]) -> Result<Data> {
    let load = |language: &String| Data::load(folder.join(language).with_extension("json"));

    if let [(language, _)] = languages {
        return Ok(load(language)?);
    }

    let languages = languages
        .iter()
        .map(|(language, share)| {
            let data = Data {
                name: language.clone(),
                ..load(language)?
            };
            Ok((data, *share))
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(Data::mix(&languages)?)
}

/// The names of the languages, with their percentages if there is more than one.
pub fn describe_languages(languages: &[(String, f64)]) -> String {
    if let [(language, _)] = languages {
        return language.clone();
    }

    let total = languages.iter().map(|(_, share)| share).sum::<f64>();
    languages
        .iter()
        .map(|(language, share)| format!("{language} ({:.1}%)", share / total * 100.0))
        .join(", ")
}

/// Saves a mix as a language of its own.
pub fn save_mix(folder: &Path, languages: &[(String, f64)], name: &str) -> Result<Data> {
    if languages.len() < 2 {
        return Err(ReplError::NoMixToSave);
    }
    // Everything after a `.` is left out of the file name
    if name.contains([':', '.', '/', '\\']) {
        return Err(ReplError::InvalidLanguageName(name.to_string()));
    }
    // These are the same file on Windows and macOS
    if languages.iter().any(|(l, _)| l.eq_ignore_ascii_case(name)) {
        return Err(ReplError::MixReplacesLanguage(name.to_string()));
    }

    let mix = Data {
        name: name.to_string(),
        ..load_languages(folder, languages)?
    };
    mix.save(folder)?;

    Ok(mix)
}

/// Every corpus config that matches the pattern, with the name of its language.
pub fn corpus_configs(pattern: &Path) -> Result<Vec<(String, PathBuf)>> {
    let paths = glob::glob(&pattern.to_string_lossy()).path_context(pattern)?;

    Ok(paths
        .flat_map(|path| path.inspect_err(|e| eprintln!("{e}")))
        .filter_map(|path| Some((path.file_stem()?.to_string_lossy().into_owned(), path)))
        .collect())
}
