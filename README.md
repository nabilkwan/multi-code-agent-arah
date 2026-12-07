# multi-code-agent-arah

A system for running several coding agents in parallel while forcing every change through review before it reaches `main`. A Rust credit balancer shares the work between agents according to the credits each has left. [Arah Agent](https://github.com/Hazqeel09/arah-agent)'s swarm mode is optional, for runs that use a single provider.

**Status:** Phase 2. The balancer can run a task with one author and its reviewers. So far this is only tested with fake agents.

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
```

If your config is from Phase 1, add a `level` to each agent, as in [config.example.toml](balancer/config.example.toml). Without one an agent counts as low.

`run` never commits. Approved work is left uncommitted in your project; otherwise the project stays as it was. What the agents said is kept in `~/.local/state/balancer`.

`check` and `run` need a committed `.balancer.toml` with the project's checks ([this project's](.balancer.toml)) and a task file ([example](docs/task.example.toml)). Checks run offline, so run `cargo fetch` after adding a Rust package.

## How it works

1. A **planner** splits a request into small tasks. Each task has acceptance criteria, the files it may touch and the tests that prove it.
2. The **credit balancer** picks an author and a different reviewer for each task, based on remaining credits and reset dates.
3. **1 to 4 author agents** work in parallel, each in its own git worktree with its own files.
4. Every change passes **four review gates**:
   - **Gate 1:** host-run tests, lint, type check and secret scan.
   - **Gate 2:** a read-only reviewer agent from a different model family than the author.
   - **Gate 3:** an integrator script that merges approved diffs, runs the full suite and opens a PR.
   - **Gate 4:** GitHub branch protection that requires green CI and a human approval.

It runs in WSL2 on Windows, where the agent CLIs are installed.

See [docs/PLAN.md](docs/PLAN.md) for the full plan: architecture, credit balancer, agent roles, gates, phases and risks.
