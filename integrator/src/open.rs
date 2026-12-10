use std::path::Path;

use anyhow::{Context, Result};

use crate::forge::{Forge, Pull};
use crate::record::RunRecord;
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
/// request with it. Never reads or changes the project's working folder.
pub fn open(forge: &dyn Forge, repo: &Path, run: &Path, base: &str, push: bool) -> Result<Opened> {
    let file = run.join("run.json");
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("cannot read {}", file.display()))?;
    let record = RunRecord::parse(&text)?;
    let content = record.approved_content()?;
    git::ensure_object(repo, &record.base, "commit")?;
    git::ensure_object(repo, content, "tree")?;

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
        git::push_new(repo, &forge.remote()?, &opened.commit, &opened.branch)?;
        opened.url = Some(forge.open_pull(&opened.pull)?);
    }
    Ok(opened)
}
