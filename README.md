# multi-code-agent-arah

A system for running several coding agents in parallel while forcing every change through review before it reaches `main`. A Rust credit balancer shares the work between agents according to the credits each has left. [Arah Agent](https://github.com/Hazqeel09/arah-agent)'s swarm mode is optional, for runs that use a single provider.

**Status:** Phase 1. The credit balancer shows usage and recommends an agent; it does not run tasks yet.

## Use the balancer

Needs Rust, `tmux`, and the agent CLIs signed in.

```sh
cargo install --path balancer
balancer init                                  # create the config, then follow the Kiro step it prints
balancer status                                # credits, reset times and scores
balancer pick --role code                      # who should write it, and who reviews it
balancer pick --role review --author kiro      # who should review Kiro's work
```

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
