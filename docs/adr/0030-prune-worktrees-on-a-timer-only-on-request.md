---
status: accepted
date: 2026-12-08
---

# Prune worktrees on a timer only on request, with its own install flag

## Context and problem statement

Issue #95 asks for an optional timer that runs `drawbar worktree prune --apply
--merged` under the existing skip rules, so merged worktrees and their build
output stop piling up. `drawbar install --timers` already installs two timers,
for maintenance and for idle fsmonitor daemons. Neither deletes anything a user
made. A prune timer deletes worktrees, their ignored files such as `target/`,
and with `--branches` local branches. Should `--timers` install it, or should
it need its own flag?

## Considered options

1. A new flag, `--prune-worktrees`, that installs only the prune units.
2. Add the prune units to `--timers`.
3. Add them to `--timers`, and a flag to leave them out.

## Decision outcome

Chosen: option 1, because a timer that deletes data should run only where the
user asked for it by name, and `--timers` is already in install scripts and
docs as "the maintenance timers".

- `deploy/drawbar-worktree-prune.service` runs
  `%h/.local/bin/drawbar worktree prune --merged --branches --apply`, with no
  repository and no `--allow`, so it covers the configured or discovered roots
  and every skip holds: dirty, unpushed, locked, in-session and unchecked
  worktrees stay, and so do held, unpushed and unmerged branches. It is
  `Type=oneshot` with the maintenance service's `PATH`, `LimitNOFILE`, `Nice`
  and idle I/O class.
- `deploy/drawbar-worktree-prune.timer` runs it daily, up to an hour late, and
  is persistent.
- `drawbar install --prune-worktrees` writes both units under the same checks
  as `--timers` and runs `systemctl --user enable --now
  drawbar-worktree-prune.timer`. `deploy/install.sh` passes the flag through and
  refuses it on macOS.
- The units are in `ALL_UNITS`, so `--refresh-units`, `drawbar update`'s stale
  unit check, doctor's `systemd.path` check and uninstall cover them. Refresh
  never adds them. Uninstall disables the timer with the others, then stops
  `drawbar-worktree-prune.service`, since disabling a timer leaves the run it
  started going, and keeps the units, binary and links while either step
  fails.

### Consequences

- The issue's "a fresh install with `--timers` audits the repositories" holds
  through discovery (ADR 0024), not through this timer: audit needs no timer.
- A user who wants the cleanup passes one more flag, and an existing
  `--timers` install never starts deleting worktrees after an update.
- Hourly is too eager for a destructive run and weekly lets `target/`
  directories pile up for days, so the timer is daily. Change it with a
  `systemctl --user edit` drop-in.

## Pros and cons of the other options

### Add the prune units to `--timers`

- Good, because the issue's acceptance reads as one flag for all the timers.
- Bad, because rerunning a documented `install.sh --timers` would start
  deleting worktrees and branches with no new consent.

### Add them to `--timers`, with a flag to leave them out

- Good, because most users would get the cleanup.
- Bad, because the default deletes data, and an opt-out is easy to miss.
