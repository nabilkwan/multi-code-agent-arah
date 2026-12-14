use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

/// The GitHub App the integrator acts as.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub app_id: u64,
    pub installation_id: u64,
    /// The App's private key file, readable by the user only.
    pub private_key: PathBuf,
    #[serde(default = "api")]
    pub api: String,
}

fn api() -> String {
    "https://api.github.com".into()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("cannot read {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(toml::from_str(text)?)
    }

    /// Refuses a key that other users could read, as ssh does.
    pub fn read_key(&self) -> Result<Vec<u8>> {
        let path = &self.private_key;
        let mode = std::fs::metadata(path)
            .with_context(|| format!("cannot read {}", path.display()))?
            .permissions()
            .mode();
        ensure!(
            mode & 0o077 == 0,
            "{} can be read by other users; run: chmod 600 {}",
            path.display(),
            path.display()
        );
        Ok(std::fs::read(path)?)
    }
}

pub fn default_path() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("INTEGRATOR_CONFIG_DIR") {
        return Ok(PathBuf::from(dir).join("config.toml"));
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(base.join("arah-integrator/config.toml"))
}

/// The balancer's runs, found the way the balancer finds its state folder.
pub fn balancer_runs() -> Result<PathBuf> {
    let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
    let state = match (set("BALANCER_STATE_DIR"), set("XDG_STATE_HOME")) {
        (Some(dir), _) => PathBuf::from(dir),
        (None, Some(dir)) => PathBuf::from(dir).join("balancer"),
        (None, None) => {
            PathBuf::from(set("HOME").context("HOME is not set")?).join(".local/state/balancer")
        }
    };
    Ok(state.join("runs"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp::TempDir;

    #[test]
    fn a_key_others_can_read_is_refused() {
        let temp = TempDir::new().unwrap();
        let key = temp.path().join("key.pem");
        std::fs::write(&key, "key").unwrap();
        let text = format!(
            "app_id = 1\ninstallation_id = 2\nprivate_key = {:?}\n",
            key.display().to_string()
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.api, "https://api.github.com");
        for (mode, ok) in [(0o600, true), (0o400, true), (0o640, false), (0o604, false)] {
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(config.read_key().is_ok(), ok, "{mode:o}");
        }
        assert!(Config::parse(&format!("{text}token = \"x\"\n")).is_err());
    }
}
