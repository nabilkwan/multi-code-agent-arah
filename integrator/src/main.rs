use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use integrator::config::{self, Config};
use integrator::forge::{Forge, Identity, Pull, PullRef, Remote, State};
use integrator::github::GitHub;
use integrator::{git, open, track};

#[derive(Parser)]
#[command(about = "Opens pull requests with work a balancer run approved")]
struct Cli {
    /// The config file; defaults to ~/.config/arah-integrator/config.toml
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open a pull request with a run's approved work
    Open {
        /// The run's folder, which holds run.json
        run: PathBuf,
        /// The project
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// The branch the work should be added to
        #[arg(long, default_value = "main")]
        base: String,
        /// Push and open it; without this, only shows what would happen
        #[arg(long)]
        yes: bool,
    },
    /// Ask GitHub what became of the pull requests that are still open, for `balancer report`
    Sync {
        /// The balancer's runs [default: ~/.local/state/balancer/runs]
        #[arg(long)]
        runs: Option<PathBuf>,
    },
}

/// Shows what would happen without signing in to GitHub.
struct Preview;

impl Forge for Preview {
    fn identity(&self) -> Result<Identity> {
        Ok(Identity {
            name: "integrator preview".into(),
            email: "preview@localhost".into(),
        })
    }

    fn remote(&self) -> Result<Remote> {
        anyhow::bail!("a preview pushes nothing")
    }

    fn open_pull(&self, _: &Pull) -> Result<PullRef> {
        anyhow::bail!("a preview opens nothing")
    }

    fn state(&self, _: u64, _: &str) -> Result<State> {
        anyhow::bail!("a preview asks nothing")
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let path = match cli.config {
        Some(path) => path,
        None => config::default_path()?,
    };
    match cli.command {
        Cmd::Open {
            run,
            repo,
            base,
            yes,
        } => open(&path, &run, &repo, &base, yes),
        Cmd::Sync { runs } => sync(&path, runs),
    }
}

fn sync(path: &std::path::Path, runs: Option<PathBuf>) -> Result<()> {
    let runs = match runs {
        Some(runs) => runs,
        None => config::balancer_runs()?,
    };
    let config = Config::load(path)?;
    let ask = |tracked: &track::Tracked| {
        let (owner, name) = tracked
            .repo
            .split_once('/')
            .context("pull.json names no repo")?;
        let github = GitHub::new(config.clone(), owner.into(), name.into());
        github.state(tracked.number, &tracked.commit)
    };
    for (run, tracked) in track::sync(&runs, &ask)? {
        println!(
            "{run}  #{} {:?}  {}",
            tracked.number, tracked.state, tracked.url
        );
    }
    Ok(())
}

fn open(
    path: &std::path::Path,
    run: &std::path::Path,
    repo: &std::path::Path,
    base: &str,
    yes: bool,
) -> Result<()> {
    let opened = if yes {
        let (owner, name) = git::github_repo(repo)?;
        let github = GitHub::new(Config::load(path)?, owner, name);
        open::open(&github, repo, run, base, true)?
    } else {
        open::open(&Preview, repo, run, base, false)?
    };
    println!(
        "Branch: {}\nCommit: {}\nTitle: {}\n",
        opened.branch, opened.commit, opened.pull.title
    );
    println!("{}", opened.pull.body);
    match opened.url {
        Some(url) => println!("Opened: {url}"),
        None => println!("Nothing was pushed. Add --yes to push and open the pull request."),
    }
    Ok(())
}
