<img src="docs/assets/brand/avatar.svg" alt="" width="96" align="right">

# drawbar

drawbar is a system-wide Git shim and maintenance toolkit for machines running
many concurrent coding agents across linked worktrees. In a multi-horse
harness, the drawbar is the rigid bar every team member pulls through to move
the load together. `drawbar` plays the same role in front of `git`: concurrent
worktrees keep using plain upstream `git`, GitHub/GitLab, and `git-lfs`, while
shared-state operations serialize cleanly instead of failing with
`cannot lock ref` or auto-GC lock races.

One compiled binary runs two ways. Linked as `~/.local/bin/git`, it is a
sub-millisecond shim that finds the real git, holds a per-repo `flock` lease
around `fetch`, `gc` and the other commands that rewrite shared refs and packs,
turns on scoped `fsmonitor` only for large repositories, and keeps `gc --auto`
from running mid-swarm. Run as `drawbar`, it installs and removes itself,
builds a newer git, stops stray `fsmonitor` daemons, runs scheduled
maintenance, and checks its own health.

## Why

When 10+ coding agents work in linked worktrees of one clone:

- Concurrent `git fetch --prune` calls lose compare-and-swap races on
  `refs/remotes/origin/*`, and an unscheduled `git gc --auto` collides with
  active worktrees.
- Shell wrappers add about 7 ms to every call, which makes `git status` and
  `rev-parse` 3-4x slower in small repositories.
- Unscoped `core.fsmonitor=true` spawns a watch daemon in every small
  repository and churns over build directories like `target/`.
- Services that inherit a `PATH` with `/usr/bin` ahead of `~/.local/bin` bypass
  user-local shims.

Status: pre-1.0, so CLI flags, config keys and daemon protocols may still
change. Linux has full support. macOS runs the shim, `drawbar install`,
`status` and `doctor`, but has no `drawbar gc-daemons`, no systemd timers and
no `drawbard` service unit.

Documentation: https://ottoops.com/drawbar/

## Install

On Linux or macOS:

```bash
curl -fsSLO https://raw.githubusercontent.com/OttoOps/drawbar/main/deploy/install.sh
bash install.sh          # latest release; add --timers on Linux for the maintenance timers
drawbar doctor           # checks the install and what could bypass it
```

The installer checks the archive against the release's `SHA256SUMS` and its
build attestation, then runs `drawbar install`, which links the shim at
`~/.local/bin/git`. Put `~/.local/bin` ahead of `/usr/bin` on `PATH`. Upgrade
later with `drawbar update`, and undo it with `bash install.sh --uninstall`. See
[Installing](https://ottoops.com/drawbar/installing.html) for the flags, what
install touches and how uninstall puts it back.

## Commands

| Command | What it does |
|---|---|
| `git` (the shim) | Runs the real git under the [per-repo lease](https://ottoops.com/drawbar/per-repo-lease.html), the [fsmonitor scoping rules](https://ottoops.com/drawbar/fsmonitor-scoping.html) and the [auto-GC guard](https://ottoops.com/drawbar/exit-codes-and-auto-gc.html). |
| `drawbar install`, `uninstall` | [Put the shim on `PATH` and take it off again](https://ottoops.com/drawbar/installing.html), keeping every file it replaced. |
| `drawbar update` | [Install the latest verified release in place](https://ottoops.com/drawbar/installing.html#updating), refreshing the units you have; `--check` only reports. |
| `drawbar build-git` | [Build a git of 2.55 or newer](https://ottoops.com/drawbar/building-git.html) from a verified tarball. |
| `drawbar gc-daemons` | [Stop orphaned, unneeded or idle `fsmonitor` daemons](https://ottoops.com/drawbar/fsmonitor-daemons.html). Linux only. |
| `drawbar worktree audit` | [List linked worktrees](https://ottoops.com/drawbar/worktree-audit.html) across your repositories, with merge state, uncommitted and unpushed work, disk size and build artifacts. |
| `drawbar worktree prune` | [Remove the linked worktrees the audit finds clean](https://ottoops.com/drawbar/worktree-prune.html), after stopping their `fsmonitor` daemons, and with `--branches` the merged local branches whose upstream is gone. A dry run unless you pass `--apply`. |
| `drawbar maintenance` | [Run `git maintenance run --auto`](https://ottoops.com/drawbar/scheduled-maintenance.html) in each registered repository, under its lease. |
| `drawbar status`, `doctor` | [Report the install and check its health](https://ottoops.com/drawbar/status-and-doctor.html). |
| `drawbar bench` | [Time what the shim adds](https://ottoops.com/drawbar/bench.html) to each git call. |

The config file is described in
[Configuration](https://ottoops.com/drawbar/configuration.html). When something
refuses or fails, see [Troubleshooting](https://ottoops.com/drawbar/troubleshooting.html).
How drawbar keeps its trust boundary is in the
[Security model](https://ottoops.com/drawbar/security.html), and what comes
next is in the [roadmap](https://ottoops.com/drawbar/roadmap.html).

## Contributing

Every commit carries a DCO signoff (`git commit -s`), and pull requests merge
with rebase. The [contribution guide](.github/CONTRIBUTING.md) has the rest. Report
vulnerabilities privately through the [security policy](.github/SECURITY.md).
Participation follows the [Code of Conduct](.github/CODE_OF_CONDUCT.md).

## License

Copyright 2026 Paul Otto. Licensed under the Apache License 2.0, see
`LICENSE`.
