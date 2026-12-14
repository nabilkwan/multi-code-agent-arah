# Multi-code-agent-arah

The balancer shares coding tasks between AI agents and lets only reviewed work reach the user's project.

## Language

**Agent**:
A coding tool the balancer can start, such as Claude, Antigravity or Kiro.
_Avoid_: model, bot

**Family**:
The maker of the model an agent uses. Two agents from different families are independent.
_Avoid_: vendor, provider

**Level**:
How far an agent is trusted: low, medium or high. A new agent starts at low until it passes the exam.
_Avoid_: rank, score

**Task**:
One piece of work with a goal, criteria and the files it may change.
_Avoid_: job, ticket

**Run**:
One use of the balancer to do a task or a plan of several tasks.
_Avoid_: session

**Author**:
The agent that writes a task's change.

**Reviewer**:
An agent that approves or rejects another agent's change.

**Judge**:
A high-level agent from another family than the author that settles a dispute between the author and a reviewer.

**Approval**:
The statement that an exact change may become part of the result, and who stands behind it.
_Avoid_: sign-off

**Landed**:
Said of an approved change that has become part of the run's result.
_Avoid_: merged

**Integrator**:
The program that turns a run's approved work into a pull request, so that a person decides whether it reaches the main branch.
_Avoid_: merger, bot

**Run record**:
The account of a run: who wrote, approved, rejected or judged each task, why any of them stopped, and how much of each agent's credits the run used.
_Avoid_: log, report

**Overruled rejection**:
A rejection that a judge set aside because the author was right.
_Avoid_: false positive

**Miss**:
Approved work that the user closed, or changed before merging, so the reviewers who approved it missed something.
_Avoid_: false negative
