---
status: accepted
date: 2026-12-13
---

# Keep the fetch lease for joining worktrees

## Context and problem statement

[ADR 0037](0037-share-fetches-across-worktrees-under-a-repository-key.md)
lets worktrees share a fetch. Each joining worktree then takes the same
exclusive lease again. Waiters retry every 50 ms, often making progress
one caller per retry. With 32 linked worktrees fetching a new commit from
a local remote, the [parallel fetch benchmark](../src/bench.md#parallel-fetches-from-linked-worktrees)
measured a median round p95 of 1,499 ms from lease release to shim exit.
Git ran one fetch per round.

## Decision drivers

- Keep the exclusive lease against other processes that update refs and packs.
- Preserve every caller's eligibility, freshness and destination checks.
- Bound the work started when the fetch wakes many waiting requests.
- Let callers retry and let the daemon cache results without holding a lease.

## Considered options

1. Keep the fetch's lease for the callers that joined it.
2. Shorten the retry interval for each caller.
3. Cache a single validation of the repository for the whole burst.

## Decision outcome

Choose option 1. This supersedes ADR 0037's second lease acquisition for
callers joining a running fetch from another worktree. The repository key
already requires the same lease wait for every participant.

The lease belongs to the running fetch and its existing waiters. Once the
fetch finishes, the table removes that group before waking the waiters.
Only the result can enter the cache. A caller reusing a completed result
still acquires the lease with its own timeout.

Up to eight joining callers per fetch recheck their worktrees concurrently
on their existing threads. This bounds the extra Git processes even when
dozens of callers wake together. Git can name the four repository paths in
one `rev-parse` call. If its output lacks exactly four nonempty lines, as
when a path contains a newline, drawbard asks for each path separately.

The final checks and writes take turns. Each caller compares the refs and
shallow state, verifies the destination, lease file and working directory,
and writes its own `FETCH_HEAD` when required. Two paths can name the same
file through links, so even distinct worktrees serialize these writes.
Each caller releases its share before retrying or sending its response.
The last one releases the lock.

### Consequences

- Joined worktrees avoid repeated lock acquisition and polling. The existing
  wait for another process's lease is unchanged.
- A competing writer can wait for the whole group, including a slow caller.
  The group closes when the fetch finishes, so new requests cannot extend it.
- A busy repository still pays for one freshness check per caller.

## Pros and cons of the other options

### Shorter polling

- Keeps each lease acquisition independent.
- Repeatedly opens and tries the same lock and serializes all Git queries.

### One validation for the burst

- Saves repeated ref scans.
- Misses changes by Git processes outside the lease and differences between
  the worktrees. One caller can find new refs while another is checking its
  config.
