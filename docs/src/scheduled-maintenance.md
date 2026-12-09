# Scheduled maintenance

`drawbar maintenance` keeps the repositories agents work in tidy. The shim
runs agent git with `-c gc.auto=0`, so git's automatic housekeeping never runs
in those clones, and this command does it instead.

## Which repositories

With no paths, it covers, in this order and each once:

1. every repository in git's `maintenance.repo` registry, the list
   `git maintenance register` adds to, with a relative value taken from your
   home directory, where the timer runs, and a subdirectory standing for the
   repository that holds it, which maintenance runs git in;
2. every repository the shim has taken a lease in that has a linked worktree,
   from the shim's record in `$XDG_STATE_HOME/drawbar/repositories`, or
   `~/.local/state/drawbar/repositories` when `XDG_STATE_HOME` is unset or not
   an absolute path;
3. every path in `worktree.roots` from the config file.

The shim records a repository the first time it takes a lease there, for a
fetch, pull, prune or other leased command, so a clone with a linked worktree
is maintained without `git maintenance register`, and drawbar never writes
git's `maintenance.repo`. A clone with no linked worktree still needs
`git maintenance register` or a `worktree.roots` entry. `drawbar worktree`
reads the same record; see [Auditing worktrees](worktree-audit.md).
A recorded repository whose directory is gone, or was replaced since the
shim leased in it, is skipped. Paths that resolve to the same directory are
maintained once, under the first name.

drawbar reads that record only while its directory is private to you and no
other user can change a directory above it, because maintenance runs git in
each repository it lists. When it is not, or git cannot read
`maintenance.repo`, or drawbar ignores the config file, `drawbar maintenance`
says why, still covers the other sources, and exits `1`.

## Checking what it covers

`drawbar status` lists the repositories an hourly run covers, from the same
sources in the same order, with how long ago a run last finished in each:

```console
$ drawbar status
...
maintenance
  /home/acme/src/widgets: maintained 37m ago
  /home/acme/src/gadgets: not maintained yet
```

A run that finishes in a repository sets the modification time of
`drawbar-maintenance.stamp` in its git directory, beside
`drawbar-lease.lock`. It never follows a link at that name. When the stamp
cannot be written, the run says so and still counts as maintained.

`drawbar doctor` fails `repos.maintenance` for each repository the shim has
taken a lease in, and so holds back automatic GC in, that the list leaves out,
such as a clone with no linked worktree. Its fix registers the repository with
`git -C <repo> maintenance register`. See
[Status and doctor](status-and-doctor.md) and
[ADR 0029](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0029-check-maintenance-coverage-and-stamp-each-run-in-the-repository.md).

## Each run

Each repository runs `git worktree prune`, which drops the entries of linked
worktrees whose directories are gone, then `git maintenance run --auto`. Both
go through the shim, so they take the repository's lease and wait their turn
behind agents fetching in the same clone:

```console
$ drawbar maintenance
drawbar: maintained /home/acme/src/widgets
drawbar: skipped /home/acme/src/old-clone: not a directory
```

Paths after the command replace all three sources, as in
`drawbar maintenance ~/src/widgets`. A listed path that is not a directory
is skipped. A repository whose run fails, including one that could not get
the lease within the wait, is reported, and the rest still run. The command
exits `0` when nothing failed, `1` when a run failed or a registry could not
be read, and `2` for a bad argument.

Plain `git maintenance start` never takes the lease, because git's own
scheduler runs `git for-each-repo`, which starts git from its exec path and
skips the shim.

`drawbar install --timers` writes four systemd user units to
`$XDG_CONFIG_HOME/systemd/user`, or to `~/.config/systemd/user` when
`XDG_CONFIG_HOME` is unset, and enables both timers:

| Service | Runs | Timer | Schedule |
|---|---|---|---|
| `drawbar-maintenance.service` | `drawbar maintenance --check-updates` | `drawbar-maintenance.timer` | Hourly, up to 10 minutes late |
| `drawbar-gc-daemons.service` | `drawbar gc-daemons` | `drawbar-gc-daemons.timer` | Hourly, up to 5 minutes late |

Both services set `LimitNOFILE=1048576` and put `%h/.local/bin` first on
`PATH`. Both timers are persistent, so a run missed while the machine was off
happens at the next boot. The templates are in [`deploy/`](https://github.com/OttoOps/drawbar/tree/main/deploy/) and are
built into the binary, and `drawbar update` rewrites the installed ones to
match the new release. `--check-updates` also looks up the latest drawbar
release at most once a day and caches it for `drawbar status`; a failed lookup
is reported and does not fail the run. Change them with `systemctl --user edit <unit>`
drop-ins, which install leaves alone.

`--timers` leaves out the timer that removes merged worktrees, which
`drawbar install --prune-worktrees` installs on its own; see
[Pruning worktrees](worktree-prune.md#on-a-timer).

Install refuses, and changes nothing, when a file at one of those names was
not written by drawbar, the systemd user manager is not reachable, or
`systemctl --user show -p FragmentPath` says systemd loads one of the units
from another file, such as one in `~/.config/systemd/user.control`.
`drawbar uninstall` disables the timers before it removes the unit files, and
leaves running a timer systemd loads from another file.
When `systemctl` fails, it keeps the files, along with the links and the
binary their services run, reports the error, and removes them all on the next
uninstall. `DRAWBAR_SYSTEMCTL` names a `systemctl` other
than the one on `PATH`. See
[ADR 0009](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0009-scheduled-maintenance-through-the-shim.md),
[ADR 0025](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0025-maintain-the-leased-repositories-with-linked-worktrees.md),
[ADR 0026](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0026-remove-the-leased-repository-record-on-uninstall.md)
and
[ADR 0029](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0029-check-maintenance-coverage-and-stamp-each-run-in-the-repository.md).
