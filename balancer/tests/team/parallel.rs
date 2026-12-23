//! Several made-up authors at once.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use super::*;
use balancer::parallel;
use balancer::plan::Plan;

fn two(write: Act) -> World {
    World::new()
        .agent("ann", "medium", 0.9, [write, YES, USELESS])
        .agent("rob", "medium", 0.6, [write, YES, USELESS])
}

/// Writes the goal's text to the goal's file.
pub const OBEY: Act = |c| {
    let (file, text) = c.find("PUT ").split_once(' ').unwrap();
    c.put(file, text)
};

/// A task as its id, the file it may change, its goal and anything else.
pub type Step<'a> = (&'a str, &'a str, &'a str, &'a str);

pub fn run(world: &World, authors: usize, steps: &[Step]) -> Ended {
    let mut text = String::new();
    for (id, file, goal, extra) in steps {
        text += &format!(
            "[[tasks]]\nid = \"{id}\"\ntitle = \"{id}\"\ngoal = '''\n{goal}\n'''\ncriteria = [\"c\"]\nfiles = [\"{file}\"]\n{extra}\n"
        );
    }
    let plan = Plan::parse(&text).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let watched = Arc::clone(&done);
    // A plan that waits forever would stop every check after it, so it fails the whole run instead.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(60));
        if !watched.load(Ordering::SeqCst) {
            eprintln!("a plan was still running after 60 seconds");
            std::process::exit(1);
        }
    });
    let ended = world.with(|config, store, repo| {
        parallel::run(&world.stage, config, store, &plan, repo, authors)
    });
    done.store(true, Ordering::SeqCst);
    ended
}

pub const ONE: Step = ("one", "src/b.txt", "PUT src/b.txt 1", "");
pub const TWO: Step = ("two", "src/c.txt", "PUT src/c.txt 2", "");

/// Waits for others to arrive, so that work can only finish if it is done at the same time.
struct Meeting {
    here: Mutex<u32>,
    arrived: Condvar,
}

impl Meeting {
    const fn new() -> Self {
        Self {
            here: Mutex::new(0),
            arrived: Condvar::new(),
        }
    }

    fn meet(&self, people: u32) -> Result<()> {
        let mut here = self.here.lock().unwrap();
        *here += 1;
        self.arrived.notify_all();
        let wait = Duration::from_secs(20);
        let missing = |h: &mut u32| *h < people;
        let (_here, late) = self
            .arrived
            .wait_timeout_while(here, wait, missing)
            .unwrap();
        if late.timed_out() {
            bail!("nobody else came");
        }
        Ok(())
    }
}

/// Notices work that is done at the same time.
struct Overlap(AtomicU32);

impl Overlap {
    fn alone<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.0.fetch_add(1, Ordering::SeqCst) > 0 {
            bail!("somebody else is here");
        }
        // Long enough for anyone who should have waited to show up.
        std::thread::sleep(Duration::from_millis(200));
        let result = work();
        self.0.fetch_sub(1, Ordering::SeqCst);
        result
    }
}

#[test]
fn separate_tasks_are_done_at_the_same_time() {
    static MEETING: Meeting = Meeting::new();
    let world = two(|c| MEETING.meet(2).and_then(|()| OBEY(c)));
    let ended = run(&world, 2, &[ONE, TWO]);
    assert_eq!(ended.result, Ok(()));
    assert_eq!(ended.status, "?? src/b.txt\n?? src/c.txt\n");
    let mut authors: Vec<_> = ended.asked.iter().filter(|a| a.0 == "write").collect();
    authors.sort();
    assert_eq!(
        (authors.len(), &*authors[0].1, &*authors[1].1),
        (2, "ann", "rob")
    );
}

#[test]
fn one_author_works_through_a_plan_alone() {
    static OVERLAP: Overlap = Overlap(AtomicU32::new(0));
    let world = two(|c| OVERLAP.alone(|| OBEY(c)));
    assert_eq!(run(&world, 1, &[ONE, TWO]).result, Ok(()));
}

#[test]
fn tasks_that_share_a_file_take_turns() {
    static OVERLAP: Overlap = Overlap(AtomicU32::new(0));
    let world = two(|c| {
        OVERLAP.alone(|| {
            let text = c.read("src/a.txt") + c.find("Task: ") + "\n";
            c.put("src/a.txt", &text)
        })
    });
    let ended = run(
        &world,
        2,
        &[("one", "src/a.txt", "g", ""), ("two", "src/*.txt", "g", "")],
    );
    assert_eq!(ended.result, Ok(()));
    assert_eq!(ended.greeting, "hello\none\ntwo\n");
}

#[test]
fn a_task_starts_from_the_work_it_needs() {
    let world = two(|c| match c.find("Task: ") {
        "two" => c.put("src/c.txt", &c.read("src/b.txt")),
        _ => OBEY(c),
    });
    let ended = run(
        &world,
        2,
        &[ONE, ("two", "src/c.txt", "g", "needs = [\"one\"]")],
    );
    assert_eq!(ended.result, Ok(()));
    assert_eq!(world.read("src/c.txt"), "1");
}

#[test]
fn a_failed_task_does_not_waste_the_rest() {
    let world = two(OBEY);
    let steps = [
        ("bad", "src/x.txt", "PUT src/other.txt x", ""),
        ("next", "src/d.txt", "PUT src/d.txt 1", "needs = [\"bad\"]"),
        ("last", "src/e.txt", "PUT src/e.txt 1", "needs = [\"next\"]"),
        ONE,
        TWO,
    ];
    let ended = run(&world, 2, &steps);
    assert_eq!(ended.result, Err("3 of 5 tasks were not finished".into()));
    assert_eq!(ended.status, "?? src/b.txt\n?? src/c.txt\n");

    let record = world.record();
    assert_eq!(record["applied"], true);
    assert_eq!(record["content"], world.content());
    let tasks = record["tasks"].as_array().unwrap();
    let ids: Vec<_> = tasks.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["bad", "next", "last", "one", "two"]);
    assert_eq!(tasks[0]["stopped"], "failed the checks 3 times");
    assert_eq!(tasks[1]["stopped"], "needs bad, which stopped");
    assert_eq!(tasks[2]["stopped"], "needs next, which stopped");
    for task in &tasks[3..] {
        let by = &task["approval"]["approved_by"][0]["name"];
        assert!(by.is_string() && *by != task["author"]["name"], "{task}");
    }
    let landed = |i: usize| &tasks[i]["approval"]["content"];
    assert!([landed(3), landed(4)].contains(&&record["content"]));
}

#[test]
fn rejected_work_never_reaches_the_project() {
    let world = World::new()
        .agent("ann", "medium", 0.9, [OBEY, NO, USELESS])
        .agent("rob", "medium", 0.6, [OBEY, NO, USELESS]);
    let ended = run(&world, 2, &[ONE, TWO]);
    ended.stopped("2 of 2 tasks were not finished");
    assert!(!ended.kept("change.patch"));
}

/// Passes unless both files hold the same word.
fn differ(tree: &Path) -> bool {
    let read = |name| fs::read_to_string(tree.join(name)).ok();
    read("src/b.txt").is_none() || read("src/b.txt") != read("src/c.txt")
}

#[test]
fn work_that_breaks_when_combined_is_fixed_and_reviewed_again() {
    static MEETING: Meeting = Meeting::new();
    let mut world = two(|c| {
        let file = c.find("PUT ");
        if c.is_retry() {
            assert!(c.prompt.contains("not together with other tasks"));
            return c.put(file, "other");
        }
        MEETING.meet(2)?;
        c.put(file, "same")
    });
    world.stage.check = differ;
    let steps = [
        ("one", "src/b.txt", "PUT src/b.txt", ""),
        ("two", "src/c.txt", "PUT src/c.txt", ""),
    ];
    let ended = run(&world, 2, &steps);
    assert_eq!(ended.result, Ok(()));
    let mut words = [world.read("src/b.txt"), world.read("src/c.txt")];
    words.sort();
    assert_eq!(words, ["other", "same"]);
    assert_eq!(ended.count("review"), 3);
}

#[test]
fn work_that_stays_broken_when_combined_is_left_out() {
    static MEETING: Meeting = Meeting::new();
    let mut world = two(|c| {
        MEETING.meet(2)?;
        c.put(c.find("PUT "), "same")
    });
    world.stage.check = differ;
    let steps = [
        ("one", "src/b.txt", "PUT src/b.txt", ""),
        ("two", "src/c.txt", "PUT src/c.txt", ""),
    ];
    let ended = run(&world, 2, &steps);
    assert_eq!(ended.result, Err("1 of 2 tasks were not finished".into()));
    assert_eq!(ended.status.lines().count(), 1, "{}", ended.status);
}

#[test]
fn trouble_in_one_task_stops_only_that_task() {
    // An agent that fails is replaced; a crash of the balancer itself ends the task.
    let failures: [(Act, std::result::Result<(), String>, &str); 2] = [
        (USELESS, Ok(()), "?? src/b.txt\n?? src/c.txt\n"),
        (
            |_| panic!("on purpose"),
            Err("1 of 2 tasks were not finished".into()),
            "?? src/c.txt\n",
        ),
    ];
    for (failure, result, status) in failures {
        let world = World::new()
            .agent("ann", "medium", 0.9, [failure, YES, USELESS])
            .agent("rob", "medium", 0.6, [OBEY, YES, USELESS])
            .agent("jo", "medium", 0.3, [OBEY, YES, USELESS]);
        let ended = run(&world, 2, &[ONE, TWO]);
        assert_eq!(ended.result, result);
        assert_eq!(ended.status, status);
    }
}

#[test]
fn approved_work_is_kept_when_the_project_changes_meanwhile() {
    static REPO: Mutex<Option<PathBuf>> = Mutex::new(None);
    let world = two(|c| {
        let repo = REPO.lock().unwrap().clone().unwrap();
        fs::write(repo.join("src/mine.txt"), "mine")?;
        OBEY(c)
    });
    *REPO.lock().unwrap() = Some(world.path("repo"));
    let ended = run(&world, 2, &[ONE]);
    let error = ended.result.unwrap_err();
    assert!(error.contains("approved, but not applied"), "{error}");
    assert_eq!(ended.status, "?? src/mine.txt\n");
    assert_eq!(world.record()["applied"], false);
    let patch = ended.kept.iter().find(|p| p.ends_with("change.patch"));
    assert!(fs::read_to_string(patch.unwrap()).unwrap().contains("+1"));
}

#[test]
fn too_few_agents_stop_the_plan_instead_of_hanging() {
    let world = World::new().agent("ann", "medium", 0.9, [OBEY, YES, USELESS]);
    let ended = run(&world, 2, &[ONE, TWO]);
    ended.stopped("2 of 2 tasks were not finished");
    let why = &world.record()["tasks"][1]["stopped"];
    assert_eq!(*why, "no author with enough reviewers is available");
}

#[test]
fn an_agent_does_one_thing_at_a_time() {
    let slow: Act = |c| {
        std::thread::sleep(Duration::from_millis(100));
        if c.prompt.starts_with("Your job: author") {
            OBEY(c)
        } else {
            c.approve()
        }
    };
    let world = World::new()
        .agent("ann", "medium", 0.9, [slow, slow, USELESS])
        .agent("rob", "medium", 0.6, [slow, slow, USELESS])
        .agent("jo", "medium", 0.3, [slow, slow, USELESS]);
    let three = ("three", "src/d.txt", "PUT src/d.txt 3", "");
    let ended = run(&world, 3, &[ONE, TWO, three]);
    assert_eq!(ended.result, Ok(()));
    assert_eq!((ended.count("write"), ended.count("review")), (3, 3));
}
