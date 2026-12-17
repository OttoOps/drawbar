---
status: accepted
date: 2026-12-16
---

# Keep `CARGO_LANE=off` runs in the slice, and name the uncapped bypass

This supersedes two parts of ADR 0034: the decision driver that kept
`CARGO_LANE=off` fast and fail-open, and its rule that `off` hands the call
straight to the real `cargo` with only a `bypass` record. It also records a
local mode beside the line in ADR 0012 that says "`CARGO_LANE=off` turns it
off". The rest of ADR 0012 and ADR 0034 stand.

## Context and problem statement

ADR 0012 gave `bin/cargo` one switch, `CARGO_LANE=off`, which handed every call
straight to the real `cargo`. ADR 0034 opened with two agents that reran a
failed offloaded test with it on 2026-12-09, outside `cargo-lane.slice`, and
drove the desktop to a load of about 30 on 16 cores. It kept `off` fast and
fail-open and only logged each use.

Agents kept using it. In the day before this ADR, `decisions.jsonl` logged 100
`CARGO_LANE=off` bypasses from 13 agent worktrees across two repositories: 74
`test`, 23 `clippy`, 2 `build` and 1 `check`. The load of 30 came back. Each
bypass was a full-width build outside the slice, with no CPU quota and no
memory cap. An agent that sets the switch mostly wants to keep a test off boat,
because the test needs a local service or a file outside the worktree, and it
gets an uncapped build along with that.

How can a run stay on this machine and still run inside the slice?

## Decision drivers

- A test that needs this machine has to be able to stay here.
- Every agent build on this machine runs in `cargo-lane.slice`, including the
  runs that opt out of boat, which is the first driver of ADR 0012.
- Agents already type `CARGO_LANE=off`, and agent guidance outside this
  repository names it, so the fix has to work before every agent learns a new
  name.
- Debugging the shim still needs a way to reach the real `cargo` with nothing
  in between.
- `decisions.jsonl` shows how often each mode is used.

## Considered options

1. `CARGO_LANE=local`, with `off` as the same mode, keeps the run on this
   machine through the normal local path in the slice, and `CARGO_LANE=bypass`
   keeps the uncapped pass-through.
2. Keep `off` as the uncapped pass-through, and add `local` beside it.
3. Remove the bypass.
4. Leave `off` as it is, and refuse it in agent sessions.

## Decision outcome

Chosen: option 1, because it puts the 100 runs a day back in the slice without
waiting for every agent's guidance to change, and it keeps a bypass under a
name nobody types out of habit.

- `CARGO_LANE=local` and `CARGO_LANE=off` never send a run to boat, and
  otherwise route it as any local run:
  - `test`, `nextest` and `clippy` take a local slot and run as a scope in
    `cargo-lane.slice`. A run that finds every slot taken waits up to
    `local_slot_wait`, then exits 75. `decisions.jsonl` records the run as
    `local` with the reason `CARGO_LANE=local` or `CARGO_LANE=off`.
  - A run that stays local without a slot today keeps that path and its own
    reason. That covers `offload=off`, a call from outside an agent session
    while `offload` is not `always`, and the IDE-style flags.
  - `mutants` goes to the local mutants lane, as it does when boat cannot
    grade it, and `decisions.jsonl` records it as `local-lane` with the same
    reason. It reuses a cached result only when the local lane graded it, so a
    retry never returns boat's grading of a test that needs this machine. A run
    over the cost cap and over `mutants_local_hard_max` is still refused.
  - `build`, `check` and the other subcommands that build run in the slice as
    before, and now record the decision `local` with the reason, so each gets a
    completion record in `runs.jsonl`.
  - Light subcommands such as `metadata`, `fmt` and `run` pass straight
    through as before, with no record.
- `CARGO_LANE=bypass` runs the real `cargo` directly, outside the slice, and
  records `"decision":"bypass"` with the reason `CARGO_LANE=bypass`, as `off`
  did under ADR 0034.
- A nested call, which sees `CARGO_LANE_ACTIVE`, still runs the real `cargo`
  directly and records a bypass. When `CARGO_LANE` is also `off`, `local` or
  `bypass`, the reason names both variables, as in
  `CARGO_LANE=local,CARGO_LANE_ACTIVE`.
- Any other value of `CARGO_LANE` routes as if it were unset.
- The message for a test that goes to boat names `CARGO_LANE=local` for a test
  that needs this machine.

### Consequences

- An agent that sets `CARGO_LANE=off` out of habit now builds under the
  slice's memory cap and CPU quota, and waits for a slot when two local runs
  already hold them.
- `decisions.jsonl` keeps the two intents apart. A `local` decision with a
  `CARGO_LANE` reason means the caller kept the run here, and a `bypass` with
  `CARGO_LANE=bypass` means the caller skipped the shim.
- A `CARGO_LANE=off` test that used to start at once can wait up to
  `local_slot_wait`, 1800 s by default, for a slot, or exit 75.
- `CARGO_LANE=bypass` is as uncapped as `off` was. Its name only makes it
  harder to type by habit, and `cargo-lane status` and `cargo-lane runs` count
  each use.
- Revisit `off` once the agent guidance names `local`. If `off` is dropped,
  an old `off` routes as if unset, and that can send the run to boat.

## Pros and cons of the other options

### Keep `off` uncapped, and add `local` beside it

- Good, because nothing changes for someone who debugs the shim with `off`.
- Bad, because the load stays until every agent and every copy of the
  guidance learns the new name, and the uncapped path stays one habitual word
  away.

### Remove the bypass

- Good, because no environment variable takes a build out of the slice.
- Bad, because the real `cargo` stays reachable by its path, such as
  `~/.cargo/bin/cargo`, and that path leaves no record at all.
- Bad, because a broken shim is the time a bypass is most needed.

### Refuse `off` in agent sessions

- Good, because an agent cannot leave the slice through the variable.
- Bad, because the run fails instead of staying here, so the agent loses what
  it asked for and is likely to call `~/.cargo/bin/cargo`, which leaves the
  slice with no record.
