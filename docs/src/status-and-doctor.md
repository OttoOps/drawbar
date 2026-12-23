# Status and doctor

## Checking an install

`drawbar status` reports how drawbar is set up on this machine, and changes
nothing while it does:

```console
$ drawbar status
drawbar 0.1.0

install
  /home/acme/.local/bin/git: drawbar, links to /home/acme/.local/opt/drawbar/drawbar
  /home/acme/.local/bin/drawbar: drawbar, links to /home/acme/.local/opt/drawbar/drawbar
  /home/acme/.local/opt/drawbar/drawbar: present

real git
  /home/acme/.local/opt/git-2.56.1/bin/git: git 2.56.1

resolve cache
  /home/acme/.cache/drawbar/real-git.cache: fresh: /home/acme/.local/opt/git-2.56.1/bin/git (git 2.56.1)

config
  /home/acme/.config/drawbar/config.toml: absent, using the defaults
  fsmonitor.mode = "auto"
  fsmonitor.min_tracked_files = 3000
  fsmonitor.include = []
  fsmonitor.exclude = []
  fsmonitor.idle_hours = 12
  lease.timeout_secs = 120
  lease.fetch_stall_secs = 60
  lease.suppress_auto_gc = true
  drawbard.coalesce_ttl_secs = 0
  drawbard.share_worktrees = false
  drawbard.key_ignore_env = []
  worktree.roots = ["/home/acme/src/widgets"] (unset; discovered from the repositories the shim leased in)

fsmonitor
  /home/acme/src/widgets, 48210 tracked files
  gets core.fsmonitor: its tracked files reach fsmonitor.min_tracked_files

drawbard
  /run/user/1000/drawbar/drawbard.sock: running, protocol 2
  /home/acme/.config/systemd/user/drawbard.service: installed

maintenance
  /home/acme/src/widgets: maintained 37m ago
  /home/acme/src/gadgets: not maintained yet

events, last 24 hours
  /home/acme/.local/state/drawbar/events.jsonl: read
  drawbard: 14 fetches run for 52 requests served
  fetch failures: 2 (missing-ref: 1, timeout: 1)
  lease waits: 17 logged, p50 180 ms, p95 4210 ms

reclaimable
  3 of 5 linked worktrees in 1 repository, 1.2 GiB: `drawbar worktree prune --merged` would remove them
  2 of 4 branches whose upstream is gone: `drawbar worktree prune --merged --branches` would delete them
```

When the release cache names a newer drawbar, a line under the version says
so, as in ``drawbar 0.8.0 is available: run `drawbar update` ``. Status finds
it only in `$XDG_CACHE_HOME/drawbar/releases.json`, or
`~/.cache/drawbar/releases.json` when `XDG_CACHE_HOME` is unset or not an
absolute path, which a plain `drawbar update`
and the maintenance timer write, and never looks a release up itself. It
leaves the line out when that cache is missing, unreadable, larger than 1 MiB,
or a week old or more, when the cached release is not newer than the running
one, when the cache directory or the file is a link, and when another user
could change either of them or a directory above them. See
[Updating](installing.md#updating).

Each section of the report answers one question:

- `install` says whether `~/.local/bin/git` and `~/.local/bin/drawbar` run
  drawbar, and whether the installed copy is in place.
- `real git` names the git the shim runs and its version, found the way the
  shim finds it, or says why no git resolves.
- `resolve cache` says whether the next git call can use the cached real-git
  path (`fresh`) or has to probe the candidates again (`missing` or `stale`).
- `config` names the file it read and lists the settings in force. When the
  shim would ignore the file, the report gives the reason and lists the
  defaults in its place. `worktree.roots` shows the repositories
  `drawbar worktree` covers, and whether they came from the config file or
  were discovered from the repositories the shim leased in; with `--json`,
  `roots_from` is `config` or `discovered`, and `roots_problems` says why the
  list of leased repositories, or a repository in it, could not be read.
- `environment` lists the variables that change the shim, such as
  `DRAWBAR_REAL_GIT` and `DRAWBAR_LEASE_WAIT`, and appears only when one is
  set.
- `fsmonitor` names the repository in the current directory and its
  tracked-file count, and says whether the shim adds `core.fsmonitor` there
  and why.
- `drawbard` names drawbard's socket and says whether a daemon answers there
  and in which protocol, and whether `drawbard.service` is installed, is a
  file drawbar did not write, or cannot be read. See
  [Running drawbard](drawbard.md).
- `maintenance` lists the repositories an hourly `drawbar maintenance` covers,
  in the order it runs them, and how long ago a run last finished in each, from
  the `drawbar-maintenance.stamp` it leaves there. It says why a source of that
  list could not be read. See
  [Scheduled maintenance](scheduled-maintenance.md#checking-what-it-covers).
- `events, last 24 hours` counts what the [event log](drawbard.md#the-event-log)
  holds for the last day: the fetches drawbard ran, the requests it served,
  the failed fetches grouped by error class, and the lease waits logged, with
  their p50 and p95.
- `reclaimable` counts what a dry run of
  [`drawbar worktree prune --merged --branches`](worktree-prune.md) would
  remove from the repositories `drawbar worktree` covers: the linked worktrees
  and their size on disk, and the local branches whose upstream is gone. It
  says why a repository, its branches, or the list of discovered
  repositories could not be read. See
  [The reclaimable count](#the-reclaimable-count).

The event counts follow the log's records. The fetches run are drawbard's
`fetch` records and its `fallback` records with an `ms`, and the requests
served are its `fetch`, `joined`, `reused` and `lease` records, so more
requests than fetches means drawbard coalesced them. Fetch failures count each
failed fetch drawbard ran (`fetch`, or `fallback` with an `ms`, that ended with
a nonzero exit or a signal), grouped by its `error` class (`auth`, `lock`,
`missing-ref`, `network`, `not-found`, `other`, `timeout`; an older record with
a nonzero exit or signal and no `error` counts as `other`), without double-counting
`joined` callers. A lease wait is the
`lease_wait_ms` of each fetch drawbard ran and the `wait_ms` of every `lease`
record, drawbard's and the shim's. The shim logs only waits of 100 milliseconds
or more and waits that end without the lease
([Per-repo lease](per-repo-lease.md#the-event-log)), so a git command that
found the lease free adds no wait, and the percentiles describe the waits the
log holds. A percentile is the logged wait at that rank, rounded up, such as
the 10th of 20 waits for p50 and the 19th for p95.

Status reads `events.jsonl` and the rotated `events.jsonl.1`, each only when it
is your own regular file below directories no other user can change, and at
most its last 5 MiB, without following a link or waiting on a pipe. It skips a
line that is not JSON, a record whose `v` is not `1`, and a record older than
24 hours or dated later than now. It reads the rotated file before and after the
live one, so a log that rotates once while status reads it is neither missed
nor counted twice. A log that is missing, or one it cannot read, is no data: the section
says why, and status still prints the rest of the report and exits `0`. When it
reads one file but not the other, it counts the one it read and says it read
the log only in part.

`drawbar status --json` prints the same report as one JSON object, for scripts
and monitoring, with the newer release in `update_available`, or `null`. Its
`events` object holds the log's `path`, its `state` (`read`, `missing`,
`unreadable`, or `disabled` when neither `XDG_STATE_HOME` nor `HOME` is an
absolute path), any `error`, the `window_secs` it covers (`86400`),
`fetches_run`, `requests_served`, `fetch_failures` (a JSON object mapping each
nonzero error class name to its count, or `{}` when none failed), the number of
`lease_waits`, and
`lease_wait_ms` with its `p50` and `p95`, or `null` when no wait was logged.
Its `maintenance` object holds `repos`, each with its `path` and
`last_maintained` in seconds since the epoch, or `null`, and `problems`, the
lines saying why a source could not be read. Status takes the real git from a fresh resolve cache, the way
the shim does, and otherwise runs each candidate git with `--version`. It has
the real git read `maintenance.repo` with `git config`. It never
writes the resolve cache, the release cache, the event log, or any other file, and never
reaches the network. It asks a listening drawbard only
for its protocol, with a request every daemon refuses before it runs anything,
and waits at most 2 seconds for the answer. It exits `0` once the report is
printed and `2` for a bad argument.

## The reclaimable count

The count runs the checks a prune dry run makes, the
[audit](worktree-audit.md) of each linked worktree and prune's
[rules](worktree-prune.md#what-it-removes), and prints none of the plan. Like
the dry run, it takes no lease, writes nothing, and stops no fsmonitor daemon.
A worktree is counted only when prune would remove it, so a dirty, unpushed,
locked, busy or unchecked one is not, and its size is its whole size on disk,
build artifacts included.

The count gets 3 seconds. It starts no git after that, kills a git still
running then along with any process it started, stops measuring sizes, and
checks no further worktree or branch, so many worktrees or large `target/`
trees cannot hold status up much longer. A count cut short is `unknown`, with
the full plan one `drawbar worktree prune --merged` away, and status still
prints the rest of the report and exits `0`. The count is also `unknown` when
no real git resolves.

## Health checks

`drawbar doctor` checks that the shim is installed and runs ahead of the
system git, and that nothing in the git config or your repositories breaks it.
It prints one line per check, and under each problem one line that fixes it:

```console
$ drawbar doctor
drawbar doctor 0.1.0

ok    install.binary: /home/acme/.local/opt/drawbar/drawbar is a drawbar binary
ok    install.git: /home/acme/.local/bin/git runs drawbar
ok    install.drawbar: /home/acme/.local/bin/drawbar runs drawbar
ok    install.real-git: the shim runs /home/acme/.local/opt/git-2.56.1/bin/git (git 2.56.1)
ok    install.config: /home/acme/.config/drawbar/config.toml is absent, so the defaults apply
fail  path.order: /usr/bin comes before /home/acme/.local/bin on PATH, so git runs /usr/bin/git and skips the shim
      fix: put ~/.local/bin first on PATH: add `export PATH="$HOME/.local/bin:$PATH"` to your shell profile and start a new shell
fail  path.git: git on PATH is /usr/bin/git, not the drawbar shim
      fix: put /home/acme/.local/bin ahead of /usr/bin on PATH
ok    gitconfig.ref-format: init.defaultRefFormat is files
ok    gitconfig.fsmonitor: the global and system git config do not turn core.fsmonitor on
ok    repos.relative-worktrees: none of 3 configured repositories enables it
ok    repos.lease-lock: the lease is free in 3 of 3 configured repositories
fail  repos.maintenance: the shim holds back automatic GC in /home/acme/src/gadgets, and drawbar maintenance does not cover it, so nothing repacks it
      fix: run `git -C /home/acme/src/gadgets maintenance register`
warn  systemd.path: acme-orchestrator.service gets PATH from the user manager without /home/acme/.local/bin, so git run by name in it skips the shim
      fix: run `systemctl --user edit acme-orchestrator.service`, add `Environment="PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin"` under [Service], then run `systemctl --user restart acme-orchestrator.service`
ok    daemons.fsmonitor: 4 git fsmonitor--daemon processes use 38.2 MiB RSS and 61004 inotify watches: 4 watching a repository that qualifies
ok    daemons.inotify: 63117 of 524288 inotify watches (fs.inotify.max_user_watches) in use, 61004 of them by fsmonitor daemons
warn  drawbard.daemon: drawbard on /run/user/1000/drawbar/drawbard.sock speaks protocol 1, not this drawbar's 2, so it refuses every fetch and each takes the lease
      fix: restart drawbard so it runs this drawbar: run `systemctl --user restart drawbard.service`

unhealthy: 3 failed, 2 warned
```

| Check | Level | Problem it reports |
|---|---|---|
| `install.binary`, `install.git`, `install.drawbar` | fail, or warn | The installed copy or a `~/.local/bin` entry is missing, is not drawbar, or is a drawbar binary that install did not place, which is a warning. |
| `install.real-git` | fail | No real git resolves, so every git call exits `78`. When the candidates fail because git cannot read its config, doctor shows git's error, which names the file. |
| `install.config` | fail | The shim ignores the config file and uses the defaults. |
| `path.order` | fail | `~/.local/bin` is missing from `PATH`, or comes after `/usr/bin`. |
| `path.git` | fail | The first `git` on `PATH` is not the drawbar shim. |
| `gitconfig.ref-format` | fail, or warn | `init.defaultRefFormat` is not `files`, or `GIT_DEFAULT_REF_FORMAT` names another format. An unset `init.defaultRefFormat` is a warning. |
| `gitconfig.read` | fail | Git cannot read its global or system config, and names the file in its error. |
| `gitconfig.fsmonitor` | warn | The global or system git config, or a file it includes, turns `core.fsmonitor` on for every repository. |
| `repos.relative-worktrees` | warn | A configured repository sets `extensions.relativeWorktrees` to any value, and a git older than 2.48 is installed as the `git` in a `PATH` directory, as `/usr/bin/git`, or as the real git. |
| `repos.lease-lock` | fail, or warn | This user cannot open a repository's `drawbar-lease.lock`, so every leased git there exits `75`. A process that has held the lease for at least the lease wait is a warning. |
| `repos.maintenance` | fail | The shim holds back automatic GC, and a repository it has taken a lease in is not among the repositories `drawbar maintenance` covers, so nothing does that housekeeping there. One line per repository. It passes when `DRAWBAR_GC_AUTO_GUARD=0` or `lease.suppress_auto_gc = false` turns the guard off. |
| `systemd.path` | warn | A systemd user service that runs git has no `~/.local/bin` on the `PATH` it runs with, or has `/usr/bin` ahead of it, or runs a git other than the shim by its path, so its git skips the shim. Linux only. |
| `daemons.fsmonitor` | warn | A `git fsmonitor--daemon` is orphaned, excluded, or below the tracked-file threshold, so `drawbar gc-daemons` would stop it. The message counts the daemons, their total RSS and their inotify watches. Linux only. |
| `daemons.inotify` | warn | The user's inotify watches reach 70% of `fs.inotify.max_user_watches`, early enough to act before editors and file watchers start to fail. The message names the three repositories whose fsmonitor daemons hold the most watches, with their counts. Linux only. |
| `drawbard.daemon` | warn | drawbard speaks another protocol, so it refuses every fetch; a socket is there but nothing answers; something that is not a socket is at the socket path; the shim will not use the socket because another user could reach or replace it; a `drawbard.service`, drawbar's or not, is there but nothing listens, or `XDG_RUNTIME_DIR` is not set; or the unit file cannot be read. Before it suggests `systemctl --user restart drawbard.service`, it checks that systemd loads drawbar's unit file with no drop-ins. When systemd has no file loaded for the unit, or loads another file, the fix says to run `systemctl --user daemon-reload` and doctor again, and to move that other file only if it still wins. With drop-ins, it says to check `systemctl --user cat drawbard.service` first. drawbard is optional, so no daemon and no unit passes. |
| `lane.install` | warn | `enabled = false` under `[lane]`, but the cargo lane is still installed; or a lane that `contrib/cargo-lane/install.sh` installed is still in place, its links or its units, which no `drawbar update` carries, whether or not `enabled = false` switched drawbar's lane off. A lane that is off or not installed passes, and the message says how to add it. The `lane` checks below run only once the lane is installed. On macOS it passes and says the lane needs systemd. |
| `lane.dir` | fail | The lane directory the installed binary runs, `~/.local/opt/drawbar/lane/<version>-<digest>`, is missing, or differs from the files the binary carries: its `.drawbar-lane` marker or a script is missing or changed, a script lost its execute bit, or it holds a file drawbar does not carry. Skipped when the drawbar that runs doctor is not the installed copy or a file with the same bytes. |
| `lane.tools` | fail | `PATH` holds no `bash`, `jq`, `flock` or `systemd-run`, which the lane's scripts run, so cargo calls fail. The fix also names `enabled = false` under `[lane]`, for a machine that does not want the lane. |
| `lane.agents` | fail | With [agent routing](agents.md) enabled, the lane or pool is disabled, or npm in this project no longer uses the installed Drawbar shell. Check for a project `.npmrc` override. |
| `lane.links` | fail | `cargo`, `cargo-lane`, `boat-cargo`, `mutants-remote` or `browser-lane` in `~/.local/bin` is missing, a directory, or not drawbar's link, so cargo calls skip the lane. |
| `lane.path` | fail | The first `cargo` on `PATH` is not the installed drawbar, so cargo runs outside the slice, or in another drawbar's lane. Checked only while `~/.local/bin/cargo` is drawbar's link. |
| `lane.real-cargo` | warn | No real cargo follows the lane on `PATH`, and `CARGO_LANE_REAL` names none, so every cargo call fails, as it would without the lane. A drawbar binary and `contrib/cargo-lane`'s old shim script do not count. The fix also names `enabled = false` under `[lane]`, for a machine without Rust. |
| `lane.units` | fail, or warn | A lane unit or the slice's CPU drop-in is missing or not drawbar's, or systemd loads a lane unit from another file, has it masked, cannot load it, or reports nothing for it. A unit systemd has not loaded, or that changed since it last did, is a warning. Skipped when systemd does not answer. |
| `lane.slice` | warn | The systemd user manager does not answer, or the lane cannot start a scope: no `systemd-run` on `PATH`, no `bus` socket in `XDG_RUNTIME_DIR`, which defaults to `/run/user/<uid>`, or `systemd-run --user --scope` fails. Cargo then runs unscoped, outside the slice's cap, or, while `scope` is `on` and `systemd-run` is there, every cargo build, check, test and lint fails. Reads `scope` and `scope_slice` as a cargo run does, with any `CARGO_LANE_CONFIG` override and `CARGO_LANE_SYSTEMD`. |
| `lane.retired` | warn | `cargo-lane-pool.service` or `cargo-lane-pool.timer`, an earlier lane's own pool reaper, is still installed, while `drawbar-pool-reap.timer` reaps the lane's sandboxes. The fix is `drawbar install`, which stops and removes them, or, for units drawbar did not write, to disable and remove them yourself. Checked only while one is there. |
| `lane.config` | warn | Each cargo call prints a `drawbar:` line about its settings: the config file or the `CARGO_LANE_CONFIG` override is ignored, so the lane runs on its defaults or without the override, or an agent session's override sets keys it may only tighten. |
| `lane.old-config` | warn | `~/.config/cargo-lane/config` is there, and nothing reads it once drawbar runs the lane: its keys have not moved into `config.toml`, or they moved before and the file came back. Checked only while the file exists. |
| `lane.state` | fail | The lane's state directory, `CARGO_LANE_STATE`, else `$XDG_STATE_HOME/cargo-lane`, else `~/.local/state/cargo-lane`, is not a directory or not writable, or is missing and cannot be made in the nearest directory above it, so the lane records no runs. |
| `pool.shim` | fail, or warn | The real boat CLI is found (via `pool.boat`, `~/.local/opt/drawbar/real-boat`, `PATH` outside `~/.local/bin`, or `~/.ascii/bin/boat`) and `~/.local/bin/boat` is missing, a directory, or a `boat` drawbar did not make, such as another pool's shim, so agents' sandboxes skip the pool; or `~/.local/bin/boat` holds a foreign, legacy or directory entry and no real boat CLI resolves (telling you to disable the other pool's reaper timer and stop its service first, set an absolute `pool.boat` outside `~/.local/bin` and run `drawbar install --force`, or set `pool.enabled = false` to keep it); or `pool.boat` names an unusable path, drawbar itself, or an alias through `~/.local/bin/boat`; or `~/.local/bin/boat` is drawbar's link but no real boat CLI resolves. A link left in place while `pool.enabled = false` is a warning. No real boat with `~/.local/bin/boat` absent and `pool.boat` unset, or `pool.enabled = false` with no drawbar link, passes. Linux only. |
| `pool.path` | fail | The first `boat` on `PATH` is not drawbar's boat shim. Checked, like the three below, only while `~/.local/bin/boat` is drawbar's link. |
| `pool.credential` | fail | `pool.boat_config_home` is not a directory owned by you that nobody else can write, so every call that needs the pool exits `75`. |
| `pool.reaper` | fail, or warn | `drawbar-pool-reap.timer` is not installed, or its service finds no real boat CLI or another one than the shim runs, so idle pool sandboxes run until boat's auto-stop. Installed but not enabled, or not active, is a warning. |
| `pool.state` | fail | The pool's state in `$XDG_STATE_HOME/drawbar/pool` cannot be read. |

The configured repositories are the `maintenance.repo` registry that
`drawbar maintenance` runs on, with a relative value taken from your home
directory as maintenance takes it, each `fsmonitor.include` entry that is itself a
repository, and the repository in the current directory. Doctor finds each
one's common git directory without running git, so it still reads a
repository that an old git cannot open. Linked worktrees of one clone share a
common git directory, so they count once.

To tell whether a lease is held, doctor tries a shared lock without waiting
and releases it at once. On Linux it finds the holder in `/proc/locks`, and
times the hold from the modification time the shim sets when it takes the
lease. When that time is older than the holder's process, read from
`/proc/<pid>/stat`, the holder could not set it, and doctor reports the hold
without timing it. On other platforms it reports a held lease without timing
it. Doctor compares the hold with the lease wait the shim uses:
`DRAWBAR_LEASE_WAIT`, else
`AGENT_GIT_LEASE_WAIT`, else `lease.timeout_secs`.

The `systemd.path` check inspects drawbar's own service units, when installed,
and each active systemd user service whose command line or environment points
at git: an `ExecStartPre`, `ExecStart` or `ExecStartPost` word named `git` or
`git-<something>`, or a `GIT_*` variable in its `Environment=` or its
`EnvironmentFile`s. It leaves the other services out, since most never run git
and the user manager's default `PATH` would flag every one of them. A service's
effective `PATH` is the last one its `EnvironmentFile`s set, else its own
`Environment=PATH=`, else the user manager's from
`systemctl --user show-environment`, else systemd's default. The fix names the
place that sets it. A service whose `Exec` line runs a git other than the shim
by its absolute path, such as `ExecStart=/usr/bin/git fetch`, warns too,
whatever its `PATH`. A
wildcard `EnvironmentFile=` is read as a literal file name. Doctor reads all of this with `systemctl --user`, or the
program `DRAWBAR_SYSTEMCTL` names, and skips the check when `systemctl` is
missing or no user manager answers.

The `daemons` checks find each `git fsmonitor--daemon` the way
`drawbar gc-daemons` does and give it the same verdict, without stopping
anything. A daemon is watching when its repository still qualifies, orphaned
when its repository is gone, and unneeded when it is excluded or below the
tracked-file threshold. A daemon `gc-daemons` would stop as
[idle](fsmonitor-daemons.md#idle-daemons) is counted as idle but does not warn,
because the hourly `drawbar-gc-daemons.timer` stops it. RSS is each daemon's `VmRSS`. The inotify count is the
sum of the `inotify wd:` lines in the fdinfo of every inotify descriptor the
user's processes hold, the same per-user total the kernel holds against
`fs.inotify.max_user_watches`. The count is an estimate: an inotify instance
that two descriptors share counts twice. Doctor reads `/proc`, or the tree
`DRAWBAR_PROC` names, and skips both checks when it cannot.

The `lane` checks replace `cargo-lane doctor`, which now runs `drawbar doctor`
(see [cargo-lane](cargo-lane.md#cargo-lane-status-and-drawbar-doctor)). They report
the lane's health as `cargo-lane status` does, in passing lines that never warn:
`lane.slice` names the slice the lane runs in, its state and its memory against
`MemoryMax`, and `lane.runs` counts the runs of the last day by outcome, from
the lane's `runs.jsonl`, and the bypasses, with how many ran outside the slice,
from its `decisions.jsonl`. A bypass record says only whether it ran inside
the slice the lane checked then, `CARGO_LANE_SLICE` or else `cargo-lane.slice`,
so `lane.runs` calls it the lane's slice and names none. `lane.config` names where the lane reads its
settings, and `lane.real-cargo` the real cargo it runs. The lane directory is
named for the binary's version and a digest of the files it carries, so
`lane.dir` checks the one the installed copy runs. A run writes that directory
again when it is missing, but never rewrites one that is there, so a changed
one stays until you move it out of the way and run `drawbar install`.

Doctor reads the git config the way git does outside a repository, with the
real git, and leaves out per-process settings such as `GIT_CONFIG_PARAMETERS`.
It changes nothing. `drawbar doctor --json` prints the report as one JSON
object, with `healthy`, a count per level, and each check's `id`, `level`,
`message` and `fix`. The level is `ok`, `skip`, `warn` or `fail`. A check is skipped when
something it needs is missing, such as a real git to read the config with, and
another check reports that. Doctor exits `0` when no check warned or failed,
`1` when one did, and `2` for a bad argument.
