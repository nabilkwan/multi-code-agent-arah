use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use balancer::temp::TempDir;
use balancer::workspace::{ChangeKind, Workspace};

fn git(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

fn repo() -> TempDir {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    git(dir, &["init", "-q"]);
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    fs::write(dir.join("old.txt"), "old\n").unwrap();
    fs::write(dir.join(".gitignore"), "ignored\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "start"]);
    temp
}

#[test]
fn a_copy_holds_only_the_committed_files() {
    let repo = repo();
    fs::write(repo.path().join("private.txt"), "uncommitted").unwrap();
    let copy = Workspace::copy(repo.path()).unwrap();
    let mut names: Vec<_> = fs::read_dir(copy.tree())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [".gitignore", "a.txt", "old.txt"]);
    assert!(copy.changes().unwrap().list.is_empty());
}

#[test]
fn changes_are_found_and_identified() {
    let repo = repo();
    let copy = Workspace::copy(repo.path()).unwrap();
    fs::write(copy.tree().join("a.txt"), "one\ntwo\n").unwrap();
    fs::write(copy.tree().join("new é.txt"), "new\n").unwrap();
    fs::write(copy.tree().join("ignored"), "x").unwrap();
    fs::remove_file(copy.tree().join("old.txt")).unwrap();
    let first = copy.changes().unwrap();
    let found: Vec<_> = first
        .list
        .iter()
        .map(|c| (c.path.as_str(), c.kind))
        .collect();
    assert_eq!(
        found,
        [
            ("a.txt", ChangeKind::Changed),
            ("new é.txt", ChangeKind::Added),
            ("old.txt", ChangeKind::Deleted),
        ]
    );
    assert!(first.patch.contains("+two"));
    assert_eq!(copy.line_counts(&first).unwrap()["a.txt"], 2);
    assert_eq!(copy.changes().unwrap().id, first.id);

    fs::write(copy.tree().join("a.txt"), "different\n").unwrap();
    assert_ne!(copy.changes().unwrap().id, first.id);

    let out = TempDir::new().unwrap();
    let out = out.path().join("out");
    copy.export(&first.id, &out).unwrap();
    assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "one\ntwo\n");
    assert!(!out.join("ignored").exists() && !out.join("old.txt").exists());
    assert_eq!(
        fs::read_to_string(repo.path().join("a.txt")).unwrap(),
        "one\n"
    );
}

#[test]
fn planted_git_data_is_refused_and_never_runs() {
    let repo = repo();
    for place in [".git", ".GIT", "sub/.git"] {
        let copy = Workspace::copy(repo.path()).unwrap();
        let marker = repo.path().join("ran");
        let planted = copy.tree().join(place);
        fs::create_dir_all(&planted).unwrap();
        let script = format!("[core]\n\tfsmonitor = touch {}\n", marker.display());
        fs::write(planted.join("config"), script).unwrap();
        assert!(copy.changes().is_err(), "{place}");
        assert!(!marker.exists());
    }
}

#[test]
fn links_are_recorded_as_links() {
    let repo = repo();
    let copy = Workspace::copy(repo.path()).unwrap();
    symlink("/etc/passwd", copy.tree().join("link")).unwrap();
    let changes = copy.changes().unwrap();
    assert_eq!(changes.list[0].mode, "120000");
    assert!(!changes.patch.contains("root:"));
}

#[test]
fn looking_at_a_checkout_leaves_it_alone() {
    let repo = repo();
    fs::write(repo.path().join("a.txt"), "edited\n").unwrap();
    let index = fs::read(repo.path().join(".git/index")).unwrap();
    let changes = Workspace::of_checkout(repo.path())
        .unwrap()
        .changes()
        .unwrap();
    assert_eq!(changes.list.len(), 1);
    assert_eq!(fs::read(repo.path().join(".git/index")).unwrap(), index);
}

#[test]
fn folders_without_git_are_refused() {
    let temp = TempDir::new().unwrap();
    assert!(Workspace::copy(temp.path()).is_err());
}

/// Lets two people change the same project and combines their work.
fn combine(mine: impl Fn(&Path), theirs: impl Fn(&Path)) -> Option<Vec<String>> {
    let repo = repo();
    let root = Workspace::copy(repo.path()).unwrap();
    let edit = |change: &dyn Fn(&Path)| {
        let workspace = root.fork(root.base(), root.base()).unwrap();
        change(workspace.tree());
        let id = workspace.changes().unwrap().id;
        (workspace, id)
    };
    let (_, head) = edit(&theirs);
    let (workspace, change) = edit(&mine);
    let merged = workspace.merge(&head, &change).unwrap()?;
    let result = root.fork(&head, &merged).unwrap();
    let mut names: Vec<String> = fs::read_dir(result.tree())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    Some(names)
}

fn put(name: &'static str, text: &'static str) -> impl Fn(&Path) {
    move |dir| {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

#[test]
fn separate_changes_are_combined() {
    let names = combine(put("mine", "1"), |dir| {
        fs::write(dir.join("theirs"), "2").unwrap();
        fs::remove_file(dir.join("old.txt")).unwrap();
    });
    assert_eq!(names.unwrap(), [".gitignore", "a.txt", "mine", "theirs"]);
}

#[test]
fn changes_that_would_lose_edits_are_not_combined() {
    let remove = |dir: &Path| fs::remove_file(dir.join("a.txt")).unwrap();
    for names in [
        combine(put("a.txt", "mine"), put("a.txt", "theirs")),
        combine(put("a.txt", "same"), put("a.txt", "same")),
        combine(put("a.txt", "one\nmine\n"), put("a.txt", "theirs\none\n")),
        combine(put("new", "mine"), put("new", "theirs")),
        combine(put("a.txt", "mine"), remove),
        combine(remove, put("a.txt", "theirs")),
        combine(put("x", "a file"), put("x/y", "in a folder")),
        combine(put("x/y", "in a folder"), put("x", "a file")),
    ] {
        assert_eq!(names, None);
    }
}
