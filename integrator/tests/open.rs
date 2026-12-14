//! Opens pull requests on a made-up GitHub: a bare repo in a temporary folder.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use anyhow::Result;
use integrator::forge::{Forge, Identity, Pull, PullRef, Remote, State};
use integrator::open::{Opened, open};
use integrator::temp::TempDir;
use integrator::track::{self, Tracked};
use serde_json::{Value, json};

struct Fake {
    remote: PathBuf,
    opened: Mutex<Vec<Pull>>,
    /// What GitHub would say about each pull request; asking about one it does not know fails.
    states: Mutex<BTreeMap<u64, State>>,
    asked: Mutex<Vec<u64>>,
    /// Makes the next pull request fail to open, as if GitHub were down.
    down: Mutex<bool>,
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

    fn open_pull(&self, pull: &Pull) -> Result<PullRef> {
        if std::mem::take(&mut *self.down.lock().unwrap()) {
            anyhow::bail!("GitHub is down");
        }
        let mut opened = self.opened.lock().unwrap();
        opened.push(pull.clone());
        let number = opened.len() as u64;
        Ok(PullRef {
            repo: "me/pilot".into(),
            number,
            url: format!("https://github.example/pull/{number}"),
        })
    }

    fn state(&self, number: u64, _: &str) -> Result<State> {
        self.asked.lock().unwrap().push(number);
        let states = self.states.lock().unwrap();
        states
            .get(&number)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("no pull request {number}"))
    }
}

struct World {
    temp: TempDir,
    fake: Fake,
    base: String,
    /// The approved files: the greeting changed.
    approved: String,
    /// What the balancer saves as change.patch.
    patch: String,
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

        // Like the balancer, the approved files are made in a store of their own.
        let store = temp.path().join("store");
        git(temp.path(), &["clone", "-q", "repo", "store"]);
        fs::write(store.join("src/a.txt"), "hello world\n").unwrap();
        fs::write(store.join("src/b.bin"), [0u8, 159, 146, 150]).unwrap();
        git(&store, &["add", "-A"]);
        let approved = git(&store, &["write-tree"]);
        let diff = [
            "diff",
            "--binary",
            "--full-index",
            "--no-renames",
            &base,
            &approved,
        ];
        let patch = Command::new("git").args(diff).current_dir(&store).output();
        let patch = String::from_utf8(patch.unwrap().stdout).unwrap();
        let in_repo = Command::new("git")
            .args(["cat-file", "-e", &approved])
            .current_dir(&repo)
            .status();
        assert!(!in_repo.unwrap().success());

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
                states: Mutex::default(),
                asked: Mutex::default(),
                down: Mutex::default(),
            },
            temp,
            base,
            approved,
            patch,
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
        fs::write(run.join("change.patch"), &self.patch).unwrap();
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
    let tree = git(&w.repo(), &["rev-parse", "HEAD^{tree}"]);
    w.record["base"] = json!(tree);
    w.refused("is a tree, not a commit");
    w.record["base"] = json!(base);

    let missing = "0123456789abcdef0123456789abcdef01234567";
    w.record["content"] = json!(missing);
    w.record["tasks"][0]["approval"]["content"] = json!(missing);
    w.refused("not the approved files");

    w.record["content"] = json!("HEAD");
    w.record["tasks"][0]["approval"]["content"] = json!("HEAD");
    w.refused("is not a git id");
}

#[test]
fn a_patch_that_does_not_give_the_approved_files_is_refused() {
    let mut w = World::new();
    w.patch = w.patch.replace("+hello world", "+hello there");
    w.refused("not the approved files");

    let mut w = World::new();
    w.patch = w
        .patch
        .replace(" hello", " goodbye")
        .replace("-hello", "-goodbye");
    w.refused("does not fit its base commit");

    let w = World::new();
    let run = w.temp.path().join("runs/20261210-010000.000");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("run.json"), w.record.to_string()).unwrap();
    let error = open(&w.fake, &w.repo(), &run, "main", true).unwrap_err();
    assert!(format!("{error:#}").contains("change.patch"), "{error:#}");
    assert_eq!(w.remote_branches(), "main");
}

#[test]
fn it_works_from_a_subfolder_of_the_repo() {
    let w = World::new();
    w.open(false).unwrap();
    let run = w.temp.path().join("runs/20261210-010000.000");
    // The approved change is all in src/, so git apply would skip it from here.
    let elsewhere = w.repo().join("docs");
    fs::create_dir(&elsewhere).unwrap();
    let opened = open(&w.fake, &elsewhere, &run, "main", false).unwrap();
    let tree = format!("{}^{{tree}}", opened.commit);
    assert_eq!(git(&w.repo(), &["rev-parse", &tree]), w.approved);
}

#[test]
fn an_opened_pull_request_is_kept_in_the_run_folder() {
    let world = World::new();
    world.open(false).unwrap();
    let run = world.temp.path().join("runs/20261210-010000.000");
    assert_eq!(track::load(&run).unwrap(), None);

    let opened = world.open(true).unwrap();
    let tracked = track::load(&run).unwrap().unwrap();
    assert_eq!(
        tracked,
        Tracked {
            repo: "me/pilot".into(),
            number: 1,
            url: "https://github.example/pull/1".into(),
            commit: opened.commit,
            state: State::Open,
        }
    );
}

#[test]
fn sync_asks_only_about_open_pull_requests_and_saves_the_answer() {
    let world = World::new();
    world.open(true).unwrap();
    let runs = world.temp.path().join("runs");
    let forge = |tracked: &Tracked| {
        assert_eq!(tracked.repo, "me/pilot");
        world.fake.state(tracked.number, &tracked.commit)
    };

    world.fake.states.lock().unwrap().insert(1, State::Open);
    let all = track::sync(&runs, &forge).unwrap();
    assert_eq!(all[0].1.state, State::Open);

    world
        .fake
        .states
        .lock()
        .unwrap()
        .insert(1, State::MergedAfterChanges);
    let all = track::sync(&runs, &forge).unwrap();
    assert_eq!(all[0].0, "20261210-010000.000");
    assert_eq!(all[0].1.state, State::MergedAfterChanges);
    let saved = track::load(&runs.join("20261210-010000.000"))
        .unwrap()
        .unwrap();
    assert_eq!(saved.state, State::MergedAfterChanges);

    // A settled pull request does not change any more, so GitHub is not asked again.
    world.fake.states.lock().unwrap().clear();
    track::sync(&runs, &forge).unwrap();
    assert_eq!(*world.fake.asked.lock().unwrap(), [1, 1]);
}

#[test]
fn a_pull_request_that_failed_to_open_is_opened_on_the_next_try() {
    let world = World::new();
    *world.fake.down.lock().unwrap() = true;
    assert!(world.open(true).is_err());
    let branch = "arah/20261210-010000.000";
    let pushed = git(&world.fake.remote, &["rev-parse", branch]);

    let opened = world.open(true).unwrap();
    assert_eq!(opened.url.as_deref(), Some("https://github.example/pull/1"));
    assert_eq!(opened.commit, pushed);
    assert_eq!(git(&world.fake.remote, &["rev-parse", branch]), pushed);
    let run = world.temp.path().join("runs/20261210-010000.000");
    assert_eq!(track::load(&run).unwrap().unwrap().commit, pushed);
    assert_eq!(world.fake.opened.lock().unwrap().len(), 1);
}

#[test]
fn a_branch_with_other_work_is_never_used() {
    let world = World::new();
    let branch = "arah/20261210-010000.000";
    let other = git(&world.fake.remote, &["rev-parse", "main"]);
    git(&world.fake.remote, &["branch", branch, &other]);
    let error = format!("{:#}", world.open(true).unwrap_err());
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(git(&world.fake.remote, &["rev-parse", branch]), other);
    assert!(world.fake.opened.lock().unwrap().is_empty());
}
