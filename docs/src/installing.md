# Installing

On Linux or macOS, `deploy/install.sh` installs the latest GitHub release the
first time. After that, `drawbar update` upgrades it; see [Updating](#updating).

```bash
curl -fsSLO https://raw.githubusercontent.com/OttoOps/drawbar/main/deploy/install.sh
bash install.sh             # latest release; add --timers on Linux for the maintenance timers
bash install.sh --uninstall # runs drawbar uninstall
```

The script downloads `drawbar-<version>-<target>.tar.gz` and `SHA256SUMS`, stops
before it changes anything when the archive's checksum does not match, and
checks the build attestation with `gh attestation verify` when `gh` is signed
in. It then runs `drawbar install` from the unpacked archive and passes it the
`--force`, `--adopt-legacy`, `--timers`, `--drawbard` and `--prune-worktrees` flags you gave the script. Linux gets the static musl build.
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
drawbar: wrote the cargo lane to /home/acme/.local/opt/drawbar/lane/0.28.0-5f0c3a9e1b2d4c6a
drawbar: linked /home/acme/.local/bin/cargo
...
drawbar: installed the cargo lane: cargo builds, tests and lints now run in cargo-lane.slice, capped at half the CPUs and half the memory; to switch it off, set enabled = false under [lane] in /home/acme/.config/drawbar/config.toml and run drawbar install again
```

The copy goes through a temporary file and a rename, and each link is a new
symlink renamed over the old path, so a git call that runs during install gets
either the old file or the shim. Running install again replaces the copy and
leaves the links alone, which is how you upgrade after a rebuild from source.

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

On Linux, `drawbar install` also installs the cargo lane, which runs agents'
cargo builds, tests and lints in one capped systemd slice. It writes the lane's
scripts under `~/.local/opt/drawbar/lane`, links `~/.local/bin/cargo`,
`cargo-lane`, `mutants-remote`, `boat-cargo` and `browser-lane` to the copy, and writes
`cargo-lane.slice` and the lane's services and timers in
`~/.config/systemd/user` without enabling a timer. It stops and removes
`cargo-lane-pool.service` and `.timer`, an earlier lane's own pool reaper,
since `drawbar-pool-reap.timer` reaps the lane's sandboxes now. It needs the
systemd user manager. When the manager does not answer, or an entry in the lane's way is not
drawbar's, install leaves the lane off, says why, and installs the rest; a
`cargo` it replaces with `--force` comes back at uninstall. A lane that
`contrib/cargo-lane/install.sh` installed is taken over, and uninstall puts it
back (see [cargo-lane](cargo-lane.md#taking-over-an-older-lane)). On macOS, install
leaves the lane out. To keep the lane off, set `enabled = false` under `[lane]`
in `~/.config/drawbar/config.toml` (see [Configuration](configuration.md));
`drawbar install` then removes a lane it installed. `drawbar uninstall` stops
and removes the lane with everything else and leaves the real `cargo` first on
`PATH`. `drawbar doctor` checks an installed lane, and says how to add one that
is not. See [cargo-lane](cargo-lane.md#installing).

`drawbar install --timers` also installs the systemd user units described in
[Scheduled maintenance](scheduled-maintenance.md), and `--drawbard` the
`drawbard.service` unit described in [Running drawbard](drawbard.md), and
`--prune-worktrees` the daily timer that removes merged worktrees, described in
[Pruning worktrees](worktree-prune.md#on-a-timer). Uninstall stops and removes
them, along with drawbard's socket directory. All three are Linux only. Uninstall also removes the shim's record of the repositories it leased
in (see [Scheduled maintenance](scheduled-maintenance.md)) and leaves git's
`maintenance.repo` entries alone, since drawbar never writes them.

Both commands exit `0` on success, `1` when they refuse or a step fails, and
`2` for a bad argument. See
[ADR 0008](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0008-install-by-copy-with-reversible-edits.md).

On Linux, when install finds the real boat CLI (`[pool] boat` in the config,
else the first `boat` on `PATH` outside `~/.local/bin`, else
`~/.local/opt/drawbar/real-boat`, else `~/.ascii/bin/boat`) and a systemd user
manager, it also links `~/.local/bin/boat` to the copy, which makes drawbar the
`boat` shim, records where the real boat is so every caller runs that one,
and installs and enables `drawbar-pool-reap.timer`, which runs
`drawbar pool reap` every minute; see [The boat shim](boat-pool.md#the-boat-shim).
A `~/.local/bin/boat` drawbar did not make, such as another pool's shim, stays,
and install says so and leaves the shim off, unless you pass `--force`. Disable
that pool's reaper timer and stop its service first so no in-flight run overlaps
with `drawbar-pool-reap.timer`; with `--force`, install keeps the old `boat` in
the displaced directory, as above, and prints a reminder to stop and disable
that pool's reaper timer and service if they are still active, since drawbar
never disables or stops foreign units and another reaper may stop or delete the
sandboxes drawbar's pool hands out. Set
`pool.enabled = false` in the config to keep the shim off, or to take it and
the timer off at the next install. Install leaves the shim off, and says why,
when it finds no real boat, when the one it finds is drawbar or runs through
`~/.local/bin/boat`, or when it cannot reach systemd; keep the real boat in
another directory and set `[pool] boat` to it. `drawbar uninstall` removes the
link and the timer and puts back the `boat` install replaced.

`drawbar install --refresh-units` rewrites each systemd user unit that is
installed and that drawbar wrote, from the binary's own copy, then runs
`systemctl --user daemon-reload`. It never adds a unit you do not have and never
enables, disables, starts or stops one, so a timer you removed or disabled stays
that way, and it leaves a unit drawbar did not write alone. It restarts a
running `drawbard.service` only when systemd loads drawbar's own unit file with
no drop-ins; otherwise it prints what to check and leaves the daemon running.
Unlike `--timers`, `--drawbard` and `--prune-worktrees`, it rewrites drawbar's file even when systemd
loads that unit from another file. It carries an installed cargo lane over to
the new binary, rewrites the lane's units the same way, and stops and removes
the lane's old pool reaper units drawbar wrote, but adds no lane, and
never adds the boat shim or its timer, so a machine gets them from a plain
`drawbar install`. `drawbar update` runs it for you.

## Updating

Once drawbar is installed, update it with:

```console
$ drawbar update
drawbar: downloading drawbar-0.8.0-x86_64-unknown-linux-musl.tar.gz
drawbar: drawbar-0.8.0-x86_64-unknown-linux-musl.tar.gz matches SHA256SUMS
drawbar: verified the build attestation with gh
drawbar: installing 0.8.0
...
drawbar: updated 0.7.0 -> 0.8.0
```

`drawbar update` finds the latest release, or the one `--version vX.Y.Z` names,
older ones included back to v0.7.0, or back to v0.31.0 while the cargo lane is
installed (see [cargo-lane](cargo-lane.md#installing)), and when it differs from the running
drawbar:

1. downloads the archive into a scratch directory under
   `$XDG_CACHE_HOME/drawbar` and stops, with nothing changed, when its SHA-256
   does not match the release's `SHA256SUMS`;
2. checks the build attestation with `gh attestation verify` when `gh` is
   signed in to github.com. Without `gh`, or with `gh` signed out, it says so
   and skips the check. A `gh` older than 2.49, or one with an account whose
   token it cannot read, stops the update;
3. unpacks the archive and requires the new binary to report the release's
   version, so a binary that does not run here never becomes `git`, and, while
   the cargo lane or the boat shim is installed, to be able to run as it;
4. runs the new binary's `drawbar install --refresh-units`, which swaps the
   copy and the links as install always does and refreshes exactly the units
   you have, so the timers and drawbard run the new definitions without you
   passing `--timers` or `--drawbard` again;
5. ends with `drawbar doctor`. A failed check makes update exit `1` with
   doctor's fix; a warning does not.

`drawbar update --check` only reports: it exits `0` when drawbar is up to date
and `10` when an update is available, and changes nothing. `drawbar upgrade` is
the same command. A plain update exits `0` when drawbar is up to date or was
updated, `1` when it stopped or doctor failed, and `2` for a bad argument.

Run update as the installed copy, the `drawbar` on your `PATH`. It refuses, in
one line and before it downloads anything, when the running binary is not
`~/.local/opt/drawbar/drawbar` (a source build upgrades with `drawbar install`),
when `~/.local/opt/drawbar` or `~/.local/bin` is not writable, when `--version`
names a release older than v0.7.0 (use `deploy/install.sh --version` for one),
and when another `drawbar update` holds `~/.local/opt/drawbar/update.lock`.
While `~/.local/bin/boat` is drawbar's link, update and
`deploy/install.sh --version` refuse a release too old to run as the boat
shim, since it would take every `boat` call as one of its own commands: set
`pool.enabled = false` and run `drawbar install` first.
`drawbar install` and `drawbar uninstall` refuse, changing nothing, while an
update holds it, except for the install the update runs itself.

A failure, or a Ctrl-C, before the swap leaves the old install as it was and
removes the download. Update writes `~/.local/opt/drawbar/update.pending`
before the swap and removes it once the units are reloaded. When the update
stops after the swap, the new version already runs as `git`, and running
`drawbar update` again finishes it without the network: it reruns install,
restarts drawbard if it was running before, and runs doctor. A plain update
that finds drawbar up to date still refreshes any installed unit that differs
from the binary's copy. It also records the latest release in
`$XDG_CACHE_HOME/drawbar/releases.json` (`~/.cache/drawbar/releases.json` when
`XDG_CACHE_HOME` is unset or not an absolute path), as the maintenance timer does once a day, and
`drawbar status` reads that cache to say when a newer release is available:

```console
$ drawbar status
drawbar 0.7.0
  drawbar 0.8.0 is available: run `drawbar update`
...
```

Status only reads the cache. It never looks up a release itself, so it adds no
network wait, and it says nothing about updates when the cache is missing,
unreadable, a week old or more, or in a directory another user could change.
See
[ADR 0018](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0018-update-in-place-from-a-verified-release.md).

## Using Drawbar from a settings panel

Run `drawbar components --json` for the protocol version and capabilities.
An unknown command means the caller should offer version information only.
This probe performs no installation or network access.

After verifying the downloaded Drawbar archive, run its binary with
`install --plan --json`. Show the returned `changes` to the host owner.
On approval run **the same binary** with `install --apply-plan ID --json`.
An ID identifies a plan. The caller obtains host approval separately.
A stale ID, takeover flag, changed config, unsupported migration or foreign
Git link stops the install. Inspect `status` for `planned`, `installed`,
`blocked` or `incomplete`. For an incomplete install, run the installed
copy's `doctor` and review the reported steps before retrying.

To update an existing installation, call the installed executable directly.

```sh
~/.local/opt/drawbar/drawbar update --version "$tag" --require-attestation \
  --from-sha256 "$approved_digest" --json
```

Use a version such as `vX.Y.Z` and the digest of the installation that was
approved. This mode refuses downgrades. It verifies the checksum, signed
release workflow and tag before executing the proposed binary. It can
refresh existing user units and lane scripts. It cannot take over an old
lane or add a missing shim. Use `drawbar install` directly to review those
changes. Standalone `update` also accepts `--require-attestation`.

Stdout carries one JSON object for a completed operation. Human diagnostics
go to stderr. Check the exit code, `schema`, `target`, `installedVersion`,
`attestationVerified` and `status`. Only `installed` reports a new version
that passed doctor. `unchanged` did no work. `blocked` stopped the operation.
For `pending`, run `~/.local/opt/drawbar/drawbar update` to finish interrupted
work. For `unhealthy`, the new copy is installed and needs attention from
`~/.local/opt/drawbar/drawbar doctor`. A missing report means an unknown
outcome. Read the installed version and recovery state before retrying.
