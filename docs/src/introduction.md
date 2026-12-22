# drawbar

The contention layer for machines running many concurrent coding agents. Its
scope is everything those agents contend for on one machine: the shared refs
and packs of the clones they work in, the CPU and memory their builds take,
and the day's boat sandbox starts, all under one install
([ADR 0041](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0041-make-drawbar-the-contention-layer-under-one-install.md)).

In a multi-horse harness, the **drawbar** is the rigid bar every team member
pulls through to move the load together. `drawbar` plays that role in front of
`git` today: concurrent worktrees keep using plain upstream `git`,
GitHub/GitLab, and `git-lfs`, while shared-state operations serialize cleanly
instead of failing with `cannot lock ref` or auto-GC lock races.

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
- One Rust test or clippy run takes most of a 16-CPU desktop, and a swarm of
  agents builds at the same moment.
- Every agent's boat sandbox start counts against the same daily limit.

## Architecture

- **Compiled dual-mode binary (`drawbar` / `git`):** invoked via a
  `~/.local/bin/git` symlink, it acts as a sub-millisecond shim; invoked as
  `drawbar`, it runs management commands (`install`, `uninstall`, `build-git`,
  `gc-daemons`, `maintenance`, `status`, `doctor`, `bench`, and `worktree`).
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
- **Build lane:** [cargo-lane](cargo-lane.md) runs local cargo builds, tests
  and lints in one capped systemd slice and routes heavy runs to boat sandboxes
  or GitHub Actions by cost. It is bash in `contrib/cargo-lane` with an
  installer of its own until ADR 0041's move lands, which puts it under
  `drawbar install` and `drawbar update` and opens it to toolchains beyond
  cargo.
- **Sandbox pool:** [one machine-wide pool](boat-pool.md) of boat sandboxes
  for every agent, with one reaper and one count of the day's starts. On Linux,
  `drawbar install` makes drawbar the `boat` on `PATH`, so an agent's
  `boat new` draws from the pool and its `boat delete` hands the sandbox back.
  cargo-lane's slots and one-shot sandboxes come from the same pool.

## Where to go next

- [Installing](installing.md): the install script, what `drawbar install` changes, and how uninstall puts it back.
- [Configuration](configuration.md): the config file and its defaults.
- [Which repositories get fsmonitor](fsmonitor-scoping.md): the rules the shim applies.
- [Per-repo lease](per-repo-lease.md): which commands take the lease and what happens when it times out.
- [Building Git](building-git.md): build a real git of 2.55 or newer.
- [Stopping fsmonitor daemons](fsmonitor-daemons.md): `drawbar gc-daemons`.
- [Auditing worktrees](worktree-audit.md): `drawbar worktree audit`.
- [Pruning worktrees](worktree-prune.md): `drawbar worktree prune`.
- [Scheduled maintenance](scheduled-maintenance.md): `drawbar maintenance` and the systemd timers.
- [Status and doctor](status-and-doctor.md): check an install and its health.
- [Measuring shim overhead](bench.md): time what the shim adds to each git call.
- [Exit codes and auto-GC guard](exit-codes-and-auto-gc.md): when the shim exits with a status of its own.
- [cargo-lane](cargo-lane.md): the build lane for cargo, its slice, routing and sandbox pool.
- [browser-lane](browser-lane.md): Playwright and other browser commands on boat.
- [The boat pool](boat-pool.md): the machine-wide sandbox pool and the `boat` shim.
- [Troubleshooting](troubleshooting.md): the usual refusals and failed checks, and their fixes.
- [Security model](security.md): the trust boundary, how the shim finds the real git, and what install, build and the units check.
- [Architecture decisions](adr.md): the ADRs behind the design.
- [Contributing](contributing.md) and [Roadmap](roadmap.md).
