use std::fs;
use std::io::{Cursor, Read, Seek};
use std::path::Path;

use oxeylyzer_core::data::Data;
use serde_json::Value;
use zip::ZipArchive;

use crate::ResourceError;

/// The commit on the `data-files` branch with the data for this version. Existing installs update
/// their language data when this changes.
const DATA_COMMIT: &str = "1484604cab88022c89cdd8c9021b2f11369adf00";
const VERSION_FILE: &str = ".data-version";

/// The amount of characters in each `english` that was in the data files before it became a mix.
/// Both were made from the shai corpus.
const OLD_ENGLISH_TOTALS: [i64; 2] = [449763627, 449763611];

const ARCHIVE_URL: &str = "https://github.com/o-x-e-y/oxeylyzer/archive";

/// The folder that everything in the zip is in.
fn zip_folder() -> String {
    format!("oxeylyzer-{DATA_COMMIT}/")
}

pub enum DownloadProgress {
    Connecting,
    Downloading {
        bytes_done: u64,
        bytes_total: Option<u64>,
    },
    Extracting,
    Done,
}

pub fn is_downloaded(dest: &Path) -> bool {
    dest.join(VERSION_FILE).exists()
}

pub fn is_up_to_date(dest: &Path) -> bool {
    fs::read_to_string(dest.join(VERSION_FILE)).is_ok_and(|version| version == DATA_COMMIT)
}

pub fn download_and_extract<F>(dest: &Path, progress: F) -> Result<(), ResourceError>
where
    F: Fn(DownloadProgress) + Send + 'static,
{
    let mut archive = download(&progress)?;
    let folder = zip_folder();

    progress(DownloadProgress::Extracting);

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(extraction_error)?;

        let raw_name = file.name().to_string();
        let stripped = match raw_name.strip_prefix(&folder) {
            Some(s) => s,
            None => &raw_name,
        };
        if stripped.is_empty() {
            continue;
        }

        let out_path = dest.join(stripped);

        if file.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = fs::File::create(&out_path)?;
            std::io::copy(&mut file, &mut out)?;
        }
    }

    fs::write(dest.join(VERSION_FILE), DATA_COMMIT)?;

    progress(DownloadProgress::Done);
    Ok(())
}

/// Downloads the language data again, see [`update_language_data`] for what is replaced.
pub fn download_and_update<F>(dest: &Path, progress: F) -> Result<(), ResourceError>
where
    F: Fn(DownloadProgress) + Send + 'static,
{
    let mut archive = download(&progress)?;

    progress(DownloadProgress::Extracting);
    let added = update_language_data(&mut archive, &dest.join("static/language_data"))?;
    update_layouts(&mut archive, &dest.join("static/layouts"), &added)?;
    fs::write(dest.join(VERSION_FILE), DATA_COMMIT)?;

    progress(DownloadProgress::Done);
    Ok(())
}

/// Adds languages that aren't there yet, and replaces data that [`is_older_version`]. Everything else
/// could be made by the user, so that stays the same. Returns the languages that were added.
fn update_language_data<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    dir: &Path,
) -> Result<Vec<String>, ResourceError> {
    let prefix = format!("{}static/language_data/", zip_folder());
    let mut added = Vec::new();
    fs::create_dir_all(dir)?;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(extraction_error)?;
        let Some(name) = file.name().strip_prefix(&prefix).map(str::to_string) else {
            continue;
        };
        if !name.ends_with(".json") || name.contains(['/', '\\']) {
            continue;
        }

        let path = dir.join(&name);
        let new_path = dir.join(format!("{name}.new"));
        std::io::copy(&mut file, &mut fs::File::create(&new_path)?)?;

        if !path.exists() {
            added.extend(name.strip_suffix(".json").map(str::to_string));
        }
        if !path.exists() || is_older_version(&path, &new_path) {
            fs::rename(new_path, path)?;
        } else {
            fs::remove_file(new_path)?;
        }
    }

    Ok(added)
}

/// Replaces the layouts for these languages that had `*` as their accent key by the ones with a dead
/// key. Language data has either the accented letters or `*`, so the layouts have to match.
fn update_layouts<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    dir: &Path,
    languages: &[String],
) -> Result<(), ResourceError> {
    let prefix = format!("{}static/layouts/", zip_folder());

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(extraction_error)?;
        let Some((language, name)) = file
            .name()
            .strip_prefix(&prefix)
            .and_then(|path| path.split_once('/'))
            .map(|(language, name)| (language.to_string(), name.to_string()))
        else {
            continue;
        };
        if !languages.contains(&language) || name.contains(['/', '\\']) {
            continue;
        }

        let path = dir.join(language).join(name);
        let mut new = String::new();
        if let Ok(old) = fs::read_to_string(&path)
            && file.read_to_string(&mut new).is_ok()
            && is_same_with_accent_key(&old, &new)
        {
            fs::write(path, new)?;
        }
    }

    Ok(())
}

/// Whether `old` is the layout `new` with `*` in place of its dead keys.
fn is_same_with_accent_key(old: &str, new: &str) -> bool {
    let (Ok(old), Ok(mut new)) = (
        serde_json::from_str::<Value>(old),
        serde_json::from_str::<Value>(new),
    ) else {
        return false;
    };
    let Some(Value::Object(dead)) = new.as_object_mut().and_then(|new| new.remove("dead")) else {
        return false;
    };
    let rows = new["layers"]["main"].as_array_mut().into_iter().flatten();
    for row in rows {
        if let Value::String(row) = row {
            for label in dead.keys() {
                *row = row.replace(&format!("&{label}"), "*");
            }
        }
    }

    old == new
}

/// Whether `old` is the same corpus as `new`, but from before magic keys were supported, or the
/// `english` from before it was a mix.
fn is_older_version(old: &Path, new: &Path) -> bool {
    let (Ok(old), Ok(new)) = (Data::load(old), Data::load(new)) else {
        return false;
    };
    let is_old = |data: &Data| OLD_ENGLISH_TOTALS.contains(&data.char_total);
    if new.name == "english" && is_old(&old) && !is_old(&new) {
        return true;
    }

    // Counts depend a tiny bit on the number of CPU cores
    let is_same_total = (old.char_total - new.char_total).abs() <= new.char_total / 1_000_000;
    // All mixes have the same total
    let is_same_corpus = is_same_total
        && old.chars.iter().all(|(c, percentage)| {
            let new_percentage = new.get_char(*c).copied().unwrap_or(0.0);
            (percentage - new_percentage).abs() < 0.01
        });

    is_same_corpus && old.context_ngrams.is_none() && new.context_ngrams.is_some()
}

fn extraction_error(error: zip::result::ZipError) -> ResourceError {
    ResourceError::Extraction(error.to_string())
}

fn download(
    progress: impl Fn(DownloadProgress),
) -> Result<ZipArchive<Cursor<Vec<u8>>>, ResourceError> {
    progress(DownloadProgress::Connecting);

    let resp = ureq::get(&format!("{ARCHIVE_URL}/{DATA_COMMIT}.zip"))
        .call()
        .map_err(|e| ResourceError::Download(e.to_string()))?;

    let content_length = resp
        .header("content-length")
        .and_then(|v| v.parse::<u64>().ok());

    let mut body = Vec::new();
    let mut bytes_done: u64 = 0;
    let mut reader = resp.into_reader();
    let mut buf = [0u8; 16384];

    loop {
        let n = reader.read(&mut buf).map_err(ResourceError::Io)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
        bytes_done += n as u64;
        progress(DownloadProgress::Downloading {
            bytes_done,
            bytes_total: content_length,
        });
    }

    ZipArchive::new(Cursor::new(body)).map_err(extraction_error)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::*;

    #[test]
    fn updating_only_replaces_older_versions_of_the_same_corpus() {
        let root = std::env::temp_dir().join(format!("oxeylyzer-update-{}", std::process::id()));
        let [new, installed] = ["new", "installed"].map(|dir| root.join(dir));

        let save = |dir: &Path, name: &str, text: &str, has_context: bool| {
            let mut data = Data::from(text);
            data.name = name.to_string();
            if !has_context {
                data.context_ngrams = None;
            }
            data.save(dir).unwrap();
        };
        for name in ["old", "own", "current", "added"] {
            save(&new, name, "the quick brown fox", true);
        }
        save(&new, "unsupported", "the quick brown fox", false);
        save(&installed, "old", "the quick brown fox", false);
        save(&installed, "own", "jumps over the lazy dog", false);
        save(&installed, "current", "jumps over the lazy dog", true);
        save(&installed, "unsupported", "the quick brown fox", false);
        let read =
            |dir: &Path, name: &str| fs::read(dir.join(name).with_extension("json")).unwrap();
        let [own, current] = ["own", "current"].map(|name| read(&installed, name));

        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["old", "own", "current", "added", "unsupported"] {
            let path = format!("{}static/language_data/{name}.json", zip_folder());
            zip.start_file(path, SimpleFileOptions::default()).unwrap();
            zip.write_all(&read(&new, name)).unwrap();
        }
        let layout = format!("{}static/layouts/english/qwerty.dof", zip_folder());
        zip.start_file(layout, SimpleFileOptions::default())
            .unwrap();
        let mut archive = ZipArchive::new(zip.finish().unwrap()).unwrap();

        let languages = update_language_data(&mut archive, &installed).unwrap();
        assert_eq!(languages, ["added"]);

        for name in ["old", "added"] {
            assert_eq!(read(&installed, name), read(&new, name), "{name}");
        }
        assert_eq!(read(&installed, "own"), own);
        assert_eq!(read(&installed, "current"), current);
        assert_eq!(fs::read_dir(&installed).unwrap().count(), 5);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn accent_keys_become_dead_keys_together_with_new_data() {
        let root = std::env::temp_dir().join(format!("oxeylyzer-layouts-{}", std::process::id()));
        let layout = |keys: &str, dead: &str| {
            format!(r#"{{ "name": "x", "layers": {{ "main": ["{keys}", "a b"] }}{dead} }}"#)
        };
        let dead = r#", "dead": { "acc": { "a": "à" } }"#;
        let new = layout("q &acc w", dead);
        let installed = [
            ("added/old.dof", layout("q * w", "")),
            ("added/edited.dof", layout("* q w", "")),
            ("added/own-dead.dof", layout("q &acc w", ", \"dead\": {}")),
            ("added/broken.dof", "{".to_string()),
            ("known/old.dof", layout("q * w", "")),
        ];

        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, old) in &installed {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, old).unwrap();
            let path = format!("{}static/layouts/{name}", zip_folder());
            zip.start_file(path, SimpleFileOptions::default()).unwrap();
            zip.write_all(new.as_bytes()).unwrap();
        }
        let removed = format!("{}static/layouts/added/removed.dof", zip_folder());
        zip.start_file(removed, SimpleFileOptions::default())
            .unwrap();
        zip.write_all(new.as_bytes()).unwrap();
        let mut archive = ZipArchive::new(zip.finish().unwrap()).unwrap();

        update_layouts(&mut archive, &root, &["added".to_string()]).unwrap();

        for (name, old) in installed {
            let expected = if name == "added/old.dof" { &new } else { &old };
            assert_eq!(&fs::read_to_string(root.join(name)).unwrap(), expected);
        }
        assert!(!root.join("added/removed.dof").exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_the_old_english_is_replaced_by_the_mix() {
        let root = std::env::temp_dir().join(format!("oxeylyzer-english-{}", std::process::id()));
        let save = |dir: &str, name: &str, char_total: i64| {
            let data = Data {
                name: name.to_string(),
                char_total,
                ..Data::from("the quick brown fox")
            };
            data.save(root.join(dir)).unwrap();
            root.join(dir).join(name).with_extension("json")
        };

        let mix = save("new", "english", 1_000_000_000);
        for total in OLD_ENGLISH_TOTALS {
            let old = save("installed", "english", total);
            assert!(is_older_version(&old, &mix));
            assert!(!is_older_version(&old, &old));
        }
        for total in [449763612, 1_000_000_000] {
            assert!(!is_older_version(
                &save("installed", "english", total),
                &mix
            ));
        }
        let shai = save("installed", "shai", 449763611);
        assert!(!is_older_version(&shai, &save("new", "shai", 449763611)));
        assert!(!is_older_version(
            &shai,
            &save("new", "shai", 1_000_000_000)
        ));

        // Every mix has the same total
        let own = Data {
            name: "english".to_string(),
            char_total: 1_000_000_000,
            context_ngrams: None,
            ..Data::from("jumps over the lazy dog")
        };
        own.save(root.join("installed")).unwrap();
        let own = root.join("installed/english.json");
        assert!(!is_older_version(&own, &mix));

        fs::remove_dir_all(root).unwrap();
    }
}
