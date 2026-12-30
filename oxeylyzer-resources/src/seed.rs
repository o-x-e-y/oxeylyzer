use oxeylyzer_core::weights::Config;

use crate::{
    OxeylyzerDirs, ResourceError,
    download::{self, DownloadProgress},
};

pub fn ensure_data<F>(dirs: &OxeylyzerDirs, progress: F) -> Result<(), ResourceError>
where
    F: Fn(DownloadProgress) + Send + 'static,
{
    // Download data files into $XDG_DATA_HOME/oxeylyzer if not already present.
    if !download::is_downloaded(dirs.data_dir()) {
        download::download_and_extract(dirs.data_dir(), progress)?;
    }

    ensure_config(dirs)
}

pub fn update_data<F>(dirs: &OxeylyzerDirs, progress: F) -> Result<(), ResourceError>
where
    F: Fn(DownloadProgress) + Send + 'static,
{
    match download::is_up_to_date(dirs.data_dir()) {
        true => Ok(()),
        false => download::download_and_update(dirs.data_dir(), progress),
    }
}

/// Writes a default `config.toml` to the config root if one does not exist.
///
/// Idempotent — safe to call on every startup.
pub fn ensure_config(dirs: &OxeylyzerDirs) -> Result<(), ResourceError> {
    let config_file = dirs.config_file();
    if !config_file.exists() {
        if let Some(parent) = config_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&config_file, default_config_toml(dirs)?)?;
    }
    Ok(())
}

/// Builds a default `config.toml` string from `Config::default()` with paths
/// pointing into the data root for this installation.
fn default_config_toml(dirs: &OxeylyzerDirs) -> Result<String, ResourceError> {
    let config = Config {
        corpus: dirs.language_data_dir().join("english.json"),
        layouts: vec![
            dirs.layouts_dir().join("english").join("*.dof"),
            dirs.layouts_dir().join("shai").join("*.dof"),
        ],
        corpus_configs: dirs.corpus_configs_dir().join("**").join("*.toml"),
        ..Default::default()
    };

    toml::to_string_pretty(&config).map_err(|e| ResourceError::Config(e.to_string()))
}
