# 0005: Spawn-and-wait lease path that forwards and re-raises signals

- Status: Accepted
- Date: 2026-12-01
- Supersedes: point 2 of ADR 0002, for how a leased command reports death by signal

## Context

ADR 0001 has shared-state commands (`fetch`, `pull`, `gc`, `maintenance`,
`repack`, `pack-refs`, `prune`, `remote prune`, `remote update`,
`worktree prune`) hold an exclusive `flock` on
`<common-dir>/drawbar-lease.lock` while git runs. The `exec` path from
ADR 0002 cannot hold that lock by itself. If the shim `exec`s git with the
lock fd open, git and every process git starts inherit the fd, so a detached
`git maintenance` or a stray `sleep` in a hook keeps the whole clone locked
after the command that took the lease has exited.

ADR 0002 already said leased commands would spawn git and wait, and that
without a signal crate the shim could report a child's death by signal only as
exit `128 + signo`. It named adopting a signal crate as the trigger to revisit
that. Reporting `130` instead of dying of `SIGINT` breaks bash's
wait-and-cooperative-exit rule: a script that runs `git fetch` and gets Ctrl-C
keeps running its next line, because bash reads a normal exit as "the child
handled the signal".

The crate denies `unsafe_code`, so `flock`, `kill`, signal handlers and
re-raising a signal all have to come from a dependency with a safe API.

## Decision

1. **Leased commands spawn git and wait on it.** The shim opens the lock file
   with `O_CLOEXEC`, which `std` sets on every file it opens, so neither git
   nor anything git starts holds the lock, and the kernel releases it however
   the shim exits. Unleased commands keep the `exec` path with no extra
   process.
2. **The common dir comes from the real git.** The shim runs `git <context>
   rev-parse --git-common-dir`, where `<context>` is the caller's `-C`,
   `-c`, `--git-dir`, `--work-tree`, `--bare` and `--config-env` in their
   original order, and resolves a relative answer against the directory the
   caller's `-C` flags lead to. It does not pass `--path-format=absolute`,
   because git before 2.31 prints that option back as a line of output and
   exits 0, which would turn the answer into a path that does not exist and
   leave the command unleased. When the call fails, for example outside a
   repository, the shim `exec`s the caller's command unleased so git prints
   its own error. The shim creates the lock file with `O_EXCL` and mode
   `0644` whatever the caller's umask, and otherwise opens it read-only,
   because `flock` needs no write access, so a lock file that another user
   created still serializes both users. Once git has named the common dir, a
   lock file the shim cannot open or lock stops the command with exit `75`
   and one line naming the file, because running git unleased there would
   bring back the races the lease exists to prevent.
3. **The wait is a non-blocking try, then a blocking `flock` on a thread
   with a timeout.** The timeout comes from `DRAWBAR_LEASE_WAIT`, else
   `AGENT_GIT_LEASE_WAIT`, the shell wrapper's name for it, else
   `lease.timeout_secs` from the config, else 120 seconds. Each is whole
   seconds, and an environment value that is not one is skipped with a
   warning. On timeout the shim exits `75` with one line that names the lock
   file and `fuser -v <lock>`.
4. **The shim forwards `SIGTERM`, `SIGINT`, `SIGHUP` and `SIGQUIT` to git.**
   A `signal-hook` iterator thread receives them and calls `kill` on the
   child. The main thread waits with `waitid(WNOWAIT)` and stops the
   forwarder before reaping the child, so the forwarder never signals a PID
   the kernel has handed to another process.
5. **The shim dies of the signal that killed git.** After git exits and the
   lock is released, a normal exit passes through as is. For a death by
   signal, the shim turns off its own core dumps and re-raises the signal
   with its default action. It sets both `RLIMIT_CORE` and
   `PR_SET_DUMPABLE` to 0, because a pipe `core_pattern` ignores the
   rlimit. Only when the re-raise
   fails does the shim exit `128 + signo`.
6. **`rustix` and `signal-hook` supply the system calls.** `rustix`, built
   with `std`, `fs` and `process`, gives safe `flock`, `kill`, `waitid`,
   `setrlimit` and `prctl`. `signal-hook`, built with only `iterator`, is
   the safe way to install handlers, which `std` does not offer, and its
   `emulate_default_handler` does the re-raise. Together they add
   `signal-hook-registry`, `libc`, `errno`, `linux-raw-sys` and `bitflags`
   to the build.
7. **The auto-GC guard reads the config.** `DRAWBAR_GC_AUTO_GUARD=0` turns
   the guard off and any other non-empty value turns it on. When the
   variable is unset or empty, `lease.suppress_auto_gc` decides. The shim
   reads the config once per call and shares it with the fsmonitor check
   from ADR 0004.
8. **Leased commands keep automatic housekeeping in the foreground.** A
   leased git runs with `-c gc.autoDetach=false -c maintenance.autoDetach=false`
   ahead of the caller's arguments, so the `gc --auto` or
   `maintenance run --auto` it starts finishes before the shim releases the
   lease. A caller's own `-c` for either key still wins, and so does an
   explicit `--detach`.

## Consequences

- A leased command costs one extra `git rev-parse` process and, under
  contention, one thread. The unleased path adds no process and no lock.
  Three interleaved runs of the `git --version` overhead benchmark gave
  0.28 to 0.42 ms median against 0.40 to 0.42 ms on `main` with ADR 0004,
  on the same workstation, so the difference is within run-to-run noise.
- In `tests/lease.rs`, 8 workers running 96 `git fetch` and
  `git fetch --prune` calls across linked worktrees of one clone, against a
  remote whose branches keep moving and disappearing, see no
  `cannot lock ref`. The same workload run with plain git fails about 40% of
  its fetches. The bare remote's own race, where `upload-pack` advertises a
  branch that is being deleted with a null id, still happens now and then,
  because it is inside the remote's process.
- Ctrl-C in a terminal reaches git twice, once from the terminal and once
  from the shim. Standard signals do not queue, so git sees one pending
  `SIGINT` unless it has already exited from the first.
- A `SIGKILL` to the shim releases the lease while git keeps running
  unleased, because the shim never sees that signal to forward it.
- A shimmed leased command started by a leased git in the same repository
  waits on its own parent and exits `75`. Git puts its exec directory first
  in `PATH` for its children, so its own subcommands, aliases and hooks reach
  the real git, and this happens only when something resets `PATH`.
- `flock` does not hand the lock over in arrival order, so a waiter can lose
  several rounds under heavy contention. Phase 2's fetch coalescing, or a
  report of a waiter timing out behind a steady stream of short holders, is
  the point to revisit the waiting scheme.
