use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use balancer::config::{self, Config, Role};
use balancer::score::{self, Candidate, Selector};
use balancer::store::{Snapshot, Store};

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
        /// Read usage again instead of using recent readings
        #[arg(long)]
        refresh: bool,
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
            refresh,
        } => pick(&Config::load(&path)?, role, author.as_deref(), refresh),
    }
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

fn warn(snapshot: &Snapshot) {
    for warning in &snapshot.warnings {
        eprintln!("warning: {warning}");
    }
}

fn status(config: &Config, refresh: bool) -> Result<()> {
    let snapshot = Store::open(config::state_dir()?)?.snapshot(config, refresh)?;
    warn(&snapshot);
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

fn pick(config: &Config, role: Role, author: Option<&str>, refresh: bool) -> Result<()> {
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
    warn(&snapshot);
    let last_picked = store.last_picked();
    let selector = Selector {
        config,
        readings: &snapshot.readings,
        last_picked: &last_picked,
        now: Timestamp::now(),
    };

    let picked = selector.pick(role, author);
    if let Some(pick) = &picked {
        println!("Pick: {}", describe(config, &pick.agent));
        if role == Role::Review {
            check_family(&pick.agent);
        }
        if let Some(reviewer) = &pick.reviewer {
            println!("Reviewer: {}", describe(config, reviewer));
            check_family(reviewer);
        }
    }
    println!("\nOthers:");
    for name in config.agents.keys() {
        if picked.as_ref().is_some_and(|p| p.agent.name == *name) {
            continue;
        }
        match selector.check(name, role, author) {
            Ok(c) => println!("  {}", describe(config, &c)),
            Err(why) => println!("  {name}: {why}"),
        }
    }
    let Some(pick) = picked else {
        if role == Role::Code && !selector.rank(role, author).is_empty() {
            bail!("no other agent is available to review the code");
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
    let names: Vec<&str> = [Some(&pick.agent), pick.reviewer.as_ref()]
        .into_iter()
        .flatten()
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
