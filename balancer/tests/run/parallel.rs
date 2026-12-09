//! Several fake authors at once.

use std::collections::BTreeMap;
use std::fs;
use std::process::Command;

use super::{World, YES, commit_all, files};

/// Writes down when it worked, and does what the task's goal says.
const OBEY: &str = r#"echo "TIME $(date +%s%N)"
sleep 1
eval "$(printf '%s\n' "$prompt" | sed -n 's/^DO: //p')"
case "$prompt" in *'was not accepted'*) eval "$(printf '%s\n' "$prompt" | sed -n 's/^RETRY: //p')" ;; esac
echo "TIME $(date +%s%N)""#;

fn world() -> World {
    World::new()
        .agent("ann", "medium", 0.9, OBEY, YES, "exit 1")
        .agent("rob", "medium", 0.6, OBEY, YES, "exit 1")
}

struct Plan(String);

impl Plan {
    fn new() -> Self {
        Self(String::new())
    }

    fn task(mut self, id: &str, file: &str, goal: &str, extra: &str) -> Self {
        self.0 += &format!(
            "[[tasks]]\nid = \"{id}\"\ntitle = \"Task {id}\"\ngoal = '''\n{goal}\n'''\ncriteria = [\"c\"]\nfiles = [\"{file}\"]\n{extra}\n"
        );
        self
    }

    fn run(&self, world: &World, args: &[&str]) -> (bool, String) {
        let (plan, repo) = (world.path("plan.toml"), world.path("repo"));
        fs::write(&plan, &self.0).unwrap();
        let paths = [plan.to_str().unwrap(), "--repo", repo.to_str().unwrap()];
        world.balancer(&[&["parallel"], &paths[..], args].concat())
    }
}

fn check_with(world: &World, script: &str) {
    let text = format!("[[checks]]\nname = \"c\"\ncommand = [\"sh\", \"-c\", '''{script}''']\n");
    fs::write(world.path("repo/.balancer.toml"), text).unwrap();
    commit_all(&world.path("repo")).unwrap();
}

fn read(world: &World, file: &str) -> String {
    fs::read_to_string(world.path("repo").join(file)).unwrap_or_default()
}

fn status(world: &World) -> String {
    let done = Command::new("git")
        .args(["status", "--porcelain", "-uall"])
        .current_dir(world.path("repo"))
        .output()
        .unwrap();
    String::from_utf8(done.stdout).unwrap()
}

/// When each task's author worked, with its name.
fn times(world: &World) -> BTreeMap<String, (String, u128, u128)> {
    let mut times = BTreeMap::new();
    for path in files(&world.path("state/runs")) {
        let name = path.file_stem().unwrap().to_str().unwrap().to_string();
        let Some((_, author)) = name.split_once("-write-") else {
            continue;
        };
        let text = fs::read_to_string(&path).unwrap();
        let said: Vec<u128> = text
            .lines()
            .filter_map(|l| l.strip_prefix("TIME ")?.parse().ok())
            .collect();
        let id = path.parent().unwrap().file_name().unwrap();
        let id = id.to_str().unwrap().to_string();
        times.insert(id, (author.to_string(), said[0], said[1]));
    }
    times
}

fn at_the_same_time(world: &World, a: &str, b: &str) -> bool {
    let times = times(world);
    let (a, b) = (&times[a], &times[b]);
    a.1 < b.2 && b.1 < a.2
}

#[test]
fn separate_tasks_are_done_at_the_same_time() {
    let world = world();
    let plan = Plan::new()
        .task("one", "src/b.txt", "DO: echo 1 > src/b.txt", "")
        .task("two", "src/c.txt", "DO: echo 2 > src/c.txt", "");
    let (ok, text) = plan.run(&world, &[]);
    assert!(ok, "{text}");
    assert_eq!(status(&world), "?? src/b.txt\n?? src/c.txt\n");
    assert_eq!(
        (read(&world, "src/b.txt"), read(&world, "src/c.txt")),
        ("1\n".into(), "2\n".into())
    );
    assert!(at_the_same_time(&world, "one", "two"), "{text}");
    let times = times(&world);
    assert_ne!(times["one"].0, times["two"].0, "{text}");
    assert!(text.contains("DONE   [one] Task one"), "{text}");

    let log = fs::read_to_string(world.path("state/runs.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 3, "{log}");
    let total: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(
        (&total["outcome"], &total["calls"]),
        (&"approved".into(), &4.into())
    );
}

/// Passes unless both files hold the same word.
const DIFFER: &str = "! cmp -s src/b.txt src/c.txt";

fn clash(retry: &str) -> Plan {
    let goal =
        |file: &str| format!("DO: echo same > src/{file}.txt\nRETRY: {retry} src/{file}.txt");
    Plan::new()
        .task("one", "src/b.txt", &goal("b"), "")
        .task("two", "src/c.txt", &goal("c"), "")
}

#[test]
fn work_that_breaks_when_combined_is_fixed_and_reviewed_again() {
    let world = world();
    check_with(&world, DIFFER);
    let (ok, text) = clash("echo other >").run(&world, &[]);
    assert!(ok, "{text}");
    let mut words = [read(&world, "src/b.txt"), read(&world, "src/c.txt")];
    words.sort();
    assert_eq!(words, ["other\n", "same\n"], "{text}");
    assert!(text.contains("not together with other tasks"), "{text}");
    let reviews = files(&world.path("state/runs"))
        .iter()
        .filter(|p| p.to_string_lossy().contains("-review-"))
        .count();
    assert_eq!(reviews, 3, "{text}");
}
