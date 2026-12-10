use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

use crate::forge::{Identity, Remote};

fn git(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(repo).env("GIT_TERMINAL_PROMPT", "0");
    command
}

fn output(mut command: Command) -> Result<String> {
    let done = command.output().context("cannot start git")?;
    if !done.status.success() {
        bail!(
            "git failed: {}",
            String::from_utf8_lossy(&done.stderr).trim()
        );
    }
    Ok(String::from_utf8(done.stdout)?.trim().to_string())
}

/// Fails unless the object exists and has the given kind.
pub fn ensure_object(repo: &Path, id: &str, kind: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "{id:?} is not a git id"
    );
    let mut command = git(repo);
    command.args(["cat-file", "-t", id]);
    let found = output(command).with_context(|| format!("{id} is not in {}", repo.display()))?;
    ensure!(found == kind, "{id} is a {found}, not a {kind}");
    Ok(())
}

/// Makes a commit with exactly the given files on top of the parent. Touches no branch and no
/// working folder.
pub fn commit(
    repo: &Path,
    tree: &str,
    parent: &str,
    message: &str,
    by: &Identity,
) -> Result<String> {
    let mut command = git(repo);
    command
        .args(["commit-tree", tree, "-p", parent, "-m", message])
        .env("GIT_AUTHOR_NAME", &by.name)
        .env("GIT_AUTHOR_EMAIL", &by.email)
        .env("GIT_COMMITTER_NAME", &by.name)
        .env("GIT_COMMITTER_EMAIL", &by.email);
    output(command)
}

fn with_remote(repo: &Path, remote: &Remote) -> Command {
    let mut command = git(repo);
    command.env("GIT_CONFIG_COUNT", remote.settings.len().to_string());
    for (i, (key, value)) in remote.settings.iter().enumerate() {
        command.env(format!("GIT_CONFIG_KEY_{i}"), key);
        command.env(format!("GIT_CONFIG_VALUE_{i}"), value);
    }
    command
}

/// Pushes the commit to a new branch. Never replaces a branch that exists.
pub fn push_new(repo: &Path, remote: &Remote, commit: &str, branch: &str) -> Result<()> {
    let target = format!("refs/heads/{branch}");
    let mut command = with_remote(repo, remote);
    command.args(["ls-remote", &remote.url, &target]);
    ensure!(
        output(command)?.is_empty(),
        "the branch {branch} already exists"
    );
    let mut command = with_remote(repo, remote);
    command.args([
        "push",
        "--quiet",
        &remote.url,
        &format!("{commit}:{target}"),
    ]);
    output(command).map(drop)
}

/// The GitHub owner and name of the repo's origin.
pub fn github_repo(repo: &Path) -> Result<(String, String)> {
    let mut command = git(repo);
    command.args(["remote", "get-url", "origin"]);
    parse_github(&output(command)?)
}

fn parse_github(url: &str) -> Result<(String, String)> {
    let path = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|p| url.strip_prefix(p))
    .with_context(|| format!("origin is not on GitHub: {url}"))?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/').context("origin has no owner")?;
    ensure!(!name.contains('/'), "origin is not a GitHub repo: {url}");
    Ok((owner.to_string(), name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_github_repo() {
        let repo = |url| parse_github(url).ok();
        let it = Some(("me".to_string(), "pilot".to_string()));
        assert_eq!(repo("https://github.com/me/pilot.git"), it);
        assert_eq!(repo("https://github.com/me/pilot"), it);
        assert_eq!(repo("git@github.com:me/pilot.git"), it);
        assert_eq!(repo("ssh://git@github.com/me/pilot.git"), it);
        for url in [
            "https://gitlab.com/me/pilot.git",
            "https://github.com/me",
            "https://github.com/me/a/b",
        ] {
            assert_eq!(repo(url), None, "{url}");
        }
    }
}
