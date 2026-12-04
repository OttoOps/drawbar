---
status: accepted
date: 2026-12-04
---

# Update in place from a verified release, reusing install and the installed units

## Context and problem statement

`deploy/install.sh` installs a release, and running it again upgrades one. The
user has to fetch the script again and pass the flags they installed with.
When they leave out `--timers`, the timer unit files stay at the old version.
A source checkout upgrades with `git pull`, `cargo build --release` and
`drawbar install` with the right flags. How should drawbar update itself in
one command, without flags, so that every `git` call during the update still
runs a whole shim and a failed update leaves the old install as it was?

## Decision drivers

- A binary that is broken, tampered with or built for another target never
  becomes the `git` on `PATH`.
- Any `git` call during the update runs either the old shim or the new one,
  never a missing or partial file (ADR 0008).
- An update keeps the user's earlier choices (timers, drawbard) and refreshes
  exactly those units, with no flags.
- Restarting drawbard does not fail the fetches it is running (ADR 0017).
- Any failure, Ctrl-C included, leaves the old install as it was, and no
  download is left behind.
- No new HTTP or archive dependency: drawbar already runs `curl` and `tar`
  for `build-git` (ADR 0007).

## Considered options

1. `drawbar update` downloads and checks the release itself, then runs the
   new binary's own `drawbar install`, which refreshes the units that are
   installed.
2. `drawbar update` downloads and runs `deploy/install.sh`.
3. `drawbar update` replaces `~/.local/opt/drawbar/drawbar` itself and leaves
   the units to the user.

## Decision outcome

Chosen: option 1, because the install path in ADR 0008 is already the atomic,
check-then-change swap, and the new binary carries the unit files that match
it.

1. **Find the release.** The release host is `DRAWBAR_RELEASES_URL`, or
   `https://github.com/OttoOps/drawbar/releases` when it is unset or empty.
   Under the rule `deploy/install.sh` applies, the host is https, or plain
   http on `127.0.0.1` or `localhost`. A host whose authority is anything but
   a host name and port, or that carries a query or a fragment, is refused
   without being printed, because error messages quote the host. curl runs
   with `--disable`, so no `~/.curlrc` changes a request or writes a file,
   and without `SSLKEYLOGFILE`, so no TLS secrets are written either. It
   follows redirects only to https, so a plain-http host on loopback cannot
   send it on to another plain-http host. The latest release is the `vX.Y.Z`
   tag in the path of the URL that `<host>/latest` redirects to. Update reads
   each redirect without following it, for at most five hops. It first
   requires each target to be on the host's own origin or https, and only a
   `.../tag/<name>` target ends the lookup, without being fetched. Errors
   name only the host's scheme and authority, never a path, query or
   redirect target, since any of them can carry a token. For the same
   reason they never quote curl's own message, only its exit code and the
   HTTP status. `--version vX.Y.Z`
   names one instead, including an older one, and `<host>/latest` is not
   read. A version part with a leading zero is refused, so a version always
   prints back as the tag it came from. The archive is
   `drawbar-<X.Y.Z>-<target>.tar.gz`, where the target is the musl build on
   Linux and the Mac's own architecture on macOS (arm64 for an x86_64 drawbar
   under Rosetta), as `install.sh` names it. A release resolves only when its
   `SHA256SUMS` lists that archive with a digest of 64 hex digits. Every
   download is a `curl` call with a connect timeout and a total time limit,
   as in `build-git`.
2. **Compare and report.** With no `--version`, a release newer than the
   running drawbar is an update, and one the same or older is up to date. With
   `--version`, any release other than the running version is an update, so a
   downgrade is one. When there is no update, `drawbar update` prints
   `drawbar: up to date (X.Y.Z)` and exits 0 after step 9's unit check.
   `drawbar update --check` changes nothing in the install and exits 0 when
   up to date, 10 when an update is available, and 1 on any error. A bad
   argument exits 2. `drawbar upgrade` is the same command.
3. **Refuse what update cannot do safely.** Before any download for an
   install, update refuses in one line, changing nothing, when:
   - the running binary is not the installed copy,
     `~/.local/opt/drawbar/drawbar`, compared as files, not as path text. The
     line names both paths and says to run `drawbar install` from that build,
     or `deploy/install.sh`;
   - `~/.local/opt/drawbar` or `~/.local/bin` is not writable. The line names
     the directory;
   - `--version` names a release older than the first release whose
     `install` has step 7's `--refresh-units` (the release that ships PR 2's
     install, not the check-only `update`). The line says to use
     `deploy/install.sh --version` for it;
   - another `drawbar update` holds the lock on
     `~/.local/opt/drawbar/update.lock`. Update takes it without waiting and
     keeps it to the end. The install child of step 6 inherits the locked
     descriptor, so the lock lasts until both have exited, even when update
     itself is killed, and two updates never swap or write units at once.

   `--check` works from any binary and takes no lock.
4. **Verify before changing anything.** The archive and `SHA256SUMS` download
   into a scratch directory under `$XDG_CACHE_HOME/drawbar`. The archive's
   SHA-256 must match `SHA256SUMS`, or update stops with nothing changed.
   Update then asks gh whether it holds github.com credentials, without
   printing a token and without taking an error for a sign-out. The probes
   need gh 2.49 or later, the first with `gh attestation`; an older gh
   stops the update and says to upgrade gh or remove it from `PATH`, so
   verification never silently drops for a signed-in user:
   - `gh` not installed: the provenance check is skipped, and update says so.
   - signed in: `gh auth token --hostname github.com` exits 0. Its output,
     the token, is discarded.
   - signed out: that probe fails, no `GH_TOKEN` or `GITHUB_TOKEN` is set,
     and `gh config get -h github.com user` exits 1 with gh's `could not
     find key` message, so gh's own config lists no github.com account. The
     check is skipped and update says so. A failed token lookup alone is not
     enough, since gh reports an unreadable keyring the same way.
   - any other result, such as a configured account whose token gh cannot
     read, stops the update with nothing changed and says to fix gh or run
     `gh auth logout --hostname github.com`.

   When signed in,
   `gh attestation verify <archive> -R OttoOps/drawbar --hostname github.com`
   must pass, and any failure stops the update with nothing changed. The
   token probe reads the active account, the one verify uses, so an expired
   inactive account does not stop it.
5. **Check the new binary before it becomes `git`.** Update unpacks the
   archive with `tar` into the scratch directory, requires
   `drawbar-<X.Y.Z>-<target>/drawbar`, runs it with `--version`, and requires
   the output `drawbar X.Y.Z` for the release it resolved. A binary that does
   not run here, or reports another version, stops the update with nothing
   changed.
6. **Swap through install.** Update runs the new binary's
   `drawbar install --refresh-units`, which copies itself to
   `~/.local/opt/drawbar/drawbar` through a temporary file and a rename and
   swaps each link by rename (ADR 0008). Install checks every entry before it
   writes, so a refusal there changes nothing either.
7. **Refresh exactly the installed units.** `--refresh-units` is a new
   `install` flag. It rewrites each unit file that is installed and is
   drawbar's (a regular file in the systemd user unit directory that starts
   with `# drawbar unit:`, the check `install` already uses) from the new
   binary's embedded copy, and no other. It never adds a unit the user does
   not have, and never enables, disables, starts or stops one, so a timer
   the user removed or disabled stays that way. A unit drawbar did not write
   is never touched. It then runs `systemctl --user daemon-reload`, so the
   timers run on their new definitions. `--timers` and `--drawbard` keep
   their meaning for a first install. On macOS no units exist to refresh.
8. **Restart drawbard safely.** After the reload, `--refresh-units` restarts
   `drawbard.service` only when it is running (`try-restart`), and only when
   systemd loads drawbar's own unit file with no drop-ins, the rule doctor
   already applies before it offers a restart. Otherwise it prints doctor's
   fix and leaves the daemon alone, since a drop-in can change `KillMode`,
   the stop timeout or the program. The unit's `KillMode=mixed` lets the old
   daemon finish its fetches while new fetches take the lease (ADR 0017).
9. **Finish, or resume.** Before the swap, update writes
   `~/.local/opt/drawbar/update.pending`, naming the version it installs and
   whether `drawbard.service` was active, and removes it only after step 7's
   reload and step 8's restart decision have succeeded. A failure after the
   swap, such as a failed `daemon-reload` or restart, leaves a working shim
   of the new version and the marker, and says so, naming `drawbar update`
   as the command that finishes. A plain `drawbar update` looks for the
   marker after its step 3 checks and before any network lookup. When the
   marker names the installed version, update runs steps 6 to 8 and 10 with
   the installed binary: its `drawbar install --refresh-units` copies itself
   over itself, which changes nothing, and repairs whatever links, config
   and units the interrupted install left, as a fresh install would. Install
   writes its `gitconfig.marker` before it commits the config block, so PR 2
   makes install trust the marker only when the config holds drawbar's
   block too. A marker without the block is one whose write never
   committed: install removes it and appends the block again. A crash at
   that point can also leave git's `<config>.lock`, which install cannot
   tell from a git that is writing the file. Install never removes it: it
   stops with nothing changed, names the lock, and says to delete it once
   no git is running, then rerun `drawbar update`. It
   restarts drawbard with `restart` rather than `try-restart` when the
   marker says drawbard was active, removes the marker, and stops there, so
   a resumed downgrade is never upgraded again and a resume works offline.
   A marker naming another version means the swap never happened: update
   removes it and carries on. With no marker, when update finds the running
   version current, it still runs steps 7 and 8 when any installed drawbar
   unit differs from its embedded copy, so a current install with matching
   units changes nothing.
10. **Finish with a health check.** Update runs the installed binary's
    `drawbar doctor` and prints its report. A `fail` makes update exit 1 with
    a line saying the new version is installed and naming the fix doctor gave.
    A `warn` is printed and update still exits 0.
11. **Clean up on every path.** The scratch directory is removed when update
    returns, on success and on every error. Until install starts, `SIGINT`,
    `SIGTERM` and `SIGHUP` make update stop and reap the child it is running
    (curl, gh, tar or the new binary's `--version`), remove the scratch
    directory and exit with the signal's status, leaving the old install
    exactly as it was. Install runs in its own process group, so a Ctrl-C at
    the terminal does not reach it. While it runs, update holds those signals
    until it exits, then cleans up. Install's own temporary files and config
    lock stay install's to finish or remove (ADR 0008), and it leaves each
    file either old or new.
12. **Show available updates in `status`.** `drawbar status` reads a cache in
    `$XDG_CACHE_HOME/drawbar`, never waits on the network, and never writes
    or starts anything, as it does today. The cache holds the latest release
    per release host and target. Only commands that already write may write
    it: a plain `drawbar update` that looks up the latest release, and the
    `drawbar maintenance` timer job, which looks it up at most once a day and
    ignores a failure. `--check` and a `--version` lookup write nothing, so
    `--check` keeps the issue's "change nothing". Without a cache entry less
    than a week old, status says nothing about updates.

`deploy/install.sh` stays the first install. After that the docs point to
`drawbar update`.

### Consequences

- An update needs `curl` and `tar`, which `install.sh` already needs.
- The units always match the binary after an update, so a hand edit to a
  drawbar unit file is lost, as it is on `install --timers`. Drop-ins survive.
- A downgrade writes the older release's units and restarts the older
  drawbard. Releases from before `drawbar update` are reached through
  `install.sh`.
- A drawbard stop still waits at most `TimeoutStopSec=10min` before systemd
  kills its fetches, and their callers fall back to the lease, as ADR 0017
  accepts.
- A user who installed from source keeps upgrading from source. Update does
  not guess where a checkout is.
- Without `gh`, provenance rests on the checksum from the same host.
- Without the maintenance timer, the `status` hint appears only after a
  plain `drawbar update`, which is when it matters least.

## Pros and cons of the other options

### Download and run `deploy/install.sh`

- Good, because one installer stays the single install path.
- Bad, because the user's flags would still have to be rebuilt, so the
  detection lives in drawbar anyway.
- Bad, because running a script fetched at update time trusts it without a
  checksum, and the script needs `bash` where the binary does not.

### Replace the binary and leave the units

- Good, because nothing touches systemd.
- Bad, because the timer and drawbard unit files stay at the old version,
  which is the problem this ADR solves, and an old drawbard refuses every
  request from the new shim until someone restarts it (ADR 0017).
