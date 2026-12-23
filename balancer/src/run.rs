use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use jiff::Timestamp;
use serde::Deserialize;

use crate::agent::Request;
use crate::config::{Config, Level, Risk, Role};
use crate::outside::{Connection, Outside};
use crate::prompts::PATCH_FILE;
use crate::record::{self, Landed, RunRecord, TaskRecord, Usage};
use crate::review::{Case, Person, Review, Status, Verdict};
use crate::sandbox::{Access, Tool};
use crate::score::Selector;
use crate::store::{self, Snapshot, Store};
use crate::task::{PROJECT_FILE, Project, Task};
use crate::temp::TempDir;
use crate::text;
use crate::usage::Reading;
use crate::workspace::{Changes, Workspace};
use crate::{exam, inspect, prompts};

/// Failed checks before the task stops. Rejections have their own limit.
const MAX_FAILURES: u32 = 3;
/// Characters of feedback an author gets.
const MAX_NOTES: usize = 20_000;
/// The approved change.
const PATCH: &str = "change.patch";
/// The last change of a task that stopped.
const UNAPPROVED: &str = "unapproved.patch";
/// A last resort against an endless loop.
const MAX_CALLS: u32 = 20;
/// How often one step is asked again because the connection dropped.
const MAX_DROPS: u32 = 3;

/// An agent did not answer: it crashed, timed out or ran out of credits. Another agent can take
/// over its part.
#[derive(Debug)]
struct AgentFailed(String);

impl std::fmt::Display for AgentFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} failed", self.0)
    }
}

fn failed_agent(error: &anyhow::Error) -> Option<&str> {
    error.downcast_ref::<AgentFailed>().map(|a| a.0.as_str())
}

/// The internet stayed away. No other agent could do better, so nobody is replaced.
#[derive(Debug)]
struct Offline;

impl std::fmt::Display for Offline {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "the internet connection was lost and did not come back")
    }
}

impl std::error::Error for Offline {}

/// The author changed nothing. It may be out of credits, or there may be nothing to do, so it is
/// only kept out of this task.
#[derive(Debug)]
struct Idle;

impl std::fmt::Display for Idle {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "changed nothing, twice")
    }
}

impl std::error::Error for Idle {}

/// Who should write a task.
#[derive(Clone, Copy)]
pub enum Author<'a> {
    Best,
    /// The balancer's own pick; someone else may take over.
    Suggested(&'a str),
    /// The user's choice, so nobody else may write.
    Only(&'a str),
}

pub enum Outcome {
    /// Holds what the user should look at closely.
    Approved(Vec<String>),
    Stopped(String),
}

#[derive(Deserialize)]
struct Dispute {
    dispute: String,
}

#[derive(Deserialize)]
struct Ruling {
    uphold: bool,
    #[serde(default)]
    reason: String,
}

/// Lets each agent do one thing at a time.
struct Turns {
    agents: BTreeMap<String, Mutex<()>>,
    /// Agents that proved to be locked in.
    tested: Mutex<BTreeSet<String>>,
}

impl Turns {
    fn new(config: &Config) -> Self {
        let turn = |name: &String| (name.clone(), Mutex::new(()));
        Self {
            agents: config.agents.keys().map(turn).collect(),
            tested: Mutex::default(),
        }
    }

    fn wait(&self, name: &str) -> Result<MutexGuard<'_, ()>> {
        Ok(lock(self.agents.get(name).context("unknown agent")?))
    }
}

/// No value here is left half changed, so a crash elsewhere does not make it unusable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks agents and keeps everything they print.
struct Crew<'a> {
    outside: &'a dyn Outside,
    config: &'a Config,
    store: &'a Store,
    turns: &'a Turns,
    folder: PathBuf,
    tools: &'a [Tool],
    /// Starts every line shown to the user.
    label: String,
    calls: u32,
}

impl Crew<'_> {
    fn say(&self, text: &str) {
        for line in text.lines() {
            println!("{}{line}", self.label);
        }
    }

    /// Proves that an agent is locked in. Nobody uses an agent before its test, so this never has to
    /// wait for one that is working.
    fn lock_test(&self, name: &str) -> Result<()> {
        let mut tested = lock(&self.turns.tested);
        if tested.contains(name) {
            return Ok(());
        }
        let _turn = self.turns.wait(name)?;
        self.store.renew(self.config, name);
        let agent = self.config.agents.get(name).context("unknown agent")?;
        let problems = self.outside.lock_test(name, agent)?;
        ensure!(
            problems.is_empty(),
            "{name} is not safely locked in: {}",
            problems.join(", ")
        );
        tested.insert(name.to_string());
        Ok(())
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
        let _turn = self.turns.wait(name)?;
        self.store.renew(self.config, name);
        let agent = self.config.agents.get(name).context("unknown agent")?;
        let timeout = Duration::from_secs(u64::from(self.config.agent_minutes) * 60);
        self.say(&format!("  {name}: {job}..."));
        let result = self.outside.ask(&Request {
            name,
            agent,
            prompt,
            tree,
            access,
            tools: self.tools,
            timeout,
        });
        let said = match &result {
            Ok(said) => said.clone(),
            Err(e) => format!("{e:#}"),
        };
        let file = format!("{:02}-{job}-{name}.txt", self.calls);
        let kept = std::fs::write(self.folder.join(file), format!("{prompt}\n----\n{said}"));
        warn(kept.map_err(Into::into));
        result.context(AgentFailed(name.to_string()))
    }

    /// After a failure, whether to ask the same agent again because the connection had dropped.
    fn came_back(&self, name: &str, drops: &mut u32) -> Result<bool> {
        let agent = self.config.agents.get(name).context("unknown agent")?;
        if *drops >= MAX_DROPS {
            return Ok(false);
        }
        match self.outside.connection(agent) {
            Connection::Fine => Ok(false),
            Connection::Restored => {
                *drops += 1;
                self.say(&format!("  the connection is back; asking {name} again"));
                Ok(true)
            }
            Connection::Lost => Err(Offline.into()),
        }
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
        let mut drops = 0;
        loop {
            let result = self.ask(name, job, prompt, &tree, Access::ReadOnly);
            if result.is_ok() || !self.came_back(name, &mut drops)? {
                return result;
            }
        }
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

/// What everyone working on a project shares.
pub struct Team<'a> {
    outside: &'a dyn Outside,
    pub config: &'a Config,
    pub store: &'a Store,
    pub folder: PathBuf,
    /// The project as the user left it.
    pub root: Workspace,
    pub project: Project,
    /// The project with all approved changes so far.
    head: Mutex<String>,
    turns: Turns,
    repo: PathBuf,
    started: Timestamp,
    /// Agents that failed during this run, so no task picks them again.
    out: Mutex<BTreeSet<String>>,
    /// Each task's record so far, by task id.
    progress: Mutex<BTreeMap<String, TaskRecord>>,
    /// Checks can need a lot of memory, so only one set runs at a time.
    checking: Mutex<()>,
}

pub struct Done {
    pub started: Timestamp,
    /// Those who gave a verdict.
    pub reviewers: Vec<String>,
    pub calls: u32,
    pub outcome: Outcome,
    pub record: TaskRecord,
}

/// For records that must not stand in the way of approved work.
pub fn warn(result: Result<()>) {
    if let Err(e) = result {
        eprintln!("warning: not recorded: {e:#}");
    }
}

impl<'a> Team<'a> {
    pub fn new(
        outside: &'a dyn Outside,
        config: &'a Config,
        store: &'a Store,
        repo: &Path,
    ) -> Result<Self> {
        ensure_clean(repo)?;
        let root = Workspace::copy(repo)?;
        let project = Project::parse(&root.base_file(PROJECT_FILE)?)
            .with_context(|| format!("invalid {PROJECT_FILE}"))?;
        Ok(Self {
            outside,
            config,
            store,
            folder: new_folder(store, "runs")?,
            head: Mutex::new(root.base().to_string()),
            root,
            project,
            turns: Turns::new(config),
            repo: repo.canonicalize()?,
            started: Timestamp::now(),
            progress: Mutex::default(),
            out: Mutex::default(),
            checking: Mutex::new(()),
        })
    }

    /// Takes one task all the way to approval.
    pub fn work(
        &self,
        task: &Task,
        id: Option<&str>,
        folder: PathBuf,
        snapshot: &Snapshot,
        author: Author,
    ) -> Result<Done> {
        let started = Timestamp::now();
        make_folder(&folder)?;
        let head = lock(&self.head).clone();
        let mut runner = Runner {
            team: self,
            crew: Crew {
                outside: self.outside,
                config: self.config,
                store: self.store,
                turns: &self.turns,
                folder,
                tools: &self.project.tools,
                label: id.map_or(String::new(), |id| format!("[{id}] ")),
                calls: 0,
            },
            task,
            workspace: self.root.fork(&head, &head)?,
            readings: self.available(snapshot),
            last_picked: &self.store.last_picked(),
            author: String::new(),
            reviewers: Vec::new(),
            change: None,
            landed: None,
            replaced: Vec::new(),
        };
        runner.crew.say(&format!("Task: {}", task.title));
        let mut case = None;
        let key = id.unwrap_or_default();
        let mut idle = false;
        let result = loop {
            let person = match runner.start(author) {
                Ok(person) => person,
                Err(e) => match runner.replaced.last() {
                    Some((gone, why)) => {
                        break Err(
                            e.context(format!("{gone} failed and nobody can take over: {why}"))
                        );
                    }
                    None => break Err(e),
                },
            };
            self.note(key, TaskRecord::begun(id, &task.title, person.clone()));
            let case = case.insert(Case::new(person));
            for (agent, why) in &runner.replaced {
                case.replaced(agent, why);
            }
            match runner.work(case) {
                // Another author starts over. An author the user chose is the only one allowed.
                Err(e) if failed_agent(&e) == Some(runner.author.as_str()) => {
                    let why = text::clean(&format!("{e:#}"));
                    runner.crew.say(&format!(
                        "  {} failed; another author starts over",
                        runner.author
                    ));
                    let gone = runner.author.clone();
                    runner.take_out(&gone);
                    if let Err(e) = runner.start_over() {
                        break Err(e);
                    }
                    runner.replaced.push((gone, why));
                }
                Err(e) if e.is::<Idle>() && idle => {
                    let why = "two authors changed nothing, so the task may already be done";
                    break Ok(Outcome::Stopped(why.into()));
                }
                Err(e) if e.is::<Idle>() => {
                    idle = true;
                    let gone = runner.author.clone();
                    runner
                        .crew
                        .say(&format!("  {gone} {e}; another author starts over"));
                    runner.readings.remove(&gone);
                    if let Err(e) = runner.start_over() {
                        break Err(e);
                    }
                    runner.replaced.push((gone, e.to_string()));
                }
                result => break result,
            }
        };
        let outcome = result.unwrap_or_else(|e| Outcome::Stopped(format!("{e:#}")));

        let approved = matches!(outcome, Outcome::Approved(_));
        let saved = runner.save_change(if approved { PATCH } else { UNAPPROVED });
        if approved && saved {
            let _ = std::fs::remove_file(runner.crew.folder.join(UNAPPROVED));
        }
        let approval = case.as_ref().and_then(Case::approval);
        let landed = match (&outcome, approval, runner.landed) {
            (Outcome::Approved(concerns), Some(approval), Some((base, content))) => Some(Landed {
                approval,
                base,
                content,
                concerns: concerns.clone(),
            }),
            _ => None,
        };
        let done = Done {
            started,
            reviewers: case.as_ref().map_or(Vec::new(), Case::voices),
            calls: runner.crew.calls,
            record: TaskRecord {
                id: id.map(String::from),
                title: task.title.clone(),
                author: case.as_ref().map(|c| c.author().clone()),
                approval: landed,
                stopped: match &outcome {
                    Outcome::Approved(_) => None,
                    Outcome::Stopped(why) => Some(why.clone()),
                },
                history: case.map_or(Vec::new(), |c| c.history().to_vec()),
            },
            outcome,
        };
        self.note(key, done.record.clone());
        Ok(done)
    }

    /// Says which checks fail, if any.
    fn check(&self, change: &str) -> Result<String> {
        let _turn = lock(&self.checking);
        let mut failed = String::new();
        for outcome in self.outside.check(&self.project, &self.root, change)? {
            if !outcome.passed {
                failed += &format!("Check {:?} failed:\n{}\n", outcome.name, outcome.output);
            }
        }
        Ok(failed)
    }

    fn set_head(&self, head: &mut String, new: String) -> Result<()> {
        // Saved at once, so approved work survives a crash.
        std::fs::write(self.folder.join(PATCH), self.root.patch(&new)?)?;
        *head = new;
        Ok(())
    }

    /// Whether any change was approved.
    pub fn has_changes(&self) -> bool {
        *lock(&self.head) != self.root.base()
    }

    /// Puts all approved changes into the user's project, unless it changed in the meantime.
    fn apply(&self, repo: &Path) -> Result<()> {
        let patch = self.folder.join(PATCH);
        let keep = || format!("approved, but not applied; it is in {}", patch.display());
        let top = user_git(repo, &["rev-parse", "--show-toplevel"])?;
        let top = Path::new(top.trim_end_matches('\n'));
        ensure_clean(top).with_context(keep)?;
        ensure!(
            user_git(top, &["rev-parse", "HEAD"])?.trim() == self.root.base(),
            "{}: the project has a new commit",
            keep()
        );
        let patch = patch.to_str().context("bad path")?;
        user_git(top, &["apply", "--whitespace=nowarn", patch]).with_context(keep)?;
        Ok(())
    }

    /// Remembers who just worked, so that the next picks share the work out.
    pub fn record_picks(&self, done: &Done) -> Result<()> {
        let author = done.record.author.as_ref().map(|a| a.name.as_str());
        let names: Vec<&str> = author
            .into_iter()
            .chain(done.reviewers.iter().map(String::as_str))
            .collect();
        self.store.record_picks(&names)
    }

    /// The readings of agents that have not failed in this run.
    pub fn available(&self, snapshot: &Snapshot) -> BTreeMap<String, Reading> {
        let out = lock(&self.out);
        let mut readings = snapshot.readings.clone();
        readings.retain(|name, _| !out.contains(name));
        readings
    }

    /// Saved whenever a task starts or ends, so a run that is killed still says where it stopped.
    fn note(&self, key: &str, record: TaskRecord) {
        let mut progress = lock(&self.progress);
        progress.insert(key.to_string(), record);
        let tasks: Vec<TaskRecord> = progress.values().cloned().collect();
        warn(self.save_record(&tasks, &Usage::default(), false, None));
    }

    /// Records who did what, and puts approved work into the user's project.
    pub fn finish(&self, tasks: &[TaskRecord], usage: &Usage) -> Result<()> {
        let changed = self.has_changes();
        let ended = Some(Timestamp::now());
        warn(self.save_record(tasks, usage, false, ended));
        if changed {
            self.apply(&self.repo)?;
            warn(self.save_record(tasks, usage, true, ended));
        }
        Ok(())
    }

    fn save_record(
        &self,
        tasks: &[TaskRecord],
        usage: &Usage,
        applied: bool,
        ended: Option<Timestamp>,
    ) -> Result<()> {
        let record = RunRecord {
            version: record::VERSION,
            started: self.started,
            ended,
            project: self.repo.clone(),
            base: self.root.base(),
            content: self.has_changes().then(|| lock(&self.head).clone()),
            applied,
            usage,
            tasks,
        };
        store::save(&self.folder.join(record::FILE), &record)
    }
}

pub fn run(
    outside: &dyn Outside,
    config: &Config,
    store: &Store,
    task: &Task,
    repo: &Path,
    author: Option<&str>,
) -> Result<()> {
    let _lock = store.lock()?;
    let team = Team::new(outside, config, store, repo)?;
    let snapshot = store.snapshot(config, true)?;
    snapshot.warn();
    let folder = team.folder.clone();
    let author = author.map_or(Author::Best, Author::Only);
    let done = team.work(task, None, folder, &snapshot, author)?;
    let after = store.snapshot(config, true)?;
    warn(team.record_picks(&done));
    let usage = Usage {
        before: snapshot.remaining(),
        after: after.remaining(),
        calls: done.calls,
    };
    println!("Details: {}", team.folder.display());
    if let Outcome::Approved(look_at) = &done.outcome {
        for item in look_at {
            println!("CHECK  {item}");
        }
    }
    team.finish(&[done.record], &usage)?;
    match done.outcome {
        Outcome::Approved(_) => {
            println!("Approved. The change is in your project, uncommitted, for you to review.");
            Ok(())
        }
        Outcome::Stopped(why) => bail!("stopped: {why}. Your project was not changed"),
    }
}

struct Runner<'a> {
    team: &'a Team<'a>,
    crew: Crew<'a>,
    task: &'a Task,
    workspace: Workspace,
    /// Usage of the agents still available; one that fails is taken out.
    readings: BTreeMap<String, Reading>,
    last_picked: &'a BTreeMap<String, Timestamp>,
    author: String,
    reviewers: Vec<String>,
    change: Option<Changes>,
    /// What the approved change started from and became, once it is part of the result.
    landed: Option<(String, String)>,
    /// Agents that failed before the current author started, and why.
    replaced: Vec<(String, String)>,
}

impl Runner<'_> {
    /// Keeps the current change in the run's folder, and says whether that worked.
    fn save_change(&self, name: &str) -> bool {
        let Some(changes) = &self.change else {
            return false;
        };
        let path = self.crew.folder.join(name);
        // A full disk must not damage a patch that is already there.
        let temp = path.with_extension("tmp");
        let saved = self.workspace.patch(&changes.id).and_then(|patch| {
            std::fs::write(&temp, patch)?;
            Ok(std::fs::rename(&temp, &path)?)
        });
        let worked = saved.is_ok();
        warn(saved);
        worked
    }

    /// Proves that an agent is locked in, or leaves it out and says why.
    fn is_fit(&mut self, name: &str) -> std::result::Result<(), String> {
        self.crew.lock_test(name).map_err(|e| {
            let why = text::clean(&format!("{e:#}"));
            self.crew.say(&format!("  {name} is left out: {why}"));
            self.take_out(name);
            why
        })
    }

    fn selector(&self, risk: Risk) -> Selector<'_> {
        Selector {
            config: self.crew.config,
            readings: &self.readings,
            last_picked: self.last_picked,
            now: Timestamp::now(),
            risk,
        }
    }

    /// Keeps an agent that failed out of the rest of the run, for every task.
    fn take_out(&mut self, name: &str) {
        lock(&self.team.out).insert(name.to_string());
        self.readings.remove(name);
    }

    /// Throws away a failed author's half-done work.
    fn start_over(&mut self) -> Result<()> {
        let head = lock(&self.team.head).clone();
        self.workspace = self.team.root.fork(&head, &head)?;
        self.change = None;
        self.reviewers.clear();
        Ok(())
    }

    /// Hands a failed reviewer's review to the best other reviewer the rules allow.
    fn replace_reviewer(
        &mut self,
        case: &mut Case,
        gone: &str,
        error: &anyhow::Error,
    ) -> Result<()> {
        let why = text::clean(&format!("{error:#}"));
        self.take_out(gone);
        let candidates = self
            .selector(Risk::Normal)
            .rank(Role::Review, Some(&self.author));
        for candidate in candidates {
            if case.is_reviewer(&candidate.name) {
                continue;
            }
            let person = self.person(&candidate.name)?;
            if let Err(why) = self.is_fit(&candidate.name) {
                case.replaced(&candidate.name, &why);
                continue;
            }
            if case.replace_reviewer(gone, person, &why).is_ok() {
                self.crew.say(&format!(
                    "  {gone} failed; {} reviews instead",
                    candidate.name
                ));
                self.reviewers.push(candidate.name);
                return Ok(());
            }
        }
        bail!("{gone} gave no usable review, and nobody else may review it: {why}")
    }

    /// Picks the author, and proves that everyone involved is locked in. Agents that are not are
    /// left out and the pick is made again.
    fn start(&mut self, wanted: Author) -> Result<Person> {
        let risk = inspect::expected_risk(self.task, &self.team.project)?;
        loop {
            let (author, reviewers) = self.choose(wanted, risk)?;
            self.crew.say(&format!("Author: {author}"));
            self.crew.say(&format!(
                "Reviewers: {} ({risk:?} risk)",
                reviewers.join(", ")
            ));
            let everyone: Vec<String> = std::iter::once(&author)
                .chain(&reviewers)
                .cloned()
                .collect();
            let unfit = everyone
                .into_iter()
                .find_map(|name| self.is_fit(&name).err().map(|why| (name, why)));
            if let Some(unfit) = unfit {
                self.replaced.push(unfit);
                continue;
            }
            self.author = author;
            self.reviewers = reviewers;
            return self.person(&self.author);
        }
    }

    fn choose(&self, wanted: Author, risk: Risk) -> Result<(String, Vec<String>)> {
        let selector = self.selector(risk);
        let suggested = match wanted {
            Author::Suggested(name) if selector.check(name, Role::Code, None).is_ok() => selector
                .reviewers(name)
                .map(|r| (name.to_string(), Some(r))),
            _ => None,
        };
        let (author, reviewers) = match (suggested, wanted) {
            (Some(pick), _) => pick,
            (None, Author::Only(name)) => {
                selector
                    .check(name, Role::Code, None)
                    .map_err(|why| anyhow::anyhow!("{name}: {why}"))?;
                (name.to_string(), selector.reviewers(name))
            }
            (None, _) => {
                let pick = selector
                    .pick(Role::Code, None)
                    .context("no author with enough reviewers is available")?;
                let name = pick.agents.into_iter().next().context("no author")?.name;
                (name, Some(pick.reviewers))
            }
        };
        let reviewers = reviewers
            .with_context(|| format!("not enough reviewers for {risk:?} risk"))?
            .into_iter()
            .map(|c| c.name)
            .collect();
        Ok((author, reviewers))
    }

    fn person(&self, name: &str) -> Result<Person> {
        let agent = self.crew.config.agents.get(name);
        Ok(Person::new(name, agent.context("unknown agent")?))
    }

    fn work(&mut self, case: &mut Case) -> Result<Outcome> {
        let mut feedback = Feedback::None;
        let mut dispute = String::new();
        let mut failures = 0;
        let mut idle = false;
        let mut look_at = Vec::new();
        loop {
            ensure!(self.crew.calls < MAX_CALLS, "too many steps");
            let mut failed = None;
            match case.status().clone() {
                Status::Author => match self.write(case, &feedback)? {
                    Written::Submitted(concerns) => look_at = concerns,
                    Written::Disputed(reason) => dispute = reason,
                    Written::Failed(why) => failed = Some(why),
                    // Some agents say that they are out of credits as if all went well.
                    Written::Nothing if idle => {
                        return Err(Idle.into());
                    }
                    Written::Nothing => {
                        idle = true;
                        failed = Some("nothing was changed".into());
                    }
                },
                Status::Review(waiting) => {
                    let name = waiting.first().context("no reviewer")?;
                    let changes = self.change.as_ref().context("no change")?;
                    let mut review = self.crew.review(name, self.task, &self.workspace, changes);
                    if let Err(e) = &review
                        && !e.is::<Offline>()
                    {
                        self.crew.say(&format!("  unusable review: {e:#}"));
                        review = self.crew.review(name, self.task, &self.workspace, changes);
                    }
                    let review = match review {
                        Ok(review) => review,
                        Err(e) if e.is::<Offline>() => return Err(e),
                        Err(e) => {
                            let name = name.clone();
                            self.replace_reviewer(case, &name, &e)?;
                            continue;
                        }
                    };
                    self.crew.say(&format!("  {name}: {:?}", review.verdict));
                    if review.verdict == Verdict::Reject {
                        let text = format!(
                            "A reviewer rejected it:\n{}",
                            prompts::findings(&review.findings)
                        );
                        self.crew.say(&text);
                        feedback = Feedback::Rejected(text);
                    }
                    case.review(name, &changes.id, review)?;
                }
                Status::Judge => self.settle(case, &dispute)?,
                Status::Stuck(why) => return Ok(Outcome::Stopped(why)),
                Status::Approved => {
                    let Some(why) = self.land()? else {
                        return Ok(Outcome::Approved(look_at));
                    };
                    case.send_back()?;
                    failed = Some(why);
                }
            }
            if let Some(why) = failed {
                let why = text::clean(&why);
                case.not_accepted(&why);
                failures += 1;
                let shown = text::tail(&why, 1000);
                self.crew.say(&format!("  not accepted:\n{shown}"));
                if failures >= MAX_FAILURES {
                    let why = format!("failed the checks {MAX_FAILURES} times");
                    return Ok(Outcome::Stopped(why));
                }
                feedback = Feedback::Failed(why);
            }
        }
    }

    /// The author's turn, followed by the checks that no AI can overrule.
    fn write(&mut self, case: &mut Case, feedback: &Feedback) -> Result<Written> {
        let id = text::secret_id()?;
        let may_dispute = case.may_dispute();
        // After a failed check, the rejection before it still has to be dealt with.
        let mut notes = feedback.text().to_string();
        if !case.findings().is_empty() && !matches!(feedback, Feedback::Rejected(_)) {
            notes += "\nThe reviewer's findings still apply:\n";
            notes += &prompts::findings(case.findings());
        }
        let notes = text::tail(&notes, MAX_NOTES);
        let prompt = prompts::author(self.task, notes, may_dispute, &id);
        let before = self.workspace.changes()?.id;
        let mut drops = 0;
        let said = loop {
            let tree = self.workspace.tree();
            let result = self
                .crew
                .ask(&self.author, "write", &prompt, tree, Access::Writable);
            if result.is_ok() || !self.crew.came_back(&self.author, &mut drops)? {
                break result?;
            }
            // Without the half-done work.
            self.workspace = self.workspace.fork(self.workspace.base(), &before)?;
        };
        let changes = self.workspace.changes()?;
        if changes.list.is_empty() {
            return Ok(Written::Nothing);
        }
        if case.was_rejected(&changes.id) {
            return Ok(match text::find_answer::<Dispute>(&said, &id) {
                Ok(answer) if may_dispute => {
                    let reason = text::clean(&answer.dispute);
                    self.crew
                        .say(&format!("  {} disagrees: {reason}", self.author));
                    case.dispute(&reason)?;
                    Written::Disputed(reason)
                }
                _ => Written::Failed("This exact change was already rejected.".into()),
            });
        }

        let report = inspect::inspect(self.task, &self.team.project, &changes)?;
        if !report.problems.is_empty() {
            let list: Vec<String> = report.problems.into_iter().collect();
            return Ok(Written::Failed(list.join("\n")));
        }
        self.crew.say("  running checks...");
        let failed = self.team.check(&changes.id)?;
        if !failed.is_empty() {
            return Ok(Written::Failed(failed));
        }

        // Kept even if nobody can review it.
        let id = changes.id.clone();
        self.change = Some(changes);
        self.save_change(UNAPPROVED);
        let people = self.pick_reviewers(case, &report)?;
        let mut concerns: Vec<String> = report.concerns.into_iter().collect();
        if report.risk == Risk::High && people.iter().all(|p| p.level != Level::High) {
            concerns.push("high risk, but no reviewer has a high skill level".into());
        }
        case.submit(&id, report.risk, people)?;
        Ok(Written::Submitted(concerns))
    }

    /// Reviewers for what the change turned out to be, all proven to be locked in.
    fn pick_reviewers(&mut self, case: &mut Case, report: &inspect::Report) -> Result<Vec<Person>> {
        'pick: loop {
            let picked = self.selector(report.risk).reviewers(&self.author);
            let picked = picked.with_context(|| {
                let concerns: Vec<String> = report.concerns.iter().cloned().collect();
                let why = if report.risk != Risk::High {
                    "none from another model family".to_string()
                } else if concerns.is_empty() {
                    "risky file or code".to_string()
                } else {
                    concerns.join(", ")
                };
                format!("not enough reviewers for {:?} risk ({why})", report.risk)
            })?;
            let mut people = Vec::new();
            for reviewer in picked {
                if let Err(why) = self.is_fit(&reviewer.name) {
                    case.replaced(&reviewer.name, &why);
                    continue 'pick;
                }
                if !self.reviewers.contains(&reviewer.name) {
                    self.reviewers.push(reviewer.name.clone());
                }
                people.push(self.person(&reviewer.name)?);
            }
            return Ok(people);
        }
    }

    /// Adds the approved change to everyone's work. If they do not fit together, says why.
    fn land(&mut self) -> Result<Option<String>> {
        let team = self.team;
        let mut head = lock(&team.head);
        let change = self.change.as_ref().context("no change")?.id.clone();
        // Nothing was added since the task started, so the checks ran on exactly this.
        if *head == self.workspace.base() {
            team.set_head(&mut head, change.clone())?;
            self.landed = Some((self.workspace.base().to_string(), change));
            return Ok(None);
        }
        let Some(merged) = self.workspace.merge(&head, &change)? else {
            self.change = None;
            self.workspace = team.root.fork(&head, &head)?;
            return Ok(Some(
                "Another task changed the same files first. The folder now holds that task's work \
                 instead of yours. Do your task again on top of it."
                    .into(),
            ));
        };
        self.crew
            .say("  running checks with the other tasks' work...");
        let failed = team.check(&merged)?;
        if failed.is_empty() {
            team.set_head(&mut head, merged.clone())?;
            self.landed = Some((self.workspace.base().to_string(), merged));
            return Ok(None);
        }
        self.change = None;
        self.workspace = team.root.fork(&head, &merged)?;
        Ok(Some(format!(
            "It works alone, but not together with other tasks' work, which is now in the folder \
             too.\n{failed}"
        )))
    }

    /// Asks the best judge the rules allow, and the next one if that fails.
    fn settle(&mut self, case: &mut Case, reason: &str) -> Result<()> {
        let mut failed: Vec<(String, String)> = Vec::new();
        loop {
            let judge = self
                .selector(Risk::Normal)
                .rank(Role::Review, Some(&self.author))
                .into_iter()
                .filter_map(|c| self.person(&c.name).ok())
                .find(|p| case.may_judge(p));
            let Some(judge) = judge else {
                return case.no_judge(&failed);
            };
            if let Err(why) = self.is_fit(&judge.name) {
                failed.push((judge.name, why));
                continue;
            }
            match self.ask_judge(case, &judge, reason) {
                Ok(ruling) => {
                    for (gone, why) in &failed {
                        case.replaced(gone, why);
                    }
                    let side = if ruling.uphold { "reviewer" } else { "author" };
                    self.crew
                        .say(&format!("  {} sides with the {side}", judge.name));
                    return case.judge(&judge, ruling.uphold, &text::clean(&ruling.reason));
                }
                Err(e) if e.is::<Offline>() => return Err(e),
                Err(e) => {
                    let why = text::clean(&format!("{e:#}"));
                    self.crew.say(&format!("  no ruling: {why}"));
                    self.take_out(&judge.name);
                    failed.push((judge.name, why));
                }
            }
        }
    }

    fn ask_judge(&mut self, case: &Case, judge: &Person, reason: &str) -> Result<Ruling> {
        let id = text::secret_id()?;
        let reason = text::tail(reason, 4000);
        let prompt = prompts::judge(self.task, case.findings(), reason, &id);
        let changes = self.change.as_ref().context("no change")?;
        let said = self
            .crew
            .ask_about(&judge.name, "judge", &prompt, &self.workspace, changes)?;
        text::find_answer(&said, &id)
            .with_context(|| format!("{} gave no usable ruling", judge.name))
    }
}

/// What the author is told before writing again.
enum Feedback {
    None,
    Rejected(String),
    Failed(String),
}

impl Feedback {
    fn text(&self) -> &str {
        match self {
            Self::None => "",
            Self::Rejected(text) | Self::Failed(text) => text,
        }
    }
}

enum Written {
    Submitted(Vec<String>),
    Disputed(String),
    Failed(String),
    Nothing,
}

fn new_folder(store: &Store, kind: &str) -> Result<PathBuf> {
    let time = Timestamp::now().strftime("%Y%m%d-%H%M%S%.3f").to_string();
    let folder = store.dir().join(kind).join(time);
    make_folder(&folder)?;
    Ok(folder)
}

/// What agents say may be private.
fn make_folder(folder: &Path) -> Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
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

/// Tests how well an agent reviews.
pub fn examine(
    outside: &dyn Outside,
    config: &Config,
    store: &Store,
    name: &str,
    cases: &[exam::Case],
) -> Result<exam::Marks> {
    let _lock = store.lock()?;
    let mut crew = Crew {
        outside,
        config,
        store,
        turns: &Turns::new(config),
        folder: new_folder(store, "exams")?,
        tools: &[],
        label: String::new(),
        calls: 0,
    };
    crew.lock_test(name)?;
    let mut marks = exam::Marks::default();
    for case in cases {
        let paper = case.paper()?;
        let review = match crew.review(name, &paper.task, &paper.workspace, &paper.changes) {
            Err(e) if e.is::<Offline>() => return Err(e),
            review => review,
        };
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
