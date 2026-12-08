---
status: accepted
date: 2026-12-08
---

# Maintain the leased repositories with linked worktrees

This supersedes the first consequence of ADR 0009, that a repository gets
scheduled maintenance only after `git maintenance register` adds it. The rest
of ADR 0009 stands.

## Context and problem statement

The shim runs every agent git with `-c gc.auto=0`, so a repository gets
housekeeping only from `drawbar maintenance`, which ADR 0009 points at git's
`maintenance.repo` registry. Nobody runs `git maintenance register` for the
clones agents work in, so that registry stays empty and the hourly timer does
nothing while loose objects pile up: issue #94 found 960 MiB in 2,898 loose
objects in one clone. Linked worktrees that agents delete also leave stale
entries under `.git/worktrees`, which only `gc`'s three-month expiry would
drop.

ADR 0024 already has the shim record every repository it takes a lease in,
for `drawbar worktree`. How do those repositories get scheduled maintenance
without the user registering each one?

## Decision drivers

- The shim's per-call cost stays where it is.
- The shim never takes `~/.gitconfig.lock`, so agents never race the user, or
  each other, on the global config.
- Registering twice adds nothing.
- `drawbar uninstall` leaves the user's own `maintenance.repo` entries alone.
- No other user can plant a repository for maintenance to run git in.

## Considered options

1. `drawbar maintenance` also reads the shim's record of leased repositories
   from ADR 0024.
2. The shim keeps a second registry for maintenance alone, in its own file.
3. The shim runs `git maintenance register`, and drawbar records the entries it
   added so uninstall can remove them.

## Decision outcome

Chosen: option 1, because the record already holds exactly these repositories,
already meets the privacy rule, and the shim does no more work.

- With no paths given, `drawbar maintenance` covers `maintenance.repo`, then
  the recorded repositories that have a linked worktree, as
  `registry::discoverable` decides for `drawbar worktree`, then
  `worktree.roots`, each path once. The recorded repositories are covered
  whether or not `worktree.roots` is set: the guard holds back their GC either
  way.
- A recorded repository without a linked worktree is not maintained. Linked
  worktrees mark the clones agents work in, which is where issue #94 found the
  loose objects and stale worktree entries.
- A record `drawbar maintenance` cannot trust or read is reported on stderr,
  the other repositories still run, and the command exits `1`.
- Each repository runs `git worktree prune`, then `git maintenance run --auto`,
  both through the shim, so both hold the lease.
- drawbar never writes `maintenance.repo`, so uninstall has nothing of the
  user's to remove there. Uninstall leaves the record, as ADR 0024 decided.

### Consequences

- A clone gets hourly maintenance from its first leased command once it has a
  linked worktree. A clone with no linked worktree still needs
  `git maintenance register` or a `worktree.roots` entry.
- The hourly service reads the record named by its own environment. When an
  agent's shell sets `XDG_STATE_HOME` and the systemd user manager does not,
  the two name different records and the service maintains none of that
  agent's repositories. `drawbar worktree` has the same limit.
- Maintenance runs its git through the shim, so the shim records each
  `maintenance.repo` entry and root it leases in, and `drawbar worktree`
  then discovers those with linked worktrees too.
- `git worktree prune` drops a worktree entry as soon as its directory is
  missing, without `gc.worktreePruneExpire`'s three-month grace. A locked
  worktree, such as one on removable media, is kept. Unlike
  `drawbar worktree prune`, maintenance does not compare the common
  directory's identity under the lease, so a repository replaced at a
  recorded path between listing and running is maintained in its new form.
  `worktree prune` and `maintenance run --auto` are safe in any repository.
- A path reached through a symbolic link can be maintained twice an hour, once
  under the name in `maintenance.repo` and once under its canonical name from
  the record. The second `--auto` run finds little to do.

## Pros and cons of the other options

### A second registry for maintenance

- Good, because it could ignore `XDG_STATE_HOME` and so agree with the
  systemd service.
- Bad, because it duplicates ADR 0024's record, its privacy checks and its
  write path, and adds a second write to the shim's leased path.

### `git maintenance register` from the shim

- Good, because `git maintenance start` would then cover the repositories too.
- Bad, because every registration rewrites `~/.gitconfig` under its lock,
  racing the user and other agents, and uninstall would have to tell drawbar's
  entries from the user's.
