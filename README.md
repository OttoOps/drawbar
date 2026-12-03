# drawbar

System-wide Git shim and maintenance toolkit for machines running many
concurrent coding agents across linked worktrees.

Documentation: <https://ottoops.com/drawbar/>

In a multi-horse harness, the **drawbar** is the rigid bar every team member
pulls through to move the load together. `drawbar` plays the same role in front
of `git`: concurrent worktrees keep using plain upstream `git`, GitHub/GitLab,
and `git-lfs`, while shared-state operations serialize cleanly instead of
failing with `cannot lock ref` or auto-GC lock races.

## Why

When 10+ coding agents work simultaneously in linked worktrees of a shared
clone:

- Concurrent `git fetch --prune` calls lose compare-and-swap races on
  `refs/remotes/origin/*` (`error: cannot lock ref ... is at A but expected B`).
- Unscheduled `git gc --auto` collides with active worktrees.
- Shell wrappers add ~7 ms of per-call overhead, slowing down small repositories
  by 3-4x on `git status` and `rev-parse`.
- Unscoped `core.fsmonitor=true` spawns background watch daemons on every small
  repo and churns over build directories like `target/`.
- Service daemons (orchestrators, MCP servers, IDE backends) often inherit a
  `PATH` with `/usr/bin` ahead of `~/.local/bin`, bypassing user-local shims.

## Architecture

- **Compiled dual-mode binary (`drawbar` / `git`):** invoked via a
  `~/.local/bin/git` symlink, it acts as a sub-millisecond shim; invoked as
  `drawbar`, it runs management commands (`install`, `uninstall`, `build-git`,
  `gc-daemons`, `maintenance`, `status`, `doctor`, and `bench`).
- **Per-repo lease (`flock`):** serializes shared-state commands (`fetch`,
  `pull`, `gc`, `maintenance`, `repack`, `pack-refs`, `prune`,
  `remote prune`, `remote update`, `worktree prune`) on
  `<common-dir>/drawbar-lease.lock`, with configurable timeout (exit `75` and
  an actionable `fuser` diagnostic).
- **Scoped `fsmonitor`:** passes `-c core.fsmonitor=true -c core.untrackedCache=true`
  only when the real `git` is `>= 2.55` *and* the repository is above the
  tracked-file threshold (or opted in via `~/.config/drawbar/config.toml`).
  Never writes `core.fsmonitor` into shared git config files, so older system
  `git` callers keep working.
- **Background maintenance:** suppresses mid-swarm auto-GC (`-c gc.auto=0`) and
  runs `git maintenance run --auto` on a user timer under the same per-repo
  lease.
- **Files ref backend guard:** sets `init.defaultRefFormat=files` so linked
  worktrees avoid cross-worktree `reftable` stack-lock errors.

## Installing

On Linux or macOS, `deploy/install.sh` installs the latest GitHub release:

```bash
curl -fsSLO https://raw.githubusercontent.com/OttoOps/drawbar/main/deploy/install.sh
bash install.sh             # latest release; add --timers on Linux for the maintenance timers
bash install.sh --uninstall # runs drawbar uninstall
```

The script downloads `drawbar-<version>-<target>.tar.gz` and `SHA256SUMS`, stops
before it changes anything when the archive's checksum does not match, and
checks the build attestation with `gh attestation verify` when `gh` is signed
in. It then runs `drawbar install` from the unpacked archive and passes it
`--force`, `--adopt-legacy` and `--timers`. Linux gets the static musl build.
`--version vX.Y.Z` picks a release, `--target` picks a build, and
`--archive <file> --sums <SHA256SUMS>` installs an archive already on disk.
`DRAWBAR_RELEASES_URL` replaces the GitHub release URL, as an `https` URL or a
plain `http` one on `127.0.0.1` or `localhost`.

`drawbar install` copies the running binary to `~/.local/opt/drawbar/drawbar`
and links `~/.local/bin/drawbar` and `~/.local/bin/git` to that copy, so every
shell or service with `~/.local/bin` ahead of `/usr/bin` on its `PATH` runs git
through the shim:

```console
$ ./target/release/drawbar install
drawbar: installed /home/acme/.local/opt/drawbar/drawbar
drawbar: linked /home/acme/.local/bin/git
drawbar: linked /home/acme/.local/bin/drawbar
drawbar: set init.defaultRefFormat=files in /home/acme/.gitconfig
```

The copy goes through a temporary file and a rename, and each link is a new
symlink renamed over the old path, so a git call that runs during install gets
either the old file or the shim. Running install again replaces the copy and
leaves the links alone, which is how you upgrade after a rebuild.

Install checks everything before it changes anything. It refuses, and changes
nothing, when `~/.local/bin/git` or `~/.local/bin/drawbar` holds something
drawbar did not make, unless you pass one of these:

| Flag | What it replaces |
|---|---|
| `--adopt-legacy` | A `~/.local/bin/git` symlink that resolves to the agent-git wrapper at `~/.local/opt/agent-git/git`, which must still exist. |
| `--force` | Any file or symlink. Install never replaces a directory. |

Install hard-links the entry it replaces into `~/.local/opt/drawbar/displaced/`
before it swaps in its own link, and uninstall moves that entry back. When the
replaced entry is a symlink whose target no longer exists, uninstall deletes it
instead, so it never leaves a dangling link.

When git's global config file leaves `init.defaultRefFormat` unset, counting
any `[include]` files, install appends this block to it and records that it did
in `~/.local/opt/drawbar/gitconfig.marker`:

```ini
[init]
	defaultRefFormat = files
```

The file is the one `git config --global` writes to: `GIT_CONFIG_GLOBAL` when it
is set, else `~/.gitconfig`, else `$XDG_CONFIG_HOME/git/config` when only that
file exists. A value you set yourself, `files` or any other, stays as it is.
Install never sets `worktree.useRelativePaths`, because git older than 2.48
cannot read worktrees created with relative paths.

`drawbar uninstall` removes both links, puts back what install replaced, strips
the block install appended so the config file returns byte for byte, and
deletes `~/.local/opt/drawbar`. When you have edited the config file and the
block is no longer at its end, uninstall runs
`git config --unset init.defaultRefFormat '^files$'` instead, which removes
the value only while it is still `files` and keeps your other settings. It leaves alone a `~/.local/bin` entry that no longer points at
drawbar. Run `hash -r` in open shells afterwards, or bash keeps trying the
cached `~/.local/bin/git` path.

`drawbar install --timers` also installs the systemd user units described in
[Scheduled maintenance](#scheduled-maintenance), and uninstall removes them.

Both commands exit `0` on success, `1` when they refuse or a step fails, and
`2` for a bad argument. See
[ADR 0008](docs/adr/0008-install-by-copy-with-reversible-edits.md).

## Configuration

`drawbar` reads an optional TOML file at
`$XDG_CONFIG_HOME/drawbar/config.toml`, or `~/.config/drawbar/config.toml` when
`XDG_CONFIG_HOME` is unset or relative. Every key is optional, and these are the
defaults:

```toml
[fsmonitor]
mode = "auto"              # "auto", "always" or "never"
min_tracked_files = 3000   # index entries at which "auto" turns fsmonitor on
include = []               # repository paths that always get fsmonitor
exclude = []               # repository paths that never get it

[lease]
timeout_secs = 120         # how long fetch, gc and the like wait for the lease
suppress_auto_gc = true    # run agent calls with -c gc.auto=0
```

Paths in `include` and `exclude` are absolute or start with `~/`.

A missing file means the defaults. When the file is unreadable, is not a
regular file such as a FIFO or a directory, is not valid TOML, or holds an unknown key or a
bad value, the loader ignores the whole file, returns the defaults, and prints
one `drawbar: ignoring ...` line on stderr that names the file and the problem.
The shim reads the file on every call. See [ADR 0003](docs/adr/0003-toml-config-that-fails-open.md).

### Which repositories get `fsmonitor`

The shim puts `-c core.fsmonitor=true -c core.untrackedCache=true` in front of
your arguments when all of these hold, checked in this order:

1. `mode` is not `"never"`, the real git is `2.55` or newer, `--bare` is not
   given, and you did not set `core.fsmonitor` yourself with `-c`,
   `--config-env`, `GIT_CONFIG_PARAMETERS` or `GIT_CONFIG_KEY_<n>`.
2. The shim finds the repository and its index has a valid header. It walks up
   from the working directory, after any `-C`, to `.git`, follows a `.git`
   file's `gitdir:` for a linked worktree, and honors `--git-dir`,
   `--work-tree`, `GIT_DIR`, `GIT_WORK_TREE` and `GIT_INDEX_FILE`. Outside a
   repository, or with a missing, unreadable or malformed index, git runs
   without the flags.
3. No `exclude` entry covers the repository. Exclude wins over include.
4. An `include` entry covers it, `mode` is `"always"`, or the index holds at
   least `min_tracked_files` entries.

An entry covers a repository whose working tree is that path or lies below
it, compared component by component without resolving symlinks, so write
entries the way `pwd -P` prints them. An entry that covers a repository's main
working tree also covers its linked worktrees.

The check spawns nothing and reads 12 bytes of the index. On one workstation,
in a release build, it took about 10 µs in a standard repository and 26 µs in a
linked worktree. [ADR 0004](docs/adr/0004-fsmonitor-qualification-from-the-index-header.md)
has the details.
The flags override a repository's own `core.fsmonitor` and
`core.untrackedCache`, so list a repository that uses an fsmonitor hook such as
Watchman in `exclude`.

## Per-repo lease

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
[ADR 0005](docs/adr/0005-spawn-and-wait-lease-with-signal-forwarding.md).

## Building Git

The shim turns on `fsmonitor` only for a real git of 2.55 or newer.
`drawbar build-git` builds one from the official source tarball into
`~/.local/opt/git-<version>`, where the shim looks for real git before it
falls back to the system one:

```console
$ drawbar build-git
drawbar: built /home/acme/.local/opt/git-2.56.1
```

| Option | Default | Meaning |
|---|---|---|
| `--version <v>` | `2.56.1` | Download `git-<v>.tar.xz` from kernel.org and build it. |
| `--tarball <path>` | | Build a local `git-<v>.tar.xz` or `git-<v>.tar.gz` instead. The version comes from the file name. |
| `--sha256 <digest>` | pinned | The tarball's expected SHA-256. Required for a version drawbar has no pinned digest for. |
| `-j`, `--jobs <n>` | `4` | The `make -j` job count. |
| `--min-free-ram <size>` | `4G` | Refuse to start when `/proc/meminfo` shows less available memory than this. Sizes take `K`, `M`, `G` or `T`. `0` skips the check. |

drawbar pins the SHA-256 of the Git 2.56.0 and 2.56.1 tarballs from
kernel.org's signed `sha256sums.asc`, copies the tarball into a scratch
directory, hashes the copy, and unpacks that same copy only when the digest
matches. `make` builds with `NO_TCLTK` and `NO_GETTEXT` set, so the build
needs a C compiler and the zlib, OpenSSL and libcurl headers, and neither Tcl
nor `msgfmt`. `make install` writes to a staging directory first, and drawbar
moves the result into place only when `libexec/git-core` holds
`git-remote-https` and `git-fsmonitor--daemon`, so a git that cannot fetch
over HTTPS never lands where the shim would pick it up. A host without the
libcurl headers stops earlier, in `make`, with the compiler's error.

It refuses to overwrite an existing `~/.local/opt/git-<version>`, so remove
that directory to rebuild, and `DRAWBAR_MAKE` names a make program other than
`make`. It exits `0` when Git was built and installed, `1` when the build was
refused or failed, and `2` for a bad argument, and every refusal prints one
`drawbar:` line. See
[ADR 0007](docs/adr/0007-build-git-from-a-verified-tarball.md).

## Stopping `fsmonitor` daemons

`drawbar gc-daemons` lists your running `git fsmonitor--daemon` processes, one
line each, and stops the ones `drawbar` no longer wants running:

```console
$ drawbar gc-daemons
4102 kept /home/acme/src/monorepo: left running
4177 below-threshold /home/acme/src/widgets (212 tracked files, under 3000): stopped
4230 excluded /home/acme/src/vendored (fsmonitor.exclude): stopped
4391 orphaned /home/acme/wt/old-branch (working tree is gone): stopped with SIGTERM
```

Each line gives the PID, the verdict, the working tree, and what happened.

| Verdict | Meaning | Stopped |
|---|---|---|
| `orphaned` | Its git dir or working tree is gone, or the working tree path now holds another directory, as after a move. | Yes |
| `excluded` | An `exclude` entry covers the repository, or `mode` is `"never"`. | Yes |
| `below-threshold` | `mode` is `"auto"`, no `include` entry covers the repository, and its index holds fewer than `min_tracked_files` entries. | Yes |
| `kept` | The rules in [Which repositories get `fsmonitor`](#which-repositories-get-fsmonitor) still qualify the repository, or its index cannot be read. | No |
| `unknown` | `drawbar` cannot tell which repository the daemon serves, as when a daemon in a deeply nested repository has lost its working tree. | No |

The verdicts come from the rules the shim uses, so the two never disagree
about a repository. `drawbar` stops a daemon whose repository still exists
with `git fsmonitor--daemon stop`, run by the resolved real git. It sends an
orphaned daemon, or one still running five seconds after that, `SIGTERM` by
its exact PID, through a pidfd, only after it checks that the PID still has
the same owner, command line, and start time. It never
matches processes by name with `pkill -f`, and it only looks at your own
processes.

- `--dry-run`, or `-n`, lists the daemons and stops nothing.
- Paths after the options limit the run to daemons whose repository lies at or
  below one of them, as in `drawbar gc-daemons ~/src/acme`.

It exits `0` when nothing failed, `1` when a daemon could not be stopped,
`/proc` could not be read, or the config file was ignored, and `2` for a bad
argument. While the config file is ignored it stops nothing, so a typo cannot
stop the daemons your `include` list keeps. It reads Linux `/proc` and needs
Linux 5.3 or newer; on other platforms it prints that it is not supported.

A repository that turns `core.fsmonitor` on in its own git config gets its
daemon back the next time git runs there, so list it in `include` if you want
it kept. [ADR 0006](docs/adr/0006-find-fsmonitor-daemons-through-proc.md) says
how `drawbar` finds each daemon's repository.

## Scheduled maintenance

`drawbar maintenance` runs `git maintenance run --auto` in every repository in
git's `maintenance.repo` registry, the list `git maintenance register` adds
to. Each run goes through the shim, so it takes the repository's lease and
waits its turn behind agents fetching in the same clone:

```console
$ git -C ~/src/widgets maintenance register
$ drawbar maintenance
drawbar: maintained /home/acme/src/widgets
drawbar: skipped /home/acme/src/old-clone: not a directory
```

Paths after the command replace the registry, as in
`drawbar maintenance ~/src/widgets`. A registered path that is not a directory
is skipped. A repository whose run fails, including one that could not get
the lease within the wait, is reported, and the rest still run. The command
exits `0` when nothing failed, `1` when a run failed or the registry could not
be read, and `2` for a bad argument.

Plain `git maintenance start` never takes the lease, because git's own
scheduler runs `git for-each-repo`, which starts git from its exec path and
skips the shim.

`drawbar install --timers` writes four systemd user units to
`$XDG_CONFIG_HOME/systemd/user`, or to `~/.config/systemd/user` when
`XDG_CONFIG_HOME` is unset, and enables both timers:

| Service | Runs | Timer | Schedule |
|---|---|---|---|
| `drawbar-maintenance.service` | `drawbar maintenance` | `drawbar-maintenance.timer` | Hourly, up to 10 minutes late |
| `drawbar-gc-daemons.service` | `drawbar gc-daemons` | `drawbar-gc-daemons.timer` | Daily, up to 30 minutes late |

Both services set `LimitNOFILE=1048576` and put `%h/.local/bin` first on
`PATH`. Both timers are persistent, so a run missed while the machine was off
happens at the next boot. The templates are in [`deploy/`](deploy/) and are
built into the binary, so running `install --timers` again after an upgrade
rewrites them to match. Change them with `systemctl --user edit <unit>`
drop-ins, which install leaves alone.

Install refuses, and changes nothing, when a file at one of those names was
not written by drawbar or the systemd user manager is not reachable.
`drawbar uninstall` disables the timers before it removes the unit files.
When `systemctl` fails, it keeps the files, along with the links and the
binary their services run, reports the error, and removes them all on the next
uninstall. `DRAWBAR_SYSTEMCTL` names a `systemctl` other
than the one on `PATH`. See
[ADR 0009](docs/adr/0009-scheduled-maintenance-through-the-shim.md).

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
  lease.timeout_secs = 120
  lease.suppress_auto_gc = true

fsmonitor
  /home/acme/src/widgets, 48210 tracked files
  gets core.fsmonitor: its tracked files reach fsmonitor.min_tracked_files
```

Each section of the report answers one question:

- `install` says whether `~/.local/bin/git` and `~/.local/bin/drawbar` run
  drawbar, and whether the installed copy is in place.
- `real git` names the git the shim runs and its version, found the way the
  shim finds it, or says why no git resolves.
- `resolve cache` says whether the next git call can use the cached real-git
  path (`fresh`) or has to probe the candidates again (`missing` or `stale`).
- `config` names the file it read and lists the settings in force. When the
  shim would ignore the file, the report gives the reason and lists the
  defaults in its place.
- `environment` lists the variables that change the shim, such as
  `DRAWBAR_REAL_GIT` and `DRAWBAR_LEASE_WAIT`, and appears only when one is
  set.
- `fsmonitor` names the repository in the current directory and its
  tracked-file count, and says whether the shim adds `core.fsmonitor` there
  and why.

`drawbar status --json` prints the same report as one JSON object, for scripts
and monitoring. Status takes the real git from a fresh resolve cache, the way
the shim does, and otherwise runs each candidate git with `--version`. It never
writes the resolve cache or any other file. It exits `0` once the report is
printed and `2` for a bad argument.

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
warn  systemd.path: acme-orchestrator.service gets PATH from the user manager without /home/acme/.local/bin, so git run by name in it skips the shim
      fix: run `systemctl --user edit acme-orchestrator.service`, add `Environment="PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin"` under [Service], then run `systemctl --user restart acme-orchestrator.service`
ok    daemons.fsmonitor: 4 git fsmonitor--daemon processes use 38.2 MiB RSS and 61004 inotify watches: 4 watching a repository that qualifies
ok    daemons.inotify: 63117 of 524288 inotify watches (fs.inotify.max_user_watches) in use, 61004 of them by fsmonitor daemons

unhealthy: 2 failed, 1 warned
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
| `systemd.path` | warn | A systemd user service that runs git has no `~/.local/bin` on the `PATH` it runs with, or has `/usr/bin` ahead of it, or runs a git other than the shim by its path, so its git skips the shim. Linux only. |
| `daemons.fsmonitor` | warn | A `git fsmonitor--daemon` is orphaned, excluded, or below the tracked-file threshold, so `drawbar gc-daemons` would stop it. The message counts the daemons, their total RSS and their inotify watches. Linux only. |
| `daemons.inotify` | warn | The user's inotify watches reach 90% of `fs.inotify.max_user_watches`. Linux only. |

The configured repositories are the `maintenance.repo` registry that
`drawbar maintenance` runs on, each `fsmonitor.include` entry that is itself a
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
tracked-file threshold. RSS is each daemon's `VmRSS`. The inotify count is the
sum of the `inotify wd:` lines in the fdinfo of every inotify descriptor the
user's processes hold, the same per-user total the kernel holds against
`fs.inotify.max_user_watches`. The count is an estimate: an inotify instance
that two descriptors share counts twice. Doctor reads `/proc`, or the tree
`DRAWBAR_PROC` names, and skips both checks when it cannot.

Doctor reads the git config the way git does outside a repository, with the
real git, and leaves out per-process settings such as `GIT_CONFIG_PARAMETERS`.
It changes nothing. `drawbar doctor --json` prints the report as one JSON
object, with `healthy`, a count per level, and each check's `id`, `level`,
`message` and `fix`. The level is `ok`, `skip`, `warn` or `fail`. A check is skipped when
something it needs is missing, such as a real git to read the config with, and
another check reports that. Doctor exits `0` when no check warned or failed,
`1` when one did, and `2` for a bad argument.

## Measuring shim overhead

`drawbar bench` times git run directly with the real git against git run
through the `~/.local/bin/git` shim, and reports what the shim adds:

```console
$ drawbar bench --repo ~/src/widgets
drawbar bench 0.1.0

real git  /home/acme/.local/opt/git-2.56.1/bin/git (git 2.56.1)
shim      /home/acme/.local/bin/git
repo      /home/acme/src/widgets
runs      50 of each command each way, after 5 warmup

git --version
  direct    median  0.852 ms  p95  1.143 ms
  shim      median  1.214 ms  p95  1.581 ms
  overhead  median +0.362 ms  p95 +0.438 ms

git status --porcelain
  direct    median 41.302 ms  p95 44.826 ms
  shim      median 41.718 ms  p95 45.407 ms
  overhead  median +0.416 ms  p95 +0.581 ms
```

Bench runs `git --version` and `git status --porcelain`, each through the real
git the shim resolves and through the shim, and reports the median and the p95
of each, then the overhead: the shim's median minus the direct median, and the
same for the p95. Both run in the repository with the same environment, so the
shim run includes everything the shim does there: resolving the real git,
reading the config, the auto-GC guard, and any `core.fsmonitor` flags. When the
shim turns `fsmonitor` on for a large repository, its `git status` can beat the
direct run, and the overhead is negative.

Each round runs every command both ways and alternates which runs first, so a
change in machine load falls on both. Warmup rounds run first and are not
counted.

| Option | Default | Meaning |
|---|---|---|
| `--repo <path>` | the current directory | Where `git status` runs. The report names the repository's top level. |
| `--iterations <n>` | `50` | Counted runs of each command each way, from 1 to 10000. |
| `--warmup <n>` | `5` | Uncounted runs before them, from 0 to 10000. |
| `--json` | | Print one JSON object instead of text. |

`drawbar bench --json` prints the `real_git` path and version, the `shim`, the
`repo`, `iterations`, `warmup`, and one entry per command in `commands`, each
with `direct`, `shim` and `overhead` times as `median_us` and `p95_us` in
whole microseconds. The text report shows the same values in milliseconds.
Bench exits `0` once the report is printed, `1` when the shim is not
installed, no real git resolves, the path is not in a git repository, or a
timed git command fails, and `2` for a bad argument.

## Shim exit status

For unleased commands `drawbar` replaces itself with the real `git` through
`exec`, so the caller sees git's own exit code, or git's death by signal,
exactly as it would without the shim, and signals sent to the shim reach git
directly. Leased commands report git's status the same way, as described
above. `drawbar` exits with a status of its own only when git never starts:

| Status | Meaning |
|---|---|
| `75` | A leased command did not get the lease, because another git command held it for the whole wait or the lock file could not be opened. |
| `78` | The real `git` could not be resolved, because `DRAWBAR_DEPTH` reached 16, `DRAWBAR_REAL_GIT` or `AGENT_GIT_REAL` names the shim or a copy of it, or no candidate is a usable git. |
| `126` | The resolved git exists but could not be executed. |
| `127` | The resolved git disappeared before it could be executed. |

Each of these prints one `drawbar:` line on stderr that names the cause and
the fix. See [ADR 0002](docs/adr/0002-exec-based-shim-passthrough.md).

## Auto-GC guard

In shim mode `drawbar` puts `-c gc.auto=0` ahead of the caller's arguments,
so the `git gc --auto` that commands such as `fetch`, `merge` and `commit`
start on their own finds no work to do while sibling worktrees are busy.
Explicit `git gc` and `git maintenance` run without it, and that holds when
global flags come first, as in `git -C widgets gc`. A `-c gc.auto=<n>` the
caller passes still wins, because git keeps the last value it reads.

Set `DRAWBAR_GC_AUTO_GUARD=0` to turn the guard off, or any other non-empty
value to turn it on. When the variable is unset or empty,
`lease.suppress_auto_gc` in the config decides, and it defaults to `true`.

## Roadmap

- **Phase 1 (`track: phase-1`):** Compiled `git` shim with cached real-git
  resolution, per-repo `flock` lease, scoped `fsmonitor`, `build-git` /
  `install` / `uninstall`, scheduled maintenance, and `drawbar doctor` / `bench`.
- **Phase 2 (`track: phase-2`):** Optional `drawbard` user daemon for
  single-flight `git fetch` coalescing across concurrent workers, with
  fail-open fallback to the Phase 1 lease.
- **Phase 3 (`track: phase-3`):** Cross-repo `drawbar worktree audit` / `prune`
  with safe `fsmonitor--daemon` teardown and build-artifact disk reporting.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
```

See [.github/CONTRIBUTING.md](.github/CONTRIBUTING.md) for DCO signoff and PR
guidelines, and [docs/adr/README.md](docs/adr/README.md) for architecture
decisions.

## License

MIT. See [LICENSE](LICENSE).
