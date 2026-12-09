use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::mpsc;

use anyhow::{Context, Result, anyhow, ensure};
use jiff::Timestamp;

use crate::config::{Config, Role};
use crate::inspect;
use crate::outside::Outside;
use crate::plan::{Plan, Step};
use crate::record::TaskRecord;
use crate::run::{Done, LogLine, Outcome, Team, warn};
use crate::score::Selector;
use crate::store::{Snapshot, Store};

#[derive(Debug, PartialEq, Eq)]
enum State {
    Waiting,
    /// Holds the author.
    Running(String),
    Approved,
    Stopped(String),
}

/// Works on a plan with several authors at once. Only approved work reaches the project.
pub fn run(
    outside: &dyn Outside,
    config: &Config,
    store: &Store,
    plan: &Plan,
    repo: &Path,
    authors: usize,
) -> Result<()> {
    let _lock = store.lock()?;
    let team = Team::new(outside, config, store, repo)?;
    let before = store.snapshot(config, true)?;
    before.warn();
    let started = Timestamp::now();
    let count = plan.steps.len();
    println!("{count} tasks, up to {authors} at once");

    let mut states: Vec<State> = plan.steps.iter().map(|_| State::Waiting).collect();
    let mut records: Vec<Option<TaskRecord>> = plan.steps.iter().map(|_| None).collect();
    let mut look_at = Vec::new();
    let mut calls = 0;
    std::thread::scope(|scope| -> Result<()> {
        let (sender, receiver) = mpsc::channel();
        loop {
            skip_blocked(plan, &mut states);
            for i in 0..count {
                if running(&states).count() >= authors {
                    break;
                }
                if !is_ready(plan, &states, i) {
                    continue;
                }
                let step = &plan.steps[i];
                let snapshot = store.saved(config)?;
                let Some(author) = pick_author(&team, step, &snapshot, &states)? else {
                    continue;
                };
                states[i] = State::Running(author.clone());
                let (team, sender) = (&team, sender.clone());
                scope.spawn(move || {
                    let work = || work(team, step, &snapshot, &author);
                    // A crash must be reported too, or the plan would wait forever.
                    let result = catch_unwind(AssertUnwindSafe(work))
                        .unwrap_or_else(|_| Err(anyhow!("the balancer crashed")));
                    let _ = sender.send((i, result));
                });
            }
            if running(&states).next().is_none() {
                let Some(i) = states.iter().position(|s| *s == State::Waiting) else {
                    return Ok(());
                };
                let why = "no author with enough reviewers is available";
                states[i] = State::Stopped(why.into());
                continue;
            }

            let (i, result) = receiver.recv()?;
            let step = &plan.steps[i];
            states[i] = match result {
                Ok(done) => {
                    calls += done.calls;
                    // Agents work side by side, so credits cannot be told apart by task.
                    let none = Snapshot::default();
                    warn(team.log(&done.log_line(&none, &none)));
                    records[i] = Some(done.record);
                    match done.outcome {
                        Outcome::Approved(items) => {
                            look_at
                                .extend(items.iter().map(|item| format!("[{}] {item}", step.id)));
                            println!("[{}] approved", step.id);
                            State::Approved
                        }
                        Outcome::Stopped(why) => State::Stopped(why),
                    }
                }
                Err(e) => State::Stopped(format!("{e:#}")),
            };
            if let State::Stopped(why) = &states[i] {
                println!("[{}] stopped: {why}", step.id);
            }
        }
    })?;

    let approved = states.iter().filter(|s| **s == State::Approved).count();
    let outcome = if approved == count {
        "approved".to_string()
    } else {
        format!("{approved} of {count} tasks approved")
    };
    let after = store.snapshot(config, true)?;
    warn(team.log(&LogLine {
        started,
        ended: Timestamp::now(),
        task: &format!("Plan of {count} tasks"),
        author: "",
        reviewers: &[],
        outcome: &outcome,
        calls,
        before: before.remaining(),
        after: after.remaining(),
    }));
    let records: Vec<TaskRecord> = plan
        .steps
        .iter()
        .zip(&states)
        .zip(records)
        .map(|((step, state), record)| {
            let why = match state {
                State::Stopped(why) => why,
                _ => "",
            };
            record.unwrap_or_else(|| TaskRecord::stopped(&step.id, &step.task.title, why))
        })
        .collect();

    println!();
    for (step, state) in plan.steps.iter().zip(&states) {
        match state {
            State::Stopped(why) => println!("STOP   [{}] {}: {why}", step.id, step.task.title),
            _ => println!("DONE   [{}] {}", step.id, step.task.title),
        }
    }
    println!("Details: {}", team.folder.display());
    for item in look_at {
        println!("CHECK  {item}");
    }
    team.finish(repo, started, &records)?;
    if team.has_changes() {
        println!("The approved work is in your project, uncommitted, for you to review.");
    } else {
        println!("Your project was not changed.");
    }
    ensure!(
        approved == count,
        "{} of {count} tasks were not finished",
        count - approved
    );
    Ok(())
}

fn work(team: &Team, step: &Step, snapshot: &Snapshot, author: &str) -> Result<Done> {
    let folder = team.folder.join(&step.id);
    team.work(&step.task, Some(&step.id), folder, snapshot, Some(author))
}

fn running(states: &[State]) -> impl Iterator<Item = &String> {
    states.iter().filter_map(|s| match s {
        State::Running(author) => Some(author),
        _ => None,
    })
}

/// A task cannot be done without the tasks it needs.
fn skip_blocked(plan: &Plan, states: &mut [State]) {
    for (i, step) in plan.steps.iter().enumerate() {
        let failed = |n: &&usize| matches!(states[**n], State::Stopped(_));
        let blocker = step.needs.iter().find(failed).copied();
        if let (State::Waiting, Some(n)) = (&states[i], blocker) {
            states[i] = State::Stopped(format!("needs {}, which stopped", plan.steps[n].id));
        }
    }
}

fn is_ready(plan: &Plan, states: &[State], i: usize) -> bool {
    let step = &plan.steps[i];
    let is_running = |j: usize| matches!(states[j], State::Running(_));
    states[i] == State::Waiting
        && step.needs.iter().all(|n| states[*n] == State::Approved)
        && !(0..states.len()).any(|j| is_running(j) && step.shares_files(&plan.steps[j]))
}

/// The best author who is not writing another task.
fn pick_author(
    team: &Team,
    step: &Step,
    snapshot: &Snapshot,
    states: &[State],
) -> Result<Option<String>> {
    let busy: BTreeSet<&String> = running(states).collect();
    let mut config = team.config.clone();
    for (name, agent) in &mut config.agents {
        if busy.contains(name) {
            agent.roles.retain(|role| *role != Role::Code);
        }
    }
    let selector = Selector {
        config: &config,
        readings: &snapshot.readings,
        last_picked: &team.store.last_picked(),
        now: Timestamp::now(),
        risk: inspect::expected_risk(&step.task, &team.project)
            .with_context(|| format!("task {}", step.id))?,
    };
    Ok(selector
        .pick(Role::Code, None)
        .and_then(|pick| pick.agents.into_iter().next())
        .map(|agent| agent.name))
}
