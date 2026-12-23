# multi-code-agent-arah

A system for running several coding agents in parallel while forcing every change through review before it reaches `main`. A Rust credit balancer shares the work between agents according to the credits each has left. [Arah Agent](https://github.com/Hazqeel09/arah-agent)'s swarm mode is optional, for runs that use a single provider.

**Status:** Phase 5, daily use. Phases 1 to 4 are built, and the GitHub gate was proved on a pilot repo: an agent-made pull request cannot merge without your approval.

## Use the balancer

Needs Rust, `bubblewrap`, `git`, `socat`, `tmux`, and the agent CLIs signed in.

```sh
cargo install --path balancer
balancer init                                  # create the config, then follow the Kiro step it prints
balancer status                                # credits, reset times and scores
balancer pick --role code                      # who should write it, and who reviews it
balancer pick --role review --author kiro      # who should review Kiro's work
balancer pick --role code --risk high          # risky work gets two reviewers
balancer doctor                                # prove each agent is locked in (no credits used)
balancer check task.toml                       # check uncommitted changes against a task
balancer exam                                  # show what the reviewer exam would run; --yes starts it
balancer run task.toml                         # one agent writes, others review (uses credits)
balancer parallel plan.toml                    # several agents write at once (uses credits)
balancer report --since 14d                    # how authors and reviewers did, and what it cost
```

If your config is from Phase 1, add a `level` to each agent, as in [config.example.toml](balancer/config.example.toml). Without one an agent counts as low.

`run` and `parallel` never commit. Approved work is left uncommitted in your project; everything else stays out of it. What the agents said is kept in `~/.local/state/balancer`, with a `run.json` for each run that says who wrote, approved or rejected each task, why any task stopped, and each agent's share of credits before and after the run.

**When an agent fails** (it crashes, times out, runs out of credits or does not pass its lock test), it is left out for the rest of the run, in every task. An author that changes nothing twice is only left out of that task; if a second author changes nothing either, the task stops, because it may already be done. Another author starts the task over from a clean copy, or another reviewer or judge takes over under the same rules; the run record notes each takeover. An author you chose with `--author` is not replaced. If no judge is left, the task stops and the dispute is yours to decide.

**When the internet drops**, the balancer waits up to 10 minutes and asks the same agent again. If it stays away, the task stops and nobody is blamed.

**When the balancer itself is stopped**, your project is untouched and `run.json` says which task was going and who was writing it; `balancer report` counts the run as unfinished. Work that passed the checks is already in the run's folder: `unapproved.patch` if it was still in review, `change.patch` if it was approved. There is no resume; start the run again, or apply a patch yourself with `git apply`.

`parallel` takes a plan with several tasks ([example](docs/plan.example.toml)). Tasks that might share a file take turns, and a task waits until the ones it `needs` are approved. Approved work is combined one task at a time and checked again. If a task stops, finished work is kept and the tasks that need it are skipped. `--authors` sets how many tasks run at once (1 to 4, normally 2).

`check`, `run` and `parallel` need a committed `.balancer.toml` with the project's checks ([this project's](.balancer.toml)) and a task file ([example](docs/task.example.toml)) or plan. Checks run offline, so run `cargo fetch` after adding a Rust package.

## Open a pull request with approved work

The integrator turns one run into one pull request: a commit with exactly the files the run approved, on top of the commit the run started from, opened by your GitHub App so that you can approve it. It never reads or changes your working folder, never replaces a branch, and cannot merge. Set it up once with [docs/GITHUB.md](docs/GITHUB.md).

```sh
cargo install --path integrator
integrator open ~/.local/state/balancer/runs/<run>             # show what it would open
integrator open ~/.local/state/balancer/runs/<run> --yes       # push the branch and open it
integrator sync                                                # fetch what became of open pull requests
```

If the branch was pushed but the pull request failed to open, running `open --yes` again opens it, as long as the branch holds exactly this run's work. `open --yes` keeps the pull request's number in the run's folder. `sync` asks GitHub, read-only, whether each one is still open, merged as it was, merged after someone added commits, or closed. `balancer report` then counts the last two as misses for the reviewers who approved the work; it reads only files and never contacts GitHub.

## How it works

1. A **planner** splits a request into small tasks. Each task has acceptance criteria, the files it may touch and the tests that prove it.
2. The **credit balancer** picks an author and a different reviewer for each task, based on remaining credits and reset dates.
3. **1 to 4 author agents** work in parallel, each in its own git worktree with its own files.
4. Every change passes **four review gates**:
   - **Gate 1:** host-run tests, lint, type check and secret scan.
   - **Gate 2:** read-only reviewer agents, at least one from a different model family than the author.
   - **Gate 3:** an integrator script that merges approved diffs, runs the full suite and opens a PR.
   - **Gate 4:** GitHub branch protection that requires green CI and a human approval.

It runs in WSL2 on Windows, where the agent CLIs are installed.

[GLOSSARY.md](GLOSSARY.md) explains the words used here. See [docs/PLAN.md](docs/PLAN.md) for the full plan: architecture, credit balancer, agent roles, gates, phases and risks.
