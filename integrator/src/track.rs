//! What became of each pull request the integrator opened. Kept in the run's folder, so the
//! balancer can report on its reviewers without signing in to GitHub.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::forge::State;

/// Its name in the run's folder.
pub const FILE: &str = "pull.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tracked {
    /// Owner and name, such as `me/pilot`.
    pub repo: String,
    pub number: u64,
    pub url: String,
    /// The commit the integrator pushed.
    pub commit: String,
    pub state: State,
}

pub fn save(run: &Path, tracked: &Tracked) -> Result<()> {
    let path = run.join(FILE);
    let text = serde_json::to_string_pretty(tracked)?;
    std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))
}

pub fn load(run: &Path) -> Result<Option<Tracked>> {
    let path = run.join(FILE);
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)?;
    let tracked =
        serde_json::from_str(&text).with_context(|| format!("{} is damaged", path.display()))?;
    Ok(Some(tracked))
}

/// Asks about every pull request that was still open and saves what became of it. Returns each
/// run's folder name with its pull request, oldest first.
pub fn sync(
    runs: &Path,
    ask: &dyn Fn(&Tracked) -> Result<State>,
) -> Result<Vec<(String, Tracked)>> {
    let entries = match std::fs::read_dir(runs) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(e).with_context(|| format!("cannot read {}", runs.display()));
        }
    };
    let mut folders: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    let mut all = Vec::new();
    for folder in folders {
        let Some(mut tracked) = load(&folder)? else {
            continue;
        };
        if tracked.state == State::Open {
            let state = ask(&tracked)?;
            if state != tracked.state {
                tracked.state = state;
                save(&folder, &tracked)?;
            }
        }
        let name = folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        all.push((name, tracked));
    }
    Ok(all)
}
