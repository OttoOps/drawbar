---
status: accepted
date: 2026-12-09
---

# Retire pool slots when the free-resume window closes

This supersedes ADR 0019's retirement periods (7 days from creation, 13 days
stopped) and its consequence that a slot's `target/` grows across branches
until then. The rest of ADR 0019, and ADR 0028, stand. potto-lab ADR-0003 sets
the same rule for every tool that pools boat sandboxes.

## Context and problem statement

On 2026-12-09 the slot `pool-cargo-inspan-06` reached 88% of its disk, 139 of
157 GB. Every worktree of a repository syncs into the same `~/<repo>` in a
slot, and the sync never touches `target/`, so a slot collects build output
from every branch that ran there. A full disk fails builds, snapshots and
`boat ssh` in that slot.

Keeping a stopped slot only pays inside boat's 10-minute window:

| Path | Start? | Ready | First build |
| --- | --- | --- | --- |
| Resume within 10 minutes, same machine | no | 0.9 s | 13.0 s |
| Resume after 10 minutes, new machine | yes | 6.3 s, then 73 s to rehydrate | 64.5 s |
| Create from `golden-<repo>` | yes | 5.9 s, then 34 s to hydrate | 81 s |

After the window a resume and a create each cost one start. The resumed slot
rehydrates its whole disk on a new machine, so a bigger `target/` makes it
slower. ADR 0028 measured the same thing from `runs.jsonl`: resumes started
cargo in a median of 119 s, golden creates in 42 s. The golden snapshot is
rebuilt daily with the dependencies built, so a create reinstalls nothing.

The decision log for 2026-12-08 and 12-09 holds 138 slot resumes: 74 within
10 minutes of the reaper's stop, 30 between 10 and 60 minutes, and 34 after
more than an hour.

## Decision drivers

- Keep the free, fast resume inside the window.
- Spend no more starts than today.
- Bound a slot's disk without a manual cleanup.

## Decision outcome

- The reaper deletes a stopped slot whose `stoppedAt` is more than
  `pool_stopped_retire` seconds ago (default 600), or whose `createdAt` is
  more than `pool_retire_age` seconds ago (default 86400). These replace
  `pool_retire_days` and `pool_stopped_retire_days`, which are now unknown
  keys and warn.
- A slot that keeps being resumed inside the window never sits stopped for
  10 minutes. To bound it within the day, the sync removes `~/<repo>/target`
  before syncing when the slot's disk is at least `pool_disk_wipe_pct`
  percent full (default 70; 0 turns it off). It prints one line, because
  that run builds cold.
- ADR 0028's selector stays. With late resumes gone, the only resumes left in
  its window are in-window ones, which are faster than a create, so it rarely
  picks golden. It is kept because it costs one read of `runs.jsonl` per
  acquire and still covers a resume that boat moves to a new machine inside
  the window.

### Consequences

- Good: a slot's `target/` holds at most a day of build output, and a full
  disk clears itself at the next run.
- Good: a cold start gets the current golden snapshot, not a week-old tree.
- Good: starts do not change; a late resume and a create each cost one.
- Bad: a slot needed again after the window pays a create's full upload and
  first build, about 81 s, against about 65 s for a late resume.
- Bad: a disk wipe makes that one run build from scratch in the slot.
