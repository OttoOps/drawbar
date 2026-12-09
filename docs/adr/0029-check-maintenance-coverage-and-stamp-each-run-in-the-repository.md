---
status: accepted
date: 2026-12-08
---

# Check maintenance coverage in doctor, and stamp each run in the repository

## Context and problem statement

The shim runs agent git with `-c gc.auto=0`, so a leased repository gets no
automatic housekeeping, and `drawbar maintenance` does it instead (ADR 0025).
Maintenance covers a leased repository only when it has a linked worktree, is
in git's `maintenance.repo`, or is in `worktree.roots`. A leased clone with
none of those builds up loose objects with nothing to warn about it. Issue #94
asks `drawbar doctor` to name each such repository, and `drawbar status` to
list the maintained repositories with when each was last maintained.

## Decision outcome

- **One list.** `maintenance::scheduled` builds the list the hourly run covers,
  from the real git, the record of ADR 0024 and the config file at the
  locations an environment lookup gives. Maintenance runs it, status shows it,
  and doctor checks against it, so the three cannot disagree. A relative
  `maintenance.repo` value, which `git maintenance register` never writes, is
  taken from `HOME`, the timer's working directory, by maintenance, status and
  every doctor check that reads the registry. A listed subdirectory, or a link
  to one, stands for the repository that holds it, as it does when git runs
  there, for the stamp and for doctor's coverage. Maintenance runs git in the
  directory that holds that repository, so a `GIT_CEILING_DIRECTORIES` value
  in the timer's environment cannot keep git from the repository doctor
  counts as covered. A `.git` file that leads nowhere covers nothing, as git
  stops there with an error. A listed path that is not an
  existing directory covers nothing, since maintenance skips it.
- **Non-UTF-8 paths.** Doctor's fix names the repository only when its path is
  UTF-8; otherwise it says to run `git maintenance register` inside it, since
  a lossy path could name another repository.
- **Doctor.** While the auto-GC guard is on (`DRAWBAR_GC_AUTO_GUARD`, else
  `lease.suppress_auto_gc`), `repos.maintenance` fails once for each recorded
  repository whose common directory no listed repository shares, and its fix
  is `git -C <repo> maintenance register`. With the guard off, git runs its own
  housekeeping and the check passes. A record drawbar cannot trust or read
  skips the check.
- **Stamp.** A run that finishes `git worktree prune` and
  `git maintenance run --auto` in a repository sets the modification time of
  `drawbar-maintenance.stamp` in its common directory, creating the file empty.
  It opens the file with `O_NOFOLLOW` and `O_NONBLOCK`, so a link or FIFO at
  that name is never followed or waited on. A stamp that cannot be written is
  reported on stdout and does not fail the run. Status reads the stamp's
  modification time.

### Why the stamp lives in the repository

The timer service and an agent shell can see different `XDG_STATE_HOME`
values (ADR 0025, ADR 0026). A stamp in the state directory would then be
written in one place and read in another, and status would say "not maintained
yet" for a repository maintained an hour ago. The common directory is the same
for both, already holds `drawbar-lease.lock`, and goes away with the
repository, so no stale entry outlives it.

### Consequences

- Status now runs the real git to read `maintenance.repo`, as doctor already
  did. It still writes nothing.
- `drawbar uninstall` leaves `drawbar-maintenance.stamp` in each repository,
  as it leaves `drawbar-lease.lock`. Both are empty files git ignores.
- A repository maintained by plain `git maintenance run` gets no stamp; status
  shows only runs of `drawbar maintenance`.
- Setting `worktree.roots` stops `drawbar worktree` from discovering leased
  repositories, while maintenance still covers them. The doctor fix is
  `git maintenance register`, because a first `worktree.roots` entry would hide
  the other discovered repositories from `drawbar worktree`.
