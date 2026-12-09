//! What differs between the agent programs. Which files and servers each may reach is in the
//! sandbox, so that those rules can be read together.

pub mod antigravity;
pub mod claude;
pub mod kiro;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::Result;

use crate::config::{Agent, ReaderKind};
use crate::exec;
use crate::sandbox::Access;
use crate::usage::Reading;

const USAGE_TIMEOUT: Duration = Duration::from_secs(60);

pub trait Cli: Sync {
    /// Arguments that give the agent a prompt. The sandbox sets the real limits; these keep the
    /// agent from asking for permission.
    fn ask(&self, prompt: &str, access: Access, model: Option<&str>) -> Vec<String>;

    /// Arguments that start the agent without using credits.
    fn probe(&self) -> &'static [&'static str];

    /// Reads the agent's usage outside the sandbox, from an empty folder.
    fn usage(&self, binary: &str, workspace: &Path, agent: &Agent) -> Result<Reading>;
}

pub fn of(kind: ReaderKind) -> &'static dyn Cli {
    match kind {
        ReaderKind::Claude => &claude::Claude,
        ReaderKind::Antigravity => &antigravity::Antigravity,
        ReaderKind::Kiro => &kiro::Kiro,
    }
}

/// Runs the agent outside the sandbox and returns what it printed.
fn output(binary: &str, workspace: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new(binary);
    command.args(args).current_dir(workspace);
    exec::run(command, USAGE_TIMEOUT)
}

fn with_model(mut args: Vec<String>, model: Option<&str>) -> Vec<String> {
    if let Some(model) = model {
        args.extend(["--model".into(), model.into()]);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_agent_gets_its_own_arguments() {
        let ask = |kind, access| of(kind).ask("P", access, Some("M"));
        assert_eq!(
            ask(ReaderKind::Claude, Access::ReadOnly),
            [
                "--no-session-persistence",
                "--permission-mode",
                "acceptEdits",
                "--allowedTools",
                "Read,Glob,Grep",
                "--model",
                "M",
                "-p",
                "P"
            ]
        );
        assert_eq!(
            ask(ReaderKind::Claude, Access::Writable)[4],
            "Read,Glob,Grep,Edit,Write,Bash"
        );
        assert_eq!(
            ask(ReaderKind::Kiro, Access::ReadOnly),
            [
                "chat",
                "--no-interactive",
                "--trust-tools=fs_read,grep,glob",
                "--model",
                "M",
                "P"
            ]
        );
        assert_eq!(
            ask(ReaderKind::Kiro, Access::Writable)[2],
            "--trust-tools=fs_read,fs_write,grep,glob,execute_bash"
        );
        let antigravity = ask(ReaderKind::Antigravity, Access::Writable);
        assert_eq!(antigravity[..2], ["--mode", "accept-edits"]);
        assert_eq!(antigravity[4..7], ["--model", "M", "-p"]);
        assert!(antigravity[7].starts_with("P") && antigravity[7].contains("file tools"));
        let plain = of(ReaderKind::Kiro).ask("P", Access::ReadOnly, None);
        assert!(!plain.contains(&"--model".to_string()));
    }
}
