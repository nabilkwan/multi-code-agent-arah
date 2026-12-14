//! Adds up what runs left behind: how each author and reviewer did, and what the work cost.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;

use crate::record::{self, Usage};

/// What the integrator writes into a run's folder.
const PULL_FILE: &str = "pull.json";

#[derive(Debug, Deserialize)]
pub struct Run {
    pub started: Timestamp,
    /// Missing if the run was killed.
    pub ended: Option<Timestamp>,
    /// Runs from before credits were recorded have none.
    pub usage: Option<Usage>,
    pub tasks: Vec<Task>,
    /// What became of the run's pull request, if one was opened.
    #[serde(skip)]
    pub pull: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Task {
    pub author: Option<Named>,
    pub approval: Option<Approval>,
    pub history: Vec<Event>,
}

#[derive(Debug, Deserialize)]
pub struct Named {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct Approval {
    pub approved_by: Vec<Named>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Submitted {},
    Approved {
        by: String,
    },
    Rejected {
        by: String,
    },
    Ruled {
        upheld: bool,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Pull {
    state: String,
}

/// Reads every run in the folder, oldest first.
pub fn load(runs: &Path) -> Result<Vec<Run>> {
    if !runs.exists() {
        return Ok(Vec::new());
    }
    let mut folders: Vec<_> = std::fs::read_dir(runs)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.join(record::FILE).is_file())
        .collect();
    folders.sort();
    let mut all = Vec::new();
    for folder in folders {
        let read = |name: &str| std::fs::read_to_string(folder.join(name));
        let mut run: Run = serde_json::from_str(&read(record::FILE)?)
            .with_context(|| format!("{} is damaged", folder.join(record::FILE).display()))?;
        if let Ok(text) = read(PULL_FILE) {
            let pull: Pull = serde_json::from_str(&text)
                .with_context(|| format!("{} is damaged", folder.join(PULL_FILE).display()))?;
            run.pull = Some(pull.state);
        }
        all.push(run);
    }
    Ok(all)
}

/// Reads a period such as `14d`.
pub fn since(text: &str) -> Result<Timestamp> {
    let Some(days) = text.strip_suffix('d').and_then(|d| d.parse::<i64>().ok()) else {
        bail!("give a number of days, such as 14d");
    };
    Ok(Timestamp::now() - SignedDuration::from_hours(24 * days))
}

#[derive(Debug, Default, PartialEq)]
pub struct Author {
    pub tasks: u32,
    pub approved: u32,
    pub stopped: u32,
    /// Times approved work was handed in, counting the last one.
    pub rounds: u32,
}

#[derive(Debug, Default, PartialEq)]
pub struct Reviewer {
    pub reviews: u32,
    pub rejected: u32,
    /// Rejections a judge set aside.
    pub overruled: u32,
    /// Approvals whose pull request was merged or closed.
    pub settled: u32,
    /// Of those, the ones the user did not merge as they were.
    pub missed: u32,
}

#[derive(Debug, PartialEq)]
pub struct Spend {
    /// Tasks in runs whose credits could be measured.
    pub tasks: u32,
    /// Share of the agent's credits used by those tasks.
    pub used: f64,
    /// Runs during which the agent's credits were reset, so the use is unknown.
    pub reset: u32,
    /// The least the agent had left at any reading.
    pub lowest: f64,
}

#[derive(Debug, Default)]
pub struct Report {
    pub runs: u32,
    pub tasks: u32,
    /// Runs whose pull request is still open, or whose result was never fetched.
    pub unsettled: u32,
    /// Runs that were killed, or are still going.
    pub unfinished: u32,
    pub authors: BTreeMap<String, Author>,
    pub reviewers: BTreeMap<String, Reviewer>,
    pub spend: BTreeMap<String, Spend>,
    /// The share below which an agent should only review and fix.
    pub reserve: f64,
}

impl Report {
    pub fn new(runs: &[Run], since: Option<Timestamp>, reserve: f64) -> Self {
        let mut report = Self {
            reserve,
            ..Self::default()
        };
        for run in runs.iter().filter(|r| since.is_none_or(|s| r.started >= s)) {
            report.add(run);
        }
        report
    }

    fn add(&mut self, run: &Run) {
        self.runs += 1;
        self.unfinished += u32::from(run.ended.is_none());
        let settled = matches!(
            run.pull.as_deref(),
            Some("merged" | "merged_after_changes" | "closed")
        );
        let landed = run.tasks.iter().any(|t| t.approval.is_some());
        if landed && !settled {
            self.unsettled += 1;
        }
        for task in &run.tasks {
            self.tasks += 1;
            self.add_task(
                task,
                settled.then_some(run.pull.as_deref() == Some("merged")),
            );
        }
        if let Some(usage) = &run.usage {
            self.add_usage(usage, run.tasks.len() as u32);
        }
    }

    /// `kept` says whether the user merged the work as it was, once that is known.
    fn add_task(&mut self, task: &Task, kept: Option<bool>) {
        if let Some(author) = &task.author {
            let row = self.authors.entry(author.name.clone()).or_default();
            row.tasks += 1;
            if task.approval.is_some() {
                row.approved += 1;
                let rounds = task
                    .history
                    .iter()
                    .filter(|e| matches!(e, Event::Submitted {}));
                row.rounds += rounds.count() as u32;
            } else {
                row.stopped += 1;
            }
        }
        let mut last_rejection = None;
        for event in &task.history {
            match event {
                Event::Approved { by } => self.reviewer(by).reviews += 1,
                Event::Rejected { by } => {
                    let row = self.reviewer(by);
                    row.reviews += 1;
                    row.rejected += 1;
                    last_rejection = Some(by.clone());
                }
                Event::Ruled { upheld: false } => {
                    if let Some(by) = last_rejection.take() {
                        self.reviewer(&by).overruled += 1;
                    }
                }
                _ => {}
            }
        }
        if let (Some(approval), Some(kept)) = (&task.approval, kept) {
            for person in &approval.approved_by {
                let row = self.reviewer(&person.name);
                row.settled += 1;
                row.missed += u32::from(!kept);
            }
        }
    }

    fn add_usage(&mut self, usage: &Usage, tasks: u32) {
        for (name, &before) in &usage.before {
            let Some(&after) = usage.after.get(name) else {
                continue;
            };
            let row = self.spend.entry(name.clone()).or_insert(Spend {
                tasks: 0,
                used: 0.0,
                reset: 0,
                lowest: 1.0,
            });
            row.lowest = row.lowest.min(before).min(after);
            if after > before {
                row.reset += 1;
            } else {
                row.tasks += tasks;
                row.used += before - after;
            }
        }
    }

    fn reviewer(&mut self, name: &str) -> &mut Reviewer {
        self.reviewers.entry(name.to_string()).or_default()
    }
}

fn ratio(part: f64, whole: u32) -> String {
    if whole == 0 {
        "-".into()
    } else {
        format!("{:.1}", part / f64::from(whole))
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        writeln!(f, "{} runs, {} tasks", self.runs, self.tasks)?;
        if self.runs == 0 {
            return Ok(());
        }
        writeln!(
            f,
            "\n{:<14}{:>6}{:>10}{:>9}{:>8}",
            "AUTHOR", "TASKS", "APPROVED", "STOPPED", "ROUNDS"
        )?;
        for (name, a) in &self.authors {
            let rounds = ratio(f64::from(a.rounds), a.approved);
            writeln!(
                f,
                "{name:<14}{:>6}{:>10}{:>9}{rounds:>8}",
                a.tasks, a.approved, a.stopped
            )?;
        }
        writeln!(
            f,
            "\n{:<14}{:>8}{:>10}{:>11}{:>10}",
            "REVIEWER", "REVIEWS", "REJECTED", "OVERRULED", "MISSED"
        )?;
        for (name, r) in &self.reviewers {
            let missed = format!("{} of {}", r.missed, r.settled);
            writeln!(
                f,
                "{name:<14}{:>8}{:>10}{:>11}{missed:>10}",
                r.reviews, r.rejected, r.overruled
            )?;
        }
        writeln!(
            f,
            "\n{:<14}{:>11}{:>8}{:>13}",
            "AGENT", "USED/TASK", "RESETS", "LOWEST LEFT"
        )?;
        for (name, s) in &self.spend {
            let used = if s.tasks == 0 {
                "-".into()
            } else {
                format!("{:.1}%", 100.0 * s.used / f64::from(s.tasks))
            };
            let lowest = format!("{:.0}%", 100.0 * s.lowest);
            let warning = if s.lowest < self.reserve {
                "  below the reserve"
            } else {
                ""
            };
            writeln!(f, "{name:<14}{used:>11}{:>8}{lowest:>13}{warning}", s.reset)?;
        }
        writeln!(
            f,
            "\nROUNDS: hand-ins per approved task. OVERRULED: rejections a judge set aside."
        )?;
        writeln!(
            f,
            "MISSED: approved work you closed or changed before merging, of the pull requests settled."
        )?;
        if self.unfinished > 0 {
            writeln!(
                f,
                "{} runs never finished; their run.json says which task was going.",
                self.unfinished
            )?;
        }
        if self.unsettled > 0 {
            writeln!(
                f,
                "{} runs with approved work have no settled pull request yet; `integrator sync` fetches them.",
                self.unsettled
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(before: f64, after: f64) -> Usage {
        let one = |share| BTreeMap::from([("ann".to_string(), share)]);
        Usage {
            before: one(before),
            after: one(after),
            calls: 2,
        }
    }

    fn run(started: &str, usage: Usage, tasks: usize) -> Run {
        let task = || Task {
            author: None,
            approval: None,
            history: Vec::new(),
        };
        Run {
            started: started.parse().unwrap(),
            ended: Some(started.parse().unwrap()),
            usage: Some(usage),
            tasks: (0..tasks).map(|_| task()).collect(),
            pull: None,
        }
    }

    #[test]
    fn credits_are_shared_by_the_run_tasks_and_a_reset_is_not_counted() {
        let runs = [
            run("2026-12-01T00:00:00Z", usage(0.9, 0.8), 2),
            run("2026-12-02T00:00:00Z", usage(0.1, 0.95), 1),
        ];
        let spend = &Report::new(&runs, None, 0.15).spend["ann"];
        assert_eq!((spend.tasks, spend.reset, spend.lowest), (2, 1, 0.1));
        assert!((spend.used - 0.1).abs() < 1e-9);
        let text = Report::new(&runs, None, 0.15).to_string();
        assert!(
            text.contains("5.0%") && text.contains("below the reserve"),
            "{text}"
        );
    }

    #[test]
    fn only_runs_in_the_period_count() {
        let runs = [
            run("2026-12-01T00:00:00Z", usage(0.9, 0.8), 1),
            run("2026-12-10T00:00:00Z", usage(0.8, 0.7), 1),
        ];
        let since = "2026-12-05T00:00:00Z".parse().ok();
        assert_eq!(Report::new(&runs, since, 0.15).runs, 1);
        assert!(super::since("14d").unwrap() < Timestamp::now());
        assert!(super::since("two weeks").is_err());
    }

    #[test]
    fn runs_that_never_finished_are_counted() {
        let mut killed = run("2026-12-01T00:00:00Z", usage(0.9, 0.8), 1);
        killed.ended = None;
        let report = Report::new(&[killed], None, 0.15);
        assert_eq!(report.unfinished, 1);
        assert!(
            report.to_string().contains("1 runs never finished"),
            "{report}"
        );
    }
}
