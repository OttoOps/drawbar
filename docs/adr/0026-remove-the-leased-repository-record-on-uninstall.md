---
status: accepted
date: 2026-12-08
---

# Remove the leased-repository record on uninstall, and recheck it before maintenance

This supersedes the last consequence of ADR 0024, that `drawbar uninstall`
leaves the record of leased repositories, and these parts of ADR 0025: that
uninstall leaves the record, that maintenance stops at a `maintenance.repo`
list it cannot read, and that a repository replaced at a recorded path between
listing and running is maintained in its new form. The rest of both stands.

## Context and problem statement

ADR 0025 made `drawbar maintenance` cover the repositories in ADR 0024's record
of leased repositories. Issue #94 asks that `drawbar uninstall` remove what
drawbar added for maintenance, and the record's links are now exactly that.
Review of ADR 0025 also found that an hourly run lists every repository first
and then waits on each lease in turn, so a recorded repository can be replaced
long before its turn, and that one unreadable source stopped the whole run.

## Decision outcome

- **Uninstall.** `drawbar uninstall` removes the links in the record, then its
  directory unless something else is in it, and says which. A record that is
  not private, as ADR 0024 defines it, is left alone and reported, and
  uninstall exits `1`. drawbar never writes `maintenance.repo`, so the user's
  entries there stay.
- **Identity.** Just before it runs a recorded repository, maintenance checks
  that the common directory still has the identity ADR 0024 recorded, and skips
  it with a line on stdout when it does not.
- **Sources.** `maintenance.repo`, the record and `worktree.roots` are read on
  their own. A list git cannot read, a record drawbar cannot trust or read, or
  a config file drawbar ignores is reported on stderr, the other sources still
  run, and the command exits `1`.
- **Duplicates.** Paths that resolve to the same directory, such as a
  `maintenance.repo` entry that is a link to a recorded repository, are
  maintained once, under the first name.

### Consequences

- An install, a leased command and an uninstall leave nothing behind. A `git`
  already running through the shim when uninstall starts can record its
  repository again afterwards; nothing reads that until a reinstall.
- A reinstall starts with an empty record, so `drawbar worktree` and
  maintenance find each repository again at its next leased command.
- The identity check runs before the shim takes the lease, not under it: a
  repository replaced in that moment is maintained in its new form.
  `git worktree prune` and `git maintenance run --auto` are safe in any
  repository.
- Maintenance runs git, and so the repository's hooks, as the user, every hour,
  in each repository it covers. A repository another user can write to can
  already run that user's code through the hooks of the user's own git
  commands there, and git refuses a repository another user owns unless
  `safe.directory` allows it. drawbar adds no ownership or mode check of its
  own: under a `0002` umask and per-user groups, the user's own repositories
  are group-writable, and such a check would skip them all.
