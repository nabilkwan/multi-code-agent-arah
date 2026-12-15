//! What `integrator sync` does with the balancer's runs folder.

use integrator::forge::State;
use integrator::temp::TempDir;
use integrator::track::{self, Tracked};

/// A closure for runs with nothing to ask about.
fn unasked() -> impl Fn(&Tracked) -> anyhow::Result<State> {
    |_| unreachable!("nothing was tracked")
}

#[test]
fn no_runs_folder_means_no_pull_requests() {
    let temp = TempDir::new().unwrap();
    let runs = temp.path().join("runs");

    let all = track::sync(&runs, &unasked()).unwrap();

    assert!(all.is_empty(), "{all:?}");
    assert!(!runs.exists(), "sync created {}", runs.display());
}

#[test]
fn a_runs_folder_that_cannot_be_read_is_an_error_that_names_it() {
    let temp = TempDir::new().unwrap();
    let runs = temp.path().join("runs");
    std::fs::write(&runs, "not a folder").unwrap();

    let err = track::sync(&runs, &unasked()).unwrap_err();

    assert!(
        err.to_string().contains(&runs.display().to_string()),
        "{err:#}"
    );
    assert!(runs.is_file(), "sync changed the runs path");
}
