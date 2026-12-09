use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::{Agent, Config, ReaderKind};
use crate::usage::{Reading, antigravity, claude, kiro};
use crate::{exec, score};

const TIMEOUT: Duration = Duration::from_secs(60);

/// Reads an agent's usage, given its name, its settings and an empty folder.
pub type Reader = dyn Fn(&str, &Agent, &Path) -> Result<Reading> + Send + Sync;

pub struct Store {
    dir: PathBuf,
    /// Held while usage is read and saved.
    usage: Mutex<()>,
    reader: Box<Reader>,
}

#[derive(Default)]
pub struct Snapshot {
    pub readings: BTreeMap<String, Reading>,
    pub warnings: Vec<String>,
}

impl Snapshot {
    pub fn warn(&self) {
        for warning in &self.warnings {
            eprintln!("warning: {warning}");
        }
    }

    /// Share of credits left per agent, from 0 to 1.
    pub fn remaining(&self) -> BTreeMap<String, f64> {
        self.readings
            .iter()
            .map(|(name, reading)| (name.clone(), score::remaining(reading)))
            .collect()
    }
}

impl Store {
    pub fn open(dir: PathBuf) -> Result<Self> {
        Self::with_reader(dir, Box::new(read))
    }

    pub fn with_reader(dir: PathBuf, reader: Box<Reader>) -> Result<Self> {
        let store = Self {
            dir,
            usage: Mutex::new(()),
            reader,
        };
        std::fs::create_dir_all(store.workspace())
            .with_context(|| format!("cannot create {}", store.workspace().display()))?;
        Ok(store)
    }

    /// Empty folder the agents are started in to read usage.
    pub fn workspace(&self) -> PathBuf {
        self.dir.join("workspace")
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Held while agents work, so two runs never compete for credits.
    pub fn lock(&self) -> Result<File> {
        let file = File::create(self.dir.join("lock"))?;
        file.try_lock()
            .context("another run or exam is in progress")?;
        Ok(file)
    }

    /// Reading usage renews sign-ins, which agents cannot do inside the sandbox.
    pub fn renew(&self, config: &Config, name: &str) {
        let _ = self.read_some(config, |n, cached| n == name && !cached);
    }

    /// The last readings, without starting any agent.
    pub fn saved(&self, config: &Config) -> Result<Snapshot> {
        self.read_some(config, |_, _| false)
    }

    /// Adds a line to the run log.
    pub fn log<T: Serialize>(&self, record: &T) -> Result<()> {
        let mut file = File::options()
            .create(true)
            .append(true)
            .open(self.dir.join("runs.jsonl"))?;
        writeln!(file, "{}", serde_json::to_string(record)?)?;
        Ok(())
    }

    pub fn last_picked(&self) -> BTreeMap<String, Timestamp> {
        load(&self.dir.join("picks.json")).unwrap_or_default()
    }

    pub fn record_picks(&self, names: &[&str]) -> Result<()> {
        let mut picks = self.last_picked();
        for name in names {
            picks.insert((*name).to_string(), Timestamp::now());
        }
        save(&self.dir.join("picks.json"), &picks)
    }

    pub fn snapshot(&self, config: &Config, refresh: bool) -> Result<Snapshot> {
        self.read_some(config, |_, cached| refresh || !cached)
    }

    /// `wanted` gets an agent's name and whether its last reading is recent.
    fn read_some(&self, config: &Config, wanted: impl Fn(&str, bool) -> bool) -> Result<Snapshot> {
        let _turn = self.usage.lock().unwrap_or_else(PoisonError::into_inner);
        let path = self.dir.join("usage.json");
        let mut warnings = Vec::new();
        let mut saved: BTreeMap<String, Reading> = match load(&path) {
            Ok(saved) => saved,
            Err(_) if !path.exists() => BTreeMap::new(),
            Err(e) => {
                warnings.push(format!("saved usage ignored: {e:#}"));
                BTreeMap::new()
            }
        };
        let cache = SignedDuration::from_mins(config.cache_minutes.into());
        let stale = SignedDuration::from_hours(config.stale_hours.into());
        let now = Timestamp::now();

        let workspace = self.workspace();
        let fresh: Vec<_> = std::thread::scope(|scope| {
            let jobs: Vec<_> = config
                .agents
                .iter()
                .filter(|(name, agent)| {
                    let cached = saved.get(*name).is_some_and(|r| r.is_usable(now, cache));
                    agent.enabled && wanted(name, cached)
                })
                .map(|(name, agent)| (name, scope.spawn(|| (self.reader)(name, agent, &workspace))))
                .collect();
            jobs.into_iter()
                .map(|(name, job)| {
                    let result = job
                        .join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("the reader crashed")));
                    (name.clone(), result)
                })
                .collect()
        });

        let now = Timestamp::now();
        let mut readings = BTreeMap::new();
        for (name, result) in fresh {
            match result {
                Ok(reading) => {
                    saved.insert(name, reading);
                }
                Err(e) => match saved.get(&name) {
                    Some(old) if old.is_usable(now, stale) => {
                        let minutes = now.duration_since(old.taken_at).as_mins();
                        warnings.push(format!(
                            "{name}: {e:#}. Using the reading from {minutes} min ago"
                        ));
                    }
                    _ => {
                        warnings.push(format!("{name}: {e:#}"));
                        saved.remove(&name);
                    }
                },
            }
        }
        for (name, reading) in &saved {
            if config.agents.get(name).is_some_and(|a| a.enabled) {
                readings.insert(name.clone(), reading.clone());
            }
        }
        if let Err(e) = save(&path, &saved) {
            warnings.push(format!("usage not saved: {e:#}"));
        }
        Ok(Snapshot { readings, warnings })
    }
}

fn read(name: &str, agent: &Agent, workspace: &Path) -> Result<Reading> {
    let binary = agent.binary.as_deref().unwrap_or(name);
    let output = |args: &[&str]| {
        let mut command = Command::new(binary);
        command.args(args).current_dir(workspace);
        exec::run(command, TIMEOUT)
    };
    let text = match agent.reader {
        ReaderKind::Antigravity => output(antigravity::ARGS)?,
        ReaderKind::Claude => output(claude::ARGS)?,
        ReaderKind::Kiro => kiro::read_screen(binary, workspace, TIMEOUT)?,
    };
    let taken_at = Timestamp::now();
    let limits = match agent.reader {
        ReaderKind::Antigravity => antigravity::parse(&text)?,
        ReaderKind::Claude => claude::parse(&text, taken_at)?,
        ReaderKind::Kiro => kiro::parse(&text, agent.bonus_start, taken_at)?,
    };
    Ok(Reading { taken_at, limits })
}

fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = std::fs::read_to_string(path)?;
    serde_json::from_str(&text).with_context(|| format!("cannot read {}", path.display()))
}

/// Writes through a temporary file, so a crash never leaves half a file.
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temp, serde_json::to_string_pretty(value)?)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}
