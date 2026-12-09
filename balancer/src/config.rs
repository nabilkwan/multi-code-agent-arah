use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

pub const EXAMPLE: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Plan,
    Code,
    Review,
    Test,
    Fix,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Low,
    Medium,
    High,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Deserialize, Serialize, ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Low,
    #[default]
    Normal,
    High,
}

impl Role {
    /// Credits never make up for a model that is too weak.
    pub fn min_level(self, risk: Risk) -> Level {
        if risk == Risk::Low && self != Self::Review {
            Level::Low
        } else {
            Level::Medium
        }
    }

    /// The author must not judge its own work.
    pub fn excludes_author(self) -> bool {
        matches!(self, Self::Review | Self::Test)
    }

    pub fn may_use_reserve(self) -> bool {
        matches!(self, Self::Review | Self::Fix)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReaderKind {
    Claude,
    Antigravity,
    Kiro,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    #[serde(default = "yes")]
    pub enabled: bool,
    pub reader: ReaderKind,
    /// Defaults to the agent's name.
    pub binary: Option<String>,
    pub family: Option<String>,
    pub model: Option<String>,
    pub roles: Vec<Role>,
    #[serde(default)]
    pub level: Level,
    #[serde(default = "one")]
    pub weight: f64,
    pub bonus_start: Option<jiff::civil::Date>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "reserve_percent")]
    pub reserve_percent: f64,
    #[serde(default = "cache_minutes")]
    pub cache_minutes: u32,
    #[serde(default = "stale_hours")]
    pub stale_hours: u32,
    #[serde(default = "agent_minutes")]
    pub agent_minutes: u32,
    pub agents: BTreeMap<String, Agent>,
}

fn yes() -> bool {
    true
}
fn one() -> f64 {
    1.0
}
fn reserve_percent() -> f64 {
    15.0
}
fn cache_minutes() -> u32 {
    5
}
fn stale_hours() -> u32 {
    24
}
fn agent_minutes() -> u32 {
    20
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        ensure!(
            (0.0..100.0).contains(&config.reserve_percent),
            "reserve_percent must be from 0 to below 100"
        );
        ensure!(
            (1..=120).contains(&config.agent_minutes),
            "agent_minutes must be from 1 to 120"
        );
        for (name, agent) in &config.agents {
            ensure!(
                agent.weight.is_finite() && agent.weight > 0.0,
                "agents.{name}: weight must be above 0"
            );
            ensure!(
                !agent.roles.is_empty(),
                "agents.{name}: roles must not be empty"
            );
        }
        if !config.agents.values().any(|agent| agent.enabled) {
            bail!("no agents are enabled");
        }
        Ok(config)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| {
            format!(
                "cannot read {}; run `balancer init` to create it",
                path.display()
            )
        })?;
        Self::parse(&text).with_context(|| format!("invalid config {}", path.display()))
    }
}

/// `BALANCER_<KIND>_DIR` overrides the XDG location, mainly for tests.
fn dir(kind: &str, xdg: &str, fallback: &str) -> Result<PathBuf> {
    let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
    if let Some(path) = set(&format!("BALANCER_{kind}_DIR")) {
        return Ok(path.into());
    }
    if let Some(path) = set(xdg) {
        return Ok(PathBuf::from(path).join("balancer"));
    }
    let home = set("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(fallback).join("balancer"))
}

pub fn config_dir() -> Result<PathBuf> {
    dir("CONFIG", "XDG_CONFIG_HOME", ".config")
}

pub fn state_dir() -> Result<PathBuf> {
    dir("STATE", "XDG_STATE_HOME", ".local/state")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_is_valid() {
        let config = Config::parse(EXAMPLE).unwrap();
        assert_eq!(config.agents.len(), 3);
        assert_eq!(config.agents["kiro"].model.as_deref(), Some("amazon-ergo"));
    }

    #[test]
    fn bad_configs_are_rejected() {
        let base = "[agents.a]\nreader = \"claude\"\nroles = [\"code\"]\n";
        assert!(Config::parse(base).is_ok());
        for bad in [
            format!("reserve_percent = 100\n{base}"),
            format!("typo = 1\n{base}"),
            format!("{base}weight = 0\n"),
            format!("{base}weight = nan\n"),
            format!("{base}enabled = false\n"),
            base.replace("\"code\"", ""),
            base.replace("claude", "unknown"),
            base.replace("\"code\"", "\"cook\""),
        ] {
            assert!(Config::parse(&bad).is_err(), "accepted: {bad}");
        }
    }
}
