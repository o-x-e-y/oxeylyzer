use std::{collections::BTreeMap, sync::Arc};

use libdof::{combos::Combos, prelude::*};
use serde::{Deserialize, Serialize};

use crate::{
    adaptive::{self, AdaptiveSwaps},
    dead::{DEAD_CHARS, DeadKeys},
    fast_layout::FastLayout,
    magic::{self, MAGIC_CHARS, MagicKey},
    *,
};

/// Type alias representing a position index on the layout.
///
/// # Examples:
/// ```
/// # use oxeylyzer_core::layout::Pos;
/// let pos: Pos = 5;
/// ```
pub type Pos = u8;

/// A pair of positions on a keyboard layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PosPair(pub Pos, pub Pos);

impl PosPair {
    /// Creates a new `PosPair`.
    ///
    /// # Examples:
    /// ```
    /// use oxeylyzer_core::layout::PosPair;
    ///
    /// let pair = PosPair::new(0, 1);
    /// assert_eq!(pair.0, 0);
    /// assert_eq!(pair.1, 1);
    /// ```
    pub const fn new(a: Pos, b: Pos) -> Self {
        Self(a, b)
    }
}

impl<U: Into<u8>> From<(U, U)> for PosPair {
    fn from((p1, p2): (U, U)) -> Self {
        Self(p1.into(), p2.into())
    }
}

impl std::fmt::Display for PosPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "({}, {})", self.0, self.1)
    }
}

/// Metadata associated with a keyboard layout.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutMetadata {
    /// The authors of the layout.
    pub authors: Vec<String>,
    /// The year the layout was created.
    pub year: Option<u32>,
    /// A link to more information about the layout.
    pub link: Option<String>,
    /// Languages supported by this layout.
    pub languages: Vec<Language>,
    /// The anchor point for the layout.
    pub anchor: Anchor,
    /// The name of the fingering system used.
    pub fingering_name: Option<NamedFingering>,
    /// The parsed physical keyboard layout.
    pub parsed_board: ParseKeyboard,
}

/// A keyboard layout representation containing keys, fingers, and geometry.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "Dof", into = "Dof")]
pub struct Layout {
    /// The name of the layout.
    pub name: String,
    /// The characters assigned to each key.
    pub keys: Arc<[char]>,
    /// The finger assigned to each key.
    pub fingers: Arc<[Finger]>,
    /// The physical layout of the keyboard.
    pub keyboard: Arc<[PhysicalKey]>,
    /// The shape of the keyboard rows.
    pub shape: Shape,
    /// Metadata associated with the layout.
    pub metadata: Arc<LayoutMetadata>,
    /// The magic keys on the layout. In [`Self::keys`], each one is represented by the character at
    /// the same index in [`MAGIC_CHARS`].
    pub magic: Arc<[MagicKey]>,
    /// Which keys trade places after certain characters.
    pub adaptive: Arc<AdaptiveSwaps>,
    /// The letters with a key on both hands. In [`Self::keys`], the right key of each one is
    /// represented by a character of its own, see [`typed_char`](chiral::typed_char).
    pub chiral: Arc<[char]>,
    /// The dead keys on the layout. In [`Self::keys`], each one is represented by a character from
    /// [`DEAD_CHARS`].
    pub dead: Arc<DeadKeys>,
}

impl Layout {
    /// The same layout, but with chiral letters being like any other repeated key.
    pub fn without_chiral(&self) -> Self {
        let keys = self.keys.iter();

        Self {
            keys: keys.map(|&c| chiral::typed_char(c, &self.chiral)).collect(),
            chiral: Arc::new([]),
            ..self.clone()
        }
    }

    /// The same layout with other keys in the same places. A letter with a key on both hands is
    /// chiral, wherever those keys were before.
    pub fn with_keys(&self, keys: &[char]) -> Self {
        let typed = keys.iter().map(|&c| chiral::typed_char(c, &self.chiral));
        let mut keys = typed.collect::<Vec<_>>();
        let chiral = chiral::mark_right_keys(&mut keys, &self.fingers).into();

        Self {
            keys: keys.into(),
            chiral,
            ..self.clone()
        }
    }

    /// The first four keys of the home row and a number, then `-` and which of `m`agic,
    /// `a`daptive, `c`hiral and `d`ead keys the layout has, if any. The number is the first one with a
    /// name that isn't taken.
    pub fn default_name(&self, is_taken: impl Fn(&str) -> bool) -> Option<String> {
        let features = [
            ('m', !self.magic.is_empty()),
            ('a', !self.adaptive.is_empty()),
            ('c', !self.chiral.is_empty()),
            ('d', !self.dead.is_empty()),
        ];
        let features = features.iter().filter(|(_, used)| *used).map(|(c, _)| c);
        let mut suffix = features.collect::<String>();
        if !suffix.is_empty() {
            suffix.insert(0, '-');
        }

        let home_row = self.shape.inner().first().copied().unwrap_or_default();
        let keys = self.keys.iter().skip(home_row).take(4);
        let keys = keys
            .map(|&key| chiral::typed_char(key, &self.chiral))
            .collect::<String>()
            .replace('*', "-")
            .replace(MAGIC_CHARS, "-")
            .replace(DEAD_CHARS, "-");

        (1..1000)
            .map(|i| format!("{keys}{i}{suffix}"))
            .find(|name| !is_taken(name))
    }

    /// Whether some characters aren't always typed with only their own key.
    pub fn has_rules(&self) -> bool {
        !self.magic.is_empty()
            || !self.adaptive.is_empty()
            || !self.chiral.is_empty()
            || !self.dead.is_empty()
    }

    /// Loads a layout from a JSON file. This JSON file should use the [`Dof`](libdof::Dof) format,
    /// signified by its `.dof` extension.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::layout::Layout;
    /// let path = "static/layouts/gust.dof";
    ///
    /// let layout = Layout::load(path).unwrap();
    /// assert_eq!(layout.name, "Gust");
    /// ```
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load<P: AsRef<std::path::Path>>(path: P) -> Result<Self> {
        let s = std::fs::read_to_string(&path).path_context(path)?;

        serde_json::from_str::<Dof>(&s)
            .map_err(|e| OxeylyzerError::AnyhowError(e.into()))?
            .try_into()
    }

    /// Loads a layout from a JSON file at a specific URL. This JSON file should use the
    /// [`Dof`](libdof::Dof) format, signified by its `.dof` extension.
    ///
    /// # Examples:
    /// ```
    /// # use oxeylyzer_core::layout::Layout;
    /// let path = "static/layouts/gust.dof";
    ///
    /// let layout = Layout::load(path).unwrap();
    /// assert_eq!(layout.name, "Gust");
    /// ```
    #[cfg(target_arch = "wasm32")]
    pub async fn load(url: &str) -> Result<Self> {
        let dof = gloo_net::http::Request::get(url)
            .send()
            .await?
            .json::<Dof>()
            .await?;

        dof.try_into()
    }
}

impl TryFrom<Dof> for Layout {
    type Error = OxeylyzerError;

    fn try_from(dof: Dof) -> Result<Self> {
        use libdof::prelude::{Key, SpecialKey};

        let dead = DeadKeys::from_dof(&dof)?;
        let labels = dof.main_layer().keys().filter_map(Key::magic_label);
        let labels = labels.filter(|label| dof.dead().key(label).is_none());
        let magic = magic::from_dof(labels, dof.magic())?;
        let adaptive = adaptive::from_dof(dof.adaptive())?;

        let mut keys = dof
            .main_layer()
            .keys()
            .map(|k| match k {
                Key::Char(c) => *c,
                Key::Special(s) => match s {
                    SpecialKey::Repeat => REPEAT_KEY,
                    SpecialKey::Space => SPACE_CHAR,
                    SpecialKey::Shift => SHIFT_CHAR,
                    _ => REPLACEMENT_CHAR,
                },
                Key::Magic { label } => magic
                    .iter()
                    .zip(MAGIC_CHARS)
                    .map(|(key, c)| (&key.label, c))
                    .chain(dead.labels.iter().zip(DEAD_CHARS))
                    .find(|(other, _)| *other == label)
                    .map_or(REPLACEMENT_CHAR, |(_, c)| c),
                // There is no layer below the main one, and corpora use `*` for the accent key
                Key::Transparent => '*',
                _ => REPLACEMENT_CHAR,
            })
            .collect::<Vec<_>>();

        if let Some(c) = dof
            .main_layer()
            .keys()
            .filter_map(Key::char_output)
            .find(|c| MAGIC_CHARS[..magic.len()].contains(c) || dead.chars().contains(c))
        {
            return Err(OxeylyzerError::ReservedCharacter(c));
        }

        let DofInternal {
            name,
            authors,
            board,
            parsed_board,
            year,
            languages,
            link,
            anchor,
            fingering,
            fingering_name,
            ..
        } = dof.into_inner();

        let fingers = fingering.keys().copied().collect::<Arc<[_]>>();
        let chiral = chiral::mark_right_keys(&mut keys, &fingers).into();
        let keyboard = board.keys().cloned().collect();
        let shape = board.shape();

        let metadata = Arc::from(LayoutMetadata {
            authors,
            year,
            link,
            languages,
            anchor,
            fingering_name,
            parsed_board,
        });

        Ok(Layout {
            name,
            keys: keys.into(),
            fingers,
            keyboard,
            shape,
            metadata,
            magic,
            adaptive,
            chiral,
            dead: dead.into(),
        })
    }
}

impl From<Layout> for Dof {
    fn from(layout: Layout) -> Self {
        let LayoutMetadata {
            authors,
            year,
            link,
            languages,
            anchor,
            fingering_name,
            parsed_board,
        } = layout.metadata.as_ref().clone();

        let label = |c| {
            let magic = layout.magic.iter().map(|key| &key.label);
            let dead = layout.dead.labels.iter();
            let mut labels = magic.zip(MAGIC_CHARS).chain(dead.zip(DEAD_CHARS));
            labels
                .find(|(_, label_char)| *label_char == c)
                .map(|(label, _)| label.clone())
        };

        let mut key_iter = layout.keys.iter();
        let main_layer = layout
            .shape
            .inner()
            .iter()
            .map(|&len| {
                key_iter
                    .by_ref()
                    .take(len)
                    .map(|c| match chiral::typed_char(*c, &layout.chiral) {
                        REPLACEMENT_CHAR => Key::Empty,
                        REPEAT_KEY => Key::Special(SpecialKey::Repeat),
                        SPACE_CHAR => Key::Special(SpecialKey::Space),
                        SHIFT_CHAR => Key::Special(SpecialKey::Shift),
                        c => match label(c) {
                            Some(label) => Key::Magic { label },
                            None => Key::Char(c),
                        },
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();

        let mut finger_iter = layout.fingers.iter();
        let fingering = layout
            .shape
            .inner()
            .iter()
            .map(|&len| finger_iter.by_ref().take(len).copied().collect::<Vec<_>>())
            .collect::<Vec<_>>();

        let mut board_iter = layout.keyboard.iter();
        let board = layout
            .shape
            .inner()
            .iter()
            .map(|&len| board_iter.by_ref().take(len).cloned().collect::<Vec<_>>())
            .collect::<Vec<_>>();

        let internal = DofInternal {
            name: layout.name,
            description: None,
            year,
            link,
            authors,
            languages,
            parsed_board,
            board: board.into(),
            layers: BTreeMap::from_iter([("main".into(), main_layer.into())]),
            anchor,
            magic: magic::to_dof(&layout.magic),
            adaptive: adaptive::to_dof(&layout.adaptive),
            dead: layout.dead.to_dof(),
            combos: Combos::default(),
            fingering: fingering.into(),
            fingering_name,
            has_generated_shift: false,
        };

        internal.into()
    }
}

impl From<FastLayout> for Layout {
    fn from(layout: FastLayout) -> Self {
        let name = match layout.name {
            Some(name) => name,
            None => layout
                .keys
                .iter()
                .copied()
                .skip(10) // TODO: maybe make more accurate based on board shape + anchor
                .take(4)
                .map(|u| layout.mapping.get_c(u))
                .collect::<String>(),
        };

        // Swapping keys can have put both keys of a letter on the same hand, or the other way around
        let mut keys = layout
            .keys
            .iter()
            .map(|&u| chiral::typed_char(layout.mapping.get_c(u), &layout.chiral))
            .collect::<Vec<_>>();
        let chiral = chiral::mark_right_keys(&mut keys, &layout.fingers).into();

        Self {
            name,
            keys: keys.into(),
            fingers: layout.fingers,
            keyboard: layout.keyboard,
            shape: layout.shape,
            metadata: layout.metadata.clone(),
            magic: layout.magic,
            adaptive: layout.adaptive,
            chiral,
            dead: layout.dead,
        }
    }
}

impl std::fmt::Display for Layout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "{}", self.name)?;

        let mut iter = self.keys.iter();

        for l in self.shape.inner().iter() {
            let mut i = 0;
            for c in iter.by_ref() {
                write!(f, "{} ", chiral::typed_char(*c, &self.chiral))?;
                i += 1;

                if *l == i {
                    break;
                }
            }
            writeln!(f)?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_star_on_the_main_layer_is_the_accent_key() {
        let dof = r#"{
            "name": "accents",
            "board": "ortho",
            "layers": { "main": [
                "' p d g v  . f o u q",
                "r n t s y  , l a e i",
                "z b k c w  m h ~ * j"
            ] },
            "fingering": "traditional"
        }"#;
        let layout = serde_json::from_str::<Layout>(dof).unwrap();
        assert_eq!(layout.keys[27..], [REPLACEMENT_CHAR, '*', 'j']);

        let saved = serde_json::to_string(&Dof::from(layout.clone())).unwrap();
        let loaded = serde_json::from_str::<Layout>(&saved).unwrap();
        assert_eq!(loaded.keys, layout.keys);
    }
}
