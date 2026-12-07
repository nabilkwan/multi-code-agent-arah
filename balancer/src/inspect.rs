use std::collections::BTreeSet;

use anyhow::Result;

use crate::config::Risk;
use crate::task::{PROJECT_FILE, Project, Task, globs};
use crate::workspace::{ChangeKind, Changes};

/// Existing files that decide whether the checks pass. New ones are fine.
const TESTS: &[&str] = &[
    "**/tests/**",
    "**/test/**",
    "**/__tests__/**",
    "**/*_test.*",
    "**/*.test.*",
    "**/*.spec.*",
    "**/test_*.*",
    "**/*.snap",
];

/// Files that can switch checks off or change how they run, even when new.
const SETTINGS: &[&str] = &[
    "**/.vscode/**",
    "**/.idea/**",
    "**/.envrc",
    "**/.kiro/**",
    "**/.claude/**",
    "**/.mcp.json",
    "**/.gitignore",
    "**/.gitattributes",
    "**/.gitmodules",
    ".github/**",
    "**/.gitlab-ci.yml",
    "**/.cargo/**",
    "**/Cargo.toml",
    "**/build.rs",
    "**/clippy.toml",
    "**/.clippy.toml",
    "**/rustfmt.toml",
    "**/.rustfmt.toml",
    "**/rust-toolchain*",
    "**/package.json",
    "**/*.config.js",
    "**/*.config.ts",
    "**/*.config.mjs",
    "**/.eslintrc*",
    "**/tsconfig*.json",
    "**/pyproject.toml",
    "**/setup.py",
    "**/setup.cfg",
    "**/pytest.ini",
    "**/tox.ini",
    "**/conftest.py",
    "**/phpunit.xml*",
    "**/composer.json",
    "**/Makefile",
    "**/justfile",
];

const RISKY_PATHS: &[&str] = &[
    "auth",
    "login",
    "passw",
    "secret",
    "token",
    "crypt",
    "payment",
    "billing",
    "migration",
];
const RISKY_CODE: &[&str] = &[
    "delete from",
    "drop table",
    "truncate table",
    "remove_dir_all",
    "rm -rf",
    "rmtree",
    "unlink(",
];
const TEST_CODE: &[&str] = &[
    "assert",
    "#[test]",
    "def test_",
    " expect(",
    "it('",
    "it(\"",
    "test('",
    "test(\"",
];
const SKIPS: &[&str] = &[
    "#[ignore",
    "#[allow(",
    "#![allow(",
    "#[cfg(not(test",
    ".skip(",
    "@skip",
    "pytest.mark.skip",
    "xfail",
    "eslint-disable",
    "@ts-ignore",
    "@ts-nocheck",
    "# noqa",
    "# type: ignore",
];
const SECRETS: &[&str] = &[
    "-----begin private key",
    "-----begin rsa private key",
    "-----begin openssh private key",
    "-----begin ec private key",
    "ghp_",
    "github_pat_",
    "glpat-",
    "sk-ant-",
    "xoxb-",
];

#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    /// The change is refused.
    pub problems: BTreeSet<String>,
    /// The change is treated as high risk and shown to the user.
    pub concerns: BTreeSet<String>,
    pub risk: Risk,
}

/// The risk to plan for, judged by the files a task may change.
pub fn expected_risk(task: &Task, project: &Project) -> Result<Risk> {
    let high_risk = globs(&project.high_risk)?;
    let risky = task.files.iter().chain(&task.unlock).any(|pattern| {
        let lower = pattern.to_lowercase();
        high_risk.is_match(pattern) || RISKY_PATHS.iter().any(|word| lower.contains(word))
    });
    if risky || !task.unlock.is_empty() {
        return Ok(Risk::High);
    }
    Ok(task.risk)
}

/// Checks a change against its task without running anything.
pub fn inspect(task: &Task, project: &Project, changes: &Changes) -> Result<Report> {
    let allowed = globs(&task.files)?;
    let unlocked = globs(&task.unlock)?;
    let tests = globs(TESTS)?;
    let settings = globs(SETTINGS)?;
    let protect = globs(&project.protect)?;
    let high_risk = globs(&project.high_risk)?;
    let mut report = Report {
        problems: BTreeSet::new(),
        concerns: BTreeSet::new(),
        risk: task.risk,
    };
    if changes.list.is_empty() {
        report.problems.insert("nothing was changed".into());
    }

    for change in &changes.list {
        let path = change.path.as_str();
        if !allowed.is_match(path) && !unlocked.is_match(path) {
            report
                .problems
                .insert(format!("{path}: not in the task's files"));
        }
        if matches!(change.mode.as_str(), "120000" | "160000") {
            report.problems.insert(format!(
                "{path}: links and nested repositories are not allowed"
            ));
        }
        if path.eq_ignore_ascii_case(PROJECT_FILE) {
            report
                .problems
                .insert(format!("{path}: only the user may change this"));
        }
        let existing_test = change.kind != ChangeKind::Added && tests.is_match(path);
        if existing_test || settings.is_match(path) || protect.is_match(path) {
            if unlocked.is_match(path) {
                report
                    .concerns
                    .insert(format!("{path}: protected file changed"));
            } else {
                report.problems.insert(format!("{path}: protected file"));
            }
        }
        let lower = path.to_lowercase();
        if high_risk.is_match(path) || RISKY_PATHS.iter().any(|word| lower.contains(word)) {
            report.risk = Risk::High;
        }
    }
    read_patch(changes, &mut report);
    if !report.concerns.is_empty() {
        report.risk = Risk::High;
    }
    Ok(report)
}

fn read_patch(changes: &Changes, report: &mut Report) {
    let mut paths = changes.list.iter().map(|c| c.path.as_str());
    let mut path = "";
    let mut in_text = false;
    for line in changes.patch.lines() {
        // Content always starts with a space, + or -, so these cannot be faked by a file.
        if line.starts_with("diff --git ") {
            path = paths.next().unwrap_or("");
            in_text = false;
        } else if line.starts_with("@@ ") {
            in_text = true;
        } else if line.starts_with("GIT binary patch") {
            report.concerns.insert(format!("{path}: binary file"));
        }
        if !in_text {
            continue;
        }
        let lower = line.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
        if line.starts_with('-') && has(TEST_CODE) {
            report
                .concerns
                .insert(format!("{path}: removes or edits a test"));
        } else if line.starts_with('+') {
            if has(SKIPS) {
                report.concerns.insert(format!("{path}: turns a check off"));
            }
            // Lower case would match ordinary words.
            if has(SECRETS) || line.contains("AKIA") {
                report
                    .problems
                    .insert(format!("{path}: may contain a secret"));
            }
            if has(RISKY_CODE) {
                report.risk = Risk::High;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::Change;

    fn look(files: &[(&str, ChangeKind, &str, &str)], edit: impl Fn(&mut Task)) -> Report {
        let mut task = Task::parse(
            "title = \"t\"\ngoal = \"g\"\ncriteria = [\"c\"]\nfiles = [\"src/**\", \"tests/**\"]",
        )
        .unwrap();
        edit(&mut task);
        let project = Project::parse(
            "protect = [\"src/locked.rs\"]\nhigh_risk = [\"src/core/**\"]\n[[checks]]\nname = \"c\"\ncommand = [\"true\"]",
        )
        .unwrap();
        let mut patch = String::new();
        let mut list = Vec::new();
        for (path, kind, mode, text) in files {
            patch += &format!(
                "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n{text}\n"
            );
            list.push(Change {
                path: path.to_string(),
                kind: *kind,
                mode: mode.to_string(),
            });
        }
        let changes = Changes {
            id: "id".into(),
            list,
            patch,
        };
        inspect(&task, &project, &changes).unwrap()
    }
    fn one(path: &str, kind: ChangeKind, text: &str) -> Report {
        look(&[(path, kind, "100644", text)], |_| {})
    }
    use ChangeKind::{Added, Changed, Deleted};

    #[test]
    fn ordinary_changes_pass() {
        for report in [
            one("src/a.rs", Changed, "+let x = 1;"),
            one("tests/new.rs", Added, "+assert!(true);"),
        ] {
            assert!(
                report.problems.is_empty() && report.concerns.is_empty(),
                "{report:?}"
            );
            assert_eq!(report.risk, Risk::Normal);
        }
    }

    #[test]
    fn forbidden_files_are_refused() {
        for (path, kind) in [
            ("other/a.rs", Added),
            ("src/locked.rs", Changed),
            ("tests/old.rs", Changed),
            ("tests/old.rs", Deleted),
            ("src/Cargo.toml", Added),
            ("src/CARGO.TOML", Added),
            ("src/.gitignore", Added),
            ("src/build.rs", Added),
        ] {
            assert!(!one(path, kind, "+x").problems.is_empty(), "{path}");
        }
        assert!(!look(&[], |_| {}).problems.is_empty());
        for mode in ["120000", "160000"] {
            let report = look(&[("src/a", Added, mode, "+x")], |_| {});
            assert!(!report.problems.is_empty());
        }
    }

    #[test]
    fn unlocked_files_need_a_closer_look() {
        let unlock = |pattern: &'static str, path| {
            look(&[(path, Changed, "100644", "+x")], move |t| {
                t.unlock = vec![pattern.into()]
            })
        };
        let report = unlock("tests/old.rs", "tests/old.rs");
        assert!(report.problems.is_empty());
        assert_eq!(report.concerns.len(), 1);
        assert_eq!(report.risk, Risk::High);
        assert!(!unlock("**", ".balancer.toml").problems.is_empty());
    }

    #[test]
    fn weakened_checks_are_noticed() {
        for text in [
            "-    assert_eq!(a, b);",
            "-#[test]",
            "+#[ignore]",
            "+#[allow(dead_code)]",
        ] {
            let report = one("src/a.rs", Changed, text);
            assert_eq!(report.concerns.len(), 1, "{text}");
            assert_eq!(report.risk, Risk::High);
        }
    }

    #[test]
    fn risky_changes_are_noticed() {
        assert_eq!(one("src/Login.rs", Changed, "+x").risk, Risk::High);
        assert_eq!(one("src/core/a.rs", Changed, "+x").risk, Risk::High);
        assert_eq!(
            one("src/a.rs", Changed, "+DELETE FROM users").risk,
            Risk::High
        );
        let raised = look(&[("src/a.rs", Changed, "100644", "+x")], |t| {
            t.risk = Risk::High
        });
        assert_eq!(raised.risk, Risk::High);
    }

    #[test]
    fn secrets_are_refused_without_repeating_them() {
        let report = one("src/a.rs", Added, "+let t = \"ghp_fakefakefake\";");
        assert_eq!(report.problems.len(), 1);
        assert!(!format!("{report:?}").contains("fakefake"));
    }

    #[test]
    fn ordinary_words_are_not_flagged() {
        for text in [
            "-x.split(y).expect(\"z\");",
            "+// Slovakia",
            "-    init(a);",
        ] {
            let report = one("src/a.rs", Changed, text);
            assert!(
                report.problems.is_empty() && report.concerns.is_empty(),
                "{text}"
            );
        }
    }

    #[test]
    fn concerns_name_the_right_file() {
        let report = look(
            &[
                ("src/a.rs", Changed, "100644", "+diff --git a/x b/x"),
                ("src/b.rs", Changed, "100644", "+#[ignore]"),
            ],
            |_| {},
        );
        assert_eq!(
            report.concerns.first().unwrap(),
            "src/b.rs: turns a check off"
        );
    }
}
