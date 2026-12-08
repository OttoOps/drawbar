---
status: accepted
date: 2026-12-08
---

# Start no git that outlives a drawbard fetch

## Context and problem statement

ADR 0017 runs drawbard under `KillMode=mixed`, so a stop waits for the fetches
the daemon is running and then SIGKILLs whatever else is left in the unit's
cgroup. Issue #82 reports that SIGKILL landing on a `git` process on an
upgrade from 0.11.0 to 0.12.0, after the daemon had run for ten hours. A
SIGKILL in the middle of a repack or a commit-graph write can leave a `.lock`
file that fails the next maintenance in that repository.

A fetch can start two kinds of git that outlive it:

- **Detached auto maintenance.** `git fetch` ends with
  `git maintenance run --auto`, which detaches unless
  `maintenance.autoDetach` is false. Before git 2.47 the key is
  `gc.autoDetach`. ADR 0005 already puts both keys off ahead of a leased
  command's arguments, but a caller's own `-c` for either key comes later and
  wins.
- **An fsmonitor daemon.** ADR 0004 has the shim put `-c core.fsmonitor=true`
  ahead of the arguments of a command in a repository that qualifies, a fetch
  included. A fetch that succeeds in a worktree reads the index to look for
  submodules to fetch, unless submodule recursion is off. With fsmonitor on,
  reading the index starts `git fsmonitor--daemon`, which detaches and runs
  until it is stopped. Started by drawbard's fetch, it runs in drawbard's
  cgroup until the next stop kills it.

With the default `lease.suppress_auto_gc = true`, the shim also puts
`-c gc.auto=0` ahead of every fetch, so a fetch through the shim runs no auto
maintenance unless the caller turns it back on. The ten-hour lifetime of the
killed process fits an fsmonitor daemon better than maintenance.

## Decision drivers

- No git a drawbard fetch starts is left in the unit's cgroup after the caller
  has its answer, so a stop never SIGKILLs one.
- A repository that gets auto maintenance from these fetches today still gets
  it, whether or not `drawbar-maintenance.timer` is installed.
- Housekeeping runs under the lease, as ADR 0005 decided for leased commands.
- No change to the unit, the stop path or the protocol.

## Considered options

1. Run every drawbard fetch with `-c maintenance.autoDetach=false
   -c gc.autoDetach=false -c core.fsmonitor=` just before the subcommand,
   after the caller's own `-c`.
2. Run the fetch with `--no-auto-maintenance`, answer the caller, then run
   `git maintenance run --auto` attached as drawbard's own child, and have a
   stop end it with `SIGTERM` and wait for it.
3. Make drawbard a child subreaper, so a detached grandchild becomes its child,
   and have a stop wait for every child, bounded inside `TimeoutStopSec`.

## Decision outcome

Chosen: option 1, because it removes both leftovers with three config values,
leaves git to decide when maintenance runs, and keeps that maintenance under
the lease as ADR 0005 does.

- `Daemon::fetch` runs git with the three `-c` pairs between the caller's
  global options and `fetch`. git keeps the last value it reads for a key, and
  a `-c` on the command line comes after `GIT_CONFIG_PARAMETERS` and
  `GIT_CONFIG_COUNT`, so the caller's `-c`, `--config-env` and environment
  cannot turn detaching or fsmonitor back on for this fetch. The values reach
  the submodule fetches and the maintenance the fetch starts through
  `GIT_CONFIG_PARAMETERS`.
- `core.fsmonitor` is set empty. Git 2.36 and later read the empty value as
  false. Older git, which drawbard still runs, treats any non-empty value as
  a hook command and would look up `false` on the caller's `PATH`, where a
  checked-out repository could supply it. To that git an empty value means no
  hook.
- The key, and the config the daemon reads to decide whether two fetches
  match, stay the caller's request as it was sent.
- Auto maintenance the fetch runs finishes before the fetch exits. The caller
  gets its answer and the lease is released after it, as for a fetch the shim
  runs under the lease itself, and a stop waits for it as for any fetch.

### Consequences

- A fetch through drawbard never detaches maintenance, even when the caller's
  `-c` asks for it. A caller that wants detached maintenance gets it only from
  a fetch the shim runs itself.
- A fetch through drawbard starts no fsmonitor daemon. The next command that
  reads the index with fsmonitor on, run by the caller, starts one in the
  caller's own session. A fetch gains nothing from fsmonitor: it neither
  refreshes nor writes the index.
- A process git starts on purpose to outlive the fetch, outside git's own
  maintenance and fsmonitor, still ends with the unit: a
  `git credential-cache--daemon` that `credential.helper=cache` starts, or an
  `ssh` control master that `ControlPersist` keeps. Neither holds repository
  state, and losing them costs a cached credential or a reconnect.
- ADR 0017's consequence that a stop kills what a fetch leaves in the unit's
  cgroup now applies only to those processes.

## Pros and cons of the other options

### Maintenance after the answer

- Good, because the caller's answer and the lease never wait on maintenance.
- Bad, because drawbard would have to repeat git's decision to run
  maintenance: the `--[no-]auto-maintenance` and `--[no-]auto-gc` options in
  any abbreviation, `--negotiate-only`, the hints `--refetch` adds, a fetch
  that died before it got there, and `maintenance.auto` falling back to
  `gc.auto`. Each mismatch runs maintenance a fetch would not have, or skips
  one it would.
- Bad, because the maintenance would run without the lease, against ADR 0005,
  or hold the lease after the answer, making later fetches in that clone wait
  for it.
- Bad, because it does nothing about the fsmonitor daemon.

### A subreaper that waits for its children

- Good, because it catches anything a fetch leaves, whatever started it.
- Bad, because an fsmonitor daemon or a credential cache never exits on its
  own, so every stop would wait out its bound.
- Bad, because reaping orphans races `std::process::Child::wait` for the
  daemon's own children, and a lost race turns a fetch into a refusal.
- Bad, because it is Linux-only.
