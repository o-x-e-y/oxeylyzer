use std::{
    collections::HashMap,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use oxeylyzer_core::{
    REPLACEMENT_CHAR, SPACE_CHAR,
    chiral::typed_char,
    data::Data,
    fast_layout::{BigramPair, FastLayout},
    generate::{
        LayoutStats, Oxeylyzer,
        search::{Algorithm, Search, best_first, pin_positions},
    },
    layout::{Layout, LayoutMetadata, PosPair},
    rayon::{
        ThreadPoolBuilder,
        iter::{Either, IntoParallelRefIterator, ParallelIterator},
    },
    rule_usage::RuleUsage,
    weights::{Config, FingerWeights, WeightPerFinger, Weights},
};
use oxeylyzer_repl::{
    corpus_transposition::CorpusConfig,
    languages::{corpus_configs, describe_languages, load_languages, parse_languages, save_mix},
};
use oxeylyzer_resources::OxeylyzerDirs;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};

// ─── DTOs ─────────────────────────────────────────────────────────────────────

#[derive(Serialize, Clone)]
pub struct LayoutStatsDto {
    pub sfb: f64,
    pub skb: f64,
    pub dsfb: f64,
    pub fspeed: f64,
    pub finger_speed: [f64; 10],
    /// Per-finger usage as % of all keystrokes (LP..RP order, matching finger_speed).
    pub finger_usage: [f64; 10],
    pub off_home: [f64; 10],
    pub bottom_row: [f64; 10],
    pub stretches: f64,
    pub scissors: f64,
    pub lsbs: f64,
    pub pinky_ring: f64,
    pub score: f64,
    // trigram fields, flattened to match frontend LayoutStats type
    pub inrolls: f64,
    pub outrolls: f64,
    pub onehands: f64,
    pub alternates: f64,
    pub alternates_sfs: f64,
    pub redirects: f64,
    pub redirects_sfs: f64,
    pub bad_redirects: f64,
    pub bad_redirects_sfs: f64,
    pub bad_sfbs: f64,
    pub sfts: f64,
}

#[derive(Serialize, Clone)]
pub struct LayoutDto {
    pub name: String,
    /// What each key types. Letters with a key on both hands are in here twice, since which one is the
    /// right key can change with every swap.
    pub keys: String,
    /// How often each key is pressed, in %.
    pub key_usage: Vec<f64>,
    pub rules: RuleUsage,
    pub board: String,
    pub fingering_name: Option<String>,
    pub stats: LayoutStatsDto,
    /// Physical key geometry: [x, y, width, height] per key (flat, same order as keys)
    pub keyboard: Vec<[f64; 4]>,
    /// Number of keys per row
    pub shape: Vec<usize>,
}

/// Something that couldn't be loaded or analyzed.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SkippedDto {
    pub name: String,
    pub error: String,
    /// Whether it's a layout that is loaded but can't be analyzed, which can still be deleted.
    pub is_loaded: bool,
}

#[derive(Serialize)]
pub struct LayoutListDto {
    pub layouts: Vec<LayoutDto>,
    pub skipped: Vec<SkippedDto>,
}

#[derive(Serialize)]
pub struct LanguageDto {
    /// The name, or the names with their percentages for a mix.
    pub description: String,
    /// Each language with its share.
    pub languages: Vec<(String, f64)>,
    /// How many bigrams are the same character twice, in %.
    pub sfr: f64,
    /// Other languages of which the layouts are included.
    pub included: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct LoadedCorporaDto {
    pub loaded: Vec<String>,
    pub failed: Vec<SkippedDto>,
}

#[derive(Serialize, Clone)]
pub struct BigramEntryDto {
    pub bigram: String,
    pub percent: f64,
}

#[derive(Serialize, Clone)]
pub struct TrigramEntryDto {
    pub trigram: String,
    pub percent: f64,
}

#[derive(Serialize, Clone)]
pub struct CharFreqDto {
    pub char: String,
    pub percent: f64,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum NgramResultDto {
    Unigram {
        #[serde(rename = "char")]
        ch: String,
        percent: f64,
    },
    Bigram {
        bigram: String,
        rev: String,
        total: f64,
        fwd: f64,
        bwd: f64,
        #[serde(rename = "skipTotal")]
        skip_total: f64,
        #[serde(rename = "skipFwd")]
        skip_fwd: f64,
        #[serde(rename = "skipBwd")]
        skip_bwd: f64,
    },
    Trigram {
        trigram: String,
        percent: f64,
    },
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SessionDto {
    pub view: String,
    // Option fields default to None when missing, which keeps old session
    // files (snake_case last_layout) loadable — that key is simply ignored.
    pub last_layout: Option<String>,
    #[serde(default)]
    pub heat_scheme: Option<String>,
}

#[derive(Serialize)]
pub struct BackendStatusDto {
    pub ready: bool,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct WeightsDto {
    pub lateral_penalty: f64,
    pub sfbs: f64,
    // Presets that were saved before this existed don't have it
    #[serde(default)]
    pub skbs: f64,
    pub sfs: f64,
    pub stretches: f64,
    pub pinky_ring_bigrams: f64,
    pub inrolls: f64,
    pub outrolls: f64,
    pub onehands: f64,
    pub alternates: f64,
    pub alternates_sfs: f64,
    pub redirects: f64,
    pub redirects_sfs: f64,
    pub bad_redirects: f64,
    pub bad_redirects_sfs: f64,
    pub finger_weights: FingerWeights,
    #[serde(default)]
    pub off_home: WeightPerFinger,
    #[serde(default)]
    pub bottom_row: WeightPerFinger,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct ConfigDto {
    pub corpus: String,
    pub layouts: Vec<String>,
    pub corpus_configs: String,
    pub trigram_precision: usize,
    pub max_cores: usize,
    pub weights: WeightsDto,
}

// ─── App State ────────────────────────────────────────────────────────────────

/// A layout together with the file it was loaded from, so edits and deletes
/// act on that file instead of a path guessed from the layout's name.
pub struct LoadedLayout {
    pub layout: Layout,
    pub path: PathBuf,
}

pub struct AppState {
    /// The active analyzer engine, wrapped in Arc so it can be cheaply cloned for
    /// background generation without holding the lock.
    pub engine: Mutex<Arc<Oxeylyzer>>,
    /// All loaded layouts, keyed by lowercase name.
    pub layouts: Mutex<HashMap<String, LoadedLayout>>,
    /// The layout files that couldn't be loaded.
    pub layout_errors: Mutex<Vec<SkippedDto>>,
    /// The current languages with their shares. A mix isn't in the config, so it's gone after a
    /// restart. Layouts are saved in the folder of the first one.
    pub languages: Mutex<Vec<(String, f64)>>,
    /// Other languages of which the layouts are loaded as well.
    pub included: Mutex<Vec<String>>,
    /// The results of the last time that layouts were generated.
    pub generated: Mutex<Vec<Layout>>,
    /// Managed resource paths (XDG/AppData config dir in release, override in dev).
    pub dirs: OxeylyzerDirs,
    /// The config the engine and layouts were built from.
    pub config: Mutex<Config>,
    /// Set to true to request cancellation of an in-progress generation.
    pub cancel_flag: Arc<AtomicBool>,
    /// True while a generation run is in progress; prevents overlapping runs.
    pub generating: Arc<AtomicBool>,
    /// The config.toml contents this app last wrote, so the file watcher can
    /// tell its own writes apart from external edits.
    pub last_config_write: Mutex<Option<String>>,
}

/// Managed before [`AppState`], which only exists once data is downloaded and loaded.
#[derive(Default)]
pub struct Startup {
    ready: AtomicBool,
    error: Mutex<Option<String>>,
}

/// Clears the generating flag when dropped, including when generation panics.
struct GeneratingGuard(Arc<AtomicBool>);

impl Drop for GeneratingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

fn normalize_score(raw: i64, char_total: i64) -> f64 {
    if char_total == 0 {
        return 0.0;
    }
    (raw as f64) / (char_total as f64) / 100.0
}

/// How often each key is pressed, as % of all typed characters.
fn key_usage(engine: &Oxeylyzer, fl: &FastLayout) -> Vec<f64> {
    let total = engine.data.char_total.max(1) as f64;
    let usage = fl.keys.iter().map(|&u| match u {
        0 => 0.0,
        u => engine.data.get_char_u(u) as f64 / total * 100.0,
    });
    usage.collect()
}

fn stats_to_dto(stats: &LayoutStats, char_total: i64, finger_usage: [f64; 10]) -> LayoutStatsDto {
    // An empty corpus divides by zero; NaN would serialize as null and break the frontend.
    let f = |v: f64| if v.is_finite() { v } else { 0.0 };
    let t = &stats.trigram_stats;
    LayoutStatsDto {
        sfb: f(stats.sfb),
        skb: f(stats.skb),
        dsfb: f(stats.dsfb),
        fspeed: f(stats.fspeed),
        // The REPL shows these 10 times larger as well
        finger_speed: stats.finger_speed.map(|v| f(v * 10.0)),
        finger_usage,
        off_home: stats.off_home.map(f),
        bottom_row: stats.bottom_row.map(f),
        stretches: f(stats.stretches),
        scissors: f(stats.scissors),
        lsbs: f(stats.lsbs),
        pinky_ring: f(stats.pinky_ring),
        score: normalize_score(stats.score, char_total),
        inrolls: f(t.inrolls),
        outrolls: f(t.outrolls),
        onehands: f(t.onehands),
        alternates: f(t.alternates),
        alternates_sfs: f(t.alternates_sfs),
        redirects: f(t.redirects),
        redirects_sfs: f(t.redirects_sfs),
        bad_redirects: f(t.bad_redirects),
        bad_redirects_sfs: f(t.bad_redirects_sfs),
        bad_sfbs: f(t.bad_sfbs),
        sfts: f(t.sfts),
    }
}

/// Analyzes a layout the same way as the REPL, without the keys at `disabled`.
fn prepare(
    engine: &Arc<Oxeylyzer>,
    layout: &Layout,
    disabled: &[usize],
) -> Result<(Arc<Oxeylyzer>, FastLayout), String> {
    let result = match disabled {
        [] => engine.prepare(layout),
        disabled => {
            let keys = layout.keys.iter().enumerate();
            let keys = keys.map(|(i, &c)| match disabled.contains(&i) {
                true => REPLACEMENT_CHAR,
                false => c,
            });
            engine.prepare(&layout.with_keys(&keys.collect::<Vec<_>>()))
        }
    };
    result.map_err(|e| e.to_string())
}

fn layout_to_dto(
    engine: &Arc<Oxeylyzer>,
    layout: &Layout,
    disabled: &[usize],
) -> Result<LayoutDto, String> {
    let (engine, fl) = prepare(engine, layout, disabled)?;
    let key_usage = key_usage(&engine, &fl);
    let mut finger_usage = [0.0; 10];
    for (usage, finger) in key_usage.iter().zip(fl.fingers.iter()) {
        finger_usage[*finger as usize] += usage;
    }
    let stats = engine.get_layout_stats(&fl);

    Ok(LayoutDto {
        name: layout.name.clone(),
        keys: typed_keys(layout),
        key_usage,
        rules: RuleUsage::new(&engine, &fl).map_err(|e| e.to_string())?,
        board: board_name(layout),
        fingering_name: fl.metadata.fingering_name.as_ref().map(|n| n.to_string()),
        stats: stats_to_dto(&stats, engine.data.char_total, finger_usage),
        keyboard: fl
            .keyboard
            .iter()
            .map(|k| [k.x(), k.y(), k.width(), k.height()])
            .collect(),
        shape: fl.shape.inner().to_vec(),
    })
}

/// The named board (ortho, ansi, …), or "custom" for layouts with explicit key geometry.
fn board_name(layout: &Layout) -> String {
    match serde_json::to_value(layout)
        .ok()
        .and_then(|v| v.get("board").cloned())
    {
        Some(serde_json::Value::String(s)) => s,
        _ => "custom".to_string(),
    }
}

type Layouts = (HashMap<String, LoadedLayout>, Vec<SkippedDto>);

/// Loads every layout matched by the config's globs, plus the managed directory
/// for the current language — that's where the app saves layouts, so saved
/// layouts are always found again whatever the globs say. Those of the included
/// languages come last, and replace others with the same name.
fn load_all_layouts(
    config: &Config,
    dirs: &OxeylyzerDirs,
    language: &str,
    included: &[String],
) -> Layouts {
    let included = included.iter().map(String::as_str);
    let managed = std::iter::once(language)
        .chain(included)
        .map(|language| dirs.layouts_dir().join(language).join("*.dof"));
    let paths = config
        .layouts
        .iter()
        .map(|p| dirs.data_dir().join(p))
        .chain(managed)
        .flat_map(|pattern| {
            glob::glob(&pattern.to_string_lossy())
                .into_iter()
                .flatten()
                .flatten()
        });

    let mut layouts = HashMap::new();
    let mut errors = Vec::new();
    for path in paths {
        match Layout::load(&path) {
            Ok(layout) => {
                layouts.insert(layout.name.to_lowercase(), LoadedLayout { layout, path });
            }
            Err(e) => errors.push(SkippedDto {
                name: path.display().to_string(),
                error: e.to_string(),
                is_loaded: false,
            }),
        }
    }
    errors.sort_by(|a, b| a.name.cmp(&b.name));
    // The same file can match more than one pattern
    errors.dedup();
    (layouts, errors)
}

fn reload_layouts(state: &AppState) {
    let config = state.config.lock().unwrap().clone();
    let language = layout_language(state);
    let included = state.included.lock().unwrap().clone();
    let (layouts, errors) = load_all_layouts(&config, &state.dirs, &language, &included);
    *state.layouts.lock().unwrap() = layouts;
    *state.layout_errors.lock().unwrap() = errors;
}

/// The language that layouts are saved for.
fn layout_language(state: &AppState) -> String {
    state.languages.lock().unwrap()[0].0.clone()
}

fn get_layout(state: &AppState, name: &str) -> Result<Layout, String> {
    state
        .layouts
        .lock()
        .unwrap()
        .get(&name.to_lowercase())
        .map(|l| l.layout.clone())
        .ok_or_else(|| format!("Layout '{name}' not found"))
}

/// Turns a layout or preset name into a file stem without path separators or
/// other characters filesystems reject.
fn file_stem(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_whitespace() || c.is_control() => '_',
            c => c,
        })
        .collect()
}

/// Path for a new layout file in the managed directory, refusing names that are
/// empty or already taken (on disk or by any loaded layout).
fn new_layout_path(
    dirs: &OxeylyzerDirs,
    layouts: &HashMap<String, LoadedLayout>,
    language: &str,
    name: &str,
) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("A name is required.".to_string());
    }
    let path = layout_path(dirs, language, name);
    if layouts.contains_key(&name.to_lowercase()) || path.exists() {
        return Err(format!("A layout named '{name}' already exists."));
    }
    std::fs::create_dir_all(dirs.layouts_dir().join(language)).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Writes `json` to `path` and loads it back as the layout stored under its name.
fn write_layout(
    layouts: &mut HashMap<String, LoadedLayout>,
    path: PathBuf,
    json: &str,
) -> Result<Layout, String> {
    std::fs::write(&path, json).map_err(|e| format!("Write failed: {e}"))?;
    let layout = Layout::load(&path).map_err(|e| e.to_string())?;
    layouts.insert(
        layout.name.to_lowercase(),
        LoadedLayout {
            layout: layout.clone(),
            path,
        },
    );
    Ok(layout)
}

fn typed_keys(layout: &Layout) -> String {
    let keys = layout.keys.iter();
    keys.map(|&key| typed_char(key, &layout.chiral)).collect()
}

/// The layout with other keys in the same places, written like the keys in [`LayoutDto`].
fn with_keys(layout: &Layout, keys: &str) -> Result<Layout, String> {
    let keys = keys.chars().collect::<Vec<_>>();
    match keys.len() == layout.keys.len() {
        true => Ok(layout.with_keys(&keys)),
        false => Err(format!(
            "Key count mismatch: layout has {} keys, got {}",
            layout.keys.len(),
            keys.len()
        )),
    }
}

/// The analyzer and layout for what is on screen: a saved layout, maybe with other keys.
fn prepare_custom(
    state: &AppState,
    name: &str,
    keys: Option<&str>,
    disabled: Option<Vec<usize>>,
) -> Result<(Arc<Oxeylyzer>, FastLayout), String> {
    let engine = state.engine.lock().unwrap().clone();
    let layout = get_layout(state, name)?;
    let layout = match keys {
        Some(keys) => with_keys(&layout, keys)?,
        None => layout,
    };
    prepare(&engine, &layout, &disabled.unwrap_or_default())
}

/// What the keys of an n-gram type, or `None` if one of them is empty.
fn typed(fl: &FastLayout, keys: &[u8]) -> Option<String> {
    let keys = keys.iter().map(|&u| match u {
        0 => None,
        u => Some(typed_char(fl.mapping.get_c(u), &fl.chiral)),
    });
    keys.collect()
}

fn list_languages_from_dir(dir: &Path) -> Vec<String> {
    let mut languages: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".json").map(str::to_string)
        })
        .filter(|name| name != "test")
        .collect();
    languages.sort();
    languages
}

fn corpus_path_for(dirs: &OxeylyzerDirs, language: &str) -> PathBuf {
    dirs.language_data_dir().join(format!("{language}.json"))
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown error".to_string())
}

// ─── Engine Loading ───────────────────────────────────────────────────────────

struct Loaded {
    config: Config,
    engine: Arc<Oxeylyzer>,
    languages: Vec<(String, f64)>,
    layouts: Layouts,
}

/// Builds the engine and layout map for `config` without touching app state,
/// so a config that doesn't load is rejected before anything is replaced.
/// Without `languages`, it uses the corpus of the config.
fn load_with(
    dirs: &OxeylyzerDirs,
    config: Config,
    languages: Option<Vec<(String, f64)>>,
    included: &[String],
) -> Result<Loaded, String> {
    let (data, languages) = match languages {
        Some(languages) => {
            let data = load_languages(&language_folder(dirs, &config), &languages);
            (data.map_err(|e| e.to_string())?, languages)
        }
        None => {
            let corpus = dirs.data_dir().join(&config.corpus);
            let data = Data::load(&corpus)
                .map_err(|e| format!("Failed to load corpus '{}': {e}", corpus.display()))?;
            // Data can have another name than its file, and switching to it uses the file name
            let name = corpus.file_stem().unwrap_or_default().to_string_lossy();
            let languages = vec![(name.into_owned(), 1.0)];
            (data, languages)
        }
    };
    let engine = Arc::new(Oxeylyzer::new(data, config.clone()));
    let layouts = load_all_layouts(&config, dirs, &languages[0].0, included);
    Ok(Loaded {
        config,
        engine,
        languages,
        layouts,
    })
}

fn install(state: &AppState, loaded: Loaded) {
    *state.config.lock().unwrap() = loaded.config;
    *state.engine.lock().unwrap() = loaded.engine;
    *state.languages.lock().unwrap() = loaded.languages;
    let (layouts, errors) = loaded.layouts;
    *state.layouts.lock().unwrap() = layouts;
    *state.layout_errors.lock().unwrap() = errors;
}

/// Loads and uses a config. A mix isn't in the config, so that stays if the corpus is the same.
fn apply_config(state: &AppState, config: Config) -> Result<(), String> {
    let same_corpus = state.config.lock().unwrap().corpus == config.corpus;
    let languages = state.languages.lock().unwrap().clone();
    let mix = (same_corpus && languages.len() > 1).then_some(languages);
    let included = state.included.lock().unwrap().clone();
    install(state, load_with(&state.dirs, config, mix, &included)?);
    Ok(())
}

/// Where language data is loaded from and saved, which is next to the corpus of the config.
fn language_folder(dirs: &OxeylyzerDirs, config: &Config) -> PathBuf {
    let folder = config.corpus.parent().unwrap_or(Path::new(""));
    dirs.data_dir().join(folder)
}

fn app_state(dirs: OxeylyzerDirs, loaded: Loaded) -> AppState {
    let (layouts, layout_errors) = loaded.layouts;
    AppState {
        engine: Mutex::new(loaded.engine),
        layouts: Mutex::new(layouts),
        layout_errors: Mutex::new(layout_errors),
        languages: Mutex::new(loaded.languages),
        included: Mutex::default(),
        generated: Mutex::default(),
        dirs,
        config: Mutex::new(loaded.config),
        cancel_flag: Arc::default(),
        generating: Arc::default(),
        last_config_write: Mutex::default(),
    }
}

fn write_config(state: &AppState, config: &Config) -> Result<(), String> {
    let toml =
        toml::to_string_pretty(config).map_err(|e| format!("Failed to serialize config: {e}"))?;
    // Recorded before writing so the watcher can never see the new file first.
    *state.last_config_write.lock().unwrap() = Some(toml.clone());
    std::fs::write(state.dirs.config_file(), toml)
        .map_err(|e| format!("Failed to write config.toml: {e}"))
}

/// Reloads config.toml from disk. Returns `false` without reloading when the
/// file holds what this app last wrote itself.
fn reload_changed_config(state: &AppState) -> Result<bool, String> {
    let content = read_config(state)?;
    if state.last_config_write.lock().unwrap().as_deref() == Some(content.as_str()) {
        return Ok(false);
    }
    apply_config(state, parse_config(&content)?)?;
    Ok(true)
}

fn read_config(state: &AppState) -> Result<String, String> {
    std::fs::read_to_string(state.dirs.config_file())
        .map_err(|e| format!("Failed to read config.toml: {e}"))
}

fn parse_config(content: &str) -> Result<Config, String> {
    toml::from_str(content).map_err(|e| format!("Failed to parse config.toml: {e}"))
}

/// The config a fresh install starts with.
fn seed_config(dirs: &OxeylyzerDirs) -> Config {
    Config {
        corpus: corpus_path_for(dirs, "english"),
        layouts: vec![dirs.layouts_dir().join("english").join("*.dof")],
        corpus_configs: dirs.corpus_configs_dir().join("**").join("*.toml"),
        ..Default::default()
    }
}

/// Loads the configured engine, falling back to defaults and then to any
/// corpus that loads, so a broken config.toml can still be fixed from the
/// Config view instead of the app refusing to start.
fn initial_load(dirs: &OxeylyzerDirs) -> (Loaded, Vec<String>) {
    let mut errors = Vec::new();
    let config = Config::with_loaded_weights(dirs.config_file()).unwrap_or_else(|e| {
        errors.push(format!(
            "Couldn't read config.toml ({e}); using the default config until it's saved from the Config view."
        ));
        seed_config(dirs)
    });

    match load_with(dirs, config.clone(), None, &[]) {
        Ok(loaded) => return (loaded, errors),
        Err(e) => errors.push(e),
    }

    let fallbacks = std::iter::once("english".to_string())
        .chain(list_languages_from_dir(&dirs.language_data_dir()))
        .map(|language| corpus_path_for(dirs, &language));
    for corpus in fallbacks {
        let fallback = Config {
            corpus: corpus.clone(),
            ..config.clone()
        };
        if let Ok(loaded) = load_with(dirs, fallback, None, &[]) {
            errors.push(format!("Loaded '{}' instead.", corpus.display()));
            return (loaded, errors);
        }
    }

    errors.push("No corpus could be loaded.".to_string());
    let engine = Arc::new(Oxeylyzer::new(Data::default(), config.clone()));
    let layouts = load_all_layouts(&config, dirs, &engine.language, &[]);
    let loaded = Loaded {
        config,
        languages: vec![(engine.language.clone(), 1.0)],
        engine,
        layouts,
    };
    (loaded, errors)
}

// ─── Tauri Commands ───────────────────────────────────────────────────────────

#[tauri::command]
fn backend_status(startup: tauri::State<'_, Startup>) -> BackendStatusDto {
    BackendStatusDto {
        ready: startup.ready.load(Ordering::SeqCst),
        error: startup.error.lock().unwrap().clone(),
    }
}

#[tauri::command(async)]
fn list_layouts(state: tauri::State<'_, AppState>) -> LayoutListDto {
    layout_list(&state)
}

/// Every layout, best first. Those that can't be analyzed are left out, like in the REPL.
fn layout_list(state: &AppState) -> LayoutListDto {
    let engine = state.engine.lock().unwrap().clone();
    let layouts: Vec<Layout> = state
        .layouts
        .lock()
        .unwrap()
        .values()
        .map(|l| l.layout.clone())
        .collect();
    let (mut layouts, not_analyzed): (Vec<_>, Vec<_>) =
        layouts
            .par_iter()
            .partition_map(|layout| match layout_to_dto(&engine, layout, &[]) {
                Ok(dto) => Either::Left(dto),
                Err(error) => Either::Right(SkippedDto {
                    name: layout.name.clone(),
                    error,
                    is_loaded: true,
                }),
            });
    layouts.sort_by(|a, b| {
        let by_score = b.stats.score.total_cmp(&a.stats.score);
        by_score.then_with(|| a.name.cmp(&b.name))
    });

    let mut skipped = state.layout_errors.lock().unwrap().clone();
    skipped.extend(not_analyzed);
    skipped.sort_by(|a, b| a.name.cmp(&b.name));

    LayoutListDto { layouts, skipped }
}

#[tauri::command]
fn list_languages(state: tauri::State<'_, AppState>) -> Vec<String> {
    let config = state.config.lock().unwrap().clone();
    list_languages_from_dir(&language_folder(&state.dirs, &config))
}

#[tauri::command]
fn current_language(state: tauri::State<'_, AppState>) -> LanguageDto {
    let languages = state.languages.lock().unwrap().clone();
    let sfr = state.engine.lock().unwrap().sfr() * 100.0;
    LanguageDto {
        description: describe_languages(&languages),
        languages,
        sfr: if sfr.is_finite() { sfr } else { 0.0 },
        included: state.included.lock().unwrap().clone(),
    }
}

/// The languages that have layouts.
#[tauri::command]
fn list_layout_languages(state: tauri::State<'_, AppState>) -> Vec<String> {
    let mut languages: Vec<String> = std::fs::read_dir(state.dirs.layouts_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    languages.sort();
    languages
}

/// Sets which other languages to load the layouts of, until the app is closed.
#[tauri::command(async)]
fn include_layouts(languages: Vec<String>, state: tauri::State<'_, AppState>) {
    *state.included.lock().unwrap() = languages;
    reload_layouts(&state);
}

/// Reads the config and all layouts again.
#[tauri::command(async)]
fn reload(state: tauri::State<'_, AppState>) -> Result<(), String> {
    apply_config(&state, parse_config(&read_config(&state)?)?)
}

#[tauri::command]
fn text_dir(state: tauri::State<'_, AppState>) -> String {
    state.dirs.text_dir().display().to_string()
}

#[tauri::command(async)]
fn analyze_layout(name: String, state: tauri::State<'_, AppState>) -> Result<LayoutDto, String> {
    let engine = state.engine.lock().unwrap().clone();
    let layout = get_layout(&state, &name)?;
    layout_to_dto(&engine, &layout, &[])
}

#[tauri::command(async)]
fn get_bigrams(
    name: String,
    category: String,
    count: usize,
    keys: Option<String>,
    disabled_indices: Option<Vec<usize>>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<BigramEntryDto>, String> {
    let (engine, fl) = prepare_custom(&state, &name, keys.as_deref(), disabled_indices)?;
    bigram_entries(&engine, &fl, &category, count)
}

/// The worst key pairs, with the same numbers as the matching command in the REPL.
fn bigram_entries(
    engine: &Oxeylyzer,
    fl: &FastLayout,
    category: &str,
    count: usize,
) -> Result<Vec<BigramEntryDto>, String> {
    let with_distance_1 = |pairs: &[PosPair]| {
        let pairs = pairs.iter().map(|&pair| BigramPair { pair, dist: 1 });
        pairs.collect::<Vec<_>>()
    };
    let pairs = match category {
        "sfbs" | "fspeed" => fl.fspeed_indices.all.to_vec(),
        "scissors" => with_distance_1(&fl.scissor_indices.pairs),
        "lsbs" => with_distance_1(&fl.lsb_indices.pairs),
        "pinky-ring" => with_distance_1(&fl.pinky_ring_indices.pairs),
        "stretches" => fl.stretch_indices.all_pairs.to_vec(),
        other => return Err(format!("Unknown bigram category: '{other}'")),
    };
    // Fspeed and stretches are negative scores, the others are percentages
    let is_score = matches!(category, "fspeed" | "stretches");

    let mut entries: Vec<BigramEntryDto> = pairs
        .iter()
        .filter_map(|pair| {
            let value = match category {
                "fspeed" => engine.pair_fspeed(fl, pair),
                "stretches" => engine.pair_stretch(fl, pair),
                _ => engine.pair_sfb(fl, pair) * 100,
            };
            Some(BigramEntryDto {
                bigram: typed(fl, &[fl.char(pair.pair.0)?, fl.char(pair.pair.1)?])?,
                percent: value as f64 / engine.data.bigram_total as f64,
            })
        })
        .collect();

    entries.sort_by(|a, b| match is_score {
        true => a.percent.total_cmp(&b.percent),
        false => b.percent.total_cmp(&a.percent),
    });
    entries.truncate(count);
    Ok(entries)
}

#[tauri::command(async)]
fn get_trigrams(
    name: String,
    category: String,
    count: usize,
    keys: Option<String>,
    disabled_indices: Option<Vec<usize>>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<TrigramEntryDto>, String> {
    use oxeylyzer_core::trigram_patterns::TrigramPattern;

    let (engine, fl) = prepare_custom(&state, &name, keys.as_deref(), disabled_indices)?;

    let wanted: &[TrigramPattern] = match category.as_str() {
        "inrolls" => &[TrigramPattern::Inroll],
        "outrolls" => &[TrigramPattern::Outroll],
        "onehands" => &[TrigramPattern::Onehand],
        "alternates" => &[TrigramPattern::Alternate, TrigramPattern::AlternateSfs],
        "redirects" => &[
            TrigramPattern::Redirect,
            TrigramPattern::RedirectSfs,
            TrigramPattern::BadRedirect,
            TrigramPattern::BadRedirectSfs,
        ],
        "sfts" => &[TrigramPattern::Sft],
        other => return Err(format!("Unknown trigram category: '{other}'")),
    };

    let trigram_total = engine.data.trigram_total as f64;
    // gen_trigrams is sorted by frequency descending, so the first `count`
    // matches are already the most frequent ones.
    let entries: Vec<TrigramEntryDto> = engine
        .data
        .gen_trigrams()
        .iter()
        .filter(|(t, _)| wanted.contains(&engine.get_trigram_pattern(&fl, t)))
        .filter_map(|(t, freq)| {
            Some(TrigramEntryDto {
                trigram: typed(&fl, t)?,
                percent: *freq as f64 / trigram_total * 100.0,
            })
        })
        .take(count)
        .collect();

    Ok(entries)
}

/// Analyzes other keys on a saved layout. The keys at `disabled_indices` are left out of the stats,
/// but not out of the keys of the result.
#[tauri::command(async)]
fn analyze_custom(
    name: String,
    keys: String,
    disabled_indices: Vec<usize>,
    state: tauri::State<'_, AppState>,
) -> Result<LayoutDto, String> {
    let engine = state.engine.lock().unwrap().clone();
    let layout = with_keys(&get_layout(&state, &name)?, &keys)?;
    layout_to_dto(&engine, &layout, &disabled_indices)
}

#[tauri::command]
fn get_char_frequencies(state: tauri::State<'_, AppState>) -> Result<Vec<CharFreqDto>, String> {
    let engine = state.engine.lock().unwrap().clone();
    let total = engine.data.char_total as f64;
    if total == 0.0 {
        return Ok(vec![]);
    }
    let freqs: Vec<CharFreqDto> = (0..engine.data.len())
        .filter_map(|i| {
            let c = engine.mapping.get_c(i as u8);
            // Skip the three special chars at indices 0-2
            if c == char::REPLACEMENT_CHARACTER
                || c == oxeylyzer_core::SHIFT_CHAR
                || c == oxeylyzer_core::SPACE_CHAR
            {
                return None;
            }
            let count = engine.data.chars()[i] as f64;
            Some(CharFreqDto {
                char: c.to_string(),
                percent: count / total * 100.0,
            })
        })
        .collect();
    Ok(freqs)
}

/// Switches to a language, or to a mix of them if there is more than one. With `save_as`, the mix
/// becomes a language of its own first. Returns something the user should know about that.
#[tauri::command(async)]
fn set_language(
    languages: Vec<(String, f64)>,
    save_as: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<Option<String>, String> {
    change_language(&state, languages, save_as)
}

fn change_language(
    state: &AppState,
    languages: Vec<(String, f64)>,
    save_as: Option<String>,
) -> Result<Option<String>, String> {
    // The REPL gets them as text, and this checks the shares in the same way
    let languages = match languages.as_slice() {
        [(name, _)] => vec![name.clone()],
        languages => {
            let languages = languages.iter();
            languages
                .map(|(name, share)| format!("{name}:{share}"))
                .collect()
        }
    };
    let languages = parse_languages(&languages).map_err(|e| e.to_string())?;

    let Some(name) = save_as else {
        switch_language(state, languages)?;
        return Ok(None);
    };
    let name = name.trim();
    if name.is_empty() {
        return Err("A name is required.".to_string());
    }
    let config = state.config.lock().unwrap().clone();
    let folder = language_folder(&state.dirs, &config);
    let mix = save_mix(&folder, &languages, name).map_err(|e| e.to_string())?;
    switch_language(state, vec![(name.to_string(), 1.0)])?;

    Ok((!mix.missing_context.is_empty()).then(|| {
        format!(
            "'{name}' can't be used for magic, adaptive, chiral and dead keys, because these \
            languages have no data for them: {}",
            mix.missing_context.join(", ")
        )
    }))
}

/// A single language is written to config.toml, so the choice survives restarts and later config
/// saves.
fn switch_language(state: &AppState, languages: Vec<(String, f64)>) -> Result<(), String> {
    let mut config = state.config.lock().unwrap().clone();
    let is_mix = languages.len() > 1;
    if !is_mix {
        let file = format!("{}.json", languages[0].0);
        config.corpus = config.corpus.with_file_name(file);
    }
    let included = state.included.lock().unwrap().clone();
    let loaded = load_with(&state.dirs, config, Some(languages), &included)?;
    if !is_mix {
        write_config(state, &loaded.config)?;
    }
    install(state, loaded);
    Ok(())
}

#[tauri::command(async)]
fn lookup_ngram(
    ngram: String,
    state: tauri::State<'_, AppState>,
) -> Result<NgramResultDto, String> {
    let engine = state.engine.lock().unwrap().clone();
    let data = &engine.data;

    // The corpus stores spaces as SPACE_CHAR.
    let ngram: String = ngram
        .chars()
        .map(|c| if c == ' ' { SPACE_CHAR } else { c })
        .collect();

    // get_u maps unknown characters to byte 0 (the replacement character);
    // report those instead of silently returning the replacement's stats.
    for c in ngram.chars() {
        if data.mapping.get_u(c) == 0 {
            return Err(format!("'{c}' does not appear in the current corpus."));
        }
    }

    match ngram.chars().count() {
        1 => {
            let c = ngram.chars().next().unwrap();
            let u = data.mapping.get_u(c);
            let percent = (data.get_char_u(u) as f64 / data.char_total as f64) * 100.0;
            Ok(NgramResultDto::Unigram {
                ch: c.to_string(),
                percent,
            })
        }
        2 => {
            let chars: Vec<char> = ngram.chars().collect();
            let (c1, c2) = (chars[0], chars[1]);
            let u1 = data.mapping.get_u(c1);
            let u2 = data.mapping.get_u(c2);
            let rev: String = [c2, c1].iter().collect();

            let fwd = (data.get_bigram_u([u1, u2]) as f64 / data.bigram_total as f64) * 100.0;
            let bwd = (data.get_bigram_u([u2, u1]) as f64 / data.bigram_total as f64) * 100.0;
            let skip_fwd =
                (data.get_skipgram_u([u1, u2]) as f64 / data.skipgram_total as f64) * 100.0;
            let skip_bwd =
                (data.get_skipgram_u([u2, u1]) as f64 / data.skipgram_total as f64) * 100.0;

            Ok(NgramResultDto::Bigram {
                bigram: ngram,
                rev,
                total: fwd + bwd,
                fwd,
                bwd,
                skip_total: skip_fwd + skip_bwd,
                skip_fwd,
                skip_bwd,
            })
        }
        3 => {
            let chars: Vec<char> = ngram.chars().collect();
            let t = [
                data.mapping.get_u(chars[0]),
                data.mapping.get_u(chars[1]),
                data.mapping.get_u(chars[2]),
            ];
            let &(_, occ) = data
                .gen_trigrams()
                .iter()
                .find(|&&(tf, _)| tf == t)
                .unwrap_or(&(t, 0));
            let percent = (occ as f64) / (data.trigram_total as f64) * 100.0;
            Ok(NgramResultDto::Trigram {
                trigram: ngram,
                percent,
            })
        }
        n => Err(format!(
            "Invalid ngram length {n}. Allowed: 1, 2, or 3 characters."
        )),
    }
}

/// Makes language data with the corpus config of a language, and switches to it unless it's `raw`.
#[tauri::command]
async fn load_corpus(
    language: String,
    raw: bool,
    app_handle: tauri::AppHandle,
) -> Result<String, String> {
    // Corpus processing is CPU-heavy and can take a long time for large texts —
    // run it on a blocking thread so the UI stays responsive.
    tauri::async_runtime::spawn_blocking(move || {
        load_language(&app_handle.state::<AppState>(), &language, raw)
    })
    .await
    .map_err(|e| format!("Corpus task failed: {e}"))?
}

fn load_language(state: &AppState, language: &str, raw: bool) -> Result<String, String> {
    let (_, path) = all_corpus_configs(state)?
        .into_iter()
        .find(|(name, _)| name == language)
        .ok_or_else(|| format!("Could not find a corpus config for '{language}'."))?;
    make_language_data(state, language, &path, raw)?;

    match raw {
        true => Ok(format!(
            "Saved raw data for {language}. Set the language to use it."
        )),
        false => {
            switch_language(state, vec![(language.to_string(), 1.0)])?;
            Ok(format!("Saved data for {language} and switched to it."))
        }
    }
}

fn all_corpus_configs(state: &AppState) -> Result<Vec<(String, PathBuf)>, String> {
    let pattern = state.config.lock().unwrap().corpus_configs.clone();
    corpus_configs(&state.dirs.data_dir().join(pattern)).map_err(|e| e.to_string())
}

fn make_language_data(
    state: &AppState,
    language: &str,
    config: &Path,
    raw: bool,
) -> Result<(), String> {
    let folder = language_folder(&state.dirs, &state.config.lock().unwrap());
    let data = CorpusConfig::load(config).and_then(|config| config.make_data(language, raw));
    let data = data.map_err(|e| e.to_string())?;
    data.save(folder).map_err(|e| e.to_string())
}

/// Makes the data of every language that has a corpus config. Most of them only have a config, so
/// it's normal that a lot of them fail.
#[tauri::command]
async fn load_all_corpora(
    raw: bool,
    app_handle: tauri::AppHandle,
) -> Result<LoadedCorporaDto, String> {
    tauri::async_runtime::spawn_blocking(move || {
        load_all_languages(&app_handle.state::<AppState>(), raw, |language| {
            let _ = app_handle.emit("corpus-progress", language);
        })
    })
    .await
    .map_err(|e| format!("Corpus task failed: {e}"))?
}

fn load_all_languages(
    state: &AppState,
    raw: bool,
    on_start: impl Fn(&str),
) -> Result<LoadedCorporaDto, String> {
    let mut result = LoadedCorporaDto {
        loaded: vec![],
        failed: vec![],
    };
    for (name, path) in all_corpus_configs(state)? {
        on_start(&name);
        match make_language_data(state, &name, &path, raw) {
            Ok(()) => result.loaded.push(name),
            Err(error) => result.failed.push(SkippedDto {
                name,
                error,
                is_loaded: false,
            }),
        }
    }
    Ok(result)
}

struct GenerateRun {
    engine: Arc<Oxeylyzer>,
    base: Layout,
    /// The characters on the keys to keep in place.
    pins: String,
    algorithm: Algorithm,
    max_rules: Option<usize>,
    max_swaps: Option<usize>,
    count: usize,
    max_cores: usize,
    cancel: Arc<AtomicBool>,
}

/// Runs generation on a pool sized by `max_cores` and returns the top 50
/// results plus whether the run was cancelled.
fn run_generation(
    run: &GenerateRun,
    on_progress: &(dyn Fn(usize) + Sync),
) -> Result<(Vec<Layout>, bool), String> {
    let (analyzer, base) = prepare(&run.engine, &run.base, &[])?;
    let pins = pin_positions(&base, &run.pins);
    let search = Search::new(
        &run.engine,
        &analyzer,
        &base,
        run.algorithm,
        run.max_rules,
        run.max_swaps,
    )
    .map_err(|e| e.to_string())?
    .with_cancel_flag(run.cancel.clone());
    let pool = ThreadPoolBuilder::new()
        .num_threads(run.max_cores)
        .build()
        .map_err(|e| format!("Failed to start worker threads: {e}"))?;

    pool.install(|| {
        let done = AtomicUsize::new(0);
        let last_emit = Mutex::new(std::time::Instant::now());
        let layouts = search.generate_n(run.count, &base, &pins).inspect(|_| {
            done.fetch_add(1, Ordering::Relaxed);
            // Fast algorithms finish thousands of layouts every second
            if let Ok(mut last_emit) = last_emit.try_lock()
                && last_emit.elapsed() >= Duration::from_millis(200)
            {
                *last_emit = std::time::Instant::now();
                on_progress(done.load(Ordering::Relaxed));
            }
        });
        let results = layouts
            .collect::<oxeylyzer_core::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;

        let layouts = best_first(results).into_iter().take(50);
        let layouts = layouts.map(|(_, layout)| layout.into()).collect();
        Ok((layouts, run.cancel.load(Ordering::Relaxed)))
    })
}

/// Keeps generated layouts so they can be saved, and names each one the way it's saved by default.
fn show_generated(
    state: &AppState,
    engine: &Arc<Oxeylyzer>,
    layouts: Vec<Layout>,
) -> Result<Vec<LayoutDto>, String> {
    let dtos = generated_dtos(state, engine, &layouts)?;
    *state.generated.lock().unwrap() = layouts;
    Ok(dtos)
}

fn generated_dtos(
    state: &AppState,
    engine: &Arc<Oxeylyzer>,
    layouts: &[Layout],
) -> Result<Vec<LayoutDto>, String> {
    let named = {
        let loaded = state.layouts.lock().unwrap();
        let language = layout_language(state);
        layouts
            .iter()
            .map(|layout| {
                let name = default_name(&state.dirs, &loaded, &language, layout)?;
                Ok(Layout {
                    name,
                    ..layout.clone()
                })
            })
            .collect::<Result<Vec<_>, String>>()?
    };
    named
        .par_iter()
        .map(|layout| layout_to_dto(engine, layout, &[]))
        .collect()
}

/// The last results with the current language and weights.
#[tauri::command(async)]
fn analyze_generated(state: tauri::State<'_, AppState>) -> Result<Vec<LayoutDto>, String> {
    let engine = state.engine.lock().unwrap().clone();
    let layouts = state.generated.lock().unwrap().clone();
    generated_dtos(&state, &engine, &layouts)
}

/// Generates layouts from a base layout. With `max_rules` or `max_swaps` it searches for magic rules
/// or adaptive swaps too, and doesn't use the algorithm.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn start_generate(
    base_layout: String,
    count: usize,
    pins: String,
    algorithm: String,
    max_rules: Option<usize>,
    max_swaps: Option<usize>,
    app_handle: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    // Reject overlapping runs — two concurrent runs would double CPU usage
    // and interleave their progress events.
    if state
        .generating
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("A generation run is already in progress.".to_string());
    }
    let guard = GeneratingGuard(state.generating.clone());
    state.cancel_flag.store(false, Ordering::Relaxed);

    let run = GenerateRun {
        engine: state.engine.lock().unwrap().clone(),
        base: get_layout(&state, &base_layout)?,
        pins,
        algorithm: match algorithm.as_str() {
            "hill" => Algorithm::HillClimb,
            "sa" => Algorithm::Annealing,
            "lahc" => Algorithm::LateAcceptance,
            _ => Algorithm::IteratedLocalSearch,
        },
        max_rules,
        max_swaps,
        count,
        max_cores: state.config.lock().unwrap().max_cores,
        cancel: state.cancel_flag.clone(),
    };

    std::thread::spawn(move || {
        let _guard = guard;
        let payload = match std::panic::catch_unwind(AssertUnwindSafe(|| {
            let (layouts, cancelled) = run_generation(&run, &|done| {
                let _ = app_handle.emit(
                    "generate-progress",
                    serde_json::json!({ "done": done, "total": run.count }),
                );
            })?;
            // The language can have changed since the start
            let state = app_handle.state::<AppState>();
            let layouts = show_generated(&state, &run.engine, layouts)?;
            Ok::<_, String>((layouts, cancelled))
        })) {
            Ok(Ok((results, cancelled))) => {
                serde_json::json!({ "results": results, "cancelled": cancelled })
            }
            Ok(Err(e)) => serde_json::json!({ "results": [], "cancelled": false, "error": e }),
            Err(panic) => serde_json::json!({
                "results": [],
                "cancelled": false,
                "error": format!("Generation failed: {}", panic_message(panic.as_ref())),
            }),
        };
        let _ = app_handle.emit("generate-done", payload);
    });

    Ok(())
}

#[tauri::command]
fn cancel_generate(state: tauri::State<'_, AppState>) {
    state.cancel_flag.store(true, Ordering::Relaxed);
}

/// Deletes a layout's file. Only files inside the managed layouts directory are
/// deleted; layouts loaded from other config globs belong to the user.
#[tauri::command(async)]
fn delete_layout(name: String, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let mut layouts = state.layouts.lock().unwrap();
    let key = name.to_lowercase();
    let path = &layouts
        .get(&key)
        .ok_or_else(|| format!("Layout '{name}' not found"))?
        .path;
    if !path.starts_with(state.dirs.layouts_dir()) {
        return Err(format!(
            "'{}' lives outside the managed layouts directory; delete it manually.",
            path.display()
        ));
    }
    std::fs::remove_file(path).map_err(|e| format!("Delete failed: {e}"))?;
    layouts.remove(&key);
    Ok(())
}

/// Saves a layout with other keys as a new one. Without a name, it gets the same one as in the REPL.
#[tauri::command(async)]
fn save_custom_layout(
    base_name: String,
    keys: String,
    new_name: String,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    let layout = with_keys(&get_layout(&state, &base_name)?, &keys)?;
    save_new_layout(&state, &layout, &new_name)
}

/// Saves one of the generated layouts, with the rules that were found for it.
#[tauri::command(async)]
fn save_generated_layout(
    index: usize,
    new_name: String,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    let layout = state.generated.lock().unwrap().get(index).cloned();
    let layout = layout.ok_or("This layout isn't available anymore.")?;
    save_new_layout(&state, &layout, &new_name)
}

/// Returns the name that the layout was saved with. This doesn't analyze it, because the current
/// language doesn't have to support its rules.
fn save_new_layout(state: &AppState, layout: &Layout, name: &str) -> Result<String, String> {
    let language = layout_language(state);
    let mut layouts = state.layouts.lock().unwrap();
    let name = match name.trim() {
        "" => default_name(&state.dirs, &layouts, &language, layout)?,
        name => name.to_string(),
    };
    let path = new_layout_path(&state.dirs, &layouts, &language, &name)?;

    // The authors and such are those of the base layout
    let layout = Layout {
        name,
        metadata: Arc::new(LayoutMetadata {
            authors: vec![],
            year: None,
            link: None,
            ..(*layout.metadata).clone()
        }),
        ..layout.clone()
    };
    let json =
        serde_json::to_string_pretty(&layout).map_err(|e| format!("Serialization failed: {e}"))?;
    Ok(write_layout(&mut layouts, path, &json)?.name)
}

/// The name that the REPL would give a layout, if that isn't taken yet.
fn default_name(
    dirs: &OxeylyzerDirs,
    layouts: &HashMap<String, LoadedLayout>,
    language: &str,
    layout: &Layout,
) -> Result<String, String> {
    let is_taken = |name: &str| {
        layouts.contains_key(&name.to_lowercase()) || layout_path(dirs, language, name).exists()
    };
    layout
        .default_name(is_taken)
        .ok_or_else(|| "Could not find a name for this layout, enter one instead.".to_string())
}

fn layout_path(dirs: &OxeylyzerDirs, language: &str, name: &str) -> PathBuf {
    let file = format!("{}.dof", file_stem(name).to_lowercase());
    dirs.layouts_dir().join(language).join(file)
}

/// Returns the layout's .dof file as written, so fields the core doesn't model
/// (extra layers, magic, combos, description) survive an edit.
#[tauri::command(async)]
fn get_layout_detail(
    name: String,
    state: tauri::State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let (path, layout) = {
        let layouts = state.layouts.lock().unwrap();
        let loaded = layouts
            .get(&name.to_lowercase())
            .ok_or_else(|| format!("Layout '{name}' not found"))?;
        (loaded.path.clone(), loaded.layout.clone())
    };
    match std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        Some(json) => Ok(json),
        None => serde_json::to_value(&layout).map_err(|e| e.to_string()),
    }
}

/// Saves an edited .dof. Keeping the name (ignoring case) overwrites the file the
/// layout was loaded from; a different name creates a new layout instead.
#[tauri::command(async)]
fn save_layout_edit(
    dof_json: serde_json::Value,
    original_name: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let layout: Layout =
        serde_json::from_value(dof_json.clone()).map_err(|e| format!("Invalid layout: {e}"))?;
    let json = serde_json::to_string_pretty(&dof_json).map_err(|e| e.to_string())?;
    let language = layout_language(&state);

    let mut layouts = state.layouts.lock().unwrap();
    let original_key = original_name.to_lowercase();
    if layout.name.trim().to_lowercase() == original_key {
        let path = layouts
            .get(&original_key)
            .ok_or_else(|| format!("Layout '{original_name}' not found"))?
            .path
            .clone();
        write_layout(&mut layouts, path, &json)?;
    } else {
        let path = new_layout_path(&state.dirs, &layouts, &language, &layout.name)?;
        write_layout(&mut layouts, path, &json)?;
    }
    Ok(())
}

#[tauri::command]
fn get_session(state: tauri::State<'_, AppState>) -> Result<SessionDto, String> {
    let path = state.dirs.session_file();
    if !path.exists() {
        return Ok(SessionDto {
            view: "layouts".to_string(),
            last_layout: None,
            heat_scheme: None,
        });
    }
    let json = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_session(session: SessionDto, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let path = state.dirs.session_file();
    let json = serde_json::to_string_pretty(&session).map_err(|e| e.to_string())?;
    std::fs::write(&path, &json).map_err(|e| e.to_string())
}

// ─── Config Commands ──────────────────────────────────────────────────────────

fn config_to_dto(config: &Config) -> ConfigDto {
    let w = &config.weights;
    ConfigDto {
        corpus: config.corpus.to_string_lossy().into_owned(),
        layouts: config
            .layouts
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        corpus_configs: config.corpus_configs.to_string_lossy().into_owned(),
        trigram_precision: config.trigram_precision,
        max_cores: config.max_cores,
        weights: WeightsDto {
            lateral_penalty: w.lateral_penalty,
            sfbs: w.sfbs,
            skbs: w.skbs,
            sfs: w.sfs,
            stretches: w.stretches,
            pinky_ring_bigrams: w.pinky_ring_bigrams,
            inrolls: w.inrolls,
            outrolls: w.outrolls,
            onehands: w.onehands,
            alternates: w.alternates,
            alternates_sfs: w.alternates_sfs,
            redirects: w.redirects,
            redirects_sfs: w.redirects_sfs,
            bad_redirects: w.bad_redirects,
            bad_redirects_sfs: w.bad_redirects_sfs,
            finger_weights: w.finger_weights.clone(),
            off_home: w.off_home,
            bottom_row: w.bottom_row,
        },
    }
}

fn dto_to_weights(w: &WeightsDto) -> Weights {
    Weights {
        lateral_penalty: w.lateral_penalty,
        sfbs: w.sfbs,
        skbs: w.skbs,
        sfs: w.sfs,
        stretches: w.stretches,
        pinky_ring_bigrams: w.pinky_ring_bigrams,
        inrolls: w.inrolls,
        outrolls: w.outrolls,
        onehands: w.onehands,
        alternates: w.alternates,
        alternates_sfs: w.alternates_sfs,
        redirects: w.redirects,
        redirects_sfs: w.redirects_sfs,
        bad_redirects: w.bad_redirects,
        bad_redirects_sfs: w.bad_redirects_sfs,
        finger_weights: w.finger_weights.clone(),
        off_home: w.off_home,
        bottom_row: w.bottom_row,
    }
}

#[tauri::command]
fn get_config(state: tauri::State<'_, AppState>) -> Result<ConfigDto, String> {
    let config = state.config.lock().unwrap();
    Ok(config_to_dto(&config))
}

/// Applies a config only after it loads, so a bad corpus path is rejected
/// instead of being written to config.toml.
#[tauri::command(async)]
fn set_config(config_dto: ConfigDto, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let config = Config {
        corpus: PathBuf::from(&config_dto.corpus),
        layouts: config_dto.layouts.iter().map(PathBuf::from).collect(),
        corpus_configs: PathBuf::from(&config_dto.corpus_configs),
        trigram_precision: config_dto.trigram_precision,
        max_cores: config_dto.max_cores,
        weights: dto_to_weights(&config_dto.weights),
    };
    apply_config(&state, config.clone())?;
    write_config(&state, &config)
}

#[tauri::command]
fn get_defaults() -> Result<ConfigDto, String> {
    Ok(config_to_dto(&Config::with_defaults()))
}

// ─── Weight Presets ───────────────────────────────────────────────────────────

fn preset_path(dirs: &OxeylyzerDirs, name: &str) -> Result<PathBuf, String> {
    let stem = file_stem(name);
    if stem.is_empty() {
        return Err("A preset name is required.".to_string());
    }
    Ok(dirs.weight_presets_dir().join(format!("{stem}.toml")))
}

#[tauri::command]
fn list_weight_presets(state: tauri::State<'_, AppState>) -> Result<Vec<String>, String> {
    let dir = state.dirs.weight_presets_dir();
    if !dir.exists() {
        return Ok(vec![]);
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".toml").map(str::to_string)
        })
        .collect();
    names.sort();
    Ok(names)
}

#[tauri::command]
fn save_weight_preset(
    name: String,
    weights: WeightsDto,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let path = preset_path(&state.dirs, &name)?;
    std::fs::create_dir_all(state.dirs.weight_presets_dir()).map_err(|e| e.to_string())?;
    let toml = toml::to_string_pretty(&weights).map_err(|e| e.to_string())?;
    std::fs::write(&path, toml).map_err(|e| e.to_string())
}

#[tauri::command]
fn load_weight_preset(
    name: String,
    state: tauri::State<'_, AppState>,
) -> Result<WeightsDto, String> {
    let path = preset_path(&state.dirs, &name)?;
    let s = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    toml::from_str::<WeightsDto>(&s).map_err(|e| format!("Failed to parse preset '{name}': {e}"))
}

// ─── Startup & File Watching ─────────────────────────────────────────────────

/// Downloads data on first run and builds [`AppState`] off the main thread, so
/// the window can show download progress instead of freezing.
fn init_backend(app: tauri::AppHandle, dirs: OxeylyzerDirs) {
    let mut errors = Vec::new();

    let emitter = app.clone();
    let emit_progress = move |p| {
        use oxeylyzer_resources::DownloadProgress;
        let payload = match &p {
            DownloadProgress::Connecting => serde_json::json!({"status": "connecting"}),
            DownloadProgress::Downloading {
                bytes_done,
                bytes_total,
            } => serde_json::json!({
                "status": "downloading",
                "bytesDone": bytes_done,
                "bytesTotal": bytes_total,
            }),
            DownloadProgress::Extracting => serde_json::json!({"status": "extracting"}),
            DownloadProgress::Done => serde_json::json!({"status": "done"}),
        };
        let _ = emitter.emit("download-progress", payload);
    };
    if dirs.is_first_run() {
        if let Err(e) = dirs.ensure_data(emit_progress) {
            errors.push(format!("Failed to download the data files: {e}."));
        }
    } else if let Err(e) = dirs.update_data(emit_progress) {
        errors.push(format!("Failed to update the language data: {e}."));
    }

    // ensure_config is idempotent; ensure_data already calls it on first run,
    // but call it here too so a missing config is always recovered.
    if let Err(e) = dirs.ensure_config() {
        errors.push(format!("Failed to write the default config: {e}."));
    }

    let (loaded, load_errors) = initial_load(&dirs);
    errors.extend(load_errors);

    let config_file = dirs.config_file();
    let layouts_dir = dirs.layouts_dir();
    app.manage(app_state(dirs, loaded));
    spawn_watcher(app.clone(), config_file, layouts_dir);

    let startup = app.state::<Startup>();
    if !errors.is_empty() {
        *startup.error.lock().unwrap() = Some(errors.join(" "));
    }
    startup.ready.store(true, Ordering::SeqCst);
    let _ = app.emit("backend-ready", ());
}

/// Reloads when config.toml or layout files change on disk.
fn spawn_watcher(app: tauri::AppHandle, config_file: PathBuf, layouts_dir: PathBuf) {
    use notify::{EventKind, RecursiveMode, Watcher, recommended_watcher};

    std::thread::spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = match recommended_watcher(tx) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("File watcher init failed: {e}");
                return;
            }
        };
        // Watching the directory rather than config.toml itself keeps working
        // after editors replace the file by renaming over it.
        if let Some(config_dir) = config_file.parent() {
            let _ = watcher.watch(config_dir, RecursiveMode::NonRecursive);
        }
        let _ = watcher.watch(&layouts_dir, RecursiveMode::Recursive);

        while let Ok(first) = rx.recv() {
            // Wait for the writes to settle: the first event fires as soon as a
            // file is created or truncated, before its contents are written.
            let mut events = vec![first];
            while let Ok(event) = rx.recv_timeout(Duration::from_millis(300)) {
                events.push(event);
            }
            let paths: Vec<PathBuf> = events
                .into_iter()
                .flatten()
                .filter(|e| {
                    matches!(
                        e.kind,
                        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                    )
                })
                .flat_map(|e| e.paths)
                .collect();

            let state = app.state::<AppState>();
            if paths
                .iter()
                .any(|p| p.file_name() == config_file.file_name())
            {
                match reload_changed_config(&state) {
                    Ok(true) => {
                        let _ = app.emit("config-reloaded", ());
                    }
                    Ok(false) => {}
                    Err(e) => {
                        let _ = app.emit("load-error", format!("Auto-reload failed: {e}"));
                    }
                }
            } else if paths
                .iter()
                .any(|p| p.extension().is_some_and(|e| e == "dof"))
            {
                reload_layouts(&state);
                let _ = app.emit("layouts-reloaded", ());
            }
        }
    });
}

// ─── Entry Point ──────────────────────────────────────────────────────────────

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let dirs = if let Ok(p) = std::env::var("OXEYLYZER_DATA_DIR") {
                OxeylyzerDirs::with_override(PathBuf::from(p))
            } else {
                OxeylyzerDirs::resolve().expect("failed to resolve data directory")
            };
            app.manage(Startup::default());
            let handle = app.handle().clone();
            std::thread::spawn(move || init_backend(handle, dirs));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            backend_status,
            list_layouts,
            list_languages,
            current_language,
            list_layout_languages,
            include_layouts,
            reload,
            text_dir,
            analyze_layout,
            analyze_custom,
            get_bigrams,
            get_trigrams,
            get_char_frequencies,
            set_language,
            lookup_ngram,
            load_corpus,
            load_all_corpora,
            start_generate,
            cancel_generate,
            get_layout_detail,
            save_layout_edit,
            delete_layout,
            save_custom_layout,
            save_generated_layout,
            analyze_generated,
            get_session,
            set_session,
            get_config,
            set_config,
            get_defaults,
            list_weight_presets,
            save_weight_preset,
            load_weight_preset,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway data root with a small english corpus and the core crate's gust layout.
    fn temp_dirs(tag: &str) -> (OxeylyzerDirs, PathBuf) {
        let core = Path::new("../../oxeylyzer-core/static");
        let root = std::env::temp_dir().join(format!("oxeylyzer-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = OxeylyzerDirs::with_override(root.clone());
        std::fs::create_dir_all(dirs.language_data_dir()).unwrap();
        let text = std::fs::read_to_string("../../LICENCE.md")
            .unwrap()
            .to_lowercase();
        let english = Data {
            name: "english".to_string(),
            ..Data::from(text.as_str())
        };
        english.save(dirs.language_data_dir()).unwrap();
        std::fs::create_dir_all(dirs.layouts_dir().join("english")).unwrap();
        std::fs::copy(
            core.join("layouts/gust.dof"),
            dirs.layouts_dir().join("english/gust.dof"),
        )
        .unwrap();
        (dirs, root)
    }

    fn state_for(dirs: OxeylyzerDirs) -> AppState {
        let (loaded, _) = initial_load(&dirs);
        app_state(dirs, loaded)
    }

    /// [`state_for`] with the layouts in the core crate, which have every kind of rule except dead
    /// keys, and one with those.
    fn state_with_rules(tag: &str) -> (AppState, PathBuf) {
        let (dirs, root) = temp_dirs(tag);
        for name in ["opal", "opal_adaptive", "neon"] {
            std::fs::copy(
                format!("../../oxeylyzer-core/static/layouts/{name}.dof"),
                dirs.layouts_dir().join(format!("english/{name}.dof")),
            )
            .unwrap();
        }
        let dead = r#"{
            "name": "dead", "board": "ortho", "fingering": "traditional",
            "layers": { "main": [
                "q w &acc r t  y u i o p", "a s d f g  h j k l ;", "z x c v b  n m , . /"
            ] },
            "dead": { "acc": { "a": "e" } }
        }"#;
        std::fs::write(dirs.layouts_dir().join("english/dead.dof"), dead).unwrap();
        (state_for(dirs), root)
    }

    fn run_for(state: &AppState, base: &str, algorithm: Algorithm, count: usize) -> GenerateRun {
        GenerateRun {
            engine: state.engine.lock().unwrap().clone(),
            base: get_layout(state, base).unwrap(),
            pins: String::new(),
            algorithm,
            max_rules: None,
            max_swaps: None,
            count,
            max_cores: 0,
            cancel: Arc::default(),
        }
    }

    /// Set `OXEYLYZER_PARITY_DATA` to a copy of a data folder to compare all layouts in it. This
    /// writes a config to it.
    #[test]
    fn everything_is_the_same_as_in_the_repl() {
        use oxeylyzer_repl::repl::{Repl, ReplResponse, Result as ReplResult};

        let (state, root) = match std::env::var("OXEYLYZER_PARITY_DATA") {
            Ok(root) => (
                state_for(OxeylyzerDirs::with_override(root.into())),
                PathBuf::new(),
            ),
            Err(_) => state_with_rules("parity"),
        };
        // This writes the config that the REPL loads
        write_config(&state, &state.config.lock().unwrap().clone()).unwrap();
        let mut repl = Repl::new(state.dirs.clone()).unwrap();
        let printed = |response: ReplResult<ReplResponse>| match response.unwrap() {
            ReplResponse::NoLayout { printable } => printable,
            other => panic!("{other:?}"),
        };

        let folders = std::fs::read_dir(state.dirs.layouts_dir()).unwrap();
        let folders = folders.map(|f| f.unwrap().file_name().into_string().unwrap());
        let folders = folders.collect::<Vec<_>>();
        repl.include(&folders).unwrap();
        *state.included.lock().unwrap() = folders;
        reload_layouts(&state);

        let LayoutListDto { layouts, .. } = layout_list(&state);
        // Best first here, worst first in the REPL
        let mut ranked = layouts
            .iter()
            .map(|l| format!("{: <15} {:.3}", l.name.to_lowercase(), l.stats.score))
            .collect::<Vec<_>>();
        let rank = printed(repl.rank());
        let mut repl_ranked = rank.lines().map(str::to_string).collect::<Vec<_>>();
        let scores = |ranked: &[String]| {
            let scores = ranked.iter().map(|l| l.rsplit_once(' ').unwrap().1);
            scores.map(str::to_string).collect::<Vec<_>>()
        };
        ranked.reverse();
        assert_eq!(scores(&ranked), scores(&repl_ranked));
        ranked.sort();
        repl_ranked.sort();
        assert_eq!(ranked, repl_ranked);
        eprintln!("comparing {} layouts", layouts.len());

        for dto in &layouts {
            let name = &dto.name;
            let (analyzer, layout) = repl.layout(name).unwrap();
            let stats = analyzer.get_layout_stats(&layout);
            let trigrams = &stats.trigram_stats;

            assert_eq!(dto.rules, RuleUsage::new(&analyzer, &layout).unwrap());
            let letters = dto.rules.chiral.iter().map(|c| c.letter);
            assert_eq!(letters.collect::<Vec<_>>(), layout.chiral.to_vec());
            assert_eq!(dto.stats.off_home, stats.off_home, "{name}");
            assert_eq!(dto.stats.bottom_row, stats.bottom_row, "{name}");
            assert_eq!(
                [
                    dto.stats.sfb,
                    dto.stats.skb,
                    dto.stats.dsfb,
                    dto.stats.fspeed,
                    dto.stats.stretches,
                    dto.stats.scissors,
                    dto.stats.lsbs,
                    dto.stats.pinky_ring,
                    dto.stats.inrolls,
                    dto.stats.redirects,
                    dto.stats.sfts,
                ],
                [
                    stats.sfb,
                    stats.skb,
                    stats.dsfb,
                    stats.fspeed,
                    stats.stretches,
                    stats.scissors,
                    stats.lsbs,
                    stats.pinky_ring,
                    trigrams.inrolls,
                    trigrams.redirects,
                    trigrams.sfts,
                ],
                "{name}"
            );

            let (engine, fl) = prepare_custom(&state, name, None, None).unwrap();
            type Command = fn(&Repl, &str, Option<usize>) -> ReplResult<ReplResponse>;
            let commands: [(&str, Command); 6] = [
                ("sfbs", Repl::sfbs),
                ("fspeed", Repl::fspeed),
                ("scissors", Repl::scissors),
                ("lsbs", Repl::lsbs),
                ("pinky-ring", Repl::pinky_ring),
                ("stretches", Repl::stretches),
            ];
            for (category, command) in commands {
                let unit = match category {
                    "fspeed" | "stretches" => "",
                    _ => "%",
                };
                let entries = bigram_entries(&engine, &fl, category, 10).unwrap();
                let entries = entries.iter().map(|e| {
                    let reversed = e.bigram.chars().rev().collect::<String>();
                    format!("{}/{reversed}: {:.3}{unit}", e.bigram, e.percent)
                });
                // Empty keys are only left out here
                let in_repl = printed(command(&repl, name, Some(10)));
                let in_repl = in_repl.lines().skip(1).map(str::to_string);
                let (empty, in_repl) =
                    in_repl.partition::<Vec<_>, _>(|line| line.contains(REPLACEMENT_CHAR));
                match empty.is_empty() {
                    true => assert_eq!(entries.len(), in_repl.len(), "{category} of {name}"),
                    false => assert!(entries.len() >= in_repl.len(), "{category} of {name}"),
                }
                for (entry, in_repl) in entries.zip(in_repl) {
                    assert_eq!(entry, in_repl, "{category} of {name}");
                }
            }
        }

        if root.exists() {
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn cancel_stops_generation_promptly() {
        let (dirs, root) = temp_dirs("cancel");
        let state = state_for(dirs);

        for algorithm in [
            Algorithm::HillClimb,
            Algorithm::IteratedLocalSearch,
            Algorithm::Annealing,
            Algorithm::LateAcceptance,
        ] {
            let run = run_for(&state, "gust", algorithm, 1_000_000);
            let cancel = run.cancel.clone();
            let canceller = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::Relaxed);
                std::time::Instant::now()
            });
            let (results, cancelled) = run_generation(&run, &|_| {}).unwrap();
            let stopped = std::time::Instant::now();
            let latency = stopped - canceller.join().unwrap();
            eprintln!(
                "{algorithm:?}: stopped {latency:?} after cancel, {} results",
                results.len()
            );
            assert!(cancelled);
            assert!(!results.is_empty());
            assert!(
                latency < Duration::from_secs(10),
                "{algorithm:?} took {latency:?}"
            );
        }

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn generated_layouts_are_sorted_and_keep_their_rules_and_pins() {
        let (state, root) = state_with_rules("generated");
        let engine = state.engine.lock().unwrap().clone();

        for (base, key) in [("dead", '▲'), ("opal", '★'), ("neon", 'e')] {
            let base = get_layout(&state, base).unwrap();
            let pin = base.keys.iter().position(|c| *c == key).unwrap();
            let run = GenerateRun {
                pins: key.to_string(),
                ..run_for(&state, &base.name, Algorithm::default(), 6)
            };
            let (results, _) = run_generation(&run, &|_| {}).unwrap();
            let results = show_generated(&state, &run.engine, results).unwrap();
            let generated = state.generated.lock().unwrap().clone();

            assert!(results.is_sorted_by(|a, b| a.stats.score >= b.stats.score));
            for (dto, layout) in results.iter().zip(&generated) {
                assert_eq!(layout.keys[pin], key, "{}", base.name);
                assert_eq!(layout.magic, base.magic);
                assert_eq!(layout.dead, base.dead);
                let analyzed = layout_to_dto(&engine, layout, &[]).unwrap();
                assert_eq!(dto.stats.score, analyzed.stats.score);
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rules_that_were_found_are_saved_under_the_name_from_the_repl() {
        let (state, root) = state_with_rules("found-rules");
        let run = GenerateRun {
            max_rules: Some(3),
            max_swaps: Some(2),
            ..run_for(&state, "opal", Algorithm::default(), 1)
        };
        let (results, _) = run_generation(&run, &|_| {}).unwrap();
        let found = results[0].clone();
        let shown = show_generated(&state, &run.engine, results).unwrap();
        assert!(shown[0].name.ends_with("1-ma"), "{}", shown[0].name);
        assert!(shown[0].rules.magic[0].rules.len() <= 3);

        let analyzed = |name: String| {
            layout_to_dto(&run.engine, &get_layout(&state, &name).unwrap(), &[]).unwrap()
        };
        let saved = analyzed(save_new_layout(&state, &found, "").unwrap());
        assert_eq!(saved.name, shown[0].name);
        assert_eq!(saved.rules, shown[0].rules);
        let loaded = get_layout(&state, &saved.name).unwrap();
        assert_eq!(loaded.magic, found.magic);
        assert_eq!(loaded.adaptive, found.adaptive);
        let second = save_new_layout(&state, &found, " ").unwrap();
        assert!(second.ends_with("2-ma"), "{second}");

        let run = GenerateRun {
            max_rules: Some(3),
            ..run_for(&state, "gust", Algorithm::default(), 1)
        };
        let error = run_generation(&run, &|_| {}).unwrap_err();
        assert!(error.contains("no magic key"), "{error}");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn swapped_keys_keep_their_rules_and_change_which_letters_are_chiral() {
        let (state, root) = state_with_rules("swapped");
        let engine = state.engine.lock().unwrap().clone();

        for name in ["dead", "opal", "opal-adaptive", "neon"] {
            let layout = get_layout(&state, name).unwrap();
            let mut keys = layout.keys.to_vec();
            keys.swap(0, 11);
            let swapped = with_keys(&layout, &keys.iter().collect::<String>()).unwrap();
            let saved = save_new_layout(&state, &swapped, &format!("{name} swapped")).unwrap();
            let saved_layout = get_layout(&state, &saved).unwrap();
            assert_eq!(saved_layout.keys, swapped.keys);
            assert_eq!(saved_layout.magic, layout.magic);
            assert_eq!(saved_layout.adaptive, layout.adaptive);
            assert_eq!(saved_layout.dead, layout.dead);
        }

        let neon = get_layout(&state, "neon").unwrap();
        let letter = neon.chiral[0];
        let left = neon.keys.iter().position(|c| *c == letter).unwrap();
        let without_left = layout_to_dto(&engine, &neon, &[left]).unwrap();
        assert_eq!(without_left.key_usage[left], 0.0);
        // The keys on screen don't change, but the other one is used for everything now
        assert_eq!(without_left.keys, typed_keys(&neon));
        assert!(without_left.rules.chiral.iter().all(|c| c.letter != letter));

        let other_hand = (0..neon.keys.len()).find(|&i| {
            neon.fingers[i].hand() != neon.fingers[left].hand()
                && typed_char(neon.keys[i], &neon.chiral) != letter
        });
        let mut keys = neon.keys.to_vec();
        keys.swap(left, other_hand.unwrap());
        let moved = with_keys(&neon, &keys.iter().collect::<String>()).unwrap();
        assert!(!moved.chiral.contains(&letter));
        assert_eq!(moved.keys.iter().filter(|c| **c == letter).count(), 2);

        std::fs::remove_dir_all(root).unwrap();
    }

    /// Which letters are chiral changes with these swaps, and with it what stands for the right keys.
    #[test]
    fn swapping_keys_again_never_changes_a_letter() {
        let (state, root) = state_with_rules("swapped-again");
        let layout = r#"{
            "name": "repeated", "board": "ortho", "fingering": "traditional",
            "layers": { "main": [
                "a b c d e  a b c d f", "g h i j k  l m n o p", "q r s t u  v w x y z"
            ] }
        }"#;
        let path = state.dirs.layouts_dir().join("english/repeated.dof");
        std::fs::write(path, layout).unwrap();
        reload_layouts(&state);
        let engine = state.engine.lock().unwrap().clone();
        let layout = get_layout(&state, "repeated").unwrap();
        assert_eq!(layout.chiral[..], ['a', 'b', 'c', 'd']);

        let mut expected = typed_keys(&layout).chars().collect::<Vec<_>>();
        let mut on_screen = typed_keys(&layout);
        for (a, b) in [(0, 9), (5, 11), (1, 17), (2, 3), (6, 24), (0, 9), (8, 19)] {
            expected.swap(a, b);
            let mut keys = on_screen.chars().collect::<Vec<_>>();
            keys.swap(a, b);
            let keys = keys.into_iter().collect::<String>();
            let swapped = with_keys(&layout, &keys).unwrap();
            on_screen = layout_to_dto(&engine, &swapped, &[]).unwrap().keys;
            assert_eq!(on_screen, expected.iter().collect::<String>());
        }
        let saved = with_keys(&layout, &on_screen).unwrap();
        let saved = save_new_layout(&state, &saved, "").unwrap();
        assert_eq!(typed_keys(&get_layout(&state, &saved).unwrap()), on_screen);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelling_a_search_for_rules_does_not_wait_for_all_rounds() {
        let (state, root) = state_with_rules("cancel-rules");
        let run = GenerateRun {
            max_rules: Some(10),
            max_swaps: Some(8),
            ..run_for(&state, "opal", Algorithm::default(), 1_000_000_000)
        };
        run.cancel.store(true, Ordering::Relaxed);
        let engine = run.engine.clone();
        let (analyzer, base) = prepare(&engine, &run.base, &[]).unwrap();
        let time = |cancelled: bool| {
            let search = Search::new(
                &engine,
                &analyzer,
                &base,
                run.algorithm,
                run.max_rules,
                run.max_swaps,
            );
            let search = search
                .unwrap()
                .with_cancel_flag(Arc::new(AtomicBool::new(cancelled)));
            let start = std::time::Instant::now();
            search.generate_n(1, &base, &[]).for_each(|layout| {
                layout.unwrap();
            });
            start.elapsed()
        };
        assert!(time(true) * 2 < time(false));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn progress_is_shown_for_each_layout() {
        let (state, root) = state_with_rules("progress");
        let threads = std::thread::available_parallelism().unwrap().get();
        let run = GenerateRun {
            max_rules: Some(10),
            max_swaps: Some(8),
            ..run_for(&state, "opal", Algorithm::default(), 2 * threads)
        };
        let shown = Mutex::new(Vec::new());
        let (results, cancelled) =
            run_generation(&run, &|done| shown.lock().unwrap().push(done)).unwrap();

        assert!(!cancelled);
        assert!(!results.is_empty());
        let shown = shown.into_inner().unwrap();
        assert!(shown.is_sorted());
        if threads > 1 {
            assert!(shown.iter().any(|done| done % threads != 0), "{shown:?}");
        }

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn results_survive_a_change_of_language() {
        let (state, root) = state_with_rules("changed-language");
        let run = run_for(&state, "opal", Algorithm::default(), 2);
        let (results, _) = run_generation(&run, &|_| {}).unwrap();
        let mut data = Data::from("the tea he ate there");
        data.context_ngrams = None;
        let old_data = Arc::new(Oxeylyzer::new(data, Config::with_defaults()));
        *state.engine.lock().unwrap() = old_data.clone();

        let shown = show_generated(&state, &run.engine, results.clone()).unwrap();
        assert_eq!(shown.len(), results.len());
        assert_eq!(state.generated.lock().unwrap().len(), results.len());
        assert!(generated_dtos(&state, &old_data, &results).is_err());
        // They can still be saved
        let name = save_new_layout(&state, &results[0], "").unwrap();
        assert_eq!(get_layout(&state, &name).unwrap().keys, results[0].keys);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn layouts_that_cannot_be_analyzed_are_reported() {
        let (state, root) = state_with_rules("skipped");
        std::fs::write(state.dirs.layouts_dir().join("english/bad.dof"), "{").unwrap();
        reload_layouts(&state);
        let mut data = Data::from("the tea he ate there");
        data.context_ngrams = None;
        *state.engine.lock().unwrap() = Arc::new(Oxeylyzer::new(data, Config::with_defaults()));

        let list = layout_list(&state);
        // Chiral letters are normal repeated keys with old data, like in the REPL
        let names = list.layouts.iter().map(|l| l.name.to_lowercase());
        let mut names = names.collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["gust", "neon"]);
        assert_eq!(list.skipped.len(), 4, "{:?}", list.skipped);
        let bad = list.skipped.iter().find(|s| s.name.ends_with("bad.dof"));
        assert!(!bad.unwrap().is_loaded);
        assert_eq!(list.skipped.iter().filter(|s| s.is_loaded).count(), 3);

        std::fs::remove_dir_all(root).unwrap();
    }

    fn write_corpus(dirs: &OxeylyzerDirs, language: &str, text: &str) {
        let configs = dirs.corpus_configs_dir().join("custom");
        std::fs::create_dir_all(&configs).unwrap();
        std::fs::create_dir_all(dirs.text_dir().join(language)).unwrap();
        std::fs::write(dirs.text_dir().join(language).join("text.txt"), text).unwrap();
        std::fs::write(
            configs.join(format!("{language}.toml")),
            format!("sources = [\"../../text/{language}\"]\nletters_to_lowercase = \"abcdefgh\""),
        )
        .unwrap();
    }

    #[test]
    fn corpora_are_cleaned_and_old_data_stays_if_that_fails() {
        let (dirs, root) = temp_dirs("corpus");
        write_corpus(&dirs, "letters", &"Abc zzz ".repeat(20));
        write_corpus(&dirs, "empty", "");
        let state = state_for(dirs);
        let current = || state.languages.lock().unwrap()[0].0.clone();
        let count = |c| state.engine.lock().unwrap().data.get_char(c);

        load_language(&state, "letters", true).unwrap();
        assert_eq!(current(), "english");
        load_language(&state, "letters", false).unwrap();
        assert_eq!(current(), "letters");
        assert_eq!((count('a'), count('A'), count('z')), (20, 0, 0));
        assert!(
            state
                .config
                .lock()
                .unwrap()
                .corpus
                .ends_with("letters.json")
        );

        let english = corpus_path_for(&state.dirs, "english");
        std::fs::copy(&english, corpus_path_for(&state.dirs, "empty")).unwrap();
        assert!(load_language(&state, "empty", false).is_err());
        assert!(load_language(&state, "klingon", false).is_err());
        assert_eq!(current(), "letters");
        assert_eq!(
            std::fs::read(corpus_path_for(&state.dirs, "empty")).unwrap(),
            std::fs::read(english).unwrap()
        );

        let all = load_all_languages(&state, false, |_| {}).unwrap();
        assert_eq!(all.loaded, ["letters"]);
        assert_eq!(all.failed.len(), 1);
        assert_eq!(all.failed[0].name, "empty");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn languages_can_be_mixed_and_saved() {
        let (dirs, root) = temp_dirs("mix");
        write_corpus(&dirs, "letters", &"abc ".repeat(20));
        let state = state_for(dirs);
        load_language(&state, "letters", false).unwrap();
        let mix = |a: f64, b: f64| vec![("english".to_string(), a), ("letters".to_string(), b)];
        let config = state.config.lock().unwrap().clone();

        change_language(&state, mix(3.0, 1.0), None).unwrap();
        assert_eq!(
            describe_languages(&state.languages.lock().unwrap()),
            "english (75.0%), letters (25.0%)"
        );
        assert_eq!(layout_language(&state), "english");
        assert!(state.layouts.lock().unwrap().contains_key("gust"));
        assert_eq!(state.config.lock().unwrap().corpus, config.corpus);
        // Changing something else in the config doesn't end the mix, but another corpus does
        apply_config(&state, config.clone()).unwrap();
        assert_eq!(state.languages.lock().unwrap().len(), 2);

        assert!(change_language(&state, mix(0.0, 1.0), None).is_err());
        assert!(change_language(&state, mix(1.0, 1.0), Some("letters".into())).is_err());
        assert_eq!(state.languages.lock().unwrap()[0].1, 3.0);

        change_language(&state, mix(1.0, 1.0), Some("both".into())).unwrap();
        assert_eq!(*state.languages.lock().unwrap(), [("both".into(), 1.0)]);
        assert!(corpus_path_for(&state.dirs, "both").exists());
        apply_config(&state, config).unwrap();
        assert_eq!(layout_language(&state), "letters");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn included_layouts_stay_when_the_language_changes() {
        let (dirs, root) = temp_dirs("include");
        write_corpus(&dirs, "letters", &"abc ".repeat(20));
        let folder = dirs.layouts_dir().join("other");
        std::fs::create_dir_all(&folder).unwrap();
        let neon = "../../oxeylyzer-core/static/layouts/neon.dof";
        std::fs::copy(neon, folder.join("neon.dof")).unwrap();
        let state = state_for(dirs);
        let has_neon = || state.layouts.lock().unwrap().contains_key("neon");

        assert!(!has_neon());
        *state.included.lock().unwrap() = vec!["other".to_string()];
        reload_layouts(&state);
        assert!(has_neon());
        load_language(&state, "letters", false).unwrap();
        assert!(has_neon());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_survives_a_broken_config_and_a_missing_corpus() {
        let (dirs, root) = temp_dirs("startup");

        std::fs::write(dirs.config_file(), "this is not toml [").unwrap();
        let (loaded, errors) = initial_load(&dirs);
        assert!(
            errors[0].contains("Couldn't read config.toml"),
            "{errors:?}"
        );
        assert!(loaded.layouts.0.contains_key("gust"));

        let broken = Config {
            corpus: dirs.language_data_dir().join("klingon.json"),
            ..seed_config(&dirs)
        };
        std::fs::write(dirs.config_file(), toml::to_string(&broken).unwrap()).unwrap();
        let (loaded, errors) = initial_load(&dirs);
        assert!(
            errors.iter().any(|e| e.contains("klingon.json")),
            "{errors:?}"
        );
        assert_eq!(loaded.config.corpus, corpus_path_for(&dirs, "english"));
        assert!(loaded.engine.data.char_total > 0);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_layouts_load_even_when_the_globs_point_elsewhere() {
        let (dirs, root) = temp_dirs("globs");
        let config = Config {
            layouts: vec![dirs.layouts_dir().join("dutch").join("*.dof")],
            ..seed_config(&dirs)
        };
        let (layouts, _) = load_all_layouts(&config, &dirs, "english", &[]);
        assert_eq!(
            layouts["gust"].path,
            dirs.layouts_dir().join("english/gust.dof")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn watcher_reload_skips_the_apps_own_config_writes() {
        let (dirs, root) = temp_dirs("watch");
        let state = state_for(dirs);

        let mut config = state.config.lock().unwrap().clone();
        config.weights.sfbs = -9.0;
        write_config(&state, &config).unwrap();
        assert!(!reload_changed_config(&state).unwrap());

        config.weights.sfbs = -3.0;
        std::fs::write(state.dirs.config_file(), toml::to_string(&config).unwrap()).unwrap();
        assert!(reload_changed_config(&state).unwrap());
        assert_eq!(state.config.lock().unwrap().weights.sfbs, -3.0);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn data_with_another_name_than_its_file_can_be_reloaded() {
        let (dirs, root) = temp_dirs("other-name");
        std::fs::copy(
            "../../oxeylyzer-core/static/language_data/english.json",
            corpus_path_for(&dirs, "english"),
        )
        .unwrap();
        let state = state_for(dirs);
        assert_eq!(layout_language(&state), "english");
        assert!(state.layouts.lock().unwrap().contains_key("gust"));

        let config = state.config.lock().unwrap().clone();
        apply_config(&state, config).unwrap();

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_stem_strips_path_separators_and_keeps_dots() {
        assert_eq!(file_stem("../etc/passwd"), ".._etc_passwd");
        assert_eq!(file_stem(" my layout v1.5 "), "my_layout_v1.5");
        assert_eq!(file_stem("a:b*c?d"), "a_b_c_d");
    }

    #[test]
    fn new_layout_path_keeps_dotted_names_and_rejects_taken_ones() {
        let root = std::env::temp_dir().join(format!("oxeylyzer-test-{}", std::process::id()));
        let dirs = OxeylyzerDirs::with_override(root.clone());
        let mut layouts = HashMap::new();

        let path = new_layout_path(&dirs, &layouts, "english", "Gen v1.5").unwrap();
        assert_eq!(path.file_name().unwrap(), "gen_v1.5.dof");
        assert!(new_layout_path(&dirs, &layouts, "english", "  ").is_err());

        std::fs::write(&path, "{}").unwrap();
        assert!(new_layout_path(&dirs, &layouts, "english", "gen v1.5").is_err());

        layouts.insert(
            "qwerty".to_string(),
            LoadedLayout {
                layout: Layout::load("../../oxeylyzer-core/static/layouts/gust.dof").unwrap(),
                path: PathBuf::from("/elsewhere/qwerty.dof"),
            },
        );
        assert!(new_layout_path(&dirs, &layouts, "english", "QWERTY").is_err());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn presets_from_before_a_weight_existed_still_load() {
        let weights = config_to_dto(&Config::with_defaults()).weights;
        let mut preset = toml::Value::try_from(&weights).unwrap();
        for new in ["skbs", "off_home", "bottom_row"] {
            preset.as_table_mut().unwrap().remove(new).unwrap();
        }
        let loaded: WeightsDto = toml::from_str(&toml::to_string(&preset).unwrap()).unwrap();
        assert_eq!(loaded.sfbs, weights.sfbs);
        assert_eq!(loaded.off_home.pinky, 0.0);
    }

    #[test]
    fn config_round_trips_through_toml() {
        let config = Config {
            corpus: PathBuf::from("/data/\"quoted\" dir/english.json"),
            ..Config::with_defaults()
        };
        let toml = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml).unwrap();
        assert_eq!(parsed.corpus, config.corpus);
        assert_eq!(parsed.weights.stretches, config.weights.stretches);
        assert_eq!(parsed.layouts, config.layouts);
    }
}
