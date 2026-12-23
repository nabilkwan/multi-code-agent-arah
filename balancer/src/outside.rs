//! What a run needs from outside this program. Tests put their own version in its place.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::agent::Request;
use crate::checks::Outcome;
use crate::config::Agent;
use crate::task::Project;
use crate::workspace::Workspace;
use crate::{agent, checks, doctor, sandbox};

/// How long a lost connection may take to come back.
const PATIENCE: Duration = Duration::from_secs(10 * 60);
const PAUSE: Duration = Duration::from_secs(10);

/// How the internet connection was after an agent failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    /// It was there, so the agent failed for a reason of its own.
    Fine,
    /// It was gone and came back.
    Restored,
    /// It was gone and stayed away.
    Lost,
}

pub trait Outside: Sync {
    /// Gives an agent a prompt and returns what it said.
    fn ask(&self, request: &Request) -> Result<String>;

    /// Lists the ways in which an agent is not locked in.
    fn lock_test(&self, name: &str, agent: &Agent) -> Result<Vec<String>>;

    /// Whether an agent's server can be reached. If not, waits for it.
    fn connection(&self, agent: &Agent) -> Connection;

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

    fn connection(&self, agent: &Agent) -> Connection {
        let host = sandbox::server(agent.reader);
        wait_for(|| can_reach(host), PATIENCE, PAUSE)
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

fn can_reach(host: &str) -> bool {
    (host, 443).to_socket_addrs().is_ok_and(|mut addresses| {
        addresses.any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(5)).is_ok())
    })
}

fn wait_for(reachable: impl Fn() -> bool, patience: Duration, pause: Duration) -> Connection {
    if reachable() {
        return Connection::Fine;
    }
    println!("  no internet connection; waiting for it to come back...");
    let start = Instant::now();
    while start.elapsed() < patience {
        std::thread::sleep(pause);
        if reachable() {
            return Connection::Restored;
        }
    }
    Connection::Lost
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn a_lost_connection_is_waited_for() {
        let tries = Cell::new(0);
        let after = |n: u32| {
            tries.set(0);
            let reachable = || {
                tries.set(tries.get() + 1);
                tries.get() > n
            };
            wait_for(
                reachable,
                Duration::from_millis(50),
                Duration::from_millis(1),
            )
        };
        assert_eq!(after(0), Connection::Fine);
        assert_eq!(after(3), Connection::Restored);
        assert_eq!(after(u32::MAX), Connection::Lost);
    }
}
