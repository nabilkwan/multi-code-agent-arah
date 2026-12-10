//! Where pull requests are opened. Tests put their own version in its place.

use anyhow::Result;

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

pub trait Forge {
    fn identity(&self) -> Result<Identity>;

    fn remote(&self) -> Result<Remote>;

    /// Returns the pull request's address.
    fn open_pull(&self, pull: &Pull) -> Result<String>;
}
