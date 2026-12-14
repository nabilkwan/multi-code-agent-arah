use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use balancer::config::{self, Config, Risk, Role};
use balancer::outside::Real;
use balancer::plan::Plan;
use balancer::score::{self, Candidate, Selector};
use balancer::store::Store;
use balancer::task::{PROJECT_FILE, Project, Task};
use balancer::workspace::Workspace;
use balancer::{checks, doctor, exam, inspect, parallel, report, run};

/// Picks the coding agent with the most credits to spare.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Config file [default: ~/.config/balancer/config.toml]
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create the config file
    Init,
    /// Show remaining credits, reset times and scores
    Status {
        /// Read usage again instead of using recent readings
        #[arg(long)]
        refresh: bool,
    },
    /// Recommend an agent for a role
    Pick {
        #[arg(long)]
        role: Role,
        /// Who wrote the code; required for a review
        #[arg(long)]
        author: Option<String>,
        /// How much harm a mistake could do
        #[arg(long, value_enum, default_value_t)]
        risk: Risk,
        /// Read usage again instead of using recent readings
        #[arg(long)]
        refresh: bool,
    },
    /// Check a project's uncommitted changes against a task
    Check {
        task: PathBuf,
        /// The project
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Have agents do a task: one writes, others review
    Run {
        task: PathBuf,
        /// The project
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Who should write the code, instead of the balancer's pick
        #[arg(long)]
        author: Option<String>,
    },
    /// Have several agents do a plan's tasks at the same time
    Parallel {
        plan: PathBuf,
        /// The project
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// How many tasks to work on at once
        #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=4))]
        authors: u8,
    },
    /// Test how well agents review code (uses credits)
    Exam {
        /// Only this agent
        #[arg(long)]
        agent: Option<String>,
        /// Only the first few cases
        #[arg(long)]
        cases: Option<usize>,
        /// Start; without this, only shows what would run
        #[arg(long)]
        yes: bool,
    },
    /// Test that each agent is locked in its sandbox (uses no credits)
    Doctor,
    /// Add up how authors and reviewers did and what the work cost (uses no credits)
    Report {
        /// Only runs that started this many days ago or later, such as 14d
        #[arg(long)]
        since: Option<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let path = match cli.config {
        Some(path) => path,
        None => config::config_dir()?.join("config.toml"),
    };
    match cli.command {
        Cmd::Init => init(&path),
        Cmd::Status { refresh } => status(&Config::load(&path)?, refresh),
        Cmd::Pick {
            role,
            author,
            risk,
            refresh,
        } => pick(
            &Config::load(&path)?,
            role,
            author.as_deref(),
            risk,
            refresh,
        ),
        Cmd::Check { task, repo } => check(&task, &repo),
        Cmd::Run { task, repo, author } => {
            let config = Config::load(&path)?;
            let store = Store::open(config::state_dir()?)?;
            run::run(
                &Real,
                &config,
                &store,
                &load_task(&task)?,
                &repo,
                author.as_deref(),
            )
        }
        Cmd::Parallel {
            plan,
            repo,
            authors,
        } => {
            let config = Config::load(&path)?;
            let store = Store::open(config::state_dir()?)?;
            let plan = Plan::parse(&read_file(&plan)?).context("invalid plan")?;
            parallel::run(&Real, &config, &store, &plan, &repo, authors.into())
        }
        Cmd::Exam { agent, cases, yes } => {
            hold_exam(&Config::load(&path)?, agent.as_deref(), cases, yes)
        }
        Cmd::Doctor => examine(&Config::load(&path)?),
        Cmd::Report { since } => {
            let config = Config::load(&path)?;
            let since = since.as_deref().map(report::since).transpose()?;
            let runs = report::load(&config::state_dir()?.join("runs"))?;
            let reserve = config.reserve_percent / 100.0;
            print!("{}", report::Report::new(&runs, since, reserve));
            Ok(())
        }
    }
}

fn read_file(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
}

fn load_task(path: &Path) -> Result<Task> {
    Task::parse(&read_file(path)?).context("invalid task")
}

fn hold_exam(config: &Config, only: Option<&str>, count: Option<usize>, yes: bool) -> Result<()> {
    let mut cases = exam::cases()?;
    let all = cases.len();
    cases.truncate(count.unwrap_or(all));
    ensure!(!cases.is_empty(), "no cases to run");
    let names: Vec<&String> = config
        .agents
        .iter()
        .filter(|(name, a)| a.enabled && only.is_none_or(|o| o == *name))
        .map(|(name, _)| name)
        .collect();
    ensure!(!names.is_empty(), "no such agent");
    println!(
        "{} agents x {} cases = {} prompts",
        names.len(),
        cases.len(),
        names.len() * cases.len()
    );
    if !yes {
        println!("This uses credits. Add --yes to start.");
        return Ok(());
    }
    let store = Store::open(config::state_dir()?)?;
    let before = store.snapshot(config, true)?;
    before.warn();
    let mut failed = false;
    for name in names {
        println!("{name}");
        match run::examine(&Real, config, &store, name, &cases) {
            Ok(marks) => {
                println!(
                    "{name}: caught {} of {} bugs, wrongly rejected {} of {} correct changes",
                    marks.caught, marks.bugs, marks.wrongly_rejected, marks.correct
                );
                if marks.unanswered > 0 {
                    println!("{name}: {} cases without a usable review", marks.unanswered);
                }
                if cases.len() == all {
                    println!(
                        "{name}: set level = \"{}\" in the config",
                        format!("{:?}", marks.level()).to_lowercase()
                    );
                }
            }
            Err(e) => {
                failed = true;
                println!("{name}: {e:#}");
            }
        }
    }
    let after = store.snapshot(config, true)?.remaining();
    for (name, left) in before.remaining() {
        if let Some(now) = after.get(&name) {
            println!(
                "Credits left, {name}: {:.1}% -> {:.1}%",
                left * 100.0,
                now * 100.0
            );
        }
    }
    ensure!(!failed, "an exam could not be held");
    Ok(())
}

fn check(task: &Path, repo: &Path) -> Result<()> {
    let task = load_task(task)?;
    let workspace = Workspace::of_checkout(repo)?;
    let project = Project::parse(&workspace.base_file(PROJECT_FILE)?)
        .with_context(|| format!("invalid {PROJECT_FILE}"))?;
    let changes = workspace.changes()?;
    let report = inspect::inspect(&task, &project, &changes)?;
    println!("Task: {}", task.title);
    println!("Risk: {:?}", report.risk);
    for concern in &report.concerns {
        println!("CHECK  {concern}");
    }
    for problem in &report.problems {
        println!("FAIL   {problem}");
    }
    ensure!(
        report.problems.is_empty(),
        "the change breaks the task's rules"
    );
    let mut failed = false;
    for outcome in checks::run(&project, &workspace, &changes.id)? {
        println!(
            "{}   {}",
            if outcome.passed { "PASS" } else { "FAIL" },
            outcome.name
        );
        if !outcome.passed {
            failed = true;
            println!("{}", outcome.output);
        }
    }
    ensure!(!failed, "a check failed");
    Ok(())
}

fn examine(config: &Config) -> Result<()> {
    // Also renews sign-ins, which agents cannot do inside the sandbox.
    Store::open(config::state_dir()?)?
        .snapshot(config, true)?
        .warn();
    let mut failed = false;
    for (name, agent) in config.agents.iter().filter(|(_, a)| a.enabled) {
        match doctor::examine(name, agent) {
            Ok(problems) if problems.is_empty() => println!("PASS   {name}"),
            Ok(problems) => {
                failed = true;
                for problem in problems {
                    println!("FAIL   {name}: {problem}");
                }
            }
            Err(e) => {
                failed = true;
                println!("FAIL   {name}: {e:#}");
            }
        }
    }
    ensure!(!failed, "the sandbox is not safe to use");
    Ok(())
}

fn init(path: &PathBuf) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::File::create_new(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    file.write_all(config::EXAMPLE.as_bytes())?;
    let store = Store::open(config::state_dir()?)?;
    println!("Created {}", path.display());
    println!("\nFor Kiro, open this empty folder once and accept its trust prompt:");
    println!("  cd {} && kiro-cli chat", store.workspace().display());
    Ok(())
}

fn status(config: &Config, refresh: bool) -> Result<()> {
    let snapshot = Store::open(config::state_dir()?)?.snapshot(config, refresh)?;
    snapshot.warn();
    let now = Timestamp::now();
    println!(
        "{:<13} {:<22} {:>6}  {:<13} {:>5}  {:>5}",
        "AGENT", "LIMIT", "LEFT", "RESETS", "PACE", "SCORE"
    );
    for (name, agent) in &config.agents {
        let Some(reading) = snapshot.readings.get(name) else {
            let why = if agent.enabled {
                "usage unknown"
            } else {
                "off"
            };
            println!("{name:<13} {why}");
            continue;
        };
        for (i, limit) in reading.limits.iter().enumerate() {
            let total = match i {
                0 => format!("{:.2}", score::score(reading, agent.weight, now)),
                _ => String::new(),
            };
            let resets = limit.resets_at.to_zoned(TimeZone::system());
            println!(
                "{:<13} {:<22} {:>5.0}%  {:<13} {:>5.2}  {total:>5}",
                if i == 0 { name } else { "" },
                limit.name,
                limit.remaining * 100.0,
                resets.strftime("%d %b %H:%M"),
                score::pace(limit, now),
            );
        }
    }
    Ok(())
}

fn pick(
    config: &Config,
    role: Role,
    author: Option<&str>,
    risk: Risk,
    refresh: bool,
) -> Result<()> {
    if let Some(author) = author {
        ensure!(
            config.agents.contains_key(author),
            "unknown author {author:?}"
        );
    } else if role == Role::Review {
        bail!("--author is required for a review");
    }
    let store = Store::open(config::state_dir()?)?;
    let snapshot = store.snapshot(config, refresh)?;
    snapshot.warn();
    let last_picked = store.last_picked();
    let selector = Selector {
        config,
        readings: &snapshot.readings,
        last_picked: &last_picked,
        now: Timestamp::now(),
        risk,
    };

    let picked = selector.pick(role, author);
    if let Some(pick) = &picked {
        for agent in &pick.agents {
            println!("Pick: {}", describe(config, agent));
            if role == Role::Review {
                check_family(agent);
            }
        }
        for reviewer in &pick.reviewers {
            println!("Reviewer: {}", describe(config, reviewer));
            check_family(reviewer);
        }
    }
    println!("\nOthers:");
    for name in config.agents.keys() {
        if picked
            .as_ref()
            .is_some_and(|p| p.agents.iter().any(|a| a.name == *name))
        {
            continue;
        }
        match selector.check(name, role, author) {
            Ok(c) => println!("  {}", describe(config, &c)),
            Err(why) => println!("  {name}: {why}"),
        }
    }
    let Some(pick) = picked else {
        if matches!(role, Role::Code | Role::Review) && !selector.rank(role, author).is_empty() {
            match risk {
                Risk::High => bail!(
                    "high risk needs two reviewers, and a high skill level in one of them or the author"
                ),
                _ => bail!("no agent from another model family is available to review the code"),
            }
        }
        let reset = snapshot
            .readings
            .values()
            .flat_map(|r| &r.limits)
            .map(|l| l.resets_at)
            .min();
        match reset {
            Some(at) => bail!(
                "no agent can take this; the next reset is {}",
                at.to_zoned(TimeZone::system()).strftime("%d %b %H:%M")
            ),
            None => bail!("no agent can take this"),
        }
    };
    let names: Vec<&str> = pick
        .agents
        .iter()
        .chain(&pick.reviewers)
        .map(|c| c.name.as_str())
        .collect();
    store.record_picks(&names)
}

fn describe(config: &Config, candidate: &Candidate) -> String {
    let model = config
        .agents
        .get(&candidate.name)
        .and_then(|agent| agent.model.as_ref())
        .map_or(String::new(), |m| format!(" ({m})"));
    format!(
        "{}{model}: score {:.2}, {:.0}% left",
        candidate.name,
        candidate.score,
        candidate.remaining * 100.0
    )
}

fn check_family(reviewer: &Candidate) {
    if !reviewer.independent {
        eprintln!(
            "warning: {} may use the same model family as the author",
            reviewer.name
        );
    }
}
