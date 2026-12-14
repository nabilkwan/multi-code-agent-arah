//! Where pull requests are opened. Tests put their own version in its place.

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// A pull request to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    pub title: String,
    pub body: String,
    /// The branch with the work.
    pub head: String,
    /// The branch it should be added to.
    pub base: String,
}

/// Who the commit is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

/// Where git pushes to.
pub struct Remote {
    pub url: String,
    /// Git settings that sign the push in. They are passed through the environment, so other
    /// users cannot read them in the process list.
    pub settings: Vec<(String, String)>,
}

/// A pull request that was opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRef {
    /// Owner and name, such as `me/pilot`.
    pub repo: String,
    pub number: u64,
    pub url: String,
}

/// What became of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Open,
    /// Merged with exactly the integrator's commit.
    Merged,
    /// Someone added commits of their own before merging.
    MergedAfterChanges,
    /// Closed without merging.
    Closed,
}

pub trait Forge {
    fn identity(&self) -> Result<Identity>;

    fn remote(&self) -> Result<Remote>;

    fn open_pull(&self, pull: &Pull) -> Result<PullRef>;

    /// `ours` is the commit the integrator pushed.
    fn state(&self, number: u64, ours: &str) -> Result<State>;
}
