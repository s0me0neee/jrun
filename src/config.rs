use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::Write;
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
    replace_file(path, content.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

// Rename into place so a concurrent jrun never reads a half-written file
fn replace_file(path: &Path, content: &[u8]) -> Result<()> {
    // Write through symlinked configs instead of replacing the link
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let dir = path.parent().context("path has no parent")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(content)?;
    tmp.persist(&path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_writes_are_never_seen_half_done() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jrun/setting.json");
        let setting = Setting {
            config_path: "config.json".into(),
        };
        write_json(&setting, &path).unwrap();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..200 {
                        write_json(&setting, &path).unwrap();
                        read_json::<Setting>(&path).unwrap();
                    }
                });
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn writes_through_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let (real, link) =
            (dir.path().join("real.json"), dir.path().join("link.json"));
        std::fs::write(&real, "{}").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_json(&vec![1], &link).unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "[1]");
    }
}
