# multi-code-agent-arah

A system for running several coding agents in parallel while forcing every change through review before it reaches `main`. It is built on [Arah Agent](https://github.com/Hazqeel09/arah-agent)'s swarm mode.

**Status:** planning (started 2026-12-05). No code yet.

## How it works

1. A **planner** splits a request into small tasks. Each task has acceptance criteria, the files it may touch and the tests that prove it.
2. **2 to 4 author agents** work in parallel, each in its own git worktree with an exclusive lease on its files.
3. Every change passes **four review gates**:
   - **Gate 1:** host-run tests, lint, type check and secret scan.
   - **Gate 2:** a read-only verifier agent from a different model family than the author.
   - **Gate 3:** an integrator script that merges approved diffs, runs the full suite and opens a PR.
   - **Gate 4:** GitHub branch protection that requires green CI and a human approval.

It runs in WSL2 on Windows, because Arah Agent's daemon uses Unix sockets.

See [docs/PLAN.md](docs/PLAN.md) for the full plan: architecture, agent roles, gates, phases and risks.
