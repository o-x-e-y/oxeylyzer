//! How much each magic key, dead key, adaptive swap and chiral key of a layout is used. All numbers are
//! percentages of the typed characters.

use itertools::Itertools;
use libdof::prelude::Hand;
use serde::Serialize;

use crate::{
    Result, adaptive::swapped_keys, chiral::right_key, fast_layout::FastLayout,
    generate::Oxeylyzer, magic::MAGIC_CHARS,
};

/// Everything about how a layout is typed that isn't visible from its keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RuleUsage {
    /// The magic keys.
    pub magic: Vec<MagicUsage>,
    /// The dead keys.
    pub dead: Vec<DeadUsage>,
    /// The adaptive swaps, by the character they come after.
    pub adaptive: Vec<AdaptiveUsage>,
    /// The letters with a key on both hands.
    pub chiral: Vec<ChiralUsage>,
    /// The characters that the layout can't type, most used first.
    pub untypable: Vec<(char, f64)>,
}

/// How much a magic key is used.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MagicUsage {
    /// The character that represents the key.
    pub key: char,
    /// Its name in the `.dof` file.
    pub label: String,
    /// How often it's pressed.
    pub usage: f64,
    /// The character before it, what it types and how often. Most used first, without repeats.
    pub rules: Vec<(char, char, f64)>,
    /// The characters that it repeats, most used first.
    pub repeats: Vec<(char, f64)>,
}

/// How much a dead key is used.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeadUsage {
    /// The character that represents the key.
    pub key: char,
    /// Its name in the `.dof` file.
    pub label: String,
    /// How often it's pressed.
    pub usage: f64,
    /// The keys to press after it, what they type and how often. Most used first.
    pub sequences: Vec<(Vec<char>, char, f64)>,
}

/// How much the swaps after a character are used.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdaptiveUsage {
    /// The character that the swaps come after.
    pub after: char,
    /// The keys that trade places, with how often one of them is pressed.
    pub swaps: Vec<(Vec<char>, f64)>,
}

/// How much both keys of a chiral letter are used.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChiralUsage {
    /// The letter on both keys.
    pub letter: char,
    /// How often the left key is pressed.
    pub left: f64,
    /// How often the right key is pressed.
    pub right: f64,
    /// Which key is used if the previous character isn't on either hand, `left` or `right`.
    pub default_hand: &'static str,
}

impl RuleUsage {
    /// The analyzer and layout have to come from [`Oxeylyzer::prepare`].
    pub fn new(analyzer: &Oxeylyzer, layout: &FastLayout) -> Result<Self> {
        Ok(Self {
            magic: magic_usage(analyzer)?,
            dead: dead_usage(analyzer)?,
            adaptive: adaptive_usage(analyzer)?,
            chiral: chiral_usage(analyzer, layout),
            untypable: analyzer
                .untypable(layout)
                .into_iter()
                .map(|(c, usage)| (c, usage * 100.0))
                .collect(),
        })
    }
}

fn magic_usage(analyzer: &Oxeylyzer) -> Result<Vec<MagicUsage>> {
    let keys = analyzer.magic().iter().zip(MAGIC_CHARS).enumerate();

    keys.map(|(i, (magic, key))| {
        let rules = magic.rules.iter();
        let (repeats, rules) = rules
            .map(|(&from, &to)| Ok((from, to, analyzer.usage_after(from, to)? * 100.0)))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .sorted_by(|(.., a), (.., b)| b.total_cmp(a))
            .partition::<Vec<_>, _>(|(from, to, _)| from == to);

        Ok(MagicUsage {
            key,
            label: magic.label.clone(),
            usage: analyzer.magic_usage(i) * 100.0,
            rules,
            repeats: repeats.into_iter().map(|(c, _, u)| (c, u)).collect(),
        })
    })
    .collect()
}

fn dead_usage(analyzer: &Oxeylyzer) -> Result<Vec<DeadUsage>> {
    let dead = analyzer.dead();
    let keys = dead.labels.iter().zip(dead.chars()).enumerate();

    keys.map(|(i, (label, &key))| {
        let sequences = dead.sequences.iter();
        let sequences = sequences
            .filter(|(_, keys)| keys[0] == key)
            .map(|(&output, keys)| {
                let usage = analyzer.typed_with_dead_key(output)? * 100.0;
                Ok((keys[1..].to_vec(), output, usage))
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(DeadUsage {
            key,
            label: label.clone(),
            usage: analyzer.dead_usage(i) * 100.0,
            sequences: sequences
                .into_iter()
                .sorted_by(|(.., a), (.., b)| b.total_cmp(a))
                .collect(),
        })
    })
    .collect()
}

fn adaptive_usage(analyzer: &Oxeylyzer) -> Result<Vec<AdaptiveUsage>> {
    let adaptive = analyzer.adaptive().iter();

    adaptive
        .map(|(&after, swaps)| {
            let swaps = swaps.iter().map(|swap| {
                let usage = swapped_keys(swap)
                    .filter(|(_, to)| {
                        // Magic rules go before swaps
                        let mut magic = analyzer.magic().iter();
                        !magic.any(|key| key.rules.get(&after) == Some(to))
                    })
                    .map(|(_, to)| analyzer.usage_after(after, to))
                    .sum::<Result<f64>>()?;

                Ok((swap.to_vec(), usage * 100.0))
            });

            Ok(AdaptiveUsage {
                after,
                swaps: swaps.collect::<Result<_>>()?,
            })
        })
        .collect()
}

fn chiral_usage(analyzer: &Oxeylyzer, layout: &FastLayout) -> Vec<ChiralUsage> {
    let usage = |key| {
        let data = &analyzer.data;
        data.get_char(key) as f64 / data.char_total as f64 * 100.0
    };
    let letters = layout.chiral.iter().zip(analyzer.chiral_defaults());

    letters
        .enumerate()
        .map(|(i, (&letter, default))| ChiralUsage {
            letter,
            left: usage(letter),
            right: usage(right_key(i)),
            default_hand: match default {
                Hand::Left => "left",
                Hand::Right => "right",
            },
        })
        .collect()
}
