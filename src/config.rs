use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize, Serialize)]
pub struct Config {
    pub jvm_path: PathBuf,
    pub javac_path: PathBuf,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Setting {
    pub(crate) config_path: PathBuf,
}

fn config_dir() -> Result<PathBuf> {
    dirs::config_dir()
        .map(|d| d.join("jrun"))
        .context("cannot determine the config directory for this system")
}

pub fn setting_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("setting.json"))
}

pub fn default_config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.json"))
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&content)
        .with_context(|| format!("parsing {}", path.display()))
}

pub fn write_json<T: Serialize>(value: &T, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let content = serde_json::to_string(value)?;
    std::fs::write(path, content)
        .with_context(|| format!("writing {}", path.display()))
}
