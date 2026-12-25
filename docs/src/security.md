# Security model

drawbar sits in front of `git` for every agent and service you run, so a flaw
in it runs with your rights. The model below says whose rights those are, what
the shim does to avoid running the wrong `git`, and what each command that
changes your machine checks before it does.

## Trust boundary

drawbar runs as the user who installed it. It needs no root, installs nothing
system-wide, and Phase 1 has no daemon and no socket
([ADR 0001](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0001-compiled-git-shim-and-per-repo-lease.md)).
Phase 2 adds `drawbard`, a per-user daemon on a Unix socket that runs a
`git fetch` for the shim
([ADR 0014](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0014-coalesce-equivalent-fetches-in-a-fail-open-daemon.md)).
A leased `git fetch` sends it the real git's path, the working directory with
its device and inode, the umask, the arguments, the lease wait and the whole
environment, which can hold tokens. The shim sends nothing unless every
directory and symlink from the root to `$XDG_RUNTIME_DIR` belongs to root or
this user, any of them another user can write to is sticky, the `drawbar`
directory below it belongs to this user with no group or other access, and the
socket is a socket, not a symlink, that belongs to this user. Otherwise it
runs its own fetch under the lease. The daemon opens the working directory by
its path, so it refuses a request whose path passes through a directory that
belongs to another user, that another user can write to without the sticky
bit, or that a group can write to unless the group is this user's private group
and the directory has no access ACL: no other user can then put their own
repository at that path. Once the path passes, the daemon holds the directory
open, refuses it unless it is the one the shim runs in, and on Linux starts
every git from the directory it opened. Right before the fetch it refuses the
request if the path no longer names that directory
([ADR 0016](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0016-serve-only-working-directories-no-other-user-can-change.md),
[ADR 0036](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0036-serve-working-directories-only-my-private-group-can-write.md)).

With `drawbard.share_worktrees` on, one fetch can answer requests from
different worktrees of one clone, and drawbard writes each other caller's
`FETCH_HEAD` under the lease, in place, at the path git names for it. It shares
only between requests with the same environment, less the variables its
denylist and `drawbard.key_ignore_env` remove from every such fetch, and the
same effective config, so a credential helper, askpass program or SSH command
never runs with another caller's value. Every caller runs as the same user,
and every working directory has passed the checks above
([ADR 0037](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0037-share-fetches-across-worktrees-under-a-repository-key.md)).

Other processes that run as the same user share that trust boundary. They can
already run anything drawbar can, so drawbar treats these inputs as trusted:
the environment (`DRAWBAR_REAL_GIT`, `DRAWBAR_LEASE_WAIT`, `DRAWBAR_MAKE`,
`DRAWBAR_SYSTEMCTL` and the other `DRAWBAR_*` variables), the config file, and
everything under `~/.local/opt` and `~/.local/bin`. The checks below defend
against a wrong `git` being run by accident, a corrupted download, and a
half-finished install. They do not defend against another process of the same
user.

The crate denies `unsafe_code` in `Cargo.toml`. System calls such as `flock`,
`kill` and `waitid` come from the safe API of `rustix`, and signal handling
from `signal-hook`
([ADR 0005](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0005-spawn-and-wait-lease-with-signal-forwarding.md)).

## Finding the real git

The shim never searches `PATH` for `git`, so a directory an attacker or a
mistake puts ahead of `/usr/bin` cannot choose the binary it runs. It tries a
fixed list of candidates in order:

1. `$DRAWBAR_REAL_GIT`,
2. `$AGENT_GIT_REAL`, the shell prototype's name for it,
3. the newest `~/.local/opt/git-2.56.*/bin/git`,
4. the newest `~/.local/opt/git-2.*/bin/git`,
5. `/usr/bin/git`.

A candidate must be an absolute path to a regular file with an execute bit. The
shim then rejects it when any of these holds:

- it is the running executable, by canonical path or by device and inode,
- its bytes contain a marker string that every drawbar build embeds, so a copy
  of the shim, however it was renamed or moved, is recognized,
- `--version`, run with a 2 second timeout and a 4 KiB output cap, does not
  answer like git. The probe runs with `DRAWBAR_DEPTH` already at its limit, so
  a wrapper that execs the shim refuses at once instead of looping.

A rejected candidate is skipped, except for an explicit override. A
`DRAWBAR_REAL_GIT` or `AGENT_GIT_REAL` that names the shim or a copy of it
fails resolution with exit `78` and a message naming the variable, because
following it would loop and quietly running the next candidate would hide the
mistake
([ADR 0002](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0002-exec-based-shim-passthrough.md)).

As a second guard, every git the shim starts gets `DRAWBAR_DEPTH` one higher
than its own. At 16 the shim refuses to run and exits `78`.

The shim hands your arguments to git as raw bytes with no shell in between, so
a repository path or argument is never reparsed. It adds only its own `-c`
flags ahead of them. Its diagnostics
are one line each, with any newline in a path or variable escaped, so a hostile
file name cannot forge extra output lines.

### The resolve cache

So that the common call stays under a millisecond, the shim caches the answer in
`$XDG_CACHE_HOME/drawbar/real-git.cache`, or `~/.cache/drawbar/real-git.cache`.
`XDG_CACHE_HOME` and `HOME` count only when they are absolute paths. A hit costs
one small file read and a `stat` of the opt directory, the cached git, and each
higher-priority candidate that was skipped, and it spawns nothing. The entry is
used only while the override variables, the opt directory's modification time,
and each stat (device, inode, size, mode and modification time) still match
what was probed, so replacing or adding a candidate sends the next call back
through the probes. A candidate whose probe failed is not cached. The shim
writes the entry to a temporary file and renames it into place, so a concurrent
call reads the old entry or the new one, never half of one.
`drawbar status` reads the cache without writing it.

## The event log

The shim and drawbard append records to `$XDG_STATE_HOME/drawbar/events.jsonl`,
or `~/.local/state/drawbar/events.jsonl`: the shim after a lease wait of 100
milliseconds or more and when it ended a stalled fetch, drawbard once per request it answers. A record holds times, process IDs, a repository's common directory, a git
command name, durations, exit statuses, short reason names, the names of a
drawbard request's environment variables, and keyed ids of a drawbard request's
key, its parts and each variable's value, never arguments, environment values
or file contents. Failed fetch records also carry a fixed `error` class and a
redacted `stderr` line (the first `fatal:` or `error:` line, with URL userinfo
removed, credentials and token-looking strings replaced by `[redacted]`, and
the text capped at 200 bytes); successful records carry neither and hold no
remote URLs. The directory is `0700` and the file
`0600` whatever the umask; a link, a file with a second hard link, or a
directory or file another user owns, is never written to, and nothing is
made, changed or written below a directory another user owns or can write to
without the sticky bit. The file is rotated
to `events.jsonl.1` before a record would take it past 4 MiB, and records are
dropped while it cannot be, as is a record larger than 4 MiB. A
failed write is skipped and never changes what git does.

## The lease lock file

Commands that rewrite refs and packs take an exclusive `flock` on
`<common-dir>/drawbar-lease.lock` ([Per-repo lease](per-repo-lease.md)).

- **Close-on-exec.** The lock file is opened with `O_CLOEXEC`, so git and any
  process git starts, such as a detached `git maintenance` or a hook, never
  holds the lease. The kernel releases it however the shim exits
  ([ADR 0005](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0005-spawn-and-wait-lease-with-signal-forwarding.md)).
- **Permissions.** The shim creates the file exclusively (`O_EXCL`) with mode
  `0644` whatever the caller's umask, so every user of the repository can open
  it to lock it from the moment it exists. Otherwise it opens the file
  read-only, since `flock` needs no write access, so a lock file that another
  user created still serializes both users. The shim sets the umask briefly
  before it starts any thread, so the change reaches no other file.
- **Refusal paths.** When git cannot name a common directory, as outside a
  repository, the command runs unleased and git reports its own error. Once git
  has named it, a lock file that cannot be opened or locked stops the command
  with exit `75` and one line naming the file, because running git unleased
  there would bring back the races the lease prevents. A lease still held when
  the wait ends also exits `75`. In both cases git never ran.
- **Stalled fetches.** On Linux, `drawbar` ends a leased fetch that made no
  progress for `lease.fetch_stall_secs`. It signals only git and the processes
  below it in `/proc`, each matched by process ID and start time right before
  the signal. It signals nothing where `/proc` belongs to another PID namespace,
  since its process IDs name other processes there. It releases the lease once
  git has exited, and the others have too or 5 seconds have passed since
  `SIGKILL`
  ([ADR 0055](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0055-end-a-fetch-that-stalls-while-it-holds-the-lease.md)).
- **The lease is advisory.** It orders processes that take it. A process that
  can open the file can also hold it, and everyone else waits, up to
  `lease.timeout_secs` (120 seconds by default), then exits `75`.
- **Stamp.** A taken lease sets the file's modification time to now, which
  `drawbar doctor` uses to tell how long it has been held. A user who cannot
  write the file leaves the time as it was.
- **Signals.** The shim forwards `SIGTERM`, `SIGINT`, `SIGHUP` and `SIGQUIT` to
  git and stops forwarding before it reaps git, so it never signals a process ID
  the kernel has handed to something else. When git dies of a signal, the shim
  turns off its own core dumps (`RLIMIT_CORE` and `PR_SET_DUMPABLE` to 0) and
  dies of the same signal.

## The maintenance stamp

When `drawbar maintenance` finishes in a repository, it sets the modification
time of `<common-dir>/drawbar-maintenance.stamp` to now, creating it empty with
mode `0644` less the umask. It opens the file with `O_NOFOLLOW` and
`O_NONBLOCK` and never truncates or writes to it, so a link at that name is
never followed and a FIFO there is never waited on. A stamp it cannot set is
reported and does not fail the run. `drawbar status` reads only the stamp's
modification time, and only when it is a regular file
([ADR 0029](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0029-check-maintenance-coverage-and-stamp-each-run-in-the-repository.md)).

## Stopping fsmonitor daemons

`drawbar gc-daemons` only looks at processes whose real and effective user ID
are yours. It signals a daemon by its exact PID through a pidfd, opened before
it checks the PID's owner, command line and start time again, so a PID that
changes hands after the check is never signaled. It never matches by name with
`pkill -f`. When the config file is ignored it stops nothing
([ADR 0006](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0006-find-fsmonitor-daemons-through-proc.md)).

## Pruning worktrees

`drawbar worktree prune` decides that a worktree is clean, merged and pushed
from what it reads in the repository's common git directory: refs, each
worktree's index and `locked` file, and the upstreams in its config. Another
user who can write there could make your worktree look safe to remove, and
prune, by hand or on its timer, would then delete it. So before any git runs in
a repository, prune follows the repository's path to its git directory and
common directory itself, through the first `.git` at or above it, a `gitdir:`
line and a `commondir` file, and checks each step. It skips the repository, and
prints `skipped, untrusted:` with the first path that failed and why, when:

- a directory on the way to the repository's path, or to a directory a `.git`,
  `gitdir` or `commondir` entry leads to, belongs to a user other than root or
  you, or another user can write to it without the sticky bit,
- one of those entries belongs to another user or another user can write to it,
- anything inside the git directory or the common directory belongs to a user
  other than root or you, or another user can write to it, sticky bit or not,
  or is a symlink that leads nowhere or through a directory that fails the
  first point, or
- git then names a common directory other than the one prune checked.

Group write access does not count as another user's when the group is your
private group, your primary group with no other user in it, as under a `002`
umask with one group per user, and the entry has no POSIX ACL, whose mask the
group bits would then be. drawbar reads the group from `/etc/passwd` and
`/etc/group`, and only when `/etc/nsswitch.conf` names no other source of users
and groups than `files`, `compat`, `systemd` while `/run/systemd/userdb` holds
only systemd's own services and GDM's, and `sss` while sssd has no socket to
answer on. A group that has another member, or that another user has as primary
group, is not private, and on a system with LDAP, winbind, NIS, a running sssd
or another userdb service no group is. On systems where drawbar does not read ACLs, every group-writable
entry fails. See
[Pruning worktrees](worktree-prune.md#repositories-other-users-can-write) and
[ADR 0031](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0031-prune-only-repositories-no-other-user-can-change.md).

## The boat pool

`drawbar pool` runs the boat CLI that `boat` in the `[pool]` table names, by its
absolute path. With no `boat` key it takes the one `drawbar install` recorded as
the link `~/.local/opt/drawbar/real-boat`, beside the drawbar binary, so a
caller's `PATH` does not choose the CLI. Install checks `PATH` before an earlier
record, and both paths check `~/.ascii/bin/boat` last. Searching `PATH` skips
`~/.local/bin` (compared by the directory itself so a symlink or `..` that leads
there is skipped too), and every source skips or rejects any drawbar binary and
any path that runs through `~/.local/bin/boat`, so it never runs a `boat` shim
in the real CLI's place. A `boat` key that names an unusable path, a drawbar
binary, or a path running through `~/.local/bin/boat` is an error without
falling back, and install leaves the shim off when no real boat resolves. It
passes boat an argument list, never a shell line, and kills a call that outlives
its deadline.

The pool keeps its state in `$XDG_STATE_HOME/drawbar/pool`. drawbar creates the
directory `0700` and uses it only when it is a directory this user owns that
group and others cannot open, and no other user can change a directory above
it; otherwise every pool command refuses. It writes the state file `0600`
through a rename. The state and every answer keep only the names of the
variables an agent passes with `--env`, `-e` or `--environment`, never their
values, which go to `boat new` alone, and only the name of a `boat new` option
the pool does not know. An argument that is not UTF-8 is refused without being
printed.

The pool stops and deletes only sandboxes it holds in its state, and stopped
sandboxes named as the pool names them: `pool-any-*`, `pool-cargo-*` and
cargo-lane's one-shot `cargo-lane-run-*`, `cargo-lane-mutants-*` and
`cargo-lane-golden-*`. It never stops a running sandbox it
does not hold. Just before each stop or delete it checks that it still holds
the sandbox, asks boat about it again, and leaves it when its name or state
changed since the list. A release by lease token ends only that lease, never a
later borrower's. See
[The boat pool](boat-pool.md#reaping).

### The boat shim

`~/.local/bin/boat`, a link to the drawbar binary, is the boat shim. For every
command it does not handle it runs the real boat that the pool finds, by the
same rules, with its own argument list in place of its process and in the
caller's environment. It refuses billing, key and account commands, exit `77`,
before they reach boat. The pool's own boat calls run with `XDG_CONFIG_HOME`
set to `pool.boat_config_home` and `BOAT_NO_UPDATE=1`, and only when that
directory is owned by this user and group and others cannot write it;
otherwise every call that needs the pool exits `75`. So the key that starts,
stops and deletes sandboxes can live there, apart from the boat config agents
use.

`boat stop` and `boat delete` hand a pool sandbox back only for the agent that
leased it, which the lease records as a digest of the agent's session id, or of
its working directory, so the state holds no session id. The state also keeps the name an
agent gave `boat new --name`. cargo-lane takes every sandbox it uses from the
pool, so the shim trusts no caller for where it runs from: a lane script's
`boat` calls go through it as any agent's do, in the caller's environment
([ADR 0045](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0045-draw-the-cargo-lanes-sandboxes-from-the-pool.md)).

Every agent runs as the same user, can read the pool's boat config and can set
any variable, so these rules keep agents from mistakes, such as a late
`boat delete` that would take another agent's sandbox, and do not stop a
process that sets out to get around them. See
[The boat shim](boat-pool.md#the-boat-shim) and
[ADR 0044](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0044-hand-a-pooled-sandbox-back-only-for-the-agent-that-leased-it.md).

### browser-lane

[`browser-lane`](browser-lane.md) sends a worktree to a boat sandbox only for a
repository in `lane.browser.repos`, which is empty by default and which an agent
session's override cannot change. It leaves out files git ignores, `.env*`,
`*.pem` and `credentials*`, and a directory given with `--with` goes without the
last three. `browser-lane golden` sends the committed files of the default
branch under the same rules, without their history, and the snapshot it saves
holds them until a new one replaces it or you delete it. The sandbox starts from
a snapshot built with `--no-env`, so it holds none of the account's logins, and
each run and each golden checks that before it sends a file. A handed-back
sandbox still holds the worktree until the next run replaces it or the pool
deletes it. What comes back is unpacked only into the `--out` directory, and,
after a failed run, into `test-results/` and `playwright-report/` when git
ignores them.

## Building Git

`drawbar build-git` downloads source and compiles it, so it checks the source
first
([ADR 0007](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0007-build-git-from-a-verified-tarball.md)):

- **Pinned digests.** The SHA-256 of each supported tarball (Git 2.56.0 and
  2.56.1, `.tar.gz` and `.tar.xz`) is in the binary, copied from kernel.org's
  signed `sha256sums.asc`. drawbar does not fetch a checksum file at build time,
  because a digest fetched from the same mirror as the tarball proves nothing
  about the tarball.
- **Hash what is unpacked.** The download, or a copy of `--tarball`, lands in a
  scratch directory under the cache directory. drawbar hashes that copy and
  unpacks the same copy, so a file that changes after the check never reaches
  `tar`. A mismatch stops the build before anything is unpacked.
- **Download.** `curl -fsSL --proto =https --tlsv1.2` from kernel.org's mirror.
  `tar` runs with `--no-same-owner`.
- **Your digest is your decision.** A version or tarball with no pinned digest
  builds only when `--sha256` supplies one, and drawbar checks the file against
  it and nothing else.
- **Stage, verify, rename.** `make install` writes to a staging directory. drawbar
  checks that `libexec/git-core` holds `git-remote-https` and
  `git-fsmonitor--daemon`, then renames the tree onto
  `~/.local/opt/git-<version>`. A build that fails at any step removes its
  scratch and staging directories and leaves the destination untouched.
- **Never overwrite.** drawbar refuses to build when the destination exists.
- **Bounded.** `make -j4` by default, and a refusal to start below 4 GiB of
  available memory, so a build on a shared machine cannot exhaust it.

## Install and uninstall

`drawbar install` changes a short, fixed list of paths, all in your home
directory
([ADR 0008](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0008-install-by-copy-with-reversible-edits.md)):

| Path | Change |
|---|---|
| `~/.local/opt/drawbar/drawbar` | The running binary, copied through a temporary file and a rename. |
| `~/.local/bin/git`, `~/.local/bin/drawbar` | Symlinks to that copy, each created under a temporary name and renamed over the old path. |
| `~/.local/opt/drawbar/displaced/` | Hard links to any entry the symlinks replaced. |
| Git's global config file | An `[init] defaultRefFormat = files` block, appended only when `init.defaultRefFormat` is unset. |
| `~/.local/opt/drawbar/gitconfig.marker` | A record of whether install appended that block and whether it created the file. |
| The systemd user unit directory | Four unit files, only with `--timers`, `drawbard.service`, only with `--drawbard`, and two unit files, only with `--prune-worktrees`. |

What keeps it reversible:

- **Check, then change.** Install reads every `~/.local/bin` entry and the
  config value before it writes anything, so a refusal leaves the home directory
  as it was.
- **Replace only on request.** An entry drawbar did not make is replaced only
  with `--force`, or with `--adopt-legacy` for the agent-git prototype's
  symlink. `--adopt-legacy` decides by asking the filesystem whether the link
  resolves to the same file as `~/.local/opt/agent-git/git`, never by comparing
  link text, because a symlinked `~/.local/bin` or a `..` after a symlink can
  make matching text point elsewhere. Install never replaces a directory.
- **Keep what was replaced.** Install hard-links the old entry into `displaced/`
  before the swap, and uninstall moves it back.
- **Edit git config the way git does.** drawbar creates `<file>.lock`
  exclusively before it reads the file and renames the lock over the file to
  commit, so no `git config` write can land between its read and its write. A
  symlinked config file is locked and written at its target.
- **Strip the exact bytes.** Uninstall removes the recorded bytes when the file
  still ends with them. When it does not, it runs
  `git config --unset init.defaultRefFormat '^files$'`, which removes the value
  only while it is still `files`.
- **Never `worktree.useRelativePaths`.** Install does not set it, because git
  older than 2.48 cannot read such worktrees.
- **Uninstall finishes.** Each step runs even when an earlier one fails, every
  failure is reported, and a `~/.local/bin` entry that no longer points at
  drawbar is left alone.

Deleting `~/.local/opt/drawbar` by hand loses the displaced entries and the
marker, and uninstall can then no longer restore `~/.local/bin/git` or remove
the config block.

## The install script

`deploy/install.sh` downloads a release and hands it to `drawbar install`. It
checks the download before it runs anything from it:

- **Checksum.** It reads the archive's SHA-256 from the release's `SHA256SUMS`
  and stops, changing nothing, when the archive is not listed or the digest does
  not match.
- **Attestation.** When `gh` is installed and signed in, it runs
  `gh attestation verify` against `OttoOps/drawbar` and stops when that fails.
  When `gh` is missing or not signed in, it says it skipped the check. The
  checksum file comes from the same release as the archive, so on its own it
  catches a corrupt or mismatched download. The attestation ties the archive to
  the release workflow's build, which attests every release and signs and
  notarizes the macOS binaries
  ([ADR 0010](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0010-adopt-the-t3-codemode-release-pipeline.md)).
- **Local archives.** `--archive` with `--sums` checks the checksum only and
  prints the `gh attestation verify` command to run yourself.
- **Transport.** `DRAWBAR_RELEASES_URL` must be an `https` URL, or plain `http`
  on `127.0.0.1` or `localhost`, and `curl` follows redirects only to the same
  scheme.
- **Shape.** The archive must be named `drawbar-<version>-<target>.tar.gz` and
  hold a `drawbar` binary that runs on this machine. It is unpacked into a
  temporary directory that the script removes on exit.

## Updating in place

`drawbar update` makes the same checks as the install script before anything
changes, with no flag to turn them off
([ADR 0018](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0018-update-in-place-from-a-verified-release.md)):

- **Checksum and attestation.** The archive's SHA-256 must match `SHA256SUMS`.
  When `gh` holds github.com credentials, `gh attestation verify` against
  `OttoOps/drawbar` must pass. A `gh` too old for `gh attestation`, or one with
  a configured account whose token it cannot read, stops the update rather than
  skip the check, so verification never drops silently for a signed-in user.
  `--require-attestation`, which `--json` needs, stops the update in every case
  where that check cannot run, and also ties the archive to `release.yml` and
  the release's own tag, so an archive built from a branch or for another
  release fails
  ([ADR 0054](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0054-bind-managed-installs-to-the-reviewed-plan.md)).
- **Transport.** The release host follows the install script's rule. `curl`
  runs without `~/.curlrc` or `SSLKEYLOGFILE`, follows redirects only to
  `https`, and every error names only the host's scheme and authority, since a
  path or redirect can carry a token. `curl` reads each URL from a config on
  its stdin, so a token never shows in its command line, which other local
  users can read. The release cache that `drawbar status` reads names each
  host by a SHA-256 of its URL, and status ignores it unless only the user can
  change it. Its directory, where downloads also unpack, is made private to the
  user, and
  update refuses one that is a link or that another user owns, or one under a
  directory that another user owns or that its group or other users can write,
  unless that directory is sticky like `/tmp`.
- **The new binary.** It must be the archive's `drawbar`, report the release's
  version and run here before it is installed, through its own
  `drawbar install`, so the swap is install's check-then-change rename.
- **Who runs it.** Only the installed copy updates, one update at a time under
  `~/.local/opt/drawbar/update.lock`, and only into directories the user can
  write.

## The systemd units

`drawbar install --timers` writes four units to the systemd user directory
(`~/.config/systemd/user`, or under `$XDG_CONFIG_HOME`),
`drawbar install --drawbard` writes `drawbard.service` there, and
`drawbar install --prune-worktrees` writes the worktree prune timer and its
service there, so nothing runs
as root and nothing is system-wide
([ADR 0009](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0009-scheduled-maintenance-through-the-shim.md)):

- Every unit starts with a `# drawbar unit:` line. Install refuses, changing
  nothing, when a file at one of those names does not, or when
  `systemctl --user show -p FragmentPath` says systemd loads the unit from
  another file. Uninstall leaves such a file alone, and does not stop or
  disable a unit systemd loads from another file.
- The timers' services are `Type=oneshot`, run `%h/.local/bin/drawbar`, and set
  `PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin` and `LimitNOFILE=1048576`.
  The maintenance and worktree prune services also run at `Nice=10` with idle
  I/O scheduling.
- The worktree prune service deletes worktrees and branches, so only
  `--prune-worktrees` installs it, never `--timers` or `drawbar update`. It runs
  `drawbar worktree prune --merged --branches --apply` with no `--allow`, so
  every skip in [Pruning worktrees](worktree-prune.md) holds.
- `drawbar maintenance` starts each repository's run through the shim, so it
  takes the repository's lease and waits its turn behind agents. Maintenance
  never bypasses the lease.
- The units are built into the binary, so `install --timers` writes the units
  that match the binary it installs. Customize them with `systemctl --user edit`
  drop-ins, which drawbar does not touch.
- Uninstall disables the timers, stops a worktree prune run in progress, and
  stops and disables `drawbard.service` before it removes any unit file, so a failed `systemctl` cannot leave an
  enabled unit with a dangling link.
- `drawbard.service` runs `%h/.local/bin/drawbar daemon` with the same `PATH`
  and `LimitNOFILE`, and `XDG_RUNTIME_DIR=%t`. Its `KillMode=mixed` sends
  `SIGTERM` to the daemon alone, so the fetches it runs for other processes
  finish before it exits. It is `Type=notify` with systemd's default
  `NotifyAccess=main`, so systemd takes readiness only from the daemon's own
  process, and the daemon starts each git with the caller's environment, which
  leaves out its `NOTIFY_SOCKET` ([ADR 0021](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0021-tell-systemd-when-drawbard-listens.md)).
  Uninstall removes `$XDG_RUNTIME_DIR/drawbar` only
  when it belongs to you and no daemon holds its lock
  ([ADR 0017](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0017-run-drawbard-as-a-user-service-that-stops-without-killing-fetches.md)).

The units set no sandboxing options such as `ProtectHome`. They run with your
full user rights, like any other command you run.

## Reporting a vulnerability

Report suspected vulnerabilities privately through the
[security policy](https://github.com/OttoOps/drawbar/blob/main/.github/SECURITY.md),
not in a public issue or pull request.
