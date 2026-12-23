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
drawbard reads `drawbard.coalesce_ttl_secs`, `drawbard.share_worktrees`,
`drawbard.key_ignore_env` and `lease.fetch_stall_secs` from the
[config file](configuration.md) when it starts, so restart it after you change
one of them:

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
the time. Only part of that is open to a key that leaves out the worktree,
which [sharing fetches across worktrees](#sharing-fetches-across-worktrees)
adds. [Measuring repeat fetches](fetch-spacing.md) has the measurement.

With `drawbard.share_worktrees` on and a 15 s TTL, about 25 hours of agent
work over a weekend reused a finished fetch for 6 of 495 requests, about 6 s
of git, and no request joined a running fetch. Every request that came within
30 s of an equivalent fetch came within 6 s of it, except one reuse at the
edge of the TTL, so a TTL of 5 s would have reused at least 5 of those 6, and
one between 15 s and 30 s nothing more; the measurement does not cover a TTL
above 30 s ([Under the wider key](fetch-spacing.md#under-the-wider-key)). If you want reuse on top of sharing, set the TTL to a few
seconds, such as `5`. A 15 s TTL caught one more reuse in the window, and a
longer one serves older answers.

On a weekday under the narrowed config digest, about 24 hours and 795
requests, 2 requests joined a running fetch and none reused a finished one,
although 13 came within the 15 s TTL of an equivalent fetch from their own
worktree; the log does not say which reuse check they failed. The config no
longer kept equivalent fetches from different worktrees apart, and no request
came within 30 s of an equivalent fetch from another worktree. Most fetches
never reached the repository key, because one caller that sets a new
`GIT_OBJECT_DIRECTORY` on each fetch made 77% of them, and no key can share
those ([Under the narrowed key](fetch-spacing.md#under-the-narrowed-key)).

A TTL pays off when one caller in one worktree runs the same fetch several
times within seconds, such as a script that fetches before each of its steps.
A few seconds covers such a burst. A reused answer does not restart the TTL,
so a poller whose interval is shorter than the TTL gets the same old answer
on every poll until the TTL runs out after the fetch that produced it. Keep
the TTL below the interval of anything that polls with `git fetch`. To check what a TTL saves,
count the `reused` records in the [event log](#the-event-log) against the
`fetch` records.

## Sharing fetches across worktrees

By default two fetches share only when they come from the same working
directory, so agents that each fetch from their own worktree of one clone
rarely share one. With `drawbard.share_worktrees = true`, drawbard seats a fetch
that it can check under a repository key instead, and equivalent fetches from
different worktrees of one clone share one fetch:

```toml
[drawbard]
share_worktrees = true
key_ignore_env = ["CLAUDE*", "T3CODE_*", "MCP_*"]
```

Turning it on is your statement that no program your fetches start, such as a
credential helper, an askpass program or an SSH command, chooses a file, a
credential or a remote by the directory it runs in. drawbard checks everything
else it can, and a fetch that fails any check keeps the per-worktree key.

**Which fetches share.** drawbard seats a fetch under the repository key only when:

- its only global options are `-c`, and every option after `fetch` is one git
  2.56 spells out in full from this list, each long one also as `--no-`:
  `--all`, `--multiple`, `-m`, `-q`, `--quiet`, `-v`, `--verbose`,
  `--progress`, `-f`, `--force`, `-p`, `--prune`, `-P`, `--prune-tags`, `-t`,
  `--tags`, `-n`, `--update-shallow`, `--refetch`, `--filter`, `--atomic`,
  `-j`, `--jobs`, `--dry-run`, `--write-fetch-head`, `--auto-gc`,
  `--auto-maintenance`, `--write-commit-graph`, `--show-forced-updates`,
  `--negotiation-tip`, `--negotiation-restrict`, `--negotiation-include`,
  `--porcelain`, `-o`, `--server-option`, `-4`, `--ipv4`, `-6`, `--ipv6`,
  `--recurse-submodules` and `--`. Bundled short options such as `-qp` and
  abbreviations such as `--pru` keep the per-worktree key;
- no refspec on the command line names a destination, as `main:main` or
  `tag v1` does, and every `remote.*.fetch` refspec writes only under
  `refs/remotes/` and `refs/tags/`;
- the fetch cannot recurse into a submodule: the command line, or else both
  `fetch.recurseSubmodules` and `submodule.recurse` as git reads them, turn
  recursion off, or the worktree has no gitlink in its index, no
  `submodule.*` setting and no `modules/` directory, a `modules/` path
  drawbard cannot inspect counting as one;
- every remote it can reach, the one a bare `git fetch` takes from the
  branch's upstream among them, after `insteadOf`, is an `https://`, `http://`,
  `ssh://`, `git://` or `file:///` URL, an scp-style `host:path`, or an
  absolute path, and no `remote.<name>.vcs`, `remote.<name>.uploadpack`,
  `core.gitProxy` or `GIT_PROXY_COMMAND` is set, and the common directory's
  `remotes/` and `branches/`, which hold legacy remote files, are each missing
  or empty. One drawbard cannot list counts as holding a file, since git opens
  a named file there without listing the directory;
- the repository has no `reference-transaction` or `pre-auto-gc` hook, in its
  hooks directory, `core.hooksPath` or the common directory's `hooks/`, and no
  `hook.<name>.event` for either event. A hook path drawbard cannot inspect
  counts as a hook;
- every setting in the sections a fetch reads (`core`, `credential`, `http`,
  `remote`, `url`, `fetch`, `transfer`, `protocol`, `ssh`, `submodule`,
  `fsck`, `gc`, `maintenance` and `hook`) and every `GIT_*` variable is one
  drawbard knows, from git 2.56's documentation, and none can name a file
  relative to the worktree. A path such as `http.sslCAInfo`,
  `core.excludesFile` or `GIT_ASKPASS` must start with `/`; `~` does not count,
  even where git would expand it. A command such as `credential.helper` or
  `GIT_SSH_COMMAND` passes when its program is an absolute path, starts with
  `~`, or is a bare name found on `PATH`, every word up to its first option is
  a bare name, and every word from that option on is `--name`, `--name=` with
  an absolute path or a number, a single-letter `-x`, an absolute path, a word
  that starts with `~`, or a number. So
  `credential.helper = cache --timeout 3600` and `!/usr/bin/gh auth
  git-credential` pass, and `store --file=creds` and `ssh -o BatchMode=yes`
  do not. `HOME`, `XDG_CONFIG_HOME` and `SSH_AUTH_SOCK` must start with `/`
  too, and so must `KRB5CCNAME`, after any `FILE:` or `DIR:`, unless it names
  a cache with no file, such as `KEYRING:` or `KCM:`.

**The repository key** holds the git binary, the arguments, the umask and the
lease wait, as the per-worktree key does, and in place of the working
directory: the repository's common directory, the environment, a narrowed digest
of the effective config as `git config --list` prints it, and, unless the
command line names both a remote and at least one refspec, the upstream of the
current branch, `branch.<name>.remote` and `branch.<name>.merge`. The config
digest leaves out `branch.<name>.*` settings for other branches and the
documented Git 2.56 `branch.<current>.*` settings, namely `remote`, `merge`,
`pushRemote`, `mergeOptions`, `rebase`, `description` and `deleteMerged`,
including valueless boolean entries such as `deleteMerged`, while keeping
unknown settings on the current branch without the branch name in a separate
ordered tail, top-level `branch.*` settings, and malformed `branch.<name>.*`
entries, namely an empty branch name or valueless `remote`, `merge` or
`pushRemote`, that make git fail. When negotiation-tip options or config are
active, or when Git Trace2 logs selected config parameters via
`GIT_TRACE2_CONFIG_PARAMS` or `trace2.configParams`, the digest keeps every
`branch.<name>.*` entry verbatim, and negotiation-tip fetches also keep
`upstream` in the key. Two
worktrees on branches with the same upstream therefore share a key when another
branch's config changes, and two worktrees on branches with different upstreams
share a key when their command line names both a remote and refspecs without
negotiation-tip inputs, as in
`git fetch origin main`, since git writes the same `FETCH_HEAD` regardless of
the current branch. When the command line omits refspecs, as in `git fetch` or
`git fetch origin`, a worktree on a branch that tracks another upstream, or
none, or a detached `HEAD`, fetches on its own so its `FETCH_HEAD` merge
markers stay exact.

**The environment.** A repository-key fetch leaves out `INVOCATION_ID`,
`JOURNAL_STREAM`, `GIO_LAUNCHED_DESKTOP_FILE_PID`, `EDITOR`, `VISUAL`, `PAGER`,
`GIT_EDITOR`, `GIT_SEQUENCE_EDITOR` and `GIT_PAGER`, both from its key and from
the environment git runs with. `drawbard.key_ignore_env` adds to that list:
each entry is a variable name, or a prefix that ends in `*`. Agent harnesses
set session variables on every call, so their fetches share only when you list
those variables here. An entry is your statement that no program your fetches
start needs the variable, since no fetch sees it. No entry removes a `GIT_*`
variable but the editor and pager ones, `PATH`, `HOME`, `XDG_CONFIG_HOME`,
`TMPDIR`, `SHELL`, `SSH_AUTH_SOCK`, `SSH_ASKPASS`, `SSH_ASKPASS_REQUIRE`,
`DISPLAY`, `WAYLAND_DISPLAY`, the proxy variables, `CURL_CA_BUNDLE`,
`SSL_CERT_FILE`, `SSL_CERT_DIR`, the locale variables, `TERM`, `TZ`,
`KRB5CCNAME`, `GCM_*`, `GH_*` or `GITHUB_TOKEN`. Every other variable stays in
the key at its value, so callers with different credentials never share.

**FETCH_HEAD.** The first caller's fetch runs in its own worktree, and git
writes that worktree's `FETCH_HEAD`. Under the lease, drawbard checks every
rule above again and reads the repository before git runs, reads it again
after, and keeps the `FETCH_HEAD` it wrote, up to 1 MiB. A fetch whose first
caller no longer passes the rules, as when a hook appeared while it waited for
the lease, answers only that caller's worktree. Other callers in that
worktree use the same file.

For callers that joined from other worktrees, drawbard keeps the original
fetch's exclusive lease. It rechecks up to eight worktrees at once. Each must
still pass the sharing rules under the same key. Callers then take turns.
During each turn, drawbard checks for gitlinks if the fetch can recurse.
It checks the remote-tracking refs, tags and shallow file, rereads the
config and upstream, and asks Git for the current common directory and
destination. It scans the refs and shallow file again as its last Git
query. Before writing the caller's `FETCH_HEAD` in place, it verifies the
paths, repository and lock identities and checks whether the files it
recorded during validation have changed.

Those files include the worktree's `.git`, `commondir` and `HEAD`,
intermediate symbolic branch refs, reftable manifests, system, global
and repository configs, and included config files. A missing file that
appears can also invalidate the result.

Drawbard tracks the search for `.git` from the caller's directory,
including empty `.git` directories that Git skipped. It follows the
original paths in the gitfile and `commondir` again after the final scan.
If a symlink now leads to another worktree or repository, the caller
retries under the appropriate lease.

Drawbard asks `git var GIT_CONFIG_SYSTEM` for the system config path.
On older Git, it checks whether Git has disabled system config, then
looks for the file in Git's system config origins or an explicit
`GIT_CONFIG_SYSTEM` override. If the default file is empty or missing
and Git cannot name it, the caller fetches separately.

Git decides which conditional includes apply. An inactive relative include
on the command line still allows sharing. If drawbard cannot follow a branch
chain within eight queries, the caller retries without adopting the shared
result.

Git processes outside the lease can still make changes after these checks.
A fetch with `--dry-run` or `--no-write-fetch-head` leaves the file alone.

Once the last joining caller finishes those checks and any write, the lease
is free. A cached result never holds it. Each caller reusing a result within
`drawbard.coalesce_ttl_secs` takes the lease with its own wait and goes through
the same checks. If the repository changed or the lease wait expired, the
caller joins a newer fetch or runs its own. If the shared fetch or the
caller's write failed, a caller from another worktree runs its own fetch
under the per-worktree key.

See [ADR 0037](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0037-share-fetches-across-worktrees-under-a-repository-key.md),
[ADR 0038](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0038-keep-the-fetch-lease-for-joining-worktrees.md)
and [ADR 0039](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0039-narrow-repository-key-config-and-record-part-ids.md).
The [parallel fetch benchmark](bench.md#parallel-fetches-from-linked-worktrees)
measures how long the callers wait.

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
| `fetch` | drawbard ran git for this request. | the [key fields](#key-fields), `scope`, `repo`, `waiters`, `ms`, `lease_wait_ms`, `exit` or `signal`, and on a failed fetch `error` and `stderr` |
| `joined` | The request shared a fetch another request was running. | the key fields, `scope`, `repo`, `exit` or `signal`, `fetch_head` when drawbard wrote it, and on a failed fetch `error` and `stderr` |
| `reused` | A finished fetch answered it within `drawbard.coalesce_ttl_secs`. | the key fields, `scope`, `repo`, `exit` or `signal`, `fetch_head` when drawbard wrote it, and on a failed fetch `error` and `stderr` |
| `lease` | drawbard's wait for the lease ran out, or the lock file could not be locked, so git did not run and the caller exits `75`. | the key fields, `scope`, `repo`, `cmd`, `waiters`, `wait_ms`, `limit_secs`, `outcome` (`timed-out` or `error`), `exit` (`75`) |
| `refused` | drawbard did not take the request, so the caller ran its own fetch under the lease. | `reason`, and the key fields unless the reason is `bad-request` |
| `fallback` | drawbard took the request but the caller got no answer from it, so the caller ran its own fetch under the lease: the repository changed during the lease wait, the fetch wrote more output than an answer holds, or the answer could not be written to the caller. | the key fields, `scope`, `reason`; when drawbard ran git for this request, also `repo`, `waiters`, `ms`, `lease_wait_ms`, `exit` or `signal`, and on a failed fetch `error` and `stderr` |

- `key` names the key the request was seated under. Two requests carry the same
  `key` when drawbard would run them as one fetch. Under the per-worktree key,
  that means the same git with the same arguments, umask, lease wait and
  environment, leaving out `PWD`, `OLDPWD`, `SHLVL` and `_`, in the same
  working directory; under the repository key, the parts
  [above](#sharing-fetches-across-worktrees). Requests that differ in any of
  those carry different ones. The `key` is 16 hex digits of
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
- `exit` is git's exit status and `signal` the signal that killed it. A fetch
  drawbard ended because it [stalled](per-repo-lease.md#a-fetch-that-stalls) has
  `exit` `75` and the `error` `timeout`.
- `error` is present only when a fetch git ran ended with a nonzero exit or a
  signal (`fetch`, `fallback`, `joined`, and `reused`; never on exit `0` or
  `lease` timeouts where git did not run). It classifies git's stderr into one
  of seven fixed names: `missing-ref`, `auth`, `not-found`, `network`, `lock`,
  `timeout`, or `other`. `joined` and `reused` copy the leader's class.
- `stderr` is present alongside `error` when git's stderr holds a `fatal:` or
  `error:` line (case-insensitive). It stores the first such line after
  removing URL userinfo (`https://user:token@host/...` becomes
  `https://host/...`), replacing credentials in auth headers, query strings,
  and token-looking strings with `[redacted]`, stripping control characters,
  and capping the stored text at 200 UTF-8 bytes (ending with `...` when cut).
  `joined` and `reused` copy the leader's redacted line.
- `scope` is `repository` for a request seated under the
  [repository key](#sharing-fetches-across-worktrees), or `worktree` for one
  seated under the per-worktree key. A `worktree` record adds `narrow`, the
  first rule it failed: `disabled` (`drawbard.share_worktrees` is off),
  `global-option`, `option`, `refspec-destination`, `submodules`, `transport`,
  `hook`, `unclassified` (a setting or `GIT_*` variable drawbard does not
  know), `relative-path`, `reseated` (a caller from another worktree whose
  shared fetch failed, or whose `FETCH_HEAD` write failed), or `unread`
  (drawbard could not read what a rule needs).
- `fetch_head` is `written` when drawbard wrote the caller's `FETCH_HEAD` from
  a fetch shared under the repository key, whether that fetch ran in the
  caller's worktree or another one.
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
records and the `fallback` records with an `ms`. `drawbar status` shows those
counts, failed fetches by error class, and the p50 and p95 of the lease waits
the log holds for the last day
([Status and doctor](status-and-doctor.md#checking-an-install)).

Successful records carry no command-line arguments, remote URLs, environment
values or file contents: their only path in the log is the repository's common
directory, and their key fields are keyed hashes that do not disclose them. The
names of a request's environment variables are in the log, but never their
values. Failed fetch records additionally carry `error` and a redacted,
200-byte-capped `stderr` line (which may include a credential-stripped remote
URL or ref name from git's `fatal:`/`error:` message, never URL userinfo or
tokens).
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
| `parts` | An id of each part of the per-worktree key: `git` (the git binary), `cwd` (the working directory), `cwd_id` (its device and inode), `args`, `env` (the environment, less the variables the key leaves out), `umask` and `wait` (the lease wait the request carried). A request seated under the repository key keeps those seven and adds `config`, an id of its narrowed config digest, and `upstream`, an id of its upstream part that distinguishes an omitted upstream from an untracked branch or detached `HEAD`, so the log tells a config split from an upstream split. |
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
3 KiB to a record. See [ADR 0035](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0035-record-key-part-ids-and-environment-names-in-drawbard-records.md)
and [ADR 0039](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0039-narrow-repository-key-config-and-record-part-ids.md).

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
