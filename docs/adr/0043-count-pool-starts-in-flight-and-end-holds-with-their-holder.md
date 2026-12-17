---
status: accepted
date: 2026-12-17
---

# Count pool starts in flight, and end each hold with its holder

This settles how the machine-wide boat pool of ADR 0041 keeps its one count of
starts, how long a sandbox stays held, and what its reaper may touch. ADR 0041
decided that the pool has one count, per-class reserves and one reaper, and left
these rules open. The rest of ADR 0041, and ADR 0019, 0028, 0033 and 0042 as it
carries them, stand.

## Context and problem statement

Two pools ran on the machine before ADR 0041. cargo-lane's held its start lock,
`starts.lock`, from its `boat limits` check until boat answered the start, so
only one slot started at a time, and a second run that found the lock held was
told "another run is starting a sandbox". Its slots were held by an open `flock`
on each slot's file. The `boat` shim's agent pool held a sandbox by a lease of
fixed length.

The one pool serves both, plus mutants batches, and its interface is a command,
`drawbar pool acquire`, that returns once it hands a sandbox out. No `flock` the
command takes outlives it, so it needs another way to know who holds what. And a
start can take ten minutes, so holding one lock across it makes every class wait
on the slowest start.

How does the pool count starts, end holds, name slots and limit its reaper?

## Decision drivers

- Two acquires never spend the same start, whatever their class.
- A slow start does not block another class's start.
- A hold ends when its owner stops, without a trap on every exit path, and a
  crash leaves nothing held for long.
- A broken `boat limits` or a full day must not let any class spend starts it
  cannot see.
- The reaper never takes a sandbox someone is using.

## Considered options

1. Hold the start lock across each start, as cargo-lane did.
2. Count starts in flight in the pool's state, and hold the start lock only
   while the budget is checked and the start recorded.

## Decision outcome

Chosen: option 2, because it keeps one count without serializing starts.

- **Starts in flight.** A start takes the start lock, reads `boat limits`, and
  under the state lock checks its class's reserve against the day's remaining
  starts minus every start in flight, then records its own and lets the start
  lock go. The record is dropped when boat answers, when its owner exits, or
  after 15 minutes. A start boat has already counted may be counted twice until
  then, which errs toward refusing. A dropped record is remembered for ten
  minutes with the time it left, and a check counts every start that left after
  its own `boat limits` read began, so a start that finishes between that read
  and the check is not missed by both.
- **A mutants batch** records all of its starts at once, before its first, and
  keeps them until its holder exits, it releases its token, or 15 minutes pass,
  by which time boat counts the starts it made. It starts nothing while an
  acquire an agent waits on is waiting, which a waiter record in the state shows.
- **Fail closed.** When `boat limits` gives no answer or no daily count, no
  class starts a sandbox. `min_plan_hours` applies to every class, and a missing
  plan-hours figure counts as none left, as cargo-lane counted it.
- **Holds end with their holder.** An acquire with `--holder-pid` records that
  process by its PID and its start time from `/proc`, so a reused PID does not
  keep the hold. The hold ends when that process exits. An acquire without one
  holds by time: an agent sandbox's lease, or a cargo slot's TTL. A claim the
  pool makes for its own boat call is held by the drawbar process and freed by
  a guard when that process returns, or by the next reader when it died, and
  never by age while that process lives. A claim changes the sandbox only while
  its process still holds it. A waiting acquire is kept the same way. Each lease
  has a token, and a release by that token ends that lease and no later one.
- **Slot names carry the owner.** A cargo slot is
  `pool-cargo-<owner>--<repo>-NN`: the slug in lowercase, with `-` starting an
  escape (`--` for `/`, `-d` for `-`, `-p` for `.`, `-u` for `_`), so each name
  decodes to one slug and no two repositories share a slot name. A hash of the
  slug would have been shorter, but two slugs can share a hash. The pool
  matches slugs without regard to case, as GitHub does. A cargo acquire deletes
  only its own repository's slots.
  cargo-lane named a slot `pool-cargo-<repo>-NN` and deleted a free slot
  recorded for another owner, so a fork and its upstream deleted each other's
  warm slots. The reaper still retires stopped slots with cargo-lane's names
  by ADR 0033's rule.
- **The reaper** stops and deletes only sandboxes no one holds. Of the sandboxes
  the state does not know, it deletes stopped ones with a pool name by ADR
  0033's rule, and cargo-lane's stopped one-shot sandboxes once stopped for
  `stopped_retire_secs`, and it never stops a running one: boat's auto-stop
  ends those. It leaves a sandbox whose hold changed after its list. Before each
  stop or delete it checks that it still holds the sandbox, asks boat about it
  again, and leaves it when its name or state changed, or, before a stop, when
  its TTL was extended after the pool last saw it used.

### Consequences

- Good: a cargo slot, an agent sandbox and a mutants batch start at once, and
  the count still covers all three.
- Good: a killed agent or lane frees its sandbox at the next acquire or reap,
  with no cleanup of its own.
- Bad: the state file is written on every acquire and release, under one lock
  for the machine. Each write is small, and boat calls run outside the lock.
- Bad: a start boat has counted is counted twice for up to the length of the
  start, so a class near its reserve may be refused a start it could have had.
- Bad: a hold without a holder lasts its whole lease after its owner is gone,
  unless the owner releases it, so a caller that can name a process it lives
  in passes `--holder-pid`.
