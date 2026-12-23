//! Things that go wrong while a run is going.

use std::sync::atomic::{AtomicU32, Ordering};

use super::parallel::{OBEY, ONE, TWO, run as run_plan};
use super::*;

fn events(task: &Value) -> Vec<&str> {
    let history = task["history"].as_array().unwrap();
    history
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect()
}

/// Three agents who can all write and review.
fn three(first: Act) -> World {
    World::new()
        .agent("ann", "medium", 0.9, [first, YES, USELESS])
        .agent("rob", "medium", 0.6, [OBEY, YES, USELESS])
        .agent("jo", "medium", 0.3, [OBEY, YES, USELESS])
}

/// The folder of the only run.
fn run_folder(state: &Path) -> PathBuf {
    let mut runs = fs::read_dir(state.join("runs")).unwrap();
    runs.next().unwrap().unwrap().path()
}

#[test]
fn an_author_that_fails_in_a_plan_is_replaced_and_not_picked_again() {
    let world = three(USELESS);
    let last = ("three", "src/d.txt", "PUT src/d.txt 3", "");
    let ended = run_plan(&world, 1, &[ONE, TWO, last]);
    assert_eq!(ended.result, Ok(()));
    let by_ann = |a: &&(String, String)| a.1 == "ann";
    assert_eq!(ended.asked.iter().filter(by_ann).count(), 1);
    assert_eq!(events(&world.record()["tasks"][0])[0], "replaced");
}

#[test]
fn an_agent_whose_lock_test_fails_is_left_out() {
    for broken in ["ann", "rob"] {
        let mut world = World::new()
            .agent("ann", "medium", 0.9, [GOOD, YES, USELESS])
            .agent("rob", "medium", 0.6, [GOOD, YES, USELESS])
            .agent("jo", "medium", 0.3, [GOOD, YES, USELESS]);
        world.stage.broken = Some(broken);
        let ended = world.run();
        ended.approved();
        assert!(ended.asked.iter().all(|(_, name)| name != broken));
        let task = &world.record()["tasks"][0];
        assert_eq!(task["history"][0]["agent"], broken);
    }
}

#[test]
fn a_substitute_whose_lock_test_fails_is_skipped() {
    let mut world = World::new()
        .author(GOOD)
        .agent("rob", "medium", 0.6, [USELESS, USELESS, USELESS])
        .agent("cy", "medium", 0.5, [USELESS, YES, USELESS])
        .agent("jo", "medium", 0.3, [USELESS, YES, USELESS]);
    world.stage.broken = Some("cy");
    world.run().approved();
    let task = &world.record()["tasks"][0];
    assert_eq!(task["approval"]["approved_by"][0]["name"], "jo");
}

#[test]
fn another_judge_takes_over_when_a_judge_fails() {
    for bad in [USELESS, |_: &Call| Ok("hm".into())] {
        let world = World::new()
            .author(STUBBORN)
            .reviewer(NO)
            .agent("jo", "high", 0.4, [USELESS, USELESS, bad])
            .agent("cy", "high", 0.3, [USELESS, USELESS, FOR_AUTHOR]);
        world.run().approved();
        let task = &world.record()["tasks"][0];
        assert_eq!(
            events(task),
            ["submitted", "rejected", "disputed", "replaced", "ruled"]
        );
        assert_eq!(task["history"][3]["agent"], "jo");
        assert_eq!(task["approval"]["overruled"][0]["judge"]["name"], "cy");
    }
}

#[test]
fn when_every_judge_fails_the_user_decides() {
    let world = World::new().author(STUBBORN).reviewer(NO).judge(USELESS);
    let ended = world.run();
    ended.stopped("needs your decision");
    ended.stopped("jo");
    ended.stopped("crashed");
    assert!(ended.kept("unapproved.patch"));
}

#[test]
fn an_answer_that_cannot_be_kept_still_counts() {
    static STATE: Mutex<Option<PathBuf>> = Mutex::new(None);
    let world = World::new().reviewer(YES).author(|c| {
        let state = STATE.lock().unwrap().clone().unwrap();
        // A folder in the way of the file.
        fs::create_dir(run_folder(&state).join("01-write-ann.txt"))?;
        GOOD(c)
    });
    *STATE.lock().unwrap() = Some(world.path("state"));
    world.run().approved();
}

#[test]
fn work_is_saved_before_anyone_reviews_it() {
    static STATE: Mutex<Option<PathBuf>> = Mutex::new(None);
    let world = World::new().author(GOOD).reviewer(|c| {
        let state = STATE.lock().unwrap().clone().unwrap();
        let patch = fs::read_to_string(run_folder(&state).join("unapproved.patch"))?;
        assert!(patch.contains("+hello world"));
        c.approve()
    });
    *STATE.lock().unwrap() = Some(world.path("state"));
    let ended = world.run();
    ended.approved();
    assert!(ended.kept("change.patch") && !ended.kept("unapproved.patch"));
}

#[test]
fn an_author_that_does_nothing_is_replaced() {
    static ASKED: AtomicU32 = AtomicU32::new(0);
    let idle: Act = |_| {
        ASKED.fetch_add(1, Ordering::SeqCst);
        Ok("You have reached your limit.".into())
    };
    let world = World::new()
        .agent("ann", "medium", 0.9, [idle, YES, USELESS])
        .agent("rob", "medium", 0.6, [GOOD, YES, USELESS])
        .agent("jo", "medium", 0.3, [GOOD, YES, USELESS]);
    world.run().approved();
    assert_eq!(world.record()["tasks"][0]["author"]["name"], "rob");
    assert_eq!(ASKED.load(Ordering::SeqCst), 2);
}

#[test]
fn an_agent_is_asked_again_when_the_connection_returns() {
    static DROPPED: AtomicU32 = AtomicU32::new(0);
    let once: Act = |c| {
        assert!(!c.tree.join("src/b.txt").exists());
        match DROPPED.fetch_add(1, Ordering::SeqCst) {
            0 => HALFWAY(c),
            _ => GOOD(c),
        }
    };
    let mut world = World::new().author(once).reviewer(YES);
    world.stage.connections = Mutex::new(vec![Connection::Restored]);
    world.run().approved();
    assert_eq!(
        events(&world.record()["tasks"][0]),
        ["submitted", "approved"]
    );
}

#[test]
fn a_lost_connection_stops_the_task_without_blaming_anyone() {
    // The author is cut off, or the reviewer is after the work was handed in.
    for (write, saved) in [(USELESS, false), (GOOD, true)] {
        let mut world = World::new().author(write).reviewer(USELESS).agent(
            "cy",
            "medium",
            0.5,
            [GOOD, YES, USELESS],
        );
        world.stage.connections = Mutex::new(vec![Connection::Lost]);
        let ended = world.run();
        ended.stopped("connection was lost");
        assert_eq!(ended.asked.iter().filter(|a| a.1 == "cy").count(), 0);
        assert_eq!(ended.kept("unapproved.patch"), saved);
    }
}

#[test]
fn a_connection_that_keeps_dropping_does_not_go_on_forever() {
    let mut world = World::new().author(USELESS).reviewer(YES);
    world.stage.connections = Mutex::new(vec![Connection::Restored; 50]);
    let ended = world.run();
    ended.stopped("crashed");
    assert_eq!(ended.count("write"), 4);
}

/// Does what it is told, or nothing if that is already done.
const NOTHING_TO_DO: Act = |c| match c.find("PUT ") {
    "" => Ok("This is already done.".into()),
    _ => OBEY(c),
};

#[test]
fn a_task_that_is_already_done_does_not_use_up_the_agents() {
    let mut world = World::new();
    for (name, left) in [("ann", 0.9), ("rob", 0.6), ("jo", 0.3)] {
        world = world.agent(name, "medium", left, [NOTHING_TO_DO, YES, USELESS]);
    }
    let done = ("done", "src/x.txt", "g", "");
    let ended = run_plan(&world, 1, &[done, ONE, TWO]);
    assert_eq!(ended.result, Err("1 of 3 tasks were not finished".into()));
    assert_eq!(ended.status, "?? src/b.txt\n?? src/c.txt\n");
    let why = world.record()["tasks"][0]["stopped"].to_string();
    assert!(why.contains("may already be done"), "{why}");
    // Two authors, twice each, and one for each of the other tasks.
    assert_eq!(ended.count("write"), 6);
}

#[test]
fn an_exam_stops_when_the_connection_is_lost() {
    let mut world = World::new().reviewer(USELESS);
    world.stage.connections = Mutex::new(vec![Connection::Lost]);
    let cases = balancer::exam::cases().unwrap();
    let ended = world.with(|config, store, _| {
        run::examine(&world.stage, config, store, "rob", &cases).map(|_| ())
    });
    ended.stopped("connection was lost");
    assert_eq!(ended.count("review"), 1);
}

#[test]
fn a_replaced_reviewer_is_always_in_the_record() {
    // The change turns out riskier than the task said, so a reviewer is added late.
    let mut world = World::new()
        .author(|c| {
            c.put("src/auth.txt", "x\n")?;
            GOOD(c)
        })
        .agent("rob", "high", 0.8, [USELESS, YES, USELESS])
        .agent("cy", "medium", 0.5, [USELESS, YES, USELESS])
        .agent("jo", "medium", 0.3, [USELESS, YES, USELESS]);
    world.stage.broken = Some("cy");
    let ended = world.run();
    assert_eq!(ended.result, Ok(()));
    let task = &world.record()["tasks"][0];
    assert_eq!(events(task)[0], "replaced");
    assert_eq!(task["history"][0]["agent"], "cy");
}
