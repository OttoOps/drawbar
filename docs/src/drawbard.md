# Running drawbard

`drawbard` is the optional daemon that runs one `git fetch` for every
equivalent fetch in flight, so a swarm of agents fetching the same clone makes
one network fetch where each would otherwise take its turn under the lease.
[Per-repo lease](per-repo-lease.md#fetches-through-drawbard) says which fetches
it shares and when the shim fetches on its own instead. Every fetch works
without it: when drawbard is not running, or cannot answer, each fetch takes
the lease as it would with no daemon.

## As a systemd user service

On Linux, `drawbar install --drawbard` writes `drawbard.service` to the systemd
user unit directory, `$XDG_CONFIG_HOME/systemd/user` or
`~/.config/systemd/user`, enables it, and restarts it:

```console
$ drawbar install --drawbard
drawbar: installed /home/acme/.local/opt/drawbar/drawbar
...
drawbar: wrote /home/acme/.config/systemd/user/drawbard.service
drawbar: enabled and started drawbard.service
```

`deploy/install.sh --drawbard` passes the flag on. The unit runs
`%h/.local/bin/drawbar daemon` with `XDG_RUNTIME_DIR=%t`, `~/.local/bin` first
on `PATH`, and `LimitNOFILE=1048576`, starts with the user manager
(`WantedBy=default.target`), and restarts two seconds after it fails. It is
`Type=notify`, and drawbard sends systemd `READY=1` once its socket listens, so
`systemctl --user start`, `restart` and `try-restart` return only then, and the
`drawbar doctor` report at the end of `drawbar update` finds it listening.
drawbard reads `drawbard.coalesce_ttl_secs` from the
[config file](configuration.md) when it starts, so restart it after you change
that setting:

```console
$ systemctl --user restart drawbard.service
```

The service listens on `$XDG_RUNTIME_DIR/drawbar/drawbard.sock`. drawbard
creates `$XDG_RUNTIME_DIR/drawbar` with mode `0700` when it starts, takes the
`drawbard.lock` file there so a second daemon cannot take over the socket, and
binds the socket with mode `0600`. A shell or service whose `XDG_RUNTIME_DIR`
is unset, or names another directory, does not find the socket, and its
fetches take the lease. On a desktop session, `XDG_RUNTIME_DIR` is
`/run/user/<uid>` both in your shells and in the user manager.

`drawbar install` without `--drawbard` leaves the unit file as it is. When
drawbar wrote it, install runs `systemctl --user try-restart drawbard.service`,
so a running drawbard switches to the copy just installed. An older drawbard
speaks an older protocol and refuses every fetch, so until it restarts each
fetch takes the lease, and `drawbar doctor` says to restart it.

drawbar 0.14.0 and older never send `READY=1`, so under this unit their daemon
never finishes starting. systemd fails the start after its start timeout, 90
seconds by default, and starts it again. `drawbar update --version` to an older
release rewrites the unit from that release, so it does not hit this. After
`deploy/install.sh --version` to an older release, run `drawbar install
--refresh-units`, which puts back that release's own unit. See
[ADR 0021](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0021-tell-systemd-when-drawbard-listens.md).

### Stopping

`systemctl --user stop drawbard.service` sends `SIGTERM` to the daemon alone
(`KillMode=mixed`). drawbard removes its socket at once, so new fetches take the
lease, and exits once the fetches it is running finish and their callers have
their answers. No fetch fails because the service stopped. A fetch still
running after `TimeoutStopSec=10min` is killed with the daemon, and each caller
waiting on it runs its own fetch under the lease. systemd's default,
`KillMode=control-group`, would send `SIGTERM` to those fetches too, and every
caller would fail with them.

A fetch drawbard runs starts no git that outlives it, so a stop has nothing
else of git's to kill. drawbard runs each fetch with
`-c maintenance.autoDetach=false -c gc.autoDetach=false -c core.fsmonitor=`
after the caller's own `-c` flags:

- The auto maintenance a fetch starts runs in the foreground, under the lease,
  as it does for a fetch the shim runs itself, even when the caller's `-c`
  asks for it detached. When it has work to do, the caller gets its answer
  once it finishes, and a stop waits for it as for the fetch.
- The fetch starts no fsmonitor daemon, which a fetch would otherwise start
  when it reads the index to look for submodules in a repository that
  [fsmonitor scoping](fsmonitor-scoping.md) turns fsmonitor on for. The next
  command you run that reads the index starts it in your own session.

A process git starts to outlive the fetch for another reason, such as the
`git credential-cache--daemon` that `credential.helper=cache` starts, or an
`ssh` control master kept by `ControlPersist`, still ends with the service.
Neither holds repository state. See
[ADR 0020](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0020-start-no-git-that-outlives-a-drawbard-fetch.md).

### Uninstalling

`drawbar uninstall` runs `systemctl --user disable --now drawbard.service`,
which waits as a stop does, then removes the unit file. It then removes
`$XDG_RUNTIME_DIR/drawbar`, with the lock file and any socket left in it, once
it holds the lock itself, creating the lock file when it is missing, so a
daemon that starts meanwhile cannot bind a socket there. It leaves the directory when a drawbard still holds
the lock, when it holds other files, or when another user could reach it or
put files in it, by the same checks the shim makes before it uses the socket. When `systemctl` fails, uninstall keeps the unit file, the
`~/.local/bin` links and the binary the service runs, reports the error, and
removes them on the next uninstall, as it does for the
[timers](scheduled-maintenance.md).

Install refuses, and changes nothing, when a `drawbard.service` that drawbar did
not write is already in the unit directory, the systemd user manager is not
reachable, or systemd loads `drawbard.service` from another file, such as one
in `~/.config/systemd/user.control`, which systemd searches first. Uninstall
leaves such a unit running. Customize the unit with `systemctl --user edit drawbard.service`
drop-ins, which install and uninstall leave alone. See
[ADR 0017](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0017-run-drawbard-as-a-user-service-that-stops-without-killing-fetches.md).

## Without systemd

The unit is Linux-only, like the timers, and `install.sh` refuses `--drawbard`
on macOS. Elsewhere, run `drawbar daemon` yourself, with the same
`XDG_RUNTIME_DIR` your git callers have, from something that gives it no
terminal, since a fetch it runs could prompt there. drawbard starts a session of
its own when it can, and refuses to start when it cannot and a terminal is
still attached. On Linux without a user manager:

```console
$ setsid drawbar daemon < /dev/null > /dev/null 2>&1
```

macOS sets no `XDG_RUNTIME_DIR`. To use drawbard there, set it to a directory
that belongs to you and that no other user can write to, in your shell profile
and in a launchd agent that runs `drawbar daemon`. `SIGTERM` or `SIGINT` stops
the daemon as `systemctl stop` does. Send the signal to the daemon's own PID: a
signal to its process group also reaches the fetches it runs, and they die with
it.

## Choosing coalesce_ttl_secs

Leave `drawbard.coalesce_ttl_secs` at its default of `0`, which shares only
fetches still running. A TTL above `0` lets a successful fetch answer later
requests with the same key for that many seconds after it finished, and the
caller gets the old fetch's exit status and output as if its own fetch had
just run. That answer shows the remote as the fetch found it, which can be
older than the TTL by as long as the fetch ran, and its output names ref
updates that happened before the caller asked. drawbard reuses a result only
while the repository's config, current branch and `FETCH_HEAD` in the
caller's worktree are as the fetch left them. Another fetch from that worktree
that writes `FETCH_HEAD` ends the reuse, but one run with
`--no-write-fetch-head` does not, even when it moves remote-tracking refs.

On a busy day of agent swarms, a TTL would have saved almost nothing. Agents
fetched from many worktrees, and 898 fetches carried 878 distinct keys. A 30 s
TTL would have answered at most 8 of those fetches, about 4 s of git in a day.
The same fetches grouped by repository came within 30 s of each other 32% of
the time. Only part of that is open to a key that leaves out the worktree, and
[#143](https://github.com/OttoOps/drawbar/issues/143) tracks such a key. [Measuring repeat fetches](fetch-spacing.md) has the measurement.

A TTL pays off when one caller in one worktree runs the same fetch several
times within seconds, such as a script that fetches before each of its steps.
A few seconds covers such a burst. A reused answer does not restart the TTL,
so a poller whose interval is shorter than the TTL gets the same old answer
on every poll until the TTL runs out after the fetch that produced it. Keep
the TTL below the interval of anything that polls with `git fetch`. To check what a TTL saves,
count the `reused` records in the [event log](#the-event-log) against the
`fetch` records.

## The event log

drawbard appends one line of JSON to the event log for each request it
answers, once it has written the answer to the caller, so the write never holds
up a fetch.
The log is `$XDG_STATE_HOME/drawbar/events.jsonl`, or
`~/.local/state/drawbar/events.jsonl` when `XDG_STATE_HOME` is unset or not an
absolute path, as drawbard's environment has it; the systemd unit gives it your
`HOME`. The shim writes to the same file after a slow lease wait
([Per-repo lease](per-repo-lease.md#the-event-log)).

Every record has these fields:

| Field | Value |
| --- | --- |
| `t` | Seconds since the Unix epoch when the record was written to the log. |
| `v` | The record format, `1`. |
| `src` | `drawbard`, or `shim` for the shim's records. |
| `pid` | The writing process. |
| `event` | What happened, below. |

drawbard writes one of these events per request:

| `event` | When | Other fields |
| --- | --- | --- |
| `fetch` | drawbard ran git for this request. | the [key fields](#key-fields), `repo`, `waiters`, `ms`, `lease_wait_ms`, and `exit` or `signal` |
| `joined` | The request shared a fetch another request was running. | the key fields, `repo`, and `exit` or `signal` |
| `reused` | A finished fetch answered it within `drawbard.coalesce_ttl_secs`. | the key fields, `repo`, and `exit` or `signal` |
| `lease` | drawbard's wait for the lease ran out, or the lock file could not be locked, so git did not run and the caller exits `75`. | the key fields, `repo`, `cmd`, `waiters`, `wait_ms`, `limit_secs`, `outcome` (`timed-out` or `error`), `exit` (`75`) |
| `refused` | drawbard did not take the request, so the caller ran its own fetch under the lease. | `reason`, and the key fields unless the reason is `bad-request` |
| `fallback` | drawbard took the request but the caller got no answer from it, so the caller ran its own fetch under the lease: the repository changed during the lease wait, the fetch wrote more output than an answer holds, or the answer could not be written to the caller. | the key fields, `reason`; when drawbard ran git for this request, also `repo`, `waiters`, `ms`, `lease_wait_ms`, and `exit` or `signal` |

- `key` names the request's equivalence. Two requests carry the same `key`
  when drawbard would run them as one fetch, which means the same git with the
  same arguments, umask, lease wait and environment, leaving out `PWD`,
  `OLDPWD`, `SHLVL` and `_`, in the same working directory. Requests that
  differ in any of those carry different ones. The `key` is 16 hex digits of
  an HMAC-SHA-256 over all of them, under a secret drawbard reads from
  `/dev/urandom` when it starts and keeps only in memory. It matches only
  within one run of drawbard, so after a restart the same request has a new
  `key`. Nobody can recover an argument, environment value or path from it,
  and without the secret nobody can check a guess at one against it.
- `repo` is the repository's common directory, the directory that holds its
  lease lock file. Group records by `repo` to compare the requests of one
  repository; `refused` records have none.
- `waiters` counts the requests that waited on this fetch, the one that started
  it included, as the fetch finished.
- `ms` is how long git ran, `lease_wait_ms` and `wait_ms` how long drawbard
  waited for the lease, and `limit_secs` the wait it was allowed, all in whole
  units.
- `exit` is git's exit status and `signal` the signal that killed it.
- `reason` names why, without the paths drawbard's message to the caller can
  hold: `git-not-absolute`, `cwd-not-absolute`, `not-a-fetch`, `reads-stdin`,
  `cwd-not-private`, `bad-request`, `git-is-shim`, `cwd-replaced`,
  `unresolvable-path`, `no-repository`, `unreadable-config`, `git-failed`,
  `repository-changed`, `output-too-large`, `no-outcome`, `undelivered` (the
  answer could not be written to the caller), or `other`.

The probe that `drawbar status` and `drawbar doctor` send, and a connection
that closes before a whole request arrives, leave no record. Every request
drawbard answers is one `fetch`, `joined`, `reused` or `lease` record, so the
count of those is the requests it served. The fetches it ran are the `fetch`
records and the `fallback` records with an `ms`. `drawbar status` shows both
counts for the last day, with the p50 and p95 of the lease waits the log holds
([Status and doctor](status-and-doctor.md#checking-an-install)).

Records carry no command-line arguments, remote URLs, environment values or
file contents: a request's only paths in the log are its repository's common
directory, and its key fields are keyed hashes that do not disclose them. The
names of its environment variables are in the log, but never their values.
The directory is `0700` and the file `0600` whatever the writer's umask, and a directory or file found with any other mode is set to it. Nothing
is written to a link, to a file with a second hard link, or to a directory or
file another user owns, and nothing is made, changed or written below a
directory another user owns or can write to without the sticky bit, so no one
else can swap a path the writer is about to change. Each writer holds an
exclusive lock on the file while it checks its size and appends. Before a
record that would take the file past 4 MiB, its writer renames the file to
`events.jsonl.1`, replacing the one before; while it cannot, records are
dropped, and so is a record larger than 4 MiB, or one whose writer waited
100 ms for another writer's lock, so the log stays under about 8 MiB. A write that fails, for example on
a full disk or with `HOME` unset, is skipped and changes nothing for the fetch.
A record cut short, as on a full disk, is ended with a newline when that still
fits, so a reader skips any line that is not JSON. See
[ADR 0023](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0023-record-lease-waits-and-drawbard-requests-in-a-private-event-log.md).

### Key fields

The key fields name a request's key and each part of it, so the log shows
which part differs between two requests of one repository without holding any
of them:

| Field | Value |
| --- | --- |
| `key` | An id of the whole key, above. |
| `parts` | An id of each part of the key: `git` (the git binary), `cwd` (the working directory), `cwd_id` (its device and inode), `args`, `env` (the environment, less the variables the key leaves out), `umask` and `wait` (the lease wait the request carried). |
| `env_vars` | Each environment variable's name, mapped to an id of its name and value. |

Every id is 16 hex digits made the same way as `key`, under the same secret,
so it matches only within one run of drawbard. Two records carry the same id
for a part exactly when that part was the same in both requests, and the same
id under one name in `env_vars` exactly when that variable had the same value.
For example, two `fetch` records with one `repo` whose `parts` differ only in
`cwd` and `cwd_id` came from two worktrees of one clone. A name is shown as it
is when it is 1 to 64 ASCII letters, digits and `_`; any other name is shown as
`#` and an id of the name. `env_vars` names every variable in the key, so a
record grows with the request's environment, and one too large for the log is
dropped. A typical agent shell's 80 or so variables add about
3 KiB to a record. See
[ADR 0035](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0035-record-key-part-ids-and-environment-names-in-drawbard-records.md).

The shim's records have no key fields. Neither does any record when drawbard
could not read `/dev/urandom` at start, which it reports on its standard
error.

## Checking it

`drawbar status` reports the socket, whether drawbard answers and in which
protocol, and whether the unit is installed. From the event log it counts the
last day's fetches run and requests served, and the lease waits. `drawbar doctor` reports the
same as its `drawbard.daemon` check: it warns when the unit is installed but
nothing listens, when a socket is there but nothing answers, when the shim will
not use the socket because it is not private to you, and when the daemon
speaks another protocol. Both ask the daemon only for its protocol, with a
request every daemon refuses before it runs anything. See
[Status and doctor](status-and-doctor.md).
