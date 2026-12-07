use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::exec;
use crate::temp::TempDir;

const TIMEOUT: Duration = Duration::from_secs(120);

/// A project's files and, kept apart from them, a private copy of its git data. An agent only ever
/// sees the files, so it cannot plant git settings or hooks that would run outside the sandbox.
pub struct Workspace {
    temp: TempDir,
    tree: PathBuf,
    /// The tree is the user's own checkout instead of a copy.
    own_checkout: bool,
    base: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
    /// Git's file mode after the change.
    pub mode: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Changed,
    Deleted,
}

#[derive(Debug)]
pub struct Changes {
    /// Identifies the exact content, so any later edit gives a different id.
    pub id: String,
    pub list: Vec<Change>,
    pub patch: String,
}

impl Workspace {
    /// Copies a repository's last commit into a new folder for an agent.
    pub fn copy(repo: &Path) -> Result<Self> {
        let mut workspace = Self::new(repo)?;
        workspace.tree = workspace.temp.path().join("tree");
        workspace.export(&workspace.base, &workspace.tree)?;
        Ok(workspace)
    }

    /// Looks at the uncommitted changes in the user's own checkout.
    pub fn of_checkout(repo: &Path) -> Result<Self> {
        let mut workspace = Self::new(repo)?;
        workspace.own_checkout = true;
        Ok(workspace)
    }

    fn new(repo: &Path) -> Result<Self> {
        let top = run(git()
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "--show-toplevel"]))
        .with_context(|| format!("{} is not a git repository", repo.display()))?;
        let top = PathBuf::from(top.trim_end_matches('\n'));
        let base = run(git()
            .arg("-C")
            .arg(&top)
            .args(["rev-parse", "HEAD^{commit}"]))
        .context("the repository has no commits")?;
        let base = base.trim().to_string();
        let temp = TempDir::new()?;
        let copy = temp.path().join("git");
        run(git()
            .args(["init", "-q", "--bare", "--template="])
            .arg(&copy))?;
        run(git()
            .arg("-C")
            .arg(&copy)
            .args(["fetch", "-q", "--no-tags", "--depth=1"])
            .arg(format!("file://{}", top.display()))
            .arg("HEAD"))?;
        let workspace = Self {
            temp,
            tree: top,
            own_checkout: false,
            base,
        };
        workspace.git(&["cat-file", "-e", &workspace.base])?;
        Ok(workspace)
    }

    /// The commit the work starts from.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The change as a patch, byte for byte.
    pub fn patch(&self, changes: &Changes) -> Result<Vec<u8>> {
        run_bytes(self.command().args([
            "diff",
            "--binary",
            "--full-index",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            &self.base,
            &changes.id,
            "--",
        ]))
    }

    pub fn tree(&self) -> &Path {
        &self.tree
    }

    /// A file as it was in the starting commit.
    pub fn base_file(&self, path: &str) -> Result<String> {
        self.git(&["show", &format!("{}:{path}", self.base)])
            .with_context(|| format!("the last commit has no {path}"))
    }

    pub fn changes(&self) -> Result<Changes> {
        self.refuse_git_folders(&self.tree, self.own_checkout)?;
        self.git(&["read-tree", &self.base])?;
        self.git(&["add", "-A", "--", "."])?;
        let id = self.git(&["write-tree"])?.trim().to_string();
        let diff = [
            "diff",
            "--cached",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
        ];
        let with = |extra: &[&str]| self.git(&[&diff[..], extra, &[&self.base, "--"]].concat());
        Ok(Changes {
            list: parse_raw(&with(&["--raw", "-z", "--abbrev=40"])?)?,
            patch: with(&["--binary", "--no-color"])?,
            id,
        })
    }

    /// Writes exactly the files of a change (or commit) into a new folder.
    pub fn export(&self, id: &str, to: &Path) -> Result<()> {
        std::fs::create_dir(to)?;
        let index = self.temp.path().join("export-index");
        let _ = std::fs::remove_file(&index);
        let step = |args: &[&str]| {
            run(git()
                .env("GIT_DIR", self.temp.path().join("git"))
                .env("GIT_WORK_TREE", to)
                .env("GIT_INDEX_FILE", &index)
                .current_dir(to)
                .args(args))
        };
        step(&["read-tree", id])?;
        step(&["checkout-index", "-a"])?;
        Ok(())
    }

    /// Lines in each changed file, to check that findings point at real places.
    pub fn line_counts(&self, changes: &Changes) -> Result<BTreeMap<String, usize>> {
        changes
            .list
            .iter()
            .map(|change| {
                let lines = match change.kind {
                    ChangeKind::Deleted => 1,
                    _ => {
                        let file = format!("{}:{}", changes.id, change.path);
                        let size = run_bytes(self.command().args(["cat-file", "blob", &file]))?;
                        String::from_utf8_lossy(&size).lines().count().max(1)
                    }
                };
                Ok((change.path.clone(), lines))
            })
            .collect()
    }

    fn command(&self) -> Command {
        let mut command = git();
        command
            .env("GIT_DIR", self.temp.path().join("git"))
            .env("GIT_WORK_TREE", &self.tree)
            .env("GIT_INDEX_FILE", self.temp.path().join("index"));
        if self.tree.is_dir() {
            command.current_dir(&self.tree);
        }
        command
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        // Files may be in any encoding; only their structure matters here.
        Ok(String::from_utf8_lossy(&run_bytes(self.command().args(args))?).into_owned())
    }

    fn refuse_git_folders(&self, dir: &Path, skip: bool) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let is_git = entry.file_name().eq_ignore_ascii_case(".git");
            if is_git && skip {
                continue;
            }
            if is_git {
                bail!(
                    "git data inside the project is not allowed: {}",
                    entry.path().display()
                );
            }
            // Does not follow links.
            if entry.file_type()?.is_dir() {
                self.refuse_git_folders(&entry.path(), false)?;
            }
        }
        Ok(())
    }
}

/// Makes a repository of a folder's files.
pub fn commit_all(dir: &Path) -> Result<()> {
    run(git().args(["init", "-q", "--template="]).arg(dir))?;
    run(git().arg("-C").arg(dir).args(["add", "-A"]))?;
    run(git()
        .args([
            "-c",
            "user.name=balancer",
            "-c",
            "user.email=balancer@localhost",
        ])
        .arg("-C")
        .arg(dir)
        .args(["commit", "-qm", "start"]))?;
    Ok(())
}

/// Git without the user's or the project's settings, so nothing they name can run.
fn git() -> Command {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "core.excludesFile=/dev/null"])
        .args(["-c", "core.attributesFile=/dev/null"])
        .args(["-c", "core.quotePath=false"])
        .args(["-c", "core.bare=false"]);
    command
}

fn run_bytes(command: &mut Command) -> Result<Vec<u8>> {
    let owned = std::mem::replace(command, Command::new("git"));
    let output = exec::output(owned, TIMEOUT)?;
    ensure!(!output.truncated, "git printed too much");
    ensure!(output.success, "git failed");
    Ok(output.stdout)
}

fn run(command: &mut Command) -> Result<String> {
    Ok(String::from_utf8(run_bytes(command)?)?)
}

/// Reads `:100644 100644 <old> <new> M\0path\0` entries.
fn parse_raw(text: &str) -> Result<Vec<Change>> {
    let mut fields = text.split('\0').filter(|f| !f.is_empty());
    let mut list = Vec::new();
    while let Some(info) = fields.next() {
        let path = fields.next().context("unexpected git output")?;
        let parts: Vec<&str> = info.split(' ').collect();
        let [_, mode, _, _, status] = parts[..] else {
            bail!("unexpected git output");
        };
        let kind = match status {
            "A" => ChangeKind::Added,
            "D" => ChangeKind::Deleted,
            "M" | "T" => ChangeKind::Changed,
            _ => bail!("unexpected git status {status:?}"),
        };
        list.push(Change {
            path: path.to_string(),
            kind,
            mode: mode.to_string(),
        });
    }
    Ok(list)
}
