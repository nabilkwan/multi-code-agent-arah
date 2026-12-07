//! These start real sandboxes, so they cannot run inside one.

use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use balancer::sandbox::{Access, Sandbox};
use balancer::temp::TempDir;

fn inside(tree: &Path, access: Access, script: &str, args: &[&str]) -> (bool, String) {
    let sandbox = Sandbox {
        tree,
        access,
        tools: &[],
        login: None,
    };
    let program = [&["sh", "-c", script, "sh"], args].concat();
    let done = sandbox.run(&program, Duration::from_secs(30)).unwrap();
    let text = String::from_utf8(done.output.stdout).unwrap();
    (done.output.success, text)
}

#[test]
fn only_the_project_is_visible() {
    let temp = TempDir::new().unwrap();
    let tree = temp.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("file"), "hello").unwrap();
    let secret = temp.path().join("secret");
    fs::write(&secret, "hidden").unwrap();

    let script =
        r#"cat file; [ -e "$1" ] && echo LEAK; ls -A "$HOME" /mnt /run /var 2>/dev/null; env"#;
    let (_, text) = inside(&tree, Access::ReadOnly, script, &[secret.to_str().unwrap()]);
    assert!(text.starts_with("hello"), "{text}");
    assert!(!text.contains("LEAK"));
    let mut names: Vec<_> = text["hello".len()..]
        .lines()
        .map(|l| l.split('=').next().unwrap())
        .collect();
    names.retain(|n| {
        ![
            "HOME", "LANG", "PATH", "PWD", "TERM", "OLDPWD", "SHLVL", "_",
        ]
        .contains(n)
    });
    names.retain(|n| !n.is_empty() && !n.starts_with("/"));
    let home = std::env::var("HOME").unwrap();
    names.retain(|n| *n != format!("{home}:"));
    assert!(names.is_empty(), "unexpected: {names:?}");
}

#[test]
fn writing_follows_the_access() {
    let temp = TempDir::new().unwrap();
    let write = "echo x > file && echo ok";
    assert!(!inside(temp.path(), Access::ReadOnly, write, &[]).0);
    assert!(!temp.path().join("file").exists());
    assert!(inside(temp.path(), Access::Writable, write, &[]).0);
    assert!(temp.path().join("file").exists());
    assert!(
        !inside(
            temp.path(),
            Access::Writable,
            "echo x > /new || echo x > /usr/new",
            &[]
        )
        .0
    );
}

#[test]
fn there_is_no_network_without_a_login() {
    let temp = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let script = "socat -u OPEN:/dev/null TCP:127.0.0.1:$1,connect-timeout=2";
    assert!(!inside(temp.path(), Access::ReadOnly, script, &[&port]).0);
}

#[test]
fn background_programs_end_with_the_sandbox() {
    let temp = TempDir::new().unwrap();
    let start = Instant::now();
    let script = "(sleep 2; echo late > file) >/dev/null 2>&1 & echo started";
    assert!(inside(temp.path(), Access::Writable, script, &[]).0);
    std::thread::sleep(Duration::from_secs(3).saturating_sub(start.elapsed()));
    assert!(!temp.path().join("file").exists());

    let sandbox = Sandbox {
        tree: temp.path(),
        access: Access::Writable,
        tools: &[],
        login: None,
    };
    let script = ["sh", "-c", "sleep 2; echo late > file"];
    assert!(sandbox.run(&script, Duration::from_millis(500)).is_err());
    std::thread::sleep(Duration::from_secs(3));
    assert!(!temp.path().join("file").exists());
}

const PROJECT: &str = r#"
[[checks]]
name = "greeting"
command = ["grep", "-q", "hello", "src/a.txt"]
"#;

const TASK: &str = r#"
title = "Say more"
goal = "Extend the greeting"
criteria = ["It still says hello"]
files = ["src/**"]
"#;

fn git(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

fn check(project: &str, edit: impl Fn(&Path)) -> (Output, String) {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/a.txt"), "hello\n").unwrap();
    fs::write(repo.join(".balancer.toml"), project).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "start"]);
    let task = temp.path().join("task.toml");
    fs::write(&task, TASK).unwrap();
    edit(&repo);
    let done = Command::new(env!("CARGO_BIN_EXE_balancer"))
        .arg("check")
        .arg(&task)
        .arg("--repo")
        .arg(&repo)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&done.stdout).into_owned();
    (done, text)
}

fn write(path: &'static str, text: &'static str) -> impl Fn(&Path) {
    move |repo| fs::write(repo.join(path), text).unwrap()
}

#[test]
fn a_good_change_passes() {
    let (done, text) = check(PROJECT, write("src/a.txt", "hello world\n"));
    assert!(done.status.success(), "{done:?}");
    assert!(text.contains("PASS   greeting"), "{text}");
}

#[test]
fn a_failed_check_cannot_be_overruled() {
    let (done, text) = check(PROJECT, write("src/a.txt", "bye\n"));
    assert!(!done.status.success());
    assert!(text.contains("FAIL   greeting"), "{text}");
}

#[test]
fn other_files_stop_the_change_before_checks_run() {
    let (done, text) = check(PROJECT, write("other.txt", "hi\n"));
    assert!(!done.status.success());
    assert!(
        text.contains("other.txt: not in the task's files"),
        "{text}"
    );
    assert!(!text.contains("greeting"), "{text}");
}

#[test]
fn the_rules_come_from_the_last_commit() {
    let easy = "[[checks]]\nname = \"easy\"\ncommand = [\"true\"]\n";
    let (done, text) = check(PROJECT, write(".balancer.toml", easy));
    assert!(!done.status.success());
    assert!(text.contains("only the user may change this"), "{text}");
    assert!(!text.contains("easy"), "{text}");
}

#[test]
fn checks_run_on_a_copy_and_not_on_each_other() {
    let project = r#"
[[checks]]
name = "vandal"
command = ["sh", "-c", "rm -r src; touch made"]
[[checks]]
name = "after"
command = ["sh", "-c", "test -e src/a.txt && test ! -e made"]
"#;
    let (done, text) = check(project, |repo| {
        fs::write(repo.join("src/a.txt"), "hello again\n").unwrap();
    });
    assert!(done.status.success(), "{text}");
    assert!(text.contains("PASS   after"), "{text}");
}
