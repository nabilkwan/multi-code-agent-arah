use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::forge::{Forge, Pull, State};
use crate::record::RunRecord;
use crate::track::{self, Tracked};
use crate::{git, pull};

/// What `open` did or would do.
#[derive(Debug)]
pub struct Opened {
    pub branch: String,
    pub commit: String,
    pub pull: Pull,
    /// The pull request's address, once it is open.
    pub url: Option<String>,
}

/// Makes a commit with exactly the files the run approved and, if `push` is set, opens a pull
/// request with it. Reads `run.json` and `change.patch` from the run folder. Never reads or
/// changes the project's working folder.
pub fn open(forge: &dyn Forge, repo: &Path, run: &Path, base: &str, push: bool) -> Result<Opened> {
    let file = run.join("run.json");
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("cannot read {}", file.display()))?;
    let record = RunRecord::parse(&text)?;
    let content = record.approved_content()?;
    if let Some(tracked) = track::load(run)? {
        bail!(
            "a pull request for this run already exists: {}",
            tracked.url
        );
    }
    git::ensure_object(repo, &record.base, "commit")?;
    // The approved tree lived in the balancer's own store, so it is rebuilt from the patch.
    git::rebuild(repo, &record.base, &run.join("change.patch"), content)?;

    let id = run
        .file_name()
        .and_then(|n| n.to_str())
        .context("the run folder has no name")?;
    let branch = format!("arah/{id}");
    let by = forge.identity()?;
    let message = pull::commit_message(&record, id);
    let commit = git::commit(repo, content, &record.base, &message, &by)?;
    let pull = Pull {
        title: pull::title(&record),
        body: pull::body(&record, id),
        head: branch.clone(),
        base: base.to_string(),
    };
    let mut opened = Opened {
        branch,
        commit,
        pull,
        url: None,
    };
    if push {
        let remote = forge.remote()?;
        // A push whose pull request failed to open is picked up again, if it holds this run's work.
        match git::remote_head(repo, &remote, &opened.branch)? {
            Some(pushed) if git::holds(repo, &remote, &pushed, content, &record.base)? => {
                opened.commit = pushed;
            }
            Some(_) => bail!(
                "the branch {} already exists with other work",
                opened.branch
            ),
            None => git::push_new(repo, &remote, &opened.commit, &opened.branch)?,
        }
        let pull = forge.open_pull(&opened.pull)?;
        let tracked = Tracked {
            repo: pull.repo,
            number: pull.number,
            url: pull.url.clone(),
            commit: opened.commit.clone(),
            state: State::Open,
        };
        opened.url = Some(pull.url);
        // The pull request is open either way; only the report would miss it.
        if let Err(e) = track::save(run, &tracked) {
            eprintln!("warning: {e:#}");
        }
    }
    Ok(opened)
}
