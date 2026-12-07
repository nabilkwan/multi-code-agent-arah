use std::time::Duration;

use anyhow::Result;

use crate::sandbox::{Access, Sandbox, WORK};
use crate::task::Project;
use crate::temp::TempDir;
use crate::text;
use crate::workspace::Workspace;

const SHOWN: usize = 4000;

pub struct Outcome {
    pub name: String,
    pub passed: bool,
    /// The end of what the check printed.
    pub output: String,
}

/// Runs the project's checks on exactly the given change, with no network. Every check gets a fresh
/// copy, so one cannot affect the next.
pub fn run(project: &Project, workspace: &Workspace, change: &str) -> Result<Vec<Outcome>> {
    let mut outcomes = Vec::new();
    for check in &project.checks {
        let temp = TempDir::new()?;
        let tree = temp.path().join("tree");
        workspace.export(change, &tree)?;
        let sandbox = Sandbox {
            tree: &tree,
            access: Access::Writable,
            tools: &project.tools,
            login: None,
        };
        let dir = format!("{WORK}/{}", check.dir);
        let mut program = vec!["sh", "-c", r#"cd "$0" && exec "$@" 2>&1"#, &dir];
        program.extend(check.command.iter().map(String::as_str));
        let timeout = Duration::from_secs(u64::from(check.minutes) * 60);
        let (passed, output) = match sandbox.run(&program, timeout) {
            Ok(done) => (
                done.output.success,
                String::from_utf8_lossy(&done.output.stdout).into_owned(),
            ),
            Err(e) => (false, format!("{e:#}")),
        };
        outcomes.push(Outcome {
            name: check.name.clone(),
            passed,
            output: text::tail(&text::clean(&output), SHOWN).to_string(),
        });
    }
    Ok(outcomes)
}
