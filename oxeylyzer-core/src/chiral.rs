//! Chiral keys: letters with a key on both hands, of which the previous character decides which one is
//! used.
//!
//! The key is the one on the other hand than the key of the previous character. If a magic key or
//! swap typed that character, it's still about the character's own key. Then the key only depends on
//! the character and the one before it, like with magic keys and adaptive swaps.
//!
//! There isn't always such a key, for example at the start of a word. For all of those, the same one is
//! used: the one that gives the layout the best score, or the left one if it doesn't matter.

use itertools::Itertools;
use libdof::prelude::{Finger, Hand};

use crate::{REPEAT_KEY, REPLACEMENT_CHAR, SHIFT_CHAR, SPACE_CHAR, char_mapping::CharMapping};

/// Characters that stand for the right key of a chiral letter, in order. The left key is the letter
/// itself. These are for private use, so they don't mean anything in a corpus.
const FIRST_RIGHT_KEY: char = '\u{E000}';

/// The most chiral letters a layout can have. Others are like any other repeated key.
pub const MAX_CHIRAL: usize = 4;

/// The character that stands for the right key of the chiral letter at `index`.
pub fn right_key(index: usize) -> char {
    char::from_u32(FIRST_RIGHT_KEY as u32 + index as u32).expect("in the private use area")
}

/// What a key types, given the chiral letters of the layout.
pub fn typed_char(key: char, chiral: &[char]) -> char {
    (0..chiral.len())
        .find(|&i| key == right_key(i))
        .map_or(key, |i| chiral[i])
}

/// Whether a key becomes chiral when it's on both hands.
pub fn can_be_chiral(key: char) -> bool {
    !matches!(key, REPLACEMENT_CHAR | SPACE_CHAR | SHIFT_CHAR | REPEAT_KEY)
}

/// Finds the letters that are on the layout exactly twice with one on each hand, and marks the right
/// one of each. The letters are sorted, so moving keys doesn't change their order.
pub(crate) fn mark_right_keys(keys: &mut [char], fingers: &[Finger]) -> Vec<char> {
    let on_right_hand = |i: usize| fingers[i].hand() == Hand::Right;

    let mut chiral = Vec::new();
    for c in keys
        .iter()
        .copied()
        .filter(|c| can_be_chiral(*c))
        .sorted()
        .dedup()
    {
        let positions = keys.iter().positions(|key| *key == c).collect::<Vec<_>>();

        if let [a, b] = positions[..]
            && on_right_hand(a) != on_right_hand(b)
            && chiral.len() < MAX_CHIRAL
        {
            chiral.push((c, if on_right_hand(a) { a } else { b }));
        }
    }

    for (i, &(_, right)) in chiral.iter().enumerate() {
        keys[right] = right_key(i);
    }
    chiral.into_iter().map(|(c, _)| c).collect()
}

/// Decides which key of each chiral letter is used.
#[derive(Debug, Clone)]
pub(crate) struct ChiralKeys {
    /// The left and right key of each letter.
    pub keys: Vec<[u8; 2]>,
    /// The hand to use for each letter when the previous character doesn't have a hand.
    pub defaults: Vec<Hand>,
    /// The hand of each character's own key.
    hands: [Option<Hand>; 256],
}

impl ChiralKeys {
    pub fn new(mapping: &CharMapping, chiral: &[char]) -> Self {
        let keys = chiral
            .iter()
            .enumerate()
            .map(|(i, &letter)| [letter, right_key(i)].map(|c| mapping.get_u(c)))
            .collect();

        Self {
            keys,
            defaults: vec![Hand::Left; chiral.len()],
            hands: [None; 256],
        }
    }

    /// The letters that are one of the first `len` characters.
    pub fn letters(&self, len: usize) -> Vec<u8> {
        let letters = self.keys.iter().map(|[letter, _]| *letter);
        letters.filter(|letter| (*letter as usize) < len).collect()
    }

    /// Characters that don't have exactly one key aren't on either hand, which includes the chiral
    /// letters themselves.
    pub fn set_hands(&mut self, keys: impl Iterator<Item = (u8, Finger)>) {
        let mut amounts = [0; 256];

        self.hands = [None; 256];
        for (key, finger) in keys {
            self.hands[key as usize] = Some(finger.hand());
            amounts[key as usize] += 1;
        }
        for (hand, amount) in self.hands.iter_mut().zip(amounts) {
            *hand = hand.filter(|_| amount == 1);
        }
        for [left, _] in &self.keys {
            self.hands[*left as usize] = None;
        }
        // Unknown characters, shift and space
        self.hands[..3].fill(None);
    }

    /// The key for the letter at `index` after `previous`.
    pub fn key(&self, index: usize, previous: u8) -> u8 {
        let [left, right] = self.keys[index];

        match self.hands[previous as usize] {
            Some(Hand::Left) => right,
            Some(Hand::Right) => left,
            None => match self.defaults[index] {
                Hand::Left => left,
                Hand::Right => right,
            },
        }
    }

    /// All combinations of default hands. The left ones come first.
    pub fn possible_defaults(&self) -> impl Iterator<Item = Vec<Hand>> + use<> {
        let amount = self.keys.len();

        (0..1 << amount).map(move |hands| {
            (0..amount)
                .map(|i| match hands >> i & 1 {
                    0 => Hand::Left,
                    _ => Hand::Right,
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use libdof::prelude::Finger;

    use super::*;
    use crate::{
        data::Data,
        generate::{Oxeylyzer, test_util},
        layout::Layout,
        magic::tests::{assert_matches_counts, cleaned, magic_key, monkeyracer, press_keys},
        weights::Config,
    };

    fn with_keys(layout: &Layout, change: impl Fn(&mut serde_json::Value)) -> Layout {
        let mut dof = serde_json::to_value(layout).unwrap();
        change(&mut dof);
        serde_json::from_value(dof).unwrap()
    }

    /// Types a text by looking for the previous character on the layout each time.
    fn press_chiral_keys(text: &[char], layout: &Layout, defaults: &[Hand]) -> Vec<char> {
        let letters = &layout.chiral;
        let without_chiral = press_keys(text, &layout.magic, &layout.adaptive);

        let hand_of = |c: char| {
            if letters.contains(&c) || [SPACE_CHAR, SHIFT_CHAR, REPLACEMENT_CHAR].contains(&c) {
                return None;
            }
            let mut positions = (0..layout.keys.len()).filter(|&i| layout.keys[i] == c);
            match (positions.next(), positions.next()) {
                (Some(i), None) => Some(layout.fingers[i].hand()),
                _ => None,
            }
        };

        without_chiral
            .into_iter()
            .enumerate()
            .map(|(i, key)| {
                let Some(letter) = letters.iter().position(|c| *c == key) else {
                    return key;
                };
                let previous = i.checked_sub(1).and_then(|i| hand_of(text[i]));
                let hand = match previous {
                    Some(Hand::Left) => Hand::Right,
                    Some(Hand::Right) => Hand::Left,
                    None => defaults[letter],
                };
                match hand {
                    Hand::Left => key,
                    Hand::Right => right_key(letter),
                }
            })
            .collect()
    }

    fn assert_matches_pressed_keys(text: &[char], layout: &Layout) {
        let base = Oxeylyzer::new(text.iter().collect(), Config::with_defaults());
        let analyzer = base.for_layout(layout).unwrap();
        let pressed = press_chiral_keys(text, layout, analyzer.chiral_defaults());

        assert_matches_counts(&analyzer.data, &pressed);
    }

    #[test]
    fn neon_matches_pressed_keys() {
        let neon = test_util::neon();
        assert_eq!(*neon.chiral, ['y']);
        assert_eq!([neon.keys[0], neon.keys[9]], ['y', right_key(0)]);

        assert_matches_pressed_keys(&monkeyracer(), &neon);
    }

    #[test]
    fn chiral_keys_with_magic_and_swaps_match_pressed_keys() {
        let text = &monkeyracer()[..200_000];
        let layout = with_keys(&test_util::neon(), |dof| {
            // Two chiral letters, and a rule that types one of them
            dof["layers"]["main"][2] = "e m b f &mgc  ' l , . ;".into();
            dof["magic"] = serde_json::json!({ "mgc": { "a": "y", "y": "e", "l": "l" } });
            dof["adaptive"] = serde_json::json!({ "n": ["t h"], "y": ["o s i"] });
        });
        assert_eq!(*layout.chiral, ['e', 'y']);

        assert_matches_pressed_keys(text, &layout);
    }

    #[test]
    fn chains_and_text_edges_match_pressed_keys() {
        let neon = test_util::neon();

        for text in [
            "",
            "y",
            "yy",
            "yyyyy",
            "y y yn yi",
            "ny iy nyi iyn",
            "Yes yY",
            "8y y8 zyy eyyn",
        ] {
            assert_matches_pressed_keys(&cleaned(text), &neon);
        }
    }

    #[test]
    fn uses_the_key_on_the_other_hand() {
        let neon = test_util::neon();
        let right = right_key(0);
        let press = |text: &str, default| {
            let text = text.chars().collect::<Vec<_>>();
            String::from_iter(press_chiral_keys(&text, &neon, &[default]))
        };

        // n is on the left hand, i on the right, and r on the right thumb
        assert_eq!(press("ny", Hand::Left), format!("n{right}"));
        assert_eq!(press("iy", Hand::Right), "iy");
        assert_eq!(press("ry", Hand::Right), "ry");
        assert_eq!(press("yy", Hand::Right), format!("{right}{right}"));
    }

    #[test]
    fn uses_the_best_default() {
        let base = Oxeylyzer::new(monkeyracer().iter().collect(), Config::with_defaults());
        let neon = test_util::neon();
        let analyzer = base.for_layout(&neon).unwrap();
        let score = |analyzer: &Oxeylyzer| {
            let layout = analyzer.fast_layout(&neon, &[]);
            analyzer.initialize_cache(&layout).total_score()
        };

        let mapping = base
            .context_counts()
            .unwrap()
            .key_mapping(&[], &Default::default(), &neon.chiral)
            .unwrap();
        let mut chiral = ChiralKeys::new(&mapping, &neon.chiral);
        let keys = neon.keys.iter().map(|&c| mapping.get_u(c));
        chiral.set_hands(keys.zip(neon.fingers.iter().copied()));

        let scores = [Hand::Left, Hand::Right].map(|default| {
            chiral.defaults = vec![default];
            let keys = crate::magic::KeyTable::new(&mapping, &[], &Default::default(), &chiral);
            let context_counts = base.context_counts().unwrap();
            score(&base.with_key_table(
                context_counts,
                mapping.clone(),
                &keys,
                &Default::default(),
                &Default::default(),
            ))
        });

        assert_ne!(scores[0], scores[1]);
        assert_eq!(score(&analyzer), scores[0].max(scores[1]));

        // Without any data it doesn't matter, so it's the left one
        let empty = Oxeylyzer::new(Data::from("a"), Config::with_defaults());
        assert_eq!(
            empty.for_layout(&neon).unwrap().chiral_defaults(),
            [Hand::Left]
        );
    }

    #[test]
    fn only_marks_letters_with_one_key_on_each_hand() {
        use Finger::*;

        let mark = |keys: &str, fingers: &[Finger]| {
            let mut keys = keys.chars().collect::<Vec<_>>();
            let chiral = mark_right_keys(&mut keys, fingers);
            (String::from_iter(keys), String::from_iter(chiral))
        };
        let right = right_key(0);

        assert_eq!(
            mark("aba", &[LP, LR, RP]),
            (format!("ab{right}"), "a".into())
        );
        assert_eq!(
            mark("aba", &[RP, LR, LP]),
            (format!("{right}ba"), "a".into())
        );
        assert_eq!(mark("aba", &[LP, LR, LM]), ("aba".into(), "".into()));
        assert_eq!(mark("aaa", &[LP, RP, RM]), ("aaa".into(), "".into()));
        assert_eq!(mark("⇑⇑", &[LP, RP]), ("⇑⇑".into(), "".into()));
        assert_eq!(mark("␣␣", &[LT, RT]), ("␣␣".into(), "".into()));
    }

    #[test]
    fn chiral_keys_survive_saving_and_swapping() {
        let neon = test_util::neon();
        let json = serde_json::to_string(&neon).unwrap();
        assert!(json.contains("y w d g v q j u o y /"), "{json}");
        assert_eq!(serde_json::from_str::<Layout>(&json).unwrap(), neon);

        let base = Oxeylyzer::new(monkeyracer().iter().collect(), Config::with_defaults());
        for analyzer in [&base, &base.for_layout(&neon).unwrap()] {
            let mut fast = analyzer.fast_layout(&neon, &[]);
            assert_eq!(fast.layout_str().matches('y').count(), 2);
            assert_eq!(fast.chiral.len(), analyzer.chiral_defaults().len());
            assert_eq!(Layout::from(fast.clone()), neon);

            // Both on the right hand, so it's not chiral anymore
            fast.swap(0, 6).unwrap();
            let swapped = Layout::from(fast.clone());
            assert!(swapped.chiral.is_empty());
            assert_eq!([swapped.keys[6], swapped.keys[9]], ['y', 'y']);

            // Now the other one is on the left hand
            fast.swap(9, 1).unwrap();
            let swapped = Layout::from(fast);
            assert_eq!([swapped.keys[1], swapped.keys[6]], ['y', right_key(0)]);
            assert_eq!(*swapped.chiral, ['y']);
        }
    }

    #[test]
    fn magic_rules_go_before_chiral_keys() {
        let layout = with_keys(&test_util::neon(), |dof| {
            dof["layers"]["main"][2] = "p m b f &mgc  ' l , . ;".into();
            dof["magic"] = serde_json::json!({ "mgc": { "a": "y" } });
        });
        assert_eq!(layout.magic[0], magic_key("mgc", "ay"));
        let text = cleaned("ay iy ny aay");

        let pressed = press_chiral_keys(&text, &layout, &[Hand::Left]);
        assert_eq!(pressed[..2], ['a', '★']);
        assert_matches_pressed_keys(&text, &layout);
    }
}
