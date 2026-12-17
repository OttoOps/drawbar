---
status: accepted
date: 2026-12-16
---

# Retry a busy offload once on another sandbox, and never fall back to a busy desktop

This supersedes, for runs that offloaded because the machine was busy, ADR
0012's rule that a run boat cannot start runs locally, and ADR 0019's fallback
to the local queue (its acquire step 5 and its failure before cargo starts).
Runs with `offload=always` keep that fallback. The rest of ADR 0012 and ADR
0019 stands.

## Context and problem statement

Under `offload=auto`, a `cargo test`, `nextest` or `clippy` run from an agent
session leaves the desktop only when `contention` says the desktop is busy.
When boat failed before cargo started, `route_offload` printed
`boat run failed before cargo started; running locally` and queued the run on
the desktop: a full build on the machine at the moment cargo-lane had judged
it too busy for one. In one day, 19 runs that offloaded for reasons such as
`load 26.64 on 16 CPUs` and `5 other cargo runs in cargo-lane.slice` fell
back locally after a pool sync failure, while the load stayed in the 20s and
passed 30.

What should a run that left a busy desktop do when boat cannot serve it?

## Decision drivers

- A run that left because the desktop was busy must not land on it while it
  is still busy.
- Many failures before cargo starts belong to one sandbox, such as a slot
  whose sync fails or a create that never gets ready, so another sandbox can
  often serve the run.
- An agent must be able to tell "not here, not now" from a failed build. The
  docs already give exit 75 that meaning.
- A retry must not spend a second wait or start when boat had no sandbox to
  give.
- Every step stays explainable from `decisions.jsonl` and `runs.jsonl`.

## Considered options

1. Retry once on another sandbox when the failure came from a sandbox, then
   check contention again with the repository's thresholds: run locally only
   if it has cleared, and otherwise exit 75.
2. Keep the local fallback.
3. Exit 75 at the first failure, with no retry.
4. Retry until boat serves the run or a deadline passes.

## Decision outcome

Chosen: option 1, because it keeps the desktop out of a run it was too busy
for, gives a one-sandbox failure a second chance, and costs one more attempt
at most.

- `boat-cargo` adds `retry` to its infra marker when boat failed on a sandbox
  it was listing, starting, resuming or using, `sandbox <id>` when boat
  reported the sandbox's id, and `slot <name>` for a pool slot. A failure
  before boat had a sandbox to give (every slot busy for `pool_wait`, no start
  above the reserve, `rate_limited`, `limit_reached` or `no_ready_machine`
  from a pool resume or create, `boat limits` failing or refusing a start, the
  start lock held, missing tools, a tree that cannot be packed) carries no
  `retry`. A one-shot sandbox that does not start is retried whatever the
  error.
- `route_offload` retries such a failure once. A pool retry passes the failed
  sandbox's id as `CARGO_LANE_AVOID_SANDBOX` and its slot's name as
  `CARGO_LANE_AVOID_SLOT`, and the pool leaves any sandbox with that id or
  listed under that name out of the slots it chooses from, so the retry
  cannot take it even when its delete failed or boat never reported its id. A one-shot retry starts a new sandbox, as every
  one-shot run does.
- When boat still cannot serve the run, `route_offload` runs `contention`
  again with the repository's thresholds. If the machine is no longer busy,
  the run takes a local slot. Otherwise it exits 75 without starting cargo,
  naming the boat failure and what keeps the machine busy.
- With `pool=off`, a run boat cannot start a sandbox for at all is not
  retried and goes straight to that check.
- `offload=always` keeps the fallback to the local queue.
- `decisions.jsonl` records `"decision":"retry"` (the failure as `reason`,
  the failed slot as `sandbox`, the failed sandbox's id as `sandbox_id`) and the final route: `offload`, `local`,
  or `"decision":"busy"` (the contention as `reason`, the last failure as
  `boat_failure`). The completion record keeps `boat_failure`, `stderr_tail`,
  `slot_start` and `slot_end` from a single attempt, and has the outcome
  `busy` when the run exits 75.

### Consequences

- The desktop no longer takes a build cargo-lane judged it too busy for while
  it stays busy.
- Agents see exit 75 more often while boat fails. A repository whose
  thresholds are `:0:0`, such as Inspan's, is busy on every check, so its runs
  exit 75 whenever boat cannot serve them, for example once the day's starts
  fall to `pool_start_reserve`. Revisit if that keeps agents from testing for
  long stretches.
- A retry can wait up to another `pool_wait` when every other slot is held.

## Pros and cons of the other options

### Keep the local fallback

- Good, because every run ends with a cargo result.
- Bad, because it puts full builds on a desktop already at a load of 20 to 30,
  the case the thresholds exist to prevent.

### Exit 75 at the first failure

- Good, because it is the smallest change.
- Bad, because one bad slot becomes an exit the agent has to handle, when the
  next slot would usually have served the run.

### Retry until a deadline

- Good, because agents see fewer exits.
- Bad, because a boat outage spends several starts and minutes per run, and
  the agent learns of it late.
