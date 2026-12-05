# Multi-agent coding with enforced review (on Arah Agent): plan

As of 2026-12-05.

## Recommendation in brief

Use Arah Agent's swarm as the engine and build only a thin control plane around it. Arah Agent already runs authors in separate git worktrees and blocks any merge until a read-only Verifier approves, so the work is in planning, gates and GitHub wiring, not in orchestration.

- **Enforce review in three places that agents cannot talk their way past:** Arah's swarm protocol (author cannot merge its own diff), deterministic checks run by the host (tests, lint, types, secret scan), and GitHub branch protection (required checks plus human approval on `main`).
- **Make the reviewer a different model from the author.** For example, Codex or OpenCode authors and Claude reviews, so one model's blind spots are not approved by itself.
- **Run it in WSL2 on Windows.** Arah Agent is a Rust tool whose daemon uses Unix sockets, so Linux (WSL2) is the safe home.
- **Start small:** one author and one verifier on a single repo, then widen to a 4-worker swarm once the gates have caught real mistakes.

Arah Agent is young (v0.5.2, one maintainer), so keep the control plane loosely coupled: if Arah stalls, the gates and GitHub wiring still work with plain Claude Code workers.

## What Arah Agent gives us

Arah itself is a PyTorch library for editing model weights; the part that matters here is [Arah Agent](https://github.com/Hazqeel09/arah-agent), its Rust agent harness. These are the features this plan builds on, as its README describes them.

| Feature | What it does | How we use it |
| --- | --- | --- |
| Swarm (`arah-agent swarm`) | Up to 6 Author workers, each in its own git worktree; a shared `board.jsonl` blackboard and a SQLite task DAG; exclusive file leases | Parallel coding on one task, without agents overwriting each other |
| Author / Verifier split | Authors finish as `FinishedUnverified` with a host-computed receipt of their diff; only a read-only Verifier's approval lets it merge | First review gate, enforced by the host, not the prompt |
| `swarm.protocol_guard` | Blocks authors spawning sub-agents, read-only workers writing, and escapes from worktrees or leases | Stops an agent from routing around the reviewer |
| Agent supervisor (`arah-agent agent`) | Starts and watches Claude Code, Codex, OpenCode and other CLIs; states idle, working, blocked, done | Mix models: one family authors, another reviews |
| Budgets and `/goal` | `--budget-usd` cap per swarm; long goals survive crashes and pause when stalled | Cost control and resumable overnight runs |
| Web console (`arah-agent daemon`) | Encrypted local console with Swarm Board, diffs and one-click decision gates | Human review and merge screen |
| Plugins and MCP | Custom JSON-RPC plugins in Python, TS or Rust; `setup-mcp claude` exposes the tools inside Claude Code | Add our own gates as tools without forking |

Not a fit as-is: its Lean 4 proofs and Demotic science tools target ML research, so use the `arah-agent-bare` profile.

Sources: [Arah page](https://kucinglabs.com/arah), [Arah Agent README](https://github.com/Hazqeel09/arah-agent), [ARCHITECTURE.md](https://github.com/Hazqeel09/arah-agent/blob/main/docs/ARCHITECTURE.md).

## Architecture

The system is Arah Agent's swarm wrapped by a small control plane of our own: a planner in front, host-run gates and an integrator behind, and GitHub as the final lock.

```mermaid
flowchart TD
    You["You: a feature request"] --> Planner["Planner: small tasks with tests"]
    Planner --> DAG["Task DAG: a file lease per task"]
    subgraph Swarm["Arah Agent swarm, running in WSL2"]
        A1["Author 1 (own git worktree)"]
        A2["Author 2 (own git worktree)"]
        A3["Author 3 (own git worktree)"]
        G1["Gate 1: host checks (tests, lint, type check, secret scan)"]
        G2["Gate 2: verifier (different model, read-only)"]
        A1 --> G1
        A2 --> G1
        A3 --> G1
        G1 -- pass --> G2
        G1 -- fail --> A1
        G2 -- reject with findings --> A1
    end
    DAG --> A1
    DAG --> A2
    DAG --> A3
    G2 -- approved --> G3["Gate 3: integrator script (merge, full suite, open PR)"]
    G3 -- PR opened --> G4["Gate 4: GitHub branch protection (green CI + human approval)"]
    G4 --> Main["main"]
```

Authors work in parallel inside the swarm; anything that fails Gate 1 or is rejected at Gate 2 goes back to its author, and only Gate 4 can touch `main`.

## How agents split the work

Split by role first and by file second: one planner, several authors that each own a slice of files, and reviewers that can read but never write.

| Role | Count | Model (suggested) | Can write? | Job |
| --- | --- | --- | --- | --- |
| Planner | 1 | Claude (strong model) | Plan file only | Turns a request into small tasks, each with acceptance criteria, the files it may touch, and the tests that prove it |
| Author | 2 to 4 | Codex, OpenCode or Claude Code | Its own worktree only | Implements one task, writes or updates its tests, then stops at `FinishedUnverified` |
| Verifier | 1 per author diff | A different family from the author | No | Reviews the diff against the task's criteria; approves or sends back with findings |
| Integrator | 1 (host script, not an LLM) | none | Merges only | Lands approved diffs, runs the full suite, opens the PR |
| Human | 1 | | Approves `main` | Final review and merge on GitHub |

Rules for the planner's task list:

1. **One task, one lease.** Each task names the files it owns; Arah's exclusive file leases stop two authors editing the same file.
2. **Tests in the task, not after it.** Every task states the test that proves it, so the verifier checks against something concrete.
3. **Small diffs.** Aim for under about 300 changed lines per task; bigger diffs get split, because review quality drops with size.
4. **Dependencies in the DAG.** A task that needs another's output waits for that task's approval, not just its completion.

## How review is enforced

A diff reaches `main` only after passing four gates in order, and none of them depends on an agent choosing to follow instructions.

1. **Gate 1, deterministic checks (host).** In the author's worktree, the host runs tests, linter, type check and a secret scan. A failure goes straight back to the author; the verifier never sees a red diff.
2. **Gate 2, independent AI review (Arah Verifier).** A read-only verifier from a different model family reviews the diff against the task's criteria. Arah will not merge a `FinishedUnverified` diff without this approval, and the protocol guard stops authors from bypassing it.
3. **Gate 3, integration (host).** Approved diffs land on a feature branch; the full suite runs on the combined result. A conflict or failure becomes a new task for the author.
4. **Gate 4, human approval (GitHub).** The integrator opens a PR. Branch protection on `main` requires green CI and a human approving review, and the agents' token has no admin rights, so it cannot merge or bypass protection.

Three rules keep the gates honest:

- **Verifier findings are structured.** Each finding has a severity, a file and line, and a reason; any blocking finding means rejection, so a lenient summary cannot slip a bug through.
- **Retry cap.** After 3 rejections the task stops and is flagged to the human, instead of looping and spending budget.
- **Audit trail.** Arah's receipts and the board log record who wrote, who approved and why; the PR description links them.

## Phased plan

Five phases, each ending in a check you can see before the next one starts. Pilot on a low-risk repo you know well.

| Phase | What gets built | Done when |
| --- | --- | --- |
| 0. Spike | WSL2 Ubuntu; install Arah Agent (`arah-agent-bare`); connect one model; run `arah-agent swarm` with 1 worker on a toy repo | A swarm run finishes, and a deliberately broken diff is refused by the verifier |
| 1. One author, one reviewer | Planner prompt and task format; Gate 1 checks script; cross-model verifier (e.g. Codex authors, Claude reviews) | 5 real tasks done end to end, and the gates caught at least one real mistake |
| 2. Swarm | 3 to 4 authors with file leases; DAG dependencies; retry cap; `--budget-usd` per run | A multi-file feature lands from parallel authors with no lost edits and cost under the budget |
| 3. GitHub gate | Integrator opens PRs; branch protection with required checks and human review; agent token without admin | An agent-made PR cannot merge without human approval, verified by trying |
| 4. Daily use | Arah web console as the review screen; run log and metrics (pass rate, rejections, cost per task) | Two weeks on real work with a trusted rejection rate |

This repository holds the control plane: planner prompts, the gate scripts, the integrator script and config. Nothing in it should require forking Arah Agent.

## Risks and open decisions

The biggest risk is depending on a young, single-maintainer tool; the plan limits that by keeping our gates outside Arah.

| Risk | Mitigation |
| --- | --- |
| Arah Agent is v0.5.2 with one maintainer; APIs may change | Pin a release; keep gates and integrator as our own scripts; fallback is plain Claude Code workers plus the same gates |
| Windows: daemon and supervisor use Unix sockets | Run everything in WSL2 and keep repos on the WSL filesystem |
| Claude Pro/Max sign-in is restricted in third-party harnesses (per the README) | Use an API key for Claude inside Arah, or use `arah-agent setup-mcp claude` to call Arah from native Claude Code |
| Reviewer rubber-stamps (same blind spots as author) | Different model family for verifier; structured findings; Gate 1 runs regardless |
| Agents run with the user's permissions | Run in WSL2 or a container; no production credentials in the environment; agent GitHub token scoped to the repo, no admin |
| Runaway cost | `--budget-usd` per swarm; retry cap of 3; small tasks |

Open decisions:

- [ ] Which repo to pilot on
- [ ] Which subscriptions or API keys to connect (author family and reviewer family)
- [ ] Final project name
