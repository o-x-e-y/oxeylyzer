//! Shared test fixtures for layout search algorithm tests.

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::corpus_cleaner::CorpusCleaner;
use crate::data::Data;
use crate::fast_layout::FastLayout;
use crate::generate::Oxeylyzer;
use crate::layout::Layout;
use crate::weights::Config;

/// Returns a reference to the singleton analyzer instance used in tests.
pub(crate) fn analyzer() -> &'static Oxeylyzer {
    static GEN: OnceLock<Oxeylyzer> = OnceLock::new();
    GEN.get_or_init(|| {
        let base = PathBuf::from(concat!(std::env!("CARGO_MANIFEST_DIR"), "/.."));
        let config = Config::with_loaded_weights(base.join("config.toml")).unwrap();
        let data = Data::load(base.join(&config.corpus)).unwrap();

        Oxeylyzer::new(data, config)
    })
}

/// Returns a reference to the singleton QWERTY layout used in tests.
pub(crate) fn qwerty() -> &'static FastLayout {
    static QWERTY: OnceLock<FastLayout> = OnceLock::new();
    QWERTY.get_or_init(|| {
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

        analyzer().fast_layout(&layout, &[])
    })
}

/// An analyzer without any rules, with data from monkeyracer.
pub(crate) fn monkeyracer_analyzer() -> &'static Oxeylyzer {
    static GEN: OnceLock<Oxeylyzer> = OnceLock::new();
    GEN.get_or_init(|| {
        let base = PathBuf::from(concat!(std::env!("CARGO_MANIFEST_DIR"), "/.."));
        let config = Config::with_loaded_weights(base.join("config.toml")).unwrap();
        let cleaner = CorpusCleaner::builder()
            .with_chars('a'..='z')
            .qwerty_punctuation_mappings(true)
            .build();
        let text = base.join("static/text/monkeyracer/mr.txt");
        let data = Data::from_paths(&[text], "monkeyracer", &cleaner).unwrap();

        Oxeylyzer::new(data, config)
    })
}

/// An analyzer for [`opal`], with data from monkeyracer.
pub(crate) fn magic_analyzer() -> &'static Oxeylyzer {
    static GEN: OnceLock<Oxeylyzer> = OnceLock::new();
    GEN.get_or_init(|| monkeyracer_analyzer().with_magic(&opal().magic).unwrap())
}

/// An analyzer for [`opal_adaptive`], with data from monkeyracer.
pub(crate) fn adaptive_analyzer() -> &'static Oxeylyzer {
    static GEN: OnceLock<Oxeylyzer> = OnceLock::new();
    GEN.get_or_init(|| {
        let opal = opal_adaptive();
        monkeyracer_analyzer()
            .with_rules(&opal.magic, &opal.adaptive)
            .unwrap()
    })
}

pub(crate) fn opal() -> Layout {
    let path = "/static/layouts/opal.dof";
    Layout::load(format!("{}{path}", std::env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Opal with its adaptive swaps.
pub(crate) fn opal_adaptive() -> Layout {
    let path = "/static/layouts/opal_adaptive.dof";
    Layout::load(format!("{}{path}", std::env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Has a y on both hands.
pub(crate) fn neon() -> Layout {
    let path = "/static/layouts/neon.dof";
    Layout::load(format!("{}{path}", std::env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Scores the given layout using the analyzer's cache-based scoring method.
pub(crate) fn score(layout: &FastLayout) -> i64 {
    analyzer().initialize_cache(layout).total_score()
}

/// Asserts the generated layout is a permutation of the basis (same key multiset).
pub(crate) fn assert_valid(basis: &FastLayout, generated: &FastLayout) {
    let mut expected = basis.keys.to_vec();
    let mut actual = generated.keys.to_vec();
    expected.sort_unstable();
    actual.sort_unstable();

    assert_eq!(
        expected, actual,
        "generated layout is not a permutation of the basis"
    );
}
