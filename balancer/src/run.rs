use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::config::{Config, Level, Risk, Role};
use crate::prompts::PATCH_FILE;
use crate::review::{Case, Person, Review, Status, Verdict};
use crate::sandbox::{Access, Tool};
use crate::score::Selector;
use crate::store::{Snapshot, Store};
use crate::task::{PROJECT_FILE, Project, Task};
use crate::temp::TempDir;
use crate::text;
use crate::workspace::{Changes, Workspace};
use crate::{agent, checks, doctor, exam, inspect, prompts};

/// Failed checks before the task stops. Rejections have their own limit.
const MAX_FAILURES: u32 = 3;
/// Characters of feedback an author gets.
const MAX_NOTES: usize = 20_000;
/// A last resort against an endless loop.
const MAX_CALLS: u32 = 20;

pub enum Outcome {
    /// Holds what the user should look at closely.
    Approved(Vec<String>),
    Stopped(String),
}

#[derive(Serialize)]
struct Record<'a> {
    started: Timestamp,
    ended: Timestamp,
    task: &'a str,
    author: &'a str,
    reviewers: Vec<&'a str>,
    outcome: &'a str,
    calls: u32,
    /// Share of credits left before and after, from 0 to 1.
    before: BTreeMap<String, f64>,
    after: BTreeMap<String, f64>,
}

#[derive(Deserialize)]
struct Dispute {
    dispute: String,
}

#[derive(Deserialize)]
struct Ruling {
    uphold: bool,
}

/// Asks agents and keeps everything they print.
struct Crew<'a> {
    config: &'a Config,
    store: &'a Store,
    folder: PathBuf,
    tools: &'a [Tool],
    calls: u32,
}

impl<'a> Crew<'a> {
    fn new(config: &'a Config, store: &'a Store, kind: &str, tools: &'a [Tool]) -> Result<Self> {
        let time = Timestamp::now().strftime("%Y%m%d-%H%M%S%.3f").to_string();
        let folder = store.dir().join(kind).join(time);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)?;
        Ok(Self {
            config,
            store,
            folder,
            tools,
            calls: 0,
        })
    }

    fn ask(
        &mut self,
        name: &str,
        job: &str,
        prompt: &str,
        tree: &Path,
        access: Access,
    ) -> Result<String> {
        self.calls += 1;
        self.store.renew(self.config);
        let agent = self.config.agents.get(name).context("unknown agent")?;
        let timeout = Duration::from_secs(u64::from(self.config.agent_minutes) * 60);
        println!("  {name}: {job}...");
        let result = agent::ask(name, agent, prompt, tree, access, self.tools, timeout);
        let said = match &result {
            Ok(said) => said.clone(),
            Err(e) => format!("{e:#}"),
        };
        let file = format!("{:02}-{job}-{name}.txt", self.calls);
        std::fs::write(self.folder.join(file), format!("{prompt}\n----\n{said}"))?;
        result
    }

    /// Shows an agent the change in a fresh, read-only copy.
    fn ask_about(
        &mut self,
        name: &str,
        job: &str,
        prompt: &str,
        workspace: &Workspace,
        changes: &Changes,
    ) -> Result<String> {
        let temp = TempDir::new()?;
        let tree = temp.path().join("tree");
        workspace.export(&changes.id, &tree)?;
        let mut patch = std::fs::File::create_new(tree.join(PATCH_FILE))
            .with_context(|| format!("the project may not have a file named {PATCH_FILE}"))?;
        patch.write_all(changes.patch.as_bytes())?;
        self.ask(name, job, prompt, &tree, Access::ReadOnly)
    }

    fn review(
        &mut self,
        name: &str,
        task: &Task,
        workspace: &Workspace,
        changes: &Changes,
    ) -> Result<Review> {
        let id = text::secret_id()?;
        let prompt = prompts::reviewer(task, &id);
        let said = self.ask_about(name, "review", &prompt, workspace, changes)?;
        let answer: serde_json::Value = text::find_answer(&said, &id)?;
        Review::parse(&answer.to_string(), &workspace.line_counts(changes)?)
    }
}

pub fn run(
    config: &Config,
    store: &Store,
    task: &Task,
    repo: &Path,
    author: Option<&str>,
) -> Result<()> {
    let _lock = store.lock()?;
    ensure_clean(repo)?;
    let workspace = Workspace::copy(repo)?;
    let project = Project::parse(&workspace.base_file(PROJECT_FILE)?)
        .with_context(|| format!("invalid {PROJECT_FILE}"))?;
    let snapshot = store.snapshot(config, true)?;
    snapshot.warn();
    let last_picked = store.last_picked();
    let mut runner = Runner {
        crew: Crew::new(config, store, "runs", &project.tools)?,
        task,
        project: &project,
        workspace: &workspace,
        snapshot: &snapshot,
        last_picked: &last_picked,
        author: String::new(),
        reviewers: Vec::new(),
        change: None,
    };
    let started = Timestamp::now();
    println!("Task: {}", task.title);
    let outcome = match runner.start(author).and_then(|()| runner.work()) {
        Ok(outcome) => outcome,
        Err(e) => Outcome::Stopped(format!("{e:#}")),
    };

    let folder = runner.crew.folder.clone();
    if let Some(changes) = &runner.change {
        std::fs::write(folder.join("change.patch"), workspace.patch(changes)?)?;
    }
    let names: Vec<&str> = std::iter::once(runner.author.as_str())
        .chain(runner.reviewers.iter().map(String::as_str))
        .filter(|n| !n.is_empty())
        .collect();
    store.record_picks(&names)?;
    let after = store.snapshot(config, true)?;
    store.log(&Record {
        started,
        ended: Timestamp::now(),
        task: &task.title,
        author: &runner.author,
        reviewers: runner.reviewers.iter().map(String::as_str).collect(),
        outcome: match &outcome {
            Outcome::Approved(_) => "approved",
            Outcome::Stopped(why) => why,
        },
        calls: runner.crew.calls,
        before: snapshot.remaining(),
        after: after.remaining(),
    })?;
    println!("Details: {}", folder.display());
    match outcome {
        Outcome::Approved(look_at) => {
            for item in look_at {
                println!("CHECK  {item}");
            }
            apply(repo, &workspace, &folder.join("change.patch"))?;
            println!("Approved. The change is in your project, uncommitted, for you to review.");
            Ok(())
        }
        Outcome::Stopped(why) => bail!("stopped: {why}. Your project was not changed"),
    }
}

struct Runner<'a> {
    crew: Crew<'a>,
    task: &'a Task,
    project: &'a Project,
    workspace: &'a Workspace,
    snapshot: &'a Snapshot,
    last_picked: &'a BTreeMap<String, Timestamp>,
    author: String,
    reviewers: Vec<String>,
    change: Option<Changes>,
}

impl Runner<'_> {
    fn selector(&self, risk: Risk) -> Selector<'_> {
        Selector {
            config: self.crew.config,
            readings: &self.snapshot.readings,
            last_picked: self.last_picked,
            now: Timestamp::now(),
            risk,
        }
    }

    /// Picks the author, and proves that everyone involved is locked in.
    fn start(&mut self, wanted: Option<&str>) -> Result<()> {
        let risk = inspect::expected_risk(self.task, self.project)?;
        let selector = self.selector(risk);
        let (author, reviewers) = match wanted {
            Some(name) => {
                selector
                    .check(name, Role::Code, None)
                    .map_err(|why| anyhow::anyhow!("{name}: {why}"))?;
                (name.to_string(), selector.reviewers(name))
            }
            None => {
                let pick = selector
                    .pick(Role::Code, None)
                    .context("no author with enough reviewers is available")?;
                let name = pick.agents.into_iter().next().context("no author")?.name;
                (name, Some(pick.reviewers))
            }
        };
        let reviewers: Vec<String> = reviewers
            .with_context(|| format!("not enough reviewers for {risk:?} risk"))?
            .into_iter()
            .map(|c| c.name)
            .collect();
        println!("Author: {author}");
        println!("Reviewers: {} ({risk:?} risk)", reviewers.join(", "));
        for name in std::iter::once(&author).chain(&reviewers) {
            lock_test(self.crew.config, self.crew.store, name)?;
        }
        self.author = author;
        self.reviewers = reviewers;
        Ok(())
    }

    fn work(&mut self) -> Result<Outcome> {
        let mut case = Case::new(&self.author);
        let mut feedback = String::new();
        let mut dispute = String::new();
        let mut failures = 0;
        let mut look_at = Vec::new();
        loop {
            ensure!(self.crew.calls < MAX_CALLS, "too many steps");
            match case.status().clone() {
                Status::Author => match self.write(&mut case, &feedback)? {
                    Written::Submitted(concerns) => look_at = concerns,
                    Written::Disputed(reason) => dispute = reason,
                    Written::Failed(why) => {
                        let why = text::clean(&why);
                        failures += 1;
                        println!("  not accepted:\n{}", text::tail(&why, 1000));
                        if failures >= MAX_FAILURES {
                            let why = format!("failed the checks {MAX_FAILURES} times");
                            return Ok(Outcome::Stopped(why));
                        }
                        feedback = why;
                    }
                },
                Status::Review(waiting) => {
                    let name = waiting.first().context("no reviewer")?;
                    let changes = self.change.as_ref().context("no change")?;
                    let mut review = self.crew.review(name, self.task, self.workspace, changes);
                    if let Err(e) = &review {
                        println!("  unusable review: {e:#}");
                        review = self.crew.review(name, self.task, self.workspace, changes);
                    }
                    let review = review.with_context(|| format!("{name} gave no usable review"))?;
                    println!("  {name}: {:?}", review.verdict);
                    if review.verdict == Verdict::Reject {
                        feedback = format!(
                            "A reviewer rejected it:\n{}",
                            prompts::findings(&review.findings)
                        );
                        println!("{feedback}");
                    }
                    case.review(name, &changes.id, review)?;
                }
                Status::Judge => self.settle(&mut case, &dispute)?,
                Status::Stuck(why) => return Ok(Outcome::Stopped(why)),
                Status::Approved => return Ok(Outcome::Approved(look_at)),
            }
        }
    }

    /// The author's turn, followed by the checks that no AI can overrule.
    fn write(&mut self, case: &mut Case, feedback: &str) -> Result<Written> {
        let id = text::secret_id()?;
        let may_dispute = case.may_dispute();
        // After a failed check, the rejection before it still has to be dealt with.
        let mut notes = feedback.to_string();
        if !case.findings().is_empty() && !feedback.starts_with("A reviewer") {
            notes += "\nThe reviewer's findings still apply:\n";
            notes += &prompts::findings(case.findings());
        }
        let notes = text::tail(&notes, MAX_NOTES);
        let prompt = prompts::author(self.task, notes, may_dispute, &id);
        let tree = self.workspace.tree();
        let said = self
            .crew
            .ask(&self.author, "write", &prompt, tree, Access::Writable)?;
        let changes = self.workspace.changes()?;
        if case.was_rejected(&changes.id) {
            return Ok(match text::find_answer::<Dispute>(&said, &id) {
                Ok(answer) if may_dispute => {
                    let reason = text::clean(&answer.dispute);
                    println!("  {} disagrees: {reason}", self.author);
                    case.dispute()?;
                    Written::Disputed(reason)
                }
                _ => Written::Failed("This exact change was already rejected.".into()),
            });
        }

        let report = inspect::inspect(self.task, self.project, &changes)?;
        if !report.problems.is_empty() {
            let list: Vec<String> = report.problems.into_iter().collect();
            return Ok(Written::Failed(list.join("\n")));
        }
        println!("  running checks...");
        let mut failed = String::new();
        for outcome in checks::run(self.project, self.workspace, &changes.id)? {
            if !outcome.passed {
                failed += &format!("Check {:?} failed:\n{}\n", outcome.name, outcome.output);
            }
        }
        if !failed.is_empty() {
            return Ok(Written::Failed(failed));
        }

        let reviewers = self
            .selector(report.risk)
            .reviewers(&self.author)
            .with_context(|| format!("not enough reviewers for {:?} risk", report.risk))?;
        let mut people = Vec::new();
        for reviewer in reviewers {
            if !self.reviewers.contains(&reviewer.name) {
                lock_test(self.crew.config, self.crew.store, &reviewer.name)?;
                self.reviewers.push(reviewer.name.clone());
            }
            people.push(Person {
                name: reviewer.name,
                level: reviewer.level,
            });
        }
        case.submit(&changes.id, report.risk, people)?;
        self.change = Some(changes);
        Ok(Written::Submitted(report.concerns.into_iter().collect()))
    }

    fn settle(&mut self, case: &mut Case, reason: &str) -> Result<()> {
        let judge = self
            .selector(Risk::Normal)
            .rank(Role::Review, Some(&self.author))
            .into_iter()
            .find(|c| c.level == Level::High && !case.is_reviewer(&c.name));
        let Some(judge) = judge else {
            return case.no_judge();
        };
        lock_test(self.crew.config, self.crew.store, &judge.name)?;
        let id = text::secret_id()?;
        let reason = text::tail(reason, 4000);
        let prompt = prompts::judge(self.task, case.findings(), reason, &id);
        let changes = self.change.as_ref().context("no change")?;
        let said = self
            .crew
            .ask_about(&judge.name, "judge", &prompt, self.workspace, changes)?;
        let ruling: Ruling = text::find_answer(&said, &id)
            .with_context(|| format!("{} gave no usable ruling", judge.name))?;
        let side = if ruling.uphold { "reviewer" } else { "author" };
        println!("  {} sides with the {side}", judge.name);
        let judge = Person {
            name: judge.name,
            level: judge.level,
        };
        case.judge(&judge, ruling.uphold)
    }
}

enum Written {
    Submitted(Vec<String>),
    Disputed(String),
    Failed(String),
}

fn lock_test(config: &Config, store: &Store, name: &str) -> Result<()> {
    store.renew(config);
    let agent = config.agents.get(name).context("unknown agent")?;
    let problems = doctor::examine(name, agent)?;
    ensure!(
        problems.is_empty(),
        "{name} is not safely locked in: {}",
        problems.join(", ")
    );
    Ok(())
}

fn user_git(repo: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(args);
    crate::exec::run(command, Duration::from_secs(60))
}

fn ensure_clean(repo: &Path) -> Result<()> {
    ensure!(
        user_git(repo, &["status", "--porcelain"])?.is_empty(),
        "the project has uncommitted changes; commit or stash them first"
    );
    Ok(())
}

/// Puts the change into the user's project, unless it changed in the meantime.
fn apply(repo: &Path, workspace: &Workspace, patch: &Path) -> Result<()> {
    let keep = || format!("approved, but not applied; it is in {}", patch.display());
    let top = user_git(repo, &["rev-parse", "--show-toplevel"])?;
    let top = Path::new(top.trim_end_matches('\n'));
    ensure_clean(top).with_context(keep)?;
    ensure!(
        user_git(top, &["rev-parse", "HEAD"])?.trim() == workspace.base(),
        "{}: the project has a new commit",
        keep()
    );
    let patch = patch.to_str().context("bad path")?;
    user_git(top, &["apply", "--whitespace=nowarn", patch]).with_context(keep)?;
    Ok(())
}

/// Tests how well an agent reviews.
pub fn examine(
    config: &Config,
    store: &Store,
    name: &str,
    cases: &[exam::Case],
) -> Result<exam::Marks> {
    let _lock = store.lock()?;
    lock_test(config, store, name)?;
    let mut crew = Crew::new(config, store, "exams", &[])?;
    let mut marks = exam::Marks::default();
    for case in cases {
        let paper = case.paper()?;
        let review = crew.review(name, &paper.task, &paper.workspace, &paper.changes);
        let right = review.as_ref().is_ok_and(|r| case.is_right(r));
        let mark = match &review {
            Ok(_) if right => "right".to_string(),
            Ok(_) if case.bug.is_some() => "missed the bug".to_string(),
            Ok(_) => "rejected correct code".to_string(),
            Err(e) => format!("no usable review: {e:#}"),
        };
        println!("    {}: {mark}", case.name);
        marks.add(case, review.as_ref().ok());
    }
    println!("Details: {}", crew.folder.display());
    Ok(marks)
}
