use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::task::Task;

const MAX_TASKS: usize = 20;

/// Tasks that may be worked on at the same time.
#[derive(Debug)]
pub struct Plan {
    pub steps: Vec<Step>,
}

#[derive(Debug)]
pub struct Step {
    pub id: String,
    /// Positions of the tasks that must be approved first.
    pub needs: Vec<usize>,
    pub task: Task,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    tasks: Vec<toml::Table>,
}

impl Plan {
    pub fn parse(text: &str) -> Result<Self> {
        let file: File = toml::from_str(text)?;
        ensure!(
            (1..=MAX_TASKS).contains(&file.tasks.len()),
            "a plan needs 1 to {MAX_TASKS} tasks"
        );
        let mut steps: Vec<Step> = Vec::new();
        for table in file.tasks {
            let step = Step::parse(table, &steps)
                .with_context(|| format!("task number {}", steps.len() + 1))?;
            steps.push(step);
        }
        Ok(Self { steps })
    }
}

impl Step {
    fn parse(mut table: toml::Table, earlier: &[Self]) -> Result<Self> {
        let id: String = table.remove("id").context("no id")?.try_into()?;
        // The id names a folder.
        ensure!(
            (1..=40).contains(&id.len())
                && id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "id {id:?} may only have a-z, 0-9 and -, up to 40 characters"
        );
        ensure!(
            earlier.iter().all(|s| s.id != id),
            "id {id:?} is used twice"
        );
        let needs: Vec<String> = match table.remove("needs") {
            Some(needs) => needs.try_into().context("needs")?,
            None => Vec::new(),
        };
        // Looking only at earlier tasks rules out circles.
        let needs = needs
            .iter()
            .map(|need| {
                earlier
                    .iter()
                    .position(|s| s.id == *need)
                    .with_context(|| format!("needs {need:?}, which is not an earlier task"))
            })
            .collect::<Result<_>>()?;
        let task: Task = toml::Value::Table(table).try_into()?;
        task.validate()?;
        Ok(Self { id, needs, task })
    }

    /// Whether both tasks might change the same file. When unsure, yes.
    pub fn shares_files(&self, other: &Self) -> bool {
        let patterns = |s: &Self| [&s.task.files[..], &s.task.unlock[..]].concat();
        let theirs = patterns(other);
        patterns(self)
            .iter()
            .any(|a| theirs.iter().any(|b| may_overlap(a, b)))
    }
}

/// Compares two patterns folder by folder.
fn may_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut a, mut b) = (a.split('/'), b.split('/'));
    // From here on, a pattern may match any number of folders.
    let open =
        |part: Option<&str>| part.is_some_and(|p| p.contains("**") || p.contains(['{', '[', '\\']));
    loop {
        match (a.next(), b.next()) {
            (x, y) if open(x) || open(y) => return true,
            (None, None) => return true,
            (Some(x), Some(y)) if names_may_match(x, y) => {}
            _ => return false,
        }
    }
}

/// Compares the fixed text before the first wildcard and after the last one.
fn names_may_match(a: &str, b: &str) -> bool {
    const WILD: [char; 2] = ['*', '?'];
    if !a.contains(WILD) && !b.contains(WILD) {
        return a == b;
    }
    let start = |s: &str| s.split(WILD).next().unwrap_or("").to_string();
    let end = |s: &str| s.rsplit(WILD).next().unwrap_or("").to_string();
    let same_start = start(a).chars().zip(start(b).chars()).all(|(x, y)| x == y);
    let (a, b) = (end(a), end(b));
    same_start && a.chars().rev().zip(b.chars().rev()).all(|(x, y)| x == y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::globs;

    fn task(id: &str, extra: &str) -> String {
        format!(
            "[[tasks]]\nid = \"{id}\"\ntitle = \"t\"\ngoal = \"g\"\ncriteria = [\"c\"]\nfiles = [\"{id}.rs\"]\n{extra}\n"
        )
    }

    #[test]
    fn plans_are_validated() {
        let plan = task("a", "") + &task("b", "") + &task("c", "needs = [\"b\"]\nrisk = \"low\"");
        assert_eq!(Plan::parse(&plan).unwrap().steps[2].needs, [1]);
        for bad in [
            "tasks = []".to_string(),
            task("a", "") + &task("a", ""),
            task("../a", ""),
            task("", ""),
            task("a", "needs = [\"a\"]"),
            task("a", "needs = [\"b\"]") + &task("b", ""),
            task("a", "needs = \"b\""),
            task("a", "typo = 1"),
            task("a", "").replace("id = \"a\"", ""),
            task("a", "").replace("\"t\"", "\"\""),
            task("a", "").replace("a.rs", "[.rs"),
        ] {
            assert!(Plan::parse(&bad).is_err(), "{bad}");
        }
        let many: String = (0..21).map(|i| task(&format!("t{i}"), "")).collect();
        assert!(Plan::parse(&many).is_err());
    }

    #[test]
    fn the_example_is_valid() {
        let plan = Plan::parse(include_str!("../../docs/plan.example.toml")).unwrap();
        assert!(!plan.steps[0].shares_files(&plan.steps[1]));
    }

    #[test]
    fn different_files_do_not_overlap() {
        for (a, b) in [
            ("src/a.rs", "src/b.rs"),
            ("src/*.rs", "src/*.txt"),
            ("src/*.rs", "src/deep/a.rs"),
            ("src/**", "tests/**"),
            ("src/a*", "src/b*"),
            ("a", "aa"),
        ] {
            assert!(!may_overlap(a, b) && !may_overlap(b, a), "{a} {b}");
        }
    }

    #[test]
    fn a_shared_file_is_never_missed() {
        let patterns = [
            "src/a.rs",
            "SRC/A.rs",
            "src/*.rs",
            "src/a*",
            "src/?.rs",
            "s*/*",
            "**",
            "**/a.rs",
            "src/**",
            "src/**/*.rs",
            "src/{a,deep/b}.rs",
            "{src/a,tests/b}.rs",
            "src/[ab].rs",
            "src\\/a.rs",
            "tests/*.rs",
            "*",
            "src/*/b.rs",
        ];
        let paths = [
            "src/a.rs",
            "src/deep/b.rs",
            "tests/b.rs",
            "a.rs",
            "src/b.rs",
        ];
        for a in patterns {
            for b in patterns {
                let (in_a, in_b) = (globs(&[a]).unwrap(), globs(&[b]).unwrap());
                if paths.iter().any(|p| in_a.is_match(p) && in_b.is_match(p)) {
                    assert!(may_overlap(a, b), "{a} {b}");
                }
            }
        }
    }

    #[test]
    fn unlocked_files_count_as_shared() {
        let plan = task("a", "unlock = [\"b.rs\"]") + &task("b", "") + &task("c", "");
        let steps = Plan::parse(&plan).unwrap().steps;
        assert!(steps[0].shares_files(&steps[1]) && steps[1].shares_files(&steps[0]));
        assert!(!steps[0].shares_files(&steps[2]));
    }
}
