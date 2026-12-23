# Per-repo lease

`fetch`, `pull`, `gc`, `maintenance`, `repack`, `pack-refs`, `prune`,
`remote prune`, `remote update` and `worktree prune` take an exclusive `flock`
on `<common-dir>/drawbar-lease.lock` before git runs and hold it until git
exits, so linked worktrees of one clone take turns updating shared refs and
packs. The shim finds the common dir with `git rev-parse --git-common-dir`,
passing along the caller's `-C`, `-c`, `--git-dir`, `--work-tree`, `--bare`
and `--config-env`, and resolves a relative answer against the directory the
caller's `-C` flags lead to. A leased git also runs with `gc.autoDetach` and
`maintenance.autoDetach` off, so the housekeeping it starts finishes before
the lease is released. Every other command runs with no lock and no extra
process.

A command waits for the lease for `DRAWBAR_LEASE_WAIT` seconds, else
`AGENT_GIT_LEASE_WAIT`, else `lease.timeout_secs` from the config, else 120.
When the wait runs out, `drawbar` exits `75` and prints one line naming the
lock file and the `fuser -v` command that shows who holds it.

When git cannot name a common dir, for example outside a repository, the
command runs unleased and git reports its own error. When the lock file
exists but this user cannot read it, `drawbar` exits `75` without running
git. The lock file is close-on-exec, so git and anything git starts never hold
it, and the kernel releases it whenever the shim exits. When the shim takes the
lease it sets the lock file's modification time to now, which is how
`drawbar doctor` tells how long the lease has been held. A user who cannot
write the file leaves the time as it was.

While a leased git runs, the shim waits on it and forwards `SIGTERM`,
`SIGINT`, `SIGHUP` and `SIGQUIT` to it. Once git exits, the shim exits with
git's status, or dies of the same signal git died of. See
[ADR 0005](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0005-spawn-and-wait-lease-with-signal-forwarding.md).

## A fetch that stalls

A fetch whose remote goes silent would hold the lease until the network gives
up, which for `ssh` without `ServerAliveInterval` can be never, while every
other leased command in the repository waits and then exits `75`. On Linux,
`drawbar` ends a leased `git fetch` that makes no progress for
`lease.fetch_stall_secs` in the config, 60 seconds by default. `0` turns this
off. The caller gets exit `75` and one line that says so, and the fetch can be
run again.

A fetch makes progress while git or any process it started reads or writes a
byte, touches new memory, uses more than a fiftieth of a CPU core, waits on a
disk, is stopped, starts or exits. `drawbar` reads this from `/proc` twelve
times per limit, and at least every 5 seconds, and one sign of progress starts
the limit again. So a slow transfer runs on for as long as it takes, whatever its
transport, and so does a remote that sends git's keepalives while it prepares a
pack. When `/proc` cannot show what a process does, that counts as progress. A
moment when a process is running but shows none of these signs is not counted
either way, so a hung fetch usually ends within 15 seconds after the limit.

To end a fetch, `drawbar` sends `SIGTERM` to git, which then removes its lock
files, and to every process it started, and `SIGKILL` 5 seconds later to those
that are left. It releases the lease once git and all of them have exited. For a
process other than git that the kernel does not end, it waits 5 seconds after
`SIGKILL`.

- Only `fetch` is ended this way, not `pull` or `remote update`.
- A fetch the shim runs itself is left alone when it has a controlling terminal,
  since someone there may be typing a passphrase and can interrupt it.
- A fetch without a terminal that waits for someone, as at an askpass window or
  a browser sign-in, looks like a stalled one. Raise the limit if you answer
  those slowly.
- In a container or sandbox with its own PID namespace that still shows the
  host's `/proc`, process IDs there name other processes, so no fetch is ended.
- Over HTTP, a list of refs that arrives slower than about 4 KiB per limit looks
  like a stall, because `/proc` does not count what git's HTTP client receives.
  A transfer of objects does not have this limit.

See [ADR 0055](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0055-end-a-fetch-that-stalls-while-it-holds-the-lease.md).

## The event log

A lease wait of 100 milliseconds or more, and every wait that ends without the
lease, appends one line of JSON to `$XDG_STATE_HOME/drawbar/events.jsonl`, or
`~/.local/state/drawbar/events.jsonl` when `XDG_STATE_HOME` is unset or not an
absolute path. A faster wait writes nothing, so a command that finds the lease
free pays nothing for the log. The shim writes the record after git exits and
the lease is released, or, when it did not get the lease, before it exits
`75`, so the write never holds the lease.

The record has the common fields `t`, `v`, `src` (`shim`), `pid` and `event`
(`lease`) that [Running drawbard](drawbard.md#the-event-log) describes, and:

| Field | Value |
| --- | --- |
| `repo` | The repository's common directory, which holds `drawbar-lease.lock`. |
| `cmd` | The git command, such as `fetch` or `gc`. A name that is not letters, digits, `-` and `_`, or is longer than 64 bytes, is logged as `other`. |
| `wait_ms` | How long the shim waited, in whole milliseconds. |
| `limit_secs` | The wait it was allowed. |
| `outcome` | `acquired`, `timed-out` (the wait ran out), or `error` (the lock file could not be opened or locked). |
| `exit` | `75` when the lease was not taken; absent when it was. |

A fetch the shim ended because it stalled adds a record with the `event`
`stalled` and the fields `repo`, `cmd` (`fetch`), `limit_secs` (the
`lease.fetch_stall_secs` it reached) and `exit` (`75`). One that drawbard ended
is a [`fetch` record](drawbard.md#the-event-log) with `exit` `75` and the
`error` `timeout`.

Neither record names another argument, so a remote URL with a token in it never
reaches the log. The log is private to you and bounded at about 8 MiB, and a
write that fails is skipped without changing git's output or exit status, as
[Running drawbard](drawbard.md#the-event-log) describes. `drawbar status`
reports the p50 and p95 of the last day's logged lease waits
([Status and doctor](status-and-doctor.md#checking-an-install)).

## Fetches through drawbard

When `drawbard` ([Running drawbard](drawbard.md)) listens on
`$XDG_RUNTIME_DIR/drawbar/drawbard.sock`, a leased
`git fetch` asks it to run the fetch and holds no lease while it waits. The
daemon runs one real fetch, under this lease, for all the fetches in flight
that would start the same git with the same arguments, environment and umask in
the same directory, and each caller prints that fetch's output and exits with
its status. A fetch with its own refspec, `GIT_SSH_COMMAND` or credential
variables differs from the others, so it gets a fetch of its own and waits its
turn for the lease. A fetch with `--append`, `--depth`, `--deepen`,
`--shallow-since`, `--shallow-exclude` or `--unshallow` would do something
different the second time, and the daemon cannot pass on the refspecs a
`--stdin` fetch reads, so the shim never sends those to the daemon. The shim
sends the lease wait it resolved with the request, so the daemon waits as long
as the shim would have. Git sees the caller's environment as it is, except for
`PWD`, `OLDPWD`, `SHLVL` and `_`, which the daemon leaves out of every git it
starts and out of the comparison. With `drawbard.share_worktrees` on, fetches
from different worktrees of one clone can share too, as
[Sharing fetches across worktrees](drawbard.md#sharing-fetches-across-worktrees)
describes. The daemon runs the fetch with
`-c maintenance.autoDetach=false -c gc.autoDetach=false -c core.fsmonitor=`
after the caller's own flags, so it starts no git that outlives it, as
[Running drawbard](drawbard.md#stopping) describes.

The shim runs its own fetch under the lease, as above, when the socket is
missing or not private to this user, the daemon refuses the fetch, the whole
answer does not arrive within the lease wait plus 10 minutes, or the working
directory's path names a different directory by the time it does. The daemon
refuses a request whose path no longer names the caller's directory, and one
whose path passes through a directory another user could rename or replace,
since that user could put another repository there before git starts. It
serves a working directory when every directory on its path belongs to root or
you, and no other user can write to it: one that others can write to needs the
sticky bit, and a group-writable one passes only when its group is your private
group and it has no POSIX access ACL. Your private group is your primary group
when `/etc/group` and `/etc/passwd` show no other user in it and
`/etc/nsswitch.conf` names no other source of users and groups, and no
process of another user still holds it, as for
[pruning](worktree-prune.md#repositories-other-users-can-write). So a mode-`775` worktree made under a `002` umask with
one group per user is served, and one in a group shared with other users, or
with an ACL entry, is refused. Serving it needs Linux 5.8 or later, a `/proc`
without `hidepid`, and drawbard running outside any container's PID or user
namespace; otherwise drawbard refuses every group-writable working directory.
After those checks drawbard opens the working directory, refuses it unless it
is the one the shim runs in, and on Linux starts every git from the directory
it opened. It takes the lease through the repository it opened the same way,
and right before the fetch it refuses the request if the path no longer names
that directory. A shim
that asked the daemon and got no answer it can use finds its lease again before
its own fetch, since the repository it selects may have changed while it
waited. A fetch the daemon runs has no terminal, so git cannot prompt there for a password or
passphrase, though an askpass program still runs. Interrupting the shim does
not stop a fetch the daemon has started, and a daemon killed with `SIGKILL`
releases the lease while its fetch may still be writing refs. See
[ADR 0014](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0014-coalesce-equivalent-fetches-in-a-fail-open-daemon.md),
[ADR 0015](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0015-carry-the-lease-wait-and-directory-identity-in-drawbard-requests.md)
,
[ADR 0016](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0016-serve-only-working-directories-no-other-user-can-change.md)
and
[ADR 0036](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0036-serve-working-directories-only-my-private-group-can-write.md).
