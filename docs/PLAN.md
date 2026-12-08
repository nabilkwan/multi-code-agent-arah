# Multi-agent coding with enforced review (with Arah Agent): plan

As of 2026-12-07.

## Recommendation in brief

Build a small Rust **credit balancer** that gives each task to the agent with the most credits to spare, and keep every change behind review gates. Use Arah Agent's swarm only when one provider does all the work, because v0.5.2 cannot mix providers in one swarm.

- **Balance by pace, not by raw credits.** The balancer compares each agent's remaining credits with the time left until they reset, and keeps a reserve for reviews and fixes.
- **Enforce review outside the prompt:** host-run checks (tests, lint, types, secret scan), an integrator that refuses unapproved diffs, and GitHub branch protection (required checks plus human approval on `main`).
- **Make the reviewer a different agent and model family from the author,** so one model's blind spots are not approved by itself.
- **Run it in WSL2 on Windows.** The agent CLIs are installed there, and Arah Agent's daemon uses Unix sockets.
- **Start small:** show usage and recommend an agent first. Run one author and one reviewer next, then several authors once the gates have caught real mistakes.

This suits projects that split into separate parts, such as a frontend, a backend and tests. A small change to a few connected files is cheaper with one agent.

## What Arah Agent gives us

Arah itself is a PyTorch library for editing model weights; the part that matters here is [Arah Agent](https://github.com/Hazqeel09/arah-agent), its Rust agent harness. These are the relevant features, as its README describes them.

| Feature | What it does | How it could help |
| --- | --- | --- |
| Swarm (`arah-agent swarm`) | Up to 6 Author workers, each in its own git worktree; a shared `board.jsonl` blackboard and a SQLite task DAG; exclusive file leases | Parallel coding on one task, without agents overwriting each other |
| Author / Verifier split | Authors finish as `FinishedUnverified` with a host-computed receipt of their diff; only a read-only Verifier's approval lets it merge | First review gate, enforced by the host, not the prompt |
| `swarm.protocol_guard` | Blocks authors spawning sub-agents, read-only workers writing, and escapes from worktrees or leases | Stops an agent from routing around the reviewer |
| Agent supervisor (`arah-agent agent`) | Starts and watches Claude Code, Codex, OpenCode and other CLIs; states idle, working, blocked, done | Mix models: one family authors, another reviews |
| Budgets and `/goal` | `--budget-usd` cap per swarm; long goals survive crashes and pause when stalled | Cost control and resumable overnight runs |
| Web console (`arah-agent daemon`) | Encrypted local console with Swarm Board, diffs and one-click decision gates | Human review and merge screen |
| Plugins and MCP | Custom JSON-RPC plugins in Python, TS or Rust; `setup-mcp claude` exposes the tools inside Claude Code | Add our own gates as tools without forking |

Reading the v0.5.2 source (not yet running it) showed four limits for a mix of subscription CLIs:

- **One provider per swarm.** A worker can override the model name, but not the provider, so Antigravity, Kiro and OpenCode cannot share a swarm.
- **Edits are all or nothing.** Edit requests from subscription CLIs are rejected unless `ARAH_BYOS_ALLOW_WRITES=1`, which then approves every request, including the verifier's.
- **Isolation looks incomplete.** These CLIs appear to start in the main checkout instead of the worker's worktree. Phase 0 checks this.
- **The budget cap has nothing to count.** Token usage is recorded as zero for these CLIs, so `--budget-usd` does not limit them.

Also not a fit: its Lean 4 proofs and Demotic science tools target ML research, so use the `arah-agent-bare` profile.

Sources: [Arah page](https://kucinglabs.com/arah), [Arah Agent README](https://github.com/Hazqeel09/arah-agent), [ARCHITECTURE.md](https://github.com/Hazqeel09/arah-agent/blob/main/docs/ARCHITECTURE.md).

## Architecture

The credit balancer is the control plane: it picks the agents and starts them. The gates behind it decide what can merge.

```mermaid
flowchart TD
    You["You: a feature request"] --> Planner["Planner: small tasks with tests"]
    Planner --> Tasks["Task list: each task owns its files"]
    Tasks --> Bal["Credit balancer (Rust): picks an author and a different reviewer"]
    Usage["Usage readers: Claude, Antigravity, Kiro, OpenCode"] --> Bal
    Bal --> Author["Author (own git worktree)"]
    Author --> G1["Gate 1: host checks (tests, lint, type check, secret scan)"]
    G1 -- fail --> Author
    G1 -- pass --> G2["Gate 2: reviewer (different agent, read-only)"]
    G2 -- reject with findings --> Author
    G2 -- approved --> G3["Gate 3: integrator script (merge, full suite, open PR)"]
    G3 -- PR opened --> G4["Gate 4: GitHub branch protection (green CI + human approval)"]
    G4 --> Main["main"]
    Author -. credits used .-> Log["Usage log"]
    G2 -. credits used .-> Log
    Log -.-> Bal
```

Several authors can run at once, each in its own worktree. Only Gate 4 can touch `main`.

## Credit balancer

The goal is to use each agent's credits evenly until that agent's own reset date, with some kept in reserve. It is not to have every agent run out together, because nobody would be left to review or fix the last task.

### How it picks an agent

1. **Filter.** Keep the agents that can do the role and are allowed to see the project's code.
2. **Separate author and reviewer.** Pick both before the task starts, so there is always a reviewer with credits.
3. **Keep a reserve.** Skip agents below 15% remaining, except for reviews and fixes.
4. **Score by pace** and pick the highest. A tie goes to the agent used least recently.

   `score = % credits left / % time left until reset`

   Time left is never counted as less than 5%, so a reset that is minutes away does not distort the score.

| Example agent | Credits left | Time left until reset | Score |
| --- | --- | --- | --- |
| A | 60% | 30% | **2.0 (picked)** |
| B | 50% | 50% | 1.0 |
| C | 20% | 60% | 0.33 |

If no agent qualifies, the balancer stops and says when the next reset is.

### Agents with more than one limit

- **Limits that apply together** (such as session and weekly): use the lowest score, and apply the reserve to the lowest remaining percentage.
- **Pools spent one after another** (such as bonus credits, then plan credits): score the pool most at risk of expiring unused, and apply the reserve to the total.

An agent's score is multiplied by its `weight` in the config (1 by default), so an agent with a larger allowance can take more of the work.

### Reading usage

Tested on 2026-12-07:

| Agent | Source | Output | Reliability |
| --- | --- | --- | --- |
| Antigravity | `agy --output-format json -p "/usage"` | JSON with remaining fraction and reset time | Good |
| Claude Code | `claude -p "/usage" --output-format json` | Text inside JSON, with session and weekly limits | Fair: the text must be parsed |
| Kiro | `/usage` on the interactive screen, read through `tmux` | Terminal screen | Fragile: `--no-interactive` sends `/usage` to the model as a prompt |
| OpenCode | `opencode stats` | Usage so far, not what is left | Needs a limit set in the config |

If a reading fails, the balancer uses the last saved value and shows a warning with its age. It never treats a failed reading as full credits.

### Rust layout

| Module | Job |
| --- | --- |
| `config` | Agents, roles, reserve, and any limits set by hand |
| `usage` | One reader per agent, all returning the same structure |
| `score` | Filters and scores agents; no I/O, so it is easy to unit test |
| `runner` | Starts an agent in a worktree, with a timeout |
| `store` | Saves usage readings and recent picks |
| `log` | Records usage before and after each task (Phase 2) |
| `run`, `agent`, `prompts`, `text` | Takes a task from author to approval |
| `exam` | Tests how well an agent reviews |
| `task`, `inspect`, `checks` | A task's rules, and Gate 1 |
| `review` | Gate 2: approvals, rejections and disputes |
| `workspace`, `sandbox`, `proxy`, `doctor` | The agent's copy of the project and its sandbox |

| Command | What it does |
| --- | --- |
| `balancer status` | Shows remaining credits, reset times and scores |
| `balancer pick --role review --author kiro` | Recommends an agent and says why |
| `balancer run` | Runs a task with the picked agents |
| `balancer exam` | Tests how well agents review |

Usage logs stay on the local machine and are ignored by git. They hold no account details.

## How agents split the work

Split by role first and by file second: one planner, several authors that each own a slice of files, and reviewers that can read but never write.

| Role | Count | Model (suggested) | Can write? | Job |
| --- | --- | --- | --- | --- |
| Balancer | 1 (Rust program, not an LLM) | none | Usage log only | Picks the author and reviewer for each task and starts them |
| Planner | 1 | Claude (strong model) | Plan file only | Turns a request into small tasks, each with acceptance criteria, the files it may touch, and the tests that prove it |
| Author | 1 to 4 | Picked by the balancer: Kiro, Antigravity, OpenCode or Claude Code | Its own worktree only | Implements one task, writes or updates its tests, then stops for review |
| Reviewer | 1 per author diff | Picked by the balancer: a different family from the author | No | Reviews the diff against the task's criteria; approves or sends back with findings |
| Integrator | 1 (host script, not an LLM) | none | Merges only | Lands approved diffs, runs the full suite, opens the PR |
| Human | 1 | | Approves `main` | Final review and merge on GitHub |

Rules for the planner's task list:

1. **One task, one set of files.** Each task names the files it owns, and the runner does not start two tasks that share a file at the same time.
2. **Tests in the task, not after it.** Every task states the test that proves it, so the reviewer checks against something concrete.
3. **Small diffs.** Aim for under about 300 changed lines per task; bigger diffs get split, because review quality drops with size.
4. **Shared base first.** One agent builds the folder structure and interfaces before the work is split, so the parts fit together.
5. **Dependencies are explicit.** A task that needs another's output waits for that task's approval, not just its completion.

## How review is enforced

A diff reaches `main` only after passing four gates in order, and none of them depends on an agent choosing to follow instructions.

1. **Gate 1, deterministic checks (host).** In the author's worktree, the host runs tests, linter, type check and a secret scan. A failure goes straight back to the author; the reviewer never sees a red diff.
2. **Gate 2, independent AI review.** A read-only reviewer from a different model family reviews the diff against the task's criteria. The approval is tied to a hash of the diff, so any later edit needs a new review, and the integrator refuses a diff without one.
3. **Gate 3, integration (host).** Approved diffs land on a feature branch; the full suite runs on the combined result. A conflict or failure becomes a new task for the author.
4. **Gate 4, human approval (GitHub).** The integrator opens a PR. Branch protection on `main` requires green CI and a human approving review, and the agents' token has no admin rights, so it cannot merge or bypass protection.

Three rules keep the gates honest:

- **Reviewer findings are structured.** Each finding has a severity, a file and line, and a reason; any blocking finding means rejection, so a lenient summary cannot slip a bug through.
- **Retry cap.** After 3 rejections the task stops and is flagged to the human, instead of looping and spending budget.
- **Audit trail.** The run log records who wrote, who approved and why; the PR description summarises it.

## Safeguards against a weak reviewer

A reviewer can approve bad code, or reject good code and cause a needless "fix". So one AI's opinion never decides alone.

| Safeguard | How it works |
| --- | --- |
| Skill before credits | Each agent has a skill level (low, medium, high). Reviews and normal tasks need medium; credits only choose between agents that qualify |
| Checks that are not AI | The project's checks must pass. Their rules come from the last commit, and existing tests and build settings are protected unless the user unlocks them |
| Reviewers cannot edit | Their copy of the project is read-only |
| Rejections need proof | A changed file and line, what to do, what should happen and what happens instead |
| Second opinion | The author may dispute a rejection once. A high-level agent that has not reviewed the change decides, or else the user |
| Extra review for risk | High-risk changes need two reviewers, one of them high-level, plus the user. If the author is the only high-level agent available, the two best others review. Risky files, removed tests and switched-off checks raise the risk automatically |
| Retry cap | Three rejections stop the task |

### Reviewer exam

`balancer exam` gives each agent 12 small changes to review: 8 with a known bug and 4 that are correct. A bug only counts as caught if the reviewer points at it. The exam uses the same steps as a real review.

| Level | Bugs missed (of 8) | Correct changes rejected (of 4) |
| --- | --- | --- |
| High | At most 1 | None |
| Medium | At most 2 | At most 1 |
| Low | More | More |

The exam is small and public, so it is a floor, not proof of skill. The user sets the resulting level in the config, and repeats the exam after changing a model.

### What a run can end in

- **Approved:** the checks passed and every reviewer approved. The change is left uncommitted in the project.
- **Stopped:** three rejections, three failed checks, an unusable review, an unsettled dispute, too few reviewers or an agent that crashed. The project is not changed.

The automatic risk rules look for file names and words, so they can miss things. The user still approves the final merge.

## The sandbox

Kiro's and Antigravity's own sandboxes cover only the shell commands they run, and can fall back to running without protection. So the whole agent runs inside one of ours, built on bubblewrap:

- **Files:** it sees the system, a copy of the project without git data, and its own sign-in file, read-only. The rest of the home folder is hidden.
- **Network:** it reaches only its own AI service, through a proxy with a fixed list of hosts. Local services are out of reach, and project checks get no network.
- **Windows:** WSL's channel to Windows (vsock) ignores network isolation, so a seccomp filter blocks it.

`balancer doctor` proves this for each agent. Known limits: an agent can read its own sign-in, its conversation goes to its AI provider, and memory and disk use are not fully capped.

## Phased plan

Six phases, each ending in a check you can see before the next one starts. Pilot on a low-risk side project.

| Phase | What gets built | Done when |
| --- | --- | --- |
| 0. Spike | Usage readers tried by hand (done 2026-12-07); optionally, Arah Agent with 1 worker on a toy repo, to confirm the limits above | Each agent's usage source is known |
| 1. Balancer, advice only | Rust `balancer status` and `balancer pick`; unit tests for scoring | It shows usage for every configured agent and its picks look sensible for a week |
| 2. One author, one reviewer | `balancer run`; Kiro custom agents for specific jobs, such as a read-only reviewer and a tester; planner prompt and task format; Gate 1 checks script; retry cap; the safeguards and sandbox above (built first); an exam that sets each agent's skill level | 5 real tasks done end to end, a deliberately broken diff is refused, and credit use is logged |
| 3. Parallel authors | 2 to 4 authors in worktrees; file ownership and dependencies | A multi-file feature lands from parallel authors with no lost edits |
| 4. GitHub gate | Integrator opens PRs; branch protection with required checks and human review; agent token without admin | An agent-made PR cannot merge without human approval, verified by trying |
| 5. Daily use | Run log and metrics (pass rate, rejections, credits per task) | Two weeks on real work with a trusted rejection rate and no agent running out early |

This repository holds the control plane: the balancer, planner prompts, gate scripts, integrator script and config. Nothing in it should require forking Arah Agent.

## Risks and open decisions

The biggest risk is reading usage from CLIs that can change without notice; the plan limits that with saved values, visible warnings and separate readers.

| Risk | Mitigation |
| --- | --- |
| A CLI update breaks a usage reader | One reader per agent with tests on saved sample output; fall back to the last saved value with a warning |
| A task's cost is unknown until it ends | Log usage per task to improve estimates; keep the 15% reserve |
| Free or personal plans may keep or train on submitted code | Use side projects only; no employer code, secrets or personal data; check each provider's terms and list allowed agents per project in the config |
| Splitting small tasks costs more than it saves | Use one agent for small or tightly connected changes |
| Arah Agent is v0.5.2 with one maintainer; APIs may change | Keep it optional; pin a release; the balancer, gates and integrator do not depend on it |
| Windows: daemon and supervisor use Unix sockets | Run everything in WSL2 and keep repos on the WSL filesystem |
| Claude Pro/Max sign-in is restricted in third-party harnesses (per the README) | The balancer calls the native Claude Code CLI; for Arah, use an API key or `arah-agent setup-mcp claude` |
| Reviewer rubber-stamps (same blind spots as author) | Different model family for reviewer; structured findings; Gate 1 runs regardless |
| Agents run with the user's permissions | Run in WSL2 or a container; no production credentials in the environment; agent GitHub token scoped to the repo, no admin |
| Runaway cost | Credit reserve; timeout per run; retry cap of 3; small tasks |

Open decisions:

- [ ] Which repo to pilot on
- [ ] Which agents may author, and which may review
- [ ] OpenCode's credit limit, since it does not report one
- [ ] Final project name
