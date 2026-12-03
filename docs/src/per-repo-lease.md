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
