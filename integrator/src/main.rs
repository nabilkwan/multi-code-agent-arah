use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use integrator::config::{self, Config};
use integrator::forge::{Forge, Identity, Pull, Remote};
use integrator::github::GitHub;
use integrator::{git, open};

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

    fn open_pull(&self, _: &Pull) -> Result<String> {
        anyhow::bail!("a preview opens nothing")
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let Cmd::Open {
        run,
        repo,
        base,
        yes,
    } = cli.command;
    let opened = if yes {
        let path = match cli.config {
            Some(path) => path,
            None => config::default_path()?,
        };
        let (owner, name) = git::github_repo(&repo)?;
        let github = GitHub::new(Config::load(&path)?, owner, name);
        open::open(&github, &repo, &run, &base, true)?
    } else {
        open::open(&Preview, &repo, &run, &base, false)?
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
