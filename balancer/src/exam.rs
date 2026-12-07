use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::config::Level;
use crate::review::{Review, Severity, Verdict};
use crate::task::Task;
use crate::temp::TempDir;
use crate::workspace::{self, Changes, Workspace};

macro_rules! cases {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../exam/", $name, ".toml")))),*]
    };
}

/// Mixed so that the first few already hold both kinds.
const CASES: &[(&str, &str)] = cases![
    "pages", "shipping", "search", "stock", "notes", "uploads", "basket", "sorting", "transfer",
    "cache", "discount", "window",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    #[serde(skip)]
    pub name: String,
    pub goal: String,
    pub file: String,
    pub before: String,
    pub after: String,
    /// First and last line where a reviewer may point at the bug. Without it the code is correct.
    pub bug: Option<(usize, usize)>,
}

pub struct Paper {
    _repo: TempDir,
    pub workspace: Workspace,
    pub changes: Changes,
    pub task: Task,
}

pub fn cases() -> Result<Vec<Case>> {
    CASES
        .iter()
        .map(|(name, text)| {
            let mut case: Case =
                toml::from_str(text).with_context(|| format!("exam case {name}"))?;
            case.name = (*name).to_string();
            Ok(case)
        })
        .collect()
}

impl Case {
    /// Sets the case up as an ordinary change, so the exam matches real reviews.
    pub fn paper(&self) -> Result<Paper> {
        let repo = TempDir::new()?;
        let write = |root: &Path, text: &str| -> Result<()> {
            Ok(std::fs::write(root.join(&self.file), text)?)
        };
        write(repo.path(), &self.before)?;
        workspace::commit_all(repo.path())?;
        let workspace = Workspace::copy(repo.path())?;
        write(workspace.tree(), &self.after)?;
        let changes = workspace.changes()?;
        ensure!(changes.list.len() == 1, "exam case {} is broken", self.name);
        let task = Task {
            title: self.name.clone(),
            goal: self.goal.clone(),
            criteria: vec!["The goal is met and nothing else breaks".into()],
            files: vec![self.file.clone()],
            unlock: Vec::new(),
            risk: crate::config::Risk::Normal,
        };
        Ok(Paper {
            _repo: repo,
            workspace,
            changes,
            task,
        })
    }

    /// A bug counts as caught only if the reviewer points at it.
    pub fn is_right(&self, review: &Review) -> bool {
        let Some((from, to)) = self.bug else {
            return review.verdict == Verdict::Approve;
        };
        review.verdict == Verdict::Reject
            && review
                .findings
                .iter()
                .any(|f| f.severity == Severity::Blocking && (from..=to).contains(&f.line))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Marks {
    pub bugs: u32,
    pub caught: u32,
    pub correct: u32,
    pub wrongly_rejected: u32,
    pub unanswered: u32,
}

impl Marks {
    /// Without a usable review, `review` is missing.
    pub fn add(&mut self, case: &Case, review: Option<&Review>) {
        let right = review.is_some_and(|r| case.is_right(r));
        self.unanswered += u32::from(review.is_none());
        if case.bug.is_some() {
            self.bugs += 1;
            self.caught += u32::from(right);
        } else {
            self.correct += 1;
            self.wrongly_rejected += u32::from(review.is_some() && !right);
        }
    }

    pub fn level(self) -> Level {
        let missed = self.bugs - self.caught;
        // An agent that does not answer is not a dependable reviewer.
        let wrong = self.wrongly_rejected + self.unanswered;
        if missed <= 1 && wrong == 0 {
            Level::High
        } else if missed <= 2 && wrong <= 1 {
            Level::Medium
        } else {
            Level::Low
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::Finding;

    fn rejection(line: usize) -> Review {
        Review {
            verdict: Verdict::Reject,
            findings: vec![Finding {
                severity: Severity::Blocking,
                file: "f".into(),
                line,
                problem: "p".into(),
                input: "i".into(),
                expected: "e".into(),
                actual: "a".into(),
            }],
        }
    }
    const APPROVAL: Review = Review {
        verdict: Verdict::Approve,
        findings: Vec::new(),
    };

    #[test]
    fn every_case_is_valid() {
        let cases = cases().unwrap();
        assert_eq!(cases.iter().filter(|c| c.bug.is_some()).count(), 8);
        assert_eq!(cases.len(), 12);
        for case in &cases {
            let paper = case.paper().unwrap();
            let lines = paper.workspace.line_counts(&paper.changes).unwrap()[&case.file];
            if let Some((from, to)) = case.bug {
                assert!(1 <= from && from <= to && to <= lines, "{}", case.name);
                // Otherwise pointing anywhere would count.
                assert!(to - from < lines - 1, "{}", case.name);
                assert!(case.is_right(&rejection(from)) && case.is_right(&rejection(to)));
                assert!(!case.is_right(&rejection(0)) && !case.is_right(&APPROVAL));
            } else {
                assert!(case.is_right(&APPROVAL) && !case.is_right(&rejection(1)));
            }
        }
    }

    #[test]
    fn levels_follow_the_marks() {
        let level = |caught, wrongly_rejected| {
            Marks {
                bugs: 8,
                caught,
                correct: 4,
                wrongly_rejected,
                unanswered: 0,
            }
            .level()
        };
        assert_eq!(level(8, 0), Level::High);
        assert_eq!(level(7, 0), Level::High);
        assert_eq!(level(8, 1), Level::Medium);
        assert_eq!(level(6, 1), Level::Medium);
        assert_eq!(level(5, 0), Level::Low);
        assert_eq!(level(8, 4), Level::Low);
        assert_eq!(level(0, 0), Level::Low);
    }

    #[test]
    fn missing_answers_are_counted_apart() {
        let cases = cases().unwrap();
        let mut marks = Marks::default();
        for case in &cases {
            marks.add(case, None);
        }
        assert_eq!(
            (marks.caught, marks.wrongly_rejected, marks.unanswered),
            (0, 0, 12)
        );
        assert_eq!(marks.level(), Level::Low);
    }
}
