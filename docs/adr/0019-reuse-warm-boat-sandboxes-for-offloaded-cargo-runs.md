---
status: accepted
date: 2026-12-04
---

# Reuse warm boat sandboxes for offloaded cargo runs

## Context and problem statement

ADR-0012 runs an offloaded `cargo test`, `nextest` or `clippy` on a fresh boat
sandbox created from `golden-<repo>` and deletes it on every exit path. Each
run spends one boat start and pays for the whole path before cargo can start:

- about 6 s to ready;
- 34 s to hydrate;
- 9 s to upload the worktree;
- 81 s for the first build, because every file is touched.

On 2026-12-04 agents made 433 such runs. The $20 plan's 200 starts a day ran
out by 20:15 UTC, every later offload fell back to the desktop, and the load
average reached 84.

potto-lab ADR-0001 moved the account to the $100 plan (840 starts a day) and
set the rules for every tool that starts boat sandboxes:

- reuse before starting;
- stop after 3 minutes idle, and delete only to retire;
- budget every resume as a start;
- an auto-stop backstop on every sandbox;
- no standing floor;
- names that carry ownership;
- the interactive class starts a sandbox only while more than 60 starts
  remain today.

This ADR is how cargo-lane follows them.

Measured on one `large` sandbox from `golden-inspan` (potto-lab ADR-0001 has
the full table):

| Path | Ready | Build after a one-file change | Start? |
| --- | --- | --- | --- |
| Running, idle | 0.5 s | 15.6 s | no |
| Resumed within 10 minutes, same machine | 0.9 s | 13.0 s | no, when boat keeps the machine |
| Resumed after 10 minutes, new machine | 6.3 s | 64.5 s | yes |
| Created from the snapshot (ADR-0012) | 5.9 s, 34 s hydrated | 81 s | yes |

boat has no labels, `boat exec` does not extend the auto-stop timer, and the
timer counts from creation or the last resume.

## Decision drivers

- Starts grow with bursts, not with runs.
- A reused sandbox must never test stale code: an incremental build has to
  see every file that changed, whichever worktree the run comes from.
- A crashed desktop, reaper or agent leaves stopped sandboxes, never running
  ones, and never a sandbox that holds secrets.
- A run that boat cannot serve still runs, as in ADR-0012.

## Considered options

1. A pool of sandboxes per repository, managed by cargo-lane on the desktop.
2. One long-lived sandbox per worktree.
3. Keep one sandbox per run, forked from a saved snapshot per branch.
4. One pool shared by every repository.

## Decision outcome

Chosen: option 1.

### Pool

- **Slots.** Each repository in `offload_repos` has up to `pool_max` slots.
  Each slot is one `large` sandbox named `pool-cargo-<repo>-NN`, created from
  `golden-<repo>` with `--no-env` and `--ttl 7200`. Slots are created on
  demand, never ahead of time.
- **State.** Desktop state lives under
  `~/.local/state/cargo-lane/pool/<repo>/`:
  - `NN.lock`, held with `flock` for the whole run;
  - `NN.json`, with the sandbox id, creation time, last use, and the digest of
    the tree it last received.
  
  `boat list` is the truth for whether a sandbox exists and its state; the
  JSON only caches it.
- **Acquire.** Try each step in order, taking the most recently used slot
  first within a step:
  1. A running slot nobody holds.
  2. A stopped slot: `boat resume --ttl 7200`.
  3. A new slot, if the repository has fewer than `pool_max`.
  4. Wait up to `pool_wait` seconds for a slot to free up, checking every 5
     seconds.
  5. Fall back to the local queue from ADR-0012.
  
  Steps 2 and 3 need `boat limits --json` to show more than
  `pool_start_reserve` starts left today, and a free start this hour and this
  minute. Otherwise they are skipped.
- **Run.**
  1. `boat extend <id> --ttl 3600`, so a long suite cannot hit the timer.
  2. Upload the tarball from `cl_tar_worktree`, unchanged.
  3. Sync it into the slot, then run cargo as today.
- **Sync, replacing the blanket `touch`.** In the sandbox, cargo-lane:
  1. Unpacks the tarball into a staging directory.
  2. Hashes every file and compares the result with the manifest of the tree
     already in `~/<repo>`. A slot with no manifest, such as one fresh from
     the snapshot, hashes its tree first.
  3. Copies changed and new files in with the current time as their mtime.
  4. Deletes files the new tree does not have, never touching `target/`.
  5. Writes the new manifest.
  
  Unchanged files keep their old mtimes, so cargo rebuilds exactly what
  changed. A file that differs keeps nothing from the previous worktree,
  whatever its mtime on the desktop.
- **Release.** Record the last use and drop the lock. The slot stays running.

### Reaper

- **When.** `cargo-lane pool reap` runs every minute from
  `cargo-lane-pool.timer`.
- **What it does:**
  - Stops every running slot that nobody holds and that has been idle more
    than `pool_hot_idle` seconds (180).
  - Deletes stopped slots created more than `pool_retire_days` (7) ago, or
    stopped for more than 13 days.
  - Drops local state for sandboxes boat no longer lists.
- **Scope.** It only ever touches names that start with `pool-cargo-`.
- **If the reaper dies:** each run sets the auto-stop to an hour, so an idle
  slot stops within an hour of its last run anyway.

### Failures

- A resume that fails with `snapshot_data_expired` deletes the slot and tries
  the next.
- `rate_limited`, `limit_reached` and `no_ready_machine` skip to the next
  step of acquire.
- A failure before cargo starts marks the slot for deletion and falls back to
  the local queue with exit 75, as ADR-0012's infrastructure failures do.
- A cargo failure is the run's result, and the slot stays.

### Routing

Inspan offloads from every agent session (`OttoOps/inspan:0:0`):

- A run on a running slot takes about 3 minutes, against 125 s locally.
- That run frees all 16 desktop CPUs and about 12 GiB.

drawbar keeps `1.0:2`. Its suite takes 12 s here, so the round trip costs more
than it saves while the desktop is quiet.

### Configuration and visibility

New keys, with their defaults:

| Key | Default |
| --- | --- |
| `pool` | `auto` (`off` restores ADR-0012's one sandbox per run) |
| `pool_max` | `OttoOps/inspan:12 OttoOps/drawbar:8` |
| `pool_hot_idle` | `180` |
| `pool_ttl` | `7200` |
| `pool_retire_days` | `7` |
| `pool_start_reserve` | `60` |
| `pool_wait` | `600` |

What shows the pool at work:

- **The decisions log** records, for each offload:
  - the slot;
  - how it got it: running, resumed or created;
  - whether that spent a start;
  - how long it waited.
- **`cargo-lane pool status`** lists each slot's state, idle time and last
  use, plus today's starts used and remaining.

Mutation runs on boat keep ADR-0012's fresh sandboxes. `mutants-remote` adds
potto-lab ADR-0001's batch-class reserve: it starts a sandbox only while more
than 250 starts remain today.

### Consequences

- Good:
  - On a day like 2026-12-04, about 212 starts instead of 433, before any free
    resume within 10 minutes.
  - A run on a running slot builds in about 15 s instead of 81, and needs no
    hydration.
  - The hash-based sync makes reuse safe across worktrees and branches, and
    also speeds up a slot's first run from the snapshot.
  - A dead reaper or agent leaves at most an idle slot until its auto-stop.
- Bad:
  - More bash: slot state, locks, a reaper timer and failure paths, each
    needing tests in `tests/ci/test_cargo_lane.py`.
  - Every acquire calls `boat list`, and each start also calls `boat limits`,
    which adds about a second.
  - Hot idle costs about 14 `large` hours on a day like 2026-12-04.
  - A slot's `target/` grows across branches until it is retired after 7 days.

This supersedes ADR-0012's one sandbox per offloaded test, nextest or clippy
run. Everything else in ADR-0012 stands.

## Pros and cons of the other options

### One sandbox per worktree

- Good: perfect cache affinity, and no syncing between worktrees.
- Bad: agents create dozens of short-lived worktrees a day. Each would spend
  starts and hold a disk, and most would be used a handful of times.

### Fork per run from a saved snapshot per branch

- Good: a clean sandbox every run, with a warm `target/`.
- Bad: a fork is a start, so starts still grow with runs. Saved snapshots past
  the plan's 50 cost $0.056 a day each.

### One pool for every repository

- Good: fewer slots, because one repository's lull lends sandboxes to
  another.
- Bad: a slot that last built drawbar builds Inspan cold. With per-repository
  pools a slot's `target/` always matches its repository. Revisit if both
  pools sit half idle.
