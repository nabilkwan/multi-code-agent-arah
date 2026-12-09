//! What a run needs from outside this program. Tests put their own version in its place.

use anyhow::Result;

use crate::agent::Request;
use crate::checks::Outcome;
use crate::config::Agent;
use crate::task::Project;
use crate::workspace::Workspace;
use crate::{agent, checks, doctor};

pub trait Outside: Sync {
    /// Gives an agent a prompt and returns what it said.
    fn ask(&self, request: &Request) -> Result<String>;

    /// Lists the ways in which an agent is not locked in.
    fn lock_test(&self, name: &str, agent: &Agent) -> Result<Vec<String>>;

    /// Runs the project's checks on exactly the given change.
    fn check(&self, project: &Project, workspace: &Workspace, change: &str)
    -> Result<Vec<Outcome>>;
}

/// Agents and checks in their sandboxes.
pub struct Real;

impl Outside for Real {
    fn ask(&self, request: &Request) -> Result<String> {
        agent::ask(request)
    }

    fn lock_test(&self, name: &str, agent: &Agent) -> Result<Vec<String>> {
        doctor::examine(name, agent)
    }

    fn check(
        &self,
        project: &Project,
        workspace: &Workspace,
        change: &str,
    ) -> Result<Vec<Outcome>> {
        checks::run(project, workspace, change)
    }
}
