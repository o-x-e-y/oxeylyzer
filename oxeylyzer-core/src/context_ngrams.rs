//! N-gram counts that keep the character typed before each counted character.
//!
//! The key that types a character on a layout with magic keys depends only on that character and
//! the one before it. To rewrite an n-gram `(a, c)` into key presses you therefore need the pairs
//! `(p, a)` and `(q, c)`, where `p` and `q` are the characters directly before `a` and `c`.

use base64::{Engine, engine::general_purpose::STANDARD};
use fxhash::FxHashMap;
use itertools::Itertools;
use serde::{Deserialize, Serialize, de::Error as _};

use crate::REPLACEMENT_CHAR;

/// Counts of `[p, a, q, c]`, one map for each distance between `a` and `c`.
pub(crate) type ContextMaps = [FxHashMap<[char; 4], i64>; 3];

/// Counts of `[p, a, q, c]` for `a` and `c` being 2, 3 and 4 characters apart, where `p` directly
/// precedes `a` and `q` directly precedes `c`.
///
/// `p` and `q` are `REPLACEMENT_CHAR` when the corpus has no known character there, which includes
/// the start of the text. `a` and `c` are always known characters. At distance 2, `q` is the
/// character between `a` and `c`, so that table contains every trigram with its context.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Encoded", into = "Encoded")]
pub struct ContextNgrams {
    /// Characters the entries refer to. The first one is always `REPLACEMENT_CHAR`.
    chars: Vec<char>,
    /// Entries sorted by index, for distance 2, 3 and 4.
    counts: [Vec<([u16; 4], i64)>; 3],
}

impl ContextNgrams {
    pub(crate) fn new(maps: ContextMaps) -> Self {
        let chars = std::iter::once(REPLACEMENT_CHAR)
            .chain(
                maps.iter()
                    .flat_map(|m| m.keys().flatten().copied())
                    .filter(|&c| c != REPLACEMENT_CHAR)
                    .unique()
                    .sorted_unstable(),
            )
            .collect::<Vec<_>>();

        let index = chars
            .iter()
            .zip(0u16..)
            .map(|(&c, i)| (c, i))
            .collect::<FxHashMap<_, _>>();

        let counts = maps.map(|map| {
            let mut entries = map
                .into_iter()
                .map(|(cs, count)| (cs.map(|c| index[&c]), count))
                .collect::<Vec<_>>();
            entries.sort_unstable();
            entries
        });

        Self { chars, counts }
    }

    /// The characters that entries of [`Self::counts`] index into.
    pub fn chars(&self) -> &[char] {
        &self.chars
    }

    /// Entries `[p, a, q, c]` with their count, for `a` and `c` being `distance` characters apart.
    ///
    /// # Panics
    /// If `distance` is not 2, 3 or 4.
    pub fn counts(&self, distance: usize) -> &[([u16; 4], i64)] {
        &self.counts[distance - 2]
    }
}

/// How [`ContextNgrams`] are stored. There are millions of entries, so each table is a base64 string
/// of varints: the gap to the previous entry's index, followed by the count.
#[derive(Serialize, Deserialize)]
struct Encoded {
    chars: String,
    distance2: String,
    distance3: String,
    distance4: String,
}

impl From<ContextNgrams> for Encoded {
    fn from(ngrams: ContextNgrams) -> Self {
        let len = ngrams.chars.len() as u64;
        let [distance2, distance3, distance4] = ngrams.counts.map(|t| encode(&t, len));

        Self {
            chars: ngrams.chars.into_iter().skip(1).collect(),
            distance2,
            distance3,
            distance4,
        }
    }
}

impl TryFrom<Encoded> for ContextNgrams {
    type Error = serde_json::Error;

    fn try_from(encoded: Encoded) -> Result<Self, Self::Error> {
        let chars = std::iter::once(REPLACEMENT_CHAR)
            .chain(encoded.chars.chars())
            .collect::<Vec<_>>();
        let len = chars.len() as u64;

        let table = |s: &str| {
            decode(s, len).ok_or_else(|| serde_json::Error::custom("invalid context n-gram table"))
        };

        Ok(Self {
            counts: [
                table(&encoded.distance2)?,
                table(&encoded.distance3)?,
                table(&encoded.distance4)?,
            ],
            chars,
        })
    }
}

fn encode(entries: &[([u16; 4], i64)], len: u64) -> String {
    let mut bytes = Vec::with_capacity(entries.len() * 3);
    let mut previous = 0;

    for (chars, count) in entries {
        let index = chars.iter().fold(0, |i, &c| i * len + c as u64);
        push_varint(&mut bytes, index - previous);
        push_varint(&mut bytes, *count as u64);
        previous = index;
    }

    STANDARD.encode(bytes)
}

fn decode(s: &str, len: u64) -> Option<Vec<([u16; 4], i64)>> {
    let bytes = STANDARD.decode(s).ok()?;
    let mut bytes = bytes.as_slice();
    let mut entries = Vec::with_capacity(bytes.len() / 3);
    let mut index = 0u64;

    while !bytes.is_empty() {
        index = index.checked_add(take_varint(&mut bytes)?)?;
        let count = i64::try_from(take_varint(&mut bytes)?).ok()?;

        let mut rest = index;
        let mut chars = [0; 4];
        for c in chars.iter_mut().rev() {
            *c = (rest % len) as u16;
            rest /= len;
        }
        if rest != 0 {
            return None;
        }

        entries.push((chars, count));
    }

    Some(entries)
}

fn push_varint(bytes: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn take_varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;

    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Data;

    fn context(data: &Data, distance: usize, ngram: &str) -> i64 {
        let ngrams = data.context_ngrams.as_ref().unwrap();
        let index = |c| ngrams.chars().iter().position(|&o| o == c);
        let wanted = ngram.chars().map(index).collect::<Vec<_>>();

        ngrams
            .counts(distance)
            .iter()
            .filter(|(cs, _)| cs.iter().zip(&wanted).all(|(&c, w)| Some(c as usize) == *w))
            .map(|(_, count)| count)
            .sum()
    }

    #[test]
    fn counts_keep_the_preceding_characters() {
        let data = Data::from("abcdeabcde");

        assert_eq!(context(&data, 2, "\u{fffd}abc"), 1);
        assert_eq!(context(&data, 2, "eabc"), 1);
        assert_eq!(context(&data, 2, "abcd"), 2);
        assert_eq!(context(&data, 3, "\u{fffd}acd"), 1);
        assert_eq!(context(&data, 3, "eacd"), 1);
        assert_eq!(context(&data, 4, "abde"), 0);
        assert_eq!(context(&data, 4, "abea"), 1);
    }

    #[test]
    fn unknown_characters_are_only_kept_as_context() {
        let data = Data::from("a\u{fffd}bc");

        assert_eq!(context(&data, 2, "\u{fffd}a\u{fffd}b"), 1);
        assert_eq!(context(&data, 3, "\u{fffd}abc"), 1);
        let ngrams = data.context_ngrams.as_ref().unwrap();
        for distance in 2..=4 {
            for ([_, a, _, c], _) in ngrams.counts(distance) {
                assert!(*a != 0 && *c != 0);
            }
        }
    }

    #[test]
    fn survives_a_json_roundtrip() {
        let text = "the quick brown fox jumps over the lazy dog. ".repeat(300);
        let ngrams = Data::from(text).context_ngrams.unwrap();

        let json = serde_json::to_string(&ngrams).unwrap();
        assert_eq!(
            serde_json::from_str::<ContextNgrams>(&json).unwrap(),
            ngrams
        );
    }

    #[test]
    fn rejects_damaged_tables() {
        let json = |table: &str| {
            format!(r#"{{"chars":"ab","distance2":"{table}","distance3":"","distance4":""}}"#)
        };

        assert!(serde_json::from_str::<ContextNgrams>(&json("")).is_ok());
        assert!(serde_json::from_str::<ContextNgrams>(&json("not base64!")).is_err());
        // a gap without a count
        assert!(serde_json::from_str::<ContextNgrams>(&json(&STANDARD.encode([5]))).is_err());
        // an index past the last possible entry
        assert!(serde_json::from_str::<ContextNgrams>(&json(&STANDARD.encode([100, 1]))).is_err());
    }
}
