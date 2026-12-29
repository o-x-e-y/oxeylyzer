//! Adaptive swaps: keys that trade places after certain characters.
//!
//! With `e o` after `u`, the `e` key types `o` and the `o` key types `e` if the last output was `u`.
//! In a longer swap each key types the next one, and the last key types the first. Like magic keys,
//! this only changes which key types a character after a certain other one.

use std::{collections::BTreeMap, sync::Arc};

use itertools::Itertools;
use libdof::{adaptive::Adaptive, prelude::Key};

use crate::{OxeylyzerError, Result, SPACE_CHAR, magic::single_char};

/// The swaps after each character.
pub type AdaptiveSwaps = BTreeMap<char, Vec<Vec<char>>>;

pub(crate) fn from_dof(adaptive: &Adaptive) -> Result<Arc<AdaptiveSwaps>> {
    adaptive
        .rules()
        .iter()
        .map(|(leading, swaps)| {
            let after = single_char(leading)
                .ok_or_else(|| OxeylyzerError::UnsupportedAdaptiveSwap(leading.clone()))?;
            let swaps = swaps
                .iter()
                .map(|swap| swap.iter().filter_map(Key::char_output).collect())
                .collect();

            Ok((after, swaps))
        })
        .collect::<Result<_>>()
        .map(Arc::new)
}

pub(crate) fn to_dof(swaps: &AdaptiveSwaps) -> Adaptive {
    let mut adaptive = Adaptive::default();

    for (&after, swaps) in swaps {
        let leading = match after {
            SPACE_CHAR => " ".to_string(),
            c => c.to_string(),
        };
        let swaps = swaps
            .iter()
            .map(|swap| swap.iter().map(|&c| Key::Char(c)).collect())
            .collect();

        adaptive
            .add_rule(&leading, swaps)
            .expect("swaps are made from a valid dof or have two different keys");
    }

    adaptive
}

/// The keys in a swap, with what they type.
pub fn swapped_keys(swap: &[char]) -> impl Iterator<Item = (char, char)> {
    swap.iter().copied().circular_tuple_windows()
}

#[cfg(test)]
mod tests {
    use nanorand::{Rng, WyRand};

    use super::*;
    use crate::{
        data::Data,
        generate::{Oxeylyzer, test_util},
        layout::Layout,
        magic::{
            MagicKey,
            tests::{assert_matches_pressed_keys, cleaned, magic_key, monkeyracer, press_keys},
        },
        weights::Config,
    };

    fn swaps(rules: &[(char, &[&str])]) -> AdaptiveSwaps {
        rules
            .iter()
            .map(|(after, swaps)| (*after, swaps.iter().map(|s| s.chars().collect()).collect()))
            .collect()
    }

    #[test]
    fn opal_matches_pressed_keys() {
        let opal = test_util::opal_adaptive();
        assert_eq!(opal.adaptive[&'u'], [['e', 'o']]);
        assert_eq!(opal.magic[0].rules[&'u'], '\'');

        assert_matches_pressed_keys(
            &monkeyracer(),
            opal.magic.to_vec(),
            opal.adaptive.as_ref().clone(),
        );
    }

    #[test]
    fn random_swaps_and_rules_match_pressed_keys() {
        let text = &monkeyracer()[..200_000];
        let mut rng = WyRand::new_seed(1);
        let letters = ('a'..='z').chain(".,'-é".chars()).collect::<Vec<_>>();

        for (swap_len, amount) in [(2, 6), (3, 10), (5, 28), (28, 28)] {
            let mut adaptive = AdaptiveSwaps::new();
            let mut magic = MagicKey::default();

            for i in 0..amount {
                let mut keys = letters.clone();
                rng.shuffle(&mut keys);
                adaptive.insert(
                    letters[i],
                    keys.chunks_exact(swap_len)
                        .take(2)
                        .map(<[_]>::to_vec)
                        .collect(),
                );
                magic.rules.insert(letters[i], keys[0]);
            }

            assert_matches_pressed_keys(text, vec![], adaptive.clone());
            assert_matches_pressed_keys(text, vec![magic], adaptive);
        }
    }

    #[test]
    fn longer_swaps_type_the_next_key() {
        let adaptive = swaps(&[('x', &["abc"])]);
        let press = |text: &str| {
            let text = text.chars().collect::<Vec<_>>();
            String::from_iter(press_keys(&text, &[], &adaptive))
        };

        // After x the a key types b, so b is typed by pressing a
        assert_eq!(press("xb"), "xa");
        assert_eq!(press("xc"), "xb");
        assert_eq!(press("xa"), "xc");
        assert_eq!(press("xxab"), "xxcb");

        let text = "xb xc xa xabc xxb";
        assert_matches_pressed_keys(&cleaned(text), vec![], adaptive.clone());

        let data = Data::from("xb");
        let analyzer = Oxeylyzer::new(data, Config::with_defaults())
            .with_rules(&Default::default(), &adaptive.into())
            .unwrap();
        assert_eq!(analyzer.data.get_bigram(['x', 'a']), 1);
        assert_eq!(analyzer.data.get_bigram(['x', 'b']), 0);
        assert_eq!(analyzer.data.get_char('a'), 1);
    }

    #[test]
    fn chains_and_text_edges_match_pressed_keys() {
        let rules = [
            swaps(&[('e', &["ea"])]),
            swaps(&[('e', &["ea"]), ('a', &["ea", "bc"])]),
            swaps(&[('a', &["ab"]), ('b', &["ab"]), ('e', &["abe"])]),
        ];

        for text in [
            "",
            "e",
            "ee",
            "eeee",
            "abab",
            "ea ae aab",
            "EeA bE",
            "ebaebaeba",
        ] {
            for adaptive in &rules {
                for magic in [vec![], vec![magic_key("a", "ee ab ba")]] {
                    assert_matches_pressed_keys(&cleaned(text), magic, adaptive.clone());
                }
            }
        }
    }

    #[test]
    fn magic_rules_go_before_swaps() {
        let magic = [magic_key("a", "ue")];
        let adaptive = swaps(&[('u', &["eo"])]);

        // o is still typed with the e key, and nothing uses the o key after u
        assert_eq!(
            press_keys(&['u', 'e', 'u', 'o'], &magic, &adaptive),
            ['u', '★', 'u', 'e']
        );
        assert_matches_pressed_keys(&cleaned("ue uo ueo uoe"), magic.to_vec(), adaptive);
    }

    #[test]
    fn unsupported_swaps_give_a_clear_error() {
        let mut opal = serde_json::to_value(test_util::opal_adaptive()).unwrap();
        opal["adaptive"] = serde_json::json!({ "qu": ["e o"] });

        let err = serde_json::from_value::<Layout>(opal)
            .unwrap_err()
            .to_string();
        assert!(err.contains("after 'qu'"), "{err}");
    }

    #[test]
    fn swaps_survive_saving() {
        let mut opal = serde_json::to_value(test_util::opal_adaptive()).unwrap();
        opal["layers"]["main"][2] = "q v c m x l h , z é".into();
        opal["layers"]["main"][0] = "b f &mgc p w ' . u o y".into();
        opal["adaptive"] = serde_json::json!({ " ": ["b f"], "o": ["a e i", "é z"] });
        let layout = serde_json::from_value::<Layout>(opal).unwrap();
        assert_eq!(layout.adaptive[&SPACE_CHAR], [['b', 'f']]);

        let json = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<Layout>(&json).unwrap(), layout);

        // é isn't in the corpus. The swaps have to follow the letters.
        let base = Oxeylyzer::new(monkeyracer().iter().collect(), Config::with_defaults());
        let analyzer = base.with_rules(&layout.magic, &layout.adaptive).unwrap();
        for analyzer in [&base, &analyzer] {
            let mut fast = analyzer.fast_layout(&layout, &[]);
            fast.swap(0, 29).unwrap();
            let swapped = Layout::from(fast);

            assert_eq!(swapped.adaptive, layout.adaptive);
            assert_eq!(swapped.magic, layout.magic);
            assert_eq!([swapped.keys[0], swapped.keys[29]], ['é', 'b']);
            assert_eq!(swapped.keys[2], '★');
        }
    }
}
