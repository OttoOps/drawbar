<img src="assets/icon.svg" alt="" width="96" align="right">

# drawbar

drawbar is the contention layer for a machine running many concurrent coding
agents. Its scope is everything those agents contend for on one machine: the
shared refs and packs of the clones they work in, the CPU and memory their
builds take, and the day's boat sandbox starts, all under one install. In a
multi-horse harness, the drawbar is the rigid bar every team member pulls
through to move the load together. `drawbar` plays that role in front of `git`
today: concurrent worktrees keep using plain upstream `git`, GitHub/GitLab, and
`git-lfs`, while shared-state operations serialize cleanly instead of failing
with `cannot lock ref` or auto-GC lock races.

One compiled binary runs two ways. Linked as `~/.local/bin/git`, it is a
sub-millisecond shim that finds the real git, holds a per-repo `flock` lease
around `fetch`, `gc` and the other commands that rewrite shared refs and packs,
turns on scoped `fsmonitor` only for large repositories, and keeps `gc --auto`
from running mid-swarm. Run as `drawbar`, it installs and removes itself,
builds a newer git, stops stray `fsmonitor` daemons, runs scheduled
maintenance, and checks its own health.

The build lane, [cargo-lane](https://ottoops.com/drawbar/cargo-lane.html), runs
local cargo builds, tests and lints in one capped systemd slice and routes heavy
cargo runs to boat sandboxes or GitHub Actions by cost. It is bash in
`contrib/cargo-lane`, carried inside the binary. On Linux, `drawbar install`
links `~/.local/bin/cargo` to drawbar and installs the lane's slice and units,
unless `[lane] enabled = false` in the config switches it off.
[ADR 0041](docs/adr/0041-make-drawbar-the-contention-layer-under-one-install.md)
also brings it under `drawbar update`, so one install and one update from the
verified release cover git, builds and sandboxes. The
[boat pool](https://ottoops.com/drawbar/boat-pool.html) is there already: on
Linux, `drawbar install` makes drawbar the `boat` on `PATH`, so every agent's
`boat new` draws from one machine-wide pool of sandboxes.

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
- One Rust test or clippy run takes most of a 16-CPU desktop, and a swarm of
  agents builds at the same moment.
- Every agent's boat sandbox start counts against the same daily limit.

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
`~/.local/bin/git` and, on Linux, the cargo lane's shim at `~/.local/bin/cargo`.
Put `~/.local/bin` ahead of `/usr/bin` and `~/.cargo/bin` on `PATH`. Upgrade
later with `drawbar update`, and undo it with `bash install.sh --uninstall`. See
[Installing](https://ottoops.com/drawbar/installing.html) for the flags, what
install touches and how uninstall puts it back.

## Keep parallel agent jobs off the desktop

On Linux with Boat and npm installed, opt in once and inspect each project.

```sh
drawbar agents enable
drawbar agents status
drawbar pool status
```

[Agent routing](docs/src/agents.md) sends builds, tests and supported npm
browser commands to Boat, even on an idle machine. A full pool queues work or
returns 75. A blocked upload or local override returns 77. Vite development
servers and interactive previews stay local. Only the owner can approve an origin or open local
exceptions from an interactive terminal outside an agent.

## Commands

| Command | What it does |
|---|---|
| `git` (the shim) | Runs the real git under the [per-repo lease](https://ottoops.com/drawbar/per-repo-lease.html), the [fsmonitor scoping rules](https://ottoops.com/drawbar/fsmonitor-scoping.html) and the [auto-GC guard](https://ottoops.com/drawbar/exit-codes-and-auto-gc.html). |
| `drawbar install`, `uninstall` | [Put the shim on `PATH` and take it off again](https://ottoops.com/drawbar/installing.html), keeping every file it replaced. |
| `drawbar update` | [Install the latest verified release in place](https://ottoops.com/drawbar/installing.html#updating), refreshing the units you have; `--check` only reports. |
| `drawbar components` | [Tell another program](https://ottoops.com/drawbar/installing.html#managing-drawbar-from-another-program) whether it can install and update this drawbar. |
| `drawbar build-git` | [Build a git of 2.55 or newer](https://ottoops.com/drawbar/building-git.html) from a verified tarball. |
| `drawbar gc-daemons` | [Stop orphaned, unneeded or idle `fsmonitor` daemons](https://ottoops.com/drawbar/fsmonitor-daemons.html). Linux only. |
| `drawbar worktree audit` | [List linked worktrees](https://ottoops.com/drawbar/worktree-audit.html) across your repositories, with merge state, uncommitted and unpushed work, disk size and build artifacts. |
| `drawbar worktree prune` | [Remove the linked worktrees the audit finds clean](https://ottoops.com/drawbar/worktree-prune.html), after stopping their `fsmonitor` daemons, and with `--branches` the merged local branches whose upstream is gone. A dry run unless you pass `--apply`. |
| `drawbar maintenance` | [Run `git maintenance run --auto`](https://ottoops.com/drawbar/scheduled-maintenance.html) in each registered repository, under its lease. |
| `drawbar status`, `doctor` | [Report the install and check its health](https://ottoops.com/drawbar/status-and-doctor.html). |
| `drawbar agents` | [Check agent routing, approve a repository or control local exceptions](docs/src/agents.md). Linux only. |
| `drawbar pool status` | [Check running sandboxes, limits and included hours](docs/src/boat-pool.md). |
| `browser-lane -- COMMAND...` | [Run a browser test or frontend script on Boat](docs/src/browser-lane.md). |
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
