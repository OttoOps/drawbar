---
status: accepted
date: 2026-12-08
---

# Prefer a golden create over a slower resume

This supersedes the fixed acquire order of ADR 0019, where a stopped slot is
always resumed before a new one is created. The rest of ADR 0019 stands.

## Context and problem statement

The run log (`runs.jsonl`) records, for every offloaded run, how its pool slot
was taken (`path`) and how long cargo took to start (`ready_ms`). It shows that
resuming a stopped slot is the slowest way to start: a median of 119 s and a
p90 of 464 s (8 runs), against 42 s for a slot created from the golden
snapshot (35 runs) and 15 s for a running slot (39 runs). ADR 0019 measured a
resume within 10 minutes of the stop on the same machine, and a later one on a
new machine, which is slower. A slot the reaper stopped stays stopped until a
run needs it, so most resumes are the later kind.

Both a resume and a create spend one boat start, so choosing between them
does not change the start budget.

## Decision drivers

- Take the path that starts cargo sooner, as measured on this machine, not as
  assumed.
- Spend no more starts than today, and never one below `pool_start_reserve`.
- Fall back to today's order when the data is thin or missing.

## Considered options

1. Compare recent resumes with recent golden creates from the run log, and
   create from golden when resumes are slower.
2. Retire stopped slots sooner, through a shorter `pool_stopped_retire_days`,
   so that a resume is rarely the only option.
3. Always create from golden and never resume.

## Decision outcome

Chosen: option 1.

- **Measure.** When no running slot is free and a stopped one is, read the
  repository's completion records from the last `pool_resume_window_hours`
  (168) hours that have a `ready_ms` and one of its slots as `sandbox`. Take the
  median `ready_ms` of `path` `resumed` and of `path` `golden`. The median,
  not the p90, so one slow outlier does not flip the choice.
- **Decide.** With at least `pool_resume_min_runs` (5) records of each path, a
  median for resumes above the median for golden creates, and a
  `golden-<repo>` snapshot to create from, create instead of resuming. A tie
  resumes.
- **Create.** In a free slot number first. When every number holds a stopped
  slot, delete the least recently used one and create in its number. The start
  check and its lock come before the delete, so a run that may not start a
  sandbox deletes nothing.
- **Observe.** The offload entry in `decisions.jsonl` and the run's completion
  record carry the comparison as `resume_check`, with its counts, medians,
  `choice` and `reason`.
- **Turn off.** `pool_resume_window_hours=0` keeps ADR 0019's order.

`pool_stopped_retire_days` stays 13. Retiring a slot after fewer days does
not make the resumes that remain faster: ADR 0019's slow resume already shows
after 10 minutes, long before any retirement period. With this
decision a stopped slot is replaced on demand when resumes are slower, so a
shorter period would buy nothing there, and it would delete slots in the cases
where resuming is still the better path: when resumes are faster, and when no
golden snapshot exists, where the only create left starts from `rust-base`.

### Consequences

- Good:
  - While resumes stay slower, a run that would have resumed starts about as
    fast as a golden create, and its tail drops from the resume p90 to the
    create's.
  - The choice follows the data: a faster boat resume, or a stale golden
    snapshot, turns it back on its own.
- Bad:
  - Once golden creates win, few resumes are recorded, so every
    `pool_resume_window_hours` the pool goes back to resuming until it has
    `pool_resume_min_runs` new resumes. Those runs pay the slow path to keep the
    measurement current.
  - `ready_ms` includes waits for a busy slot and packing the worktree, which
    both paths share, so the medians carry that noise.
  - The pool can hold up to `pool_max` slots, stopped ones included, where it
    used to reuse stopped slots before growing. Stopped slots cost storage,
    not starts, and the reaper retires them as before.
  - A create that fails after its stopped slot was deleted leaves that number
    empty until a later run creates it.
  - Each acquire that reaches a stopped slot reads up to 50,000 lines of the
    run log once, and asks `boat snapshots` when golden wins.

## Pros and cons of the other options

### Retire stopped slots sooner

- Good: no new logic in acquire.
- Bad: does not make the resume that still happens faster, and deletes slots
  even when resumes are the faster path.

### Always create from golden

- Good: simplest.
- Bad: throws away fast resumes if boat improves them, and has nothing to
  fall back to when the golden snapshot is missing or stale.
