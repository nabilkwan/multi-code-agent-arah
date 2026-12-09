//! Several fake authors at once.

use std::collections::BTreeMap;
use std::fs;
use std::process::Command;

use super::{NO, World, YES, commit_all, files};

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

#[test]
fn one_author_works_through_a_plan_alone() {
    let world = world();
    let plan = Plan::new()
        .task("one", "src/b.txt", "DO: echo 1 > src/b.txt", "")
        .task("two", "src/c.txt", "DO: echo 2 > src/c.txt", "");
    let (ok, text) = plan.run(&world, &["--authors", "1"]);
    assert!(ok, "{text}");
    assert!(!at_the_same_time(&world, "one", "two"), "{text}");
    assert!(!plan.run(&world, &["--authors", "5"]).0);
}

#[test]
fn tasks_that_share_a_file_take_turns() {
    let world = world();
    let plan = Plan::new()
        .task("one", "src/a.txt", "DO: echo 1 >> src/a.txt", "")
        .task("two", "src/*.txt", "DO: echo 2 >> src/a.txt", "");
    let (ok, text) = plan.run(&world, &[]);
    assert!(ok, "{text}");
    assert_eq!(read(&world, "src/a.txt"), "hello\n1\n2\n");
    assert!(!at_the_same_time(&world, "one", "two"), "{text}");
}

#[test]
fn a_task_starts_from_the_work_it_needs() {
    let world = world();
    let plan = Plan::new()
        .task("one", "src/b.txt", "DO: echo 1 > src/b.txt", "")
        .task(
            "two",
            "src/c.txt",
            "DO: cp src/b.txt src/c.txt",
            "needs = [\"one\"]",
        );
    let (ok, text) = plan.run(&world, &[]);
    assert!(ok, "{text}");
    assert_eq!(read(&world, "src/c.txt"), "1\n");
}

#[test]
fn a_failed_task_does_not_waste_the_rest() {
    let world = world();
    let plan = Plan::new()
        .task("bad", "src/b.txt", "DO: echo x > src/other.txt", "")
        .task(
            "next",
            "src/d.txt",
            "DO: echo 2 > src/d.txt",
            "needs = [\"bad\"]",
        )
        .task(
            "last",
            "src/e.txt",
            "DO: echo 2 > src/e.txt",
            "needs = [\"next\"]",
        )
        .task("good", "src/c.txt", "DO: echo 3 > src/c.txt", "");
    let (ok, text) = plan.run(&world, &[]);
    assert!(!ok, "{text}");
    assert!(text.contains("3 of 4 tasks were not finished"), "{text}");
    assert!(
        text.contains("[next] Task next: needs bad, which stopped"),
        "{text}"
    );
    assert!(
        text.contains("[last] Task last: needs next, which stopped"),
        "{text}"
    );
    assert_eq!(status(&world), "?? src/c.txt\n");
}

#[test]
fn rejected_work_never_reaches_the_project() {
    let world = World::new()
        .agent("ann", "medium", 0.9, OBEY, NO, "exit 1")
        .agent("rob", "medium", 0.6, OBEY, NO, "exit 1");
    let plan = Plan::new()
        .task("one", "src/b.txt", "DO: echo 1 > src/b.txt", "")
        .task("two", "src/c.txt", "DO: echo 2 > src/c.txt", "");
    let (ok, text) = plan.run(&world, &[]);
    assert!(!ok, "{text}");
    assert!(text.contains("Your project was not changed"), "{text}");
    assert_eq!(status(&world), "");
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

#[test]
fn work_that_stays_broken_when_combined_is_left_out() {
    let world = world();
    check_with(&world, DIFFER);
    let (ok, text) = clash("true").run(&world, &[]);
    assert!(!ok, "{text}");
    assert!(text.contains("1 of 2 tasks were not finished"), "{text}");
    assert_eq!(status(&world).lines().count(), 1, "{text}");
}

#[test]
fn a_crashing_author_stops_only_its_own_task() {
    let world = World::new()
        .agent("ann", "medium", 0.9, "exit 1", YES, "exit 1")
        .agent("rob", "medium", 0.6, OBEY, YES, "exit 1");
    let plan = Plan::new()
        .task("one", "src/b.txt", "DO: echo 1 > src/b.txt", "")
        .task("two", "src/c.txt", "DO: echo 2 > src/c.txt", "");
    let (ok, text) = plan.run(&world, &[]);
    assert!(!ok, "{text}");
    assert_eq!(status(&world), "?? src/c.txt\n", "{text}");
}

#[test]
fn approved_work_is_kept_when_the_project_changes_meanwhile() {
    let world = world();
    let plan = Plan::new().task("one", "src/b.txt", "DO: echo 1 > src/b.txt", "");
    let (ok, text) = std::thread::scope(|scope| {
        let run = scope.spawn(|| plan.run(&world, &[]));
        while files(&world.path("state/runs")).is_empty() && !run.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        fs::write(world.path("repo/src/mine.txt"), "mine").unwrap();
        run.join().unwrap()
    });
    assert!(!ok && text.contains("approved, but not applied"), "{text}");
    assert_eq!(status(&world), "?? src/mine.txt\n");
    let kept = files(&world.path("state/runs"));
    let is_patch = |p: &&std::path::PathBuf| p.ends_with("change.patch");
    let patch = kept.iter().find(is_patch).unwrap();
    assert!(fs::read_to_string(patch).unwrap().contains("+1"));
}

#[test]
fn too_few_agents_stop_the_plan_instead_of_hanging() {
    let world = World::new().agent("ann", "medium", 0.9, OBEY, YES, "exit 1");
    let plan = Plan::new()
        .task("one", "src/b.txt", "DO: echo 1 > src/b.txt", "")
        .task("two", "src/c.txt", "DO: echo 2 > src/c.txt", "");
    let (ok, text) = plan.run(&world, &[]);
    assert!(
        !ok && text.contains("no author with enough reviewers"),
        "{text}"
    );
    assert_eq!(status(&world), "");
}

#[test]
fn an_agent_does_one_thing_at_a_time() {
    let reviews = "echo \"TIME $(date +%s%N)\"; sleep 1; echo \"TIME $(date +%s%N)\"; approve";
    let world = World::new()
        .agent("ann", "medium", 0.9, OBEY, reviews, "exit 1")
        .agent("rob", "medium", 0.6, OBEY, reviews, "exit 1")
        .agent("jo", "medium", 0.3, OBEY, reviews, "exit 1");
    let mut plan = Plan::new();
    for id in ["one", "two", "three"] {
        let file = format!("src/{id}.txt");
        plan = plan.task(id, &file, &format!("DO: echo 1 > {file}"), "");
    }
    let (ok, text) = plan.run(&world, &["--authors", "3"]);
    assert!(ok, "{text}");
    let mut jobs: BTreeMap<String, Vec<(u128, u128)>> = BTreeMap::new();
    for path in files(&world.path("state/runs")) {
        let name = path.file_stem().unwrap().to_str().unwrap();
        if !name.contains("-write-") && !name.contains("-review-") {
            continue;
        }
        let agent = name.rsplit('-').next().unwrap().to_string();
        let said = fs::read_to_string(&path).unwrap();
        let said: Vec<u128> = said
            .lines()
            .filter_map(|l| l.strip_prefix("TIME ")?.parse().ok())
            .collect();
        jobs.entry(agent).or_default().push((said[0], said[1]));
    }
    assert_eq!(jobs.values().map(Vec::len).sum::<usize>(), 6);
    for (agent, mut list) in jobs {
        list.sort_unstable();
        assert!(list.windows(2).all(|w| w[0].1 <= w[1].0), "{agent}: {text}");
    }
}

#[test]
fn a_plan_records_every_task() {
    let world = world();
    let plan = Plan::new()
        .task("bad", "src/b.txt", "DO: echo x > src/other.txt", "")
        .task(
            "next",
            "src/d.txt",
            "DO: echo 2 > src/d.txt",
            "needs = [\"bad\"]",
        )
        .task("one", "src/c.txt", "DO: echo 3 > src/c.txt", "")
        .task("two", "src/e.txt", "DO: echo 4 > src/e.txt", "");
    let (ok, text) = plan.run(&world, &[]);
    assert!(!ok, "{text}");
    let record = world.record();
    assert_eq!(record["applied"], true);
    assert_eq!(record["content"], world.content());
    let tasks = record["tasks"].as_array().unwrap();
    let ids: Vec<_> = tasks.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["bad", "next", "one", "two"]);
    assert_eq!(tasks[0]["stopped"], "failed the checks 3 times");
    assert_eq!(tasks[1]["stopped"], "needs bad, which stopped");
    let mut landed = Vec::new();
    for task in &tasks[2..] {
        assert!(task["stopped"].is_null(), "{task}");
        let by = &task["approval"]["approved_by"][0]["name"];
        assert!(by.is_string() && *by != task["author"]["name"], "{task}");
        landed.push(&task["approval"]["content"]);
    }
    assert!(landed.contains(&&record["content"]));
}
