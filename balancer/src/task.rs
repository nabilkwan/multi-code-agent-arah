use anyhow::{Context, Result, ensure};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;

use crate::config::Risk;
use crate::sandbox::Tool;

pub const PROJECT_FILE: &str = ".balancer.toml";

/// What an author is asked to do. Written by the planner or the user, never by the author.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub title: String,
    pub goal: String,
    /// What must be true when the task is done.
    pub criteria: Vec<String>,
    /// Files the author may change, as glob patterns.
    pub files: Vec<String>,
    /// Protected files the user lets this task change.
    #[serde(default)]
    pub unlock: Vec<String>,
    #[serde(default)]
    pub risk: Risk,
}

/// A project's own rules, read from the commit the task starts from.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    #[serde(default)]
    pub tools: Vec<Tool>,
    /// More files to protect, as glob patterns.
    #[serde(default)]
    pub protect: Vec<String>,
    /// Files whose changes always count as high risk.
    #[serde(default)]
    pub high_risk: Vec<String>,
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    /// Program and arguments.
    pub command: Vec<String>,
    /// Folder to run in, inside the project.
    #[serde(default)]
    pub dir: String,
    #[serde(default = "ten")]
    pub minutes: u32,
}

fn ten() -> u32 {
    10
}

impl Task {
    pub fn parse(text: &str) -> Result<Self> {
        let task: Self = toml::from_str(text)?;
        task.validate()?;
        Ok(task)
    }

    pub fn validate(&self) -> Result<()> {
        for (name, value) in [("title", &self.title), ("goal", &self.goal)] {
            ensure!(!value.trim().is_empty(), "{name} must not be empty");
        }
        ensure!(!self.criteria.is_empty(), "criteria must not be empty");
        ensure!(!self.files.is_empty(), "files must not be empty");
        globs(&self.files)?;
        globs(&self.unlock)?;
        Ok(())
    }
}

impl Project {
    pub fn parse(text: &str) -> Result<Self> {
        let project: Self = toml::from_str(text)?;
        ensure!(!project.checks.is_empty(), "checks must not be empty");
        for check in &project.checks {
            let name = &check.name;
            ensure!(!check.command.is_empty(), "check {name:?} has no command");
            ensure!(
                (1..=60).contains(&check.minutes),
                "check {name:?}: minutes must be from 1 to 60"
            );
            let dir = std::path::Path::new(&check.dir);
            ensure!(
                dir.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "check {name:?}: dir must be inside the project"
            );
        }
        globs(&project.protect)?;
        globs(&project.high_risk)?;
        Ok(project)
    }
}

/// `*` stays within a folder and `**` crosses folders. Upper and lower case match each other.
pub fn globs<T: AsRef<str>>(patterns: &[T]) -> Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.as_ref();
        let glob = GlobBuilder::new(pattern)
            .literal_separator(true)
            .case_insensitive(true)
            .build()
            .with_context(|| format!("bad pattern {pattern:?}"))?;
        set.add(glob);
    }
    Ok(set.build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TASK: &str = "title = \"t\"\ngoal = \"g\"\ncriteria = [\"c\"]\nfiles = [\"src/*.rs\"]\n";
    const PROJECT: &str = "[[checks]]\nname = \"c\"\ncommand = [\"true\"]\n";

    #[test]
    fn tasks_are_validated() {
        assert_eq!(Task::parse(TASK).unwrap().risk, Risk::Normal);
        for (from, to) in [
            ("\"t\"", "\" \""),
            ("[\"c\"]", "[]"),
            ("[\"src/*.rs\"]", "[]"),
            ("src/*.rs", "src/[.rs"),
            ("goal", "gaol"),
        ] {
            assert!(Task::parse(&TASK.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn projects_are_validated() {
        assert!(Project::parse(PROJECT).is_ok());
        assert!(Project::parse("checks = []").is_err());
        for extra in ["minutes = 0", "dir = \"../x\"", "dir = \"/x\"", "typo = 1"] {
            assert!(
                Project::parse(&format!("{PROJECT}{extra}")).is_err(),
                "{extra}"
            );
        }
        assert!(Project::parse(&PROJECT.replace("\"true\"", "")).is_err());
    }

    #[test]
    fn star_stays_in_its_folder() {
        let set = globs(&["src/*.rs"]).unwrap();
        assert!(set.is_match("src/a.rs"));
        assert!(!set.is_match("src/deep/a.rs"));
        assert!(globs(&["src/**"]).unwrap().is_match("src/deep/a.rs"));
    }
}
