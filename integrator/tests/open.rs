//! Opens pull requests on a made-up GitHub: a bare repo in a temporary folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use anyhow::Result;
use integrator::forge::{Forge, Identity, Pull, Remote};
use integrator::open::{Opened, open};
use integrator::temp::TempDir;
use serde_json::{Value, json};

struct Fake {
    remote: PathBuf,
    opened: Mutex<Vec<Pull>>,
}

impl Forge for Fake {
    fn identity(&self) -> Result<Identity> {
        Ok(Identity {
            name: "pilot[bot]".into(),
            email: "1+pilot[bot]@users.noreply.github.com".into(),
        })
    }

    fn remote(&self) -> Result<Remote> {
        Ok(Remote {
            url: format!("file://{}", self.remote.display()),
            settings: vec![("http.extraHeader".into(), "Authorization: secret".into())],
        })
    }

    fn open_pull(&self, pull: &Pull) -> Result<String> {
        let mut opened = self.opened.lock().unwrap();
        opened.push(pull.clone());
        Ok(format!("https://github.example/pull/{}", opened.len()))
    }
}

struct World {
    temp: TempDir,
    fake: Fake,
    base: String,
    /// The approved files: the greeting changed.
    approved: String,
    record: Value,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let done = Command::new("git")
        .args(["-c", "user.name=u", "-c", "user.email=u@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
    String::from_utf8(done.stdout).unwrap().trim().to_string()
}

fn ann() -> Value {
    json!({"name": "ann", "family": "anthropic", "model": null, "level": "high"})
}

fn rob() -> Value {
    json!({"name": "rob", "family": "amazon", "model": null, "level": "medium"})
}

impl World {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("src/a.txt"), "hello\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "start"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        fs::write(repo.join("src/a.txt"), "hello world\n").unwrap();
        git(&repo, &["add", "-A"]);
        let approved = git(&repo, &["write-tree"]);
        git(&repo, &["reset", "-q", "--hard"]);

        let remote = temp.path().join("remote.git");
        git(temp.path(), &["init", "-q", "--bare", "remote.git"]);
        git(
            &repo,
            &["push", "-q", &remote.display().to_string(), "main"],
        );

        let record = json!({
            "version": 1,
            "started": "2026-12-10T01:00:00Z",
            "ended": "2026-12-10T01:05:00Z",
            "project": repo,
            "base": base,
            "content": approved,
            "applied": true,
            "tasks": [
                {
                    "id": "greet", "title": "Greet the world", "author": ann(),
                    "approval": {
                        "change": approved, "risk": "normal", "approved_by": [rob()],
                        "overruled": [], "base": approved, "content": approved,
                        "concerns": []
                    },
                    "stopped": null,
                    "history": [
                        {"event": "submitted", "change": "x", "risk": "normal", "reviewers": ["rob"]},
                        {"event": "rejected", "by": "rob", "findings": []},
                        {"event": "submitted", "change": approved, "risk": "normal", "reviewers": ["rob"]},
                        {"event": "approved", "by": "rob", "findings": []}
                    ]
                },
                {
                    "id": "bye", "title": "Say bye", "author": null, "approval": null,
                    "stopped": "needs greet | which @someone broke\n`now`", "history": []
                }
            ]
        });
        Self {
            fake: Fake {
                remote,
                opened: Mutex::default(),
            },
            temp,
            base,
            approved,
            record,
        }
    }

    fn repo(&self) -> PathBuf {
        self.temp.path().join("repo")
    }

    fn open(&self, push: bool) -> Result<Opened> {
        let run = self.temp.path().join("runs/20261210-010000.000");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join("run.json"), self.record.to_string()).unwrap();
        open(&self.fake, &self.repo(), &run, "main", push)
    }

    fn remote_branches(&self) -> String {
        git(&self.fake.remote, &["branch", "--list"])
    }

    fn refused(&self, why: &str) {
        let error = format!("{:#}", self.open(true).unwrap_err());
        assert!(error.contains(why), "{error}");
        assert_eq!(self.remote_branches(), "main");
        assert!(self.fake.opened.lock().unwrap().is_empty());
    }
}

#[test]
fn a_preview_pushes_and_opens_nothing() {
    let world = World::new();
    let opened = world.open(false).unwrap();
    assert!(opened.url.is_none());
    assert_eq!(opened.branch, "arah/20261210-010000.000");
    assert_eq!(world.remote_branches(), "main");
    assert!(world.fake.opened.lock().unwrap().is_empty());
}

#[test]
fn the_pull_request_holds_exactly_the_approved_files() {
    let world = World::new();
    // Neither the user's later commits nor their unfinished work may come along.
    fs::write(world.repo().join("later.txt"), "later\n").unwrap();
    git(&world.repo(), &["add", "-A"]);
    git(&world.repo(), &["commit", "-qm", "later"]);
    let later = git(&world.repo(), &["rev-parse", "HEAD"]);
    fs::write(world.repo().join("src/a.txt"), "my edit\n").unwrap();
    fs::write(world.repo().join("mine.txt"), "mine\n").unwrap();
    let opened = world.open(true).unwrap();
    assert_eq!(opened.url.as_deref(), Some("https://github.example/pull/1"));

    let remote = &world.fake.remote;
    let head = git(remote, &["rev-parse", "arah/20261210-010000.000"]);
    assert_eq!(head, opened.commit);
    assert_eq!(git(remote, &["rev-parse", "main"]), world.base);
    assert_eq!(
        git(remote, &["rev-parse", &format!("{head}^{{tree}}")]),
        world.approved
    );
    assert_eq!(git(remote, &["rev-parse", &format!("{head}^")]), world.base);
    let who = git(remote, &["log", "-1", "--format=%an <%ae>|%cn", &head]);
    assert_eq!(
        who,
        "pilot[bot] <1+pilot[bot]@users.noreply.github.com>|pilot[bot]"
    );
    let message = git(remote, &["log", "-1", "--format=%B", &head]);
    assert!(
        message.contains("- Greet the world: by ann, approved by rob"),
        "{message}"
    );

    assert_eq!(
        fs::read_to_string(world.repo().join("src/a.txt")).unwrap(),
        "my edit\n"
    );
    assert_eq!(git(&world.repo(), &["rev-parse", "HEAD"]), later);
    assert_eq!(git(&world.repo(), &["branch", "--list"]), "* main");

    let pulls = world.fake.opened.lock().unwrap();
    let pull = &pulls[0];
    assert_eq!(
        (pull.head.as_str(), pull.base.as_str()),
        ("arah/20261210-010000.000", "main")
    );
    assert_eq!(pull.title, "Greet the world");
    let body = &pull.body;
    assert!(body.contains("| `greet` `Greet the world` | `ann` (anthropic, high) | `rob` (amazon, medium) | landed, normal risk |"), "{body}");
    assert!(
        body.contains("rejected 1 time, failed the checks 0 times"),
        "{body}"
    );
    assert!(
        body.contains(&format!("files `{}`", world.approved)),
        "{body}"
    );
}

#[test]
fn text_from_a_run_cannot_break_the_table_or_mention_anyone() {
    let world = World::new();
    world.open(true).unwrap();
    let body = world.fake.opened.lock().unwrap()[0].body.clone();
    let line = body.lines().find(|l| l.contains("`bye`")).unwrap();
    assert_eq!(
        line,
        "| `bye` `Say bye` | — | — | stopped: `needs greet ¦ which @someone broke now` |"
    );
}

#[test]
fn an_existing_branch_is_never_replaced() {
    let world = World::new();
    world.open(true).unwrap();
    let first = git(
        &world.fake.remote,
        &["rev-parse", "arah/20261210-010000.000"],
    );
    let error = format!("{:#}", world.open(true).unwrap_err());
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(
        git(
            &world.fake.remote,
            &["rev-parse", "arah/20261210-010000.000"]
        ),
        first
    );
    assert_eq!(world.fake.opened.lock().unwrap().len(), 1);
}

#[test]
fn a_judge_counts_as_standing_behind_the_work() {
    let mut world = World::new();
    let approval = &mut world.record["tasks"][0]["approval"];
    approval["approved_by"] = json!([]);
    approval["overruled"] = json!([{"reviewer": "rob", "judge": {"name": "jo", "family": "google", "model": null, "level": "high"}}]);
    world.open(true).unwrap();
    let body = world.fake.opened.lock().unwrap()[0].body.clone();
    assert!(body.contains("`jo` (google, high, judge)"), "{body}");
    assert!(
        body.contains("`rob` rejected it; `jo` sided with the author"),
        "{body}"
    );
}

#[test]
fn work_nobody_stands_behind_is_refused() {
    let world = || World::new();
    let mut w = world();
    w.record["content"] = Value::Null;
    w.refused("approved nothing");

    let mut w = world();
    w.record["tasks"][0]["approval"]["approved_by"] = json!([]);
    w.refused("nobody approved");

    let mut w = world();
    w.record["tasks"][0]["approval"]["approved_by"] = json!([ann()]);
    w.refused("the author of \"Greet the world\" approved it");

    let mut w = world();
    w.record["tasks"][0]["approval"] = Value::Null;
    w.refused("no task was approved");

    let mut w = world();
    w.record["content"] = json!(w.base.clone());
    w.refused("not the result of any approved task");
}

#[test]
fn records_that_do_not_fit_the_repo_are_refused() {
    let mut w = World::new();
    w.record["version"] = json!(2);
    w.refused("only version 1");

    let mut w = World::new();
    let base = w.base.clone();
    w.record["base"] = json!(w.approved.clone());
    w.refused("is a tree, not a commit");
    w.record["base"] = json!(base);

    let missing = "0123456789abcdef0123456789abcdef01234567";
    w.record["content"] = json!(missing);
    w.record["tasks"][0]["approval"]["content"] = json!(missing);
    w.refused("is not in");

    w.record["content"] = json!("HEAD");
    w.record["tasks"][0]["approval"]["content"] = json!("HEAD");
    w.refused("is not a git id");
}
