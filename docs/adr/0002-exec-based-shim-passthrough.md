# 0002: Exec-based shim passthrough and a fixed resolution exit status

- Status: Accepted
- Date: 2026-12-01

## Context

The `git` shim has to hand the caller the real git's stdio, exit code and
death by signal unchanged, and `SIGTERM`, `SIGINT` and `SIGHUP` sent to the
shim have to reach git. The crate denies `unsafe_code`, so re-raising a
child's signal on the shim or installing signal handlers would mean taking on
a signal crate.

A shim that spawns git and waits on it has to forward each signal by hand,
and it can report a child killed by a signal only as exit `128 + signo`. A
shell's `$?` looks the same either way, but any caller that reads the wait
status with `waitpid` then sees a normal exit where running git directly
would have shown the signal.

Resolution can also fail before git starts, because of a recursion loop, the
`DRAWBAR_DEPTH` limit, or no usable git on the machine. An agent or script
needs to tell that apart from git's own failures (`1`, `128`, `129`), from
the lease timeout (`75`, ADR 0001), and from `125`, which `git bisect run`
reads as "skip this commit".

## Decision

1. **The shim replaces itself with the real git through `exec`** whenever no
   lock has to be held while git runs. Git keeps the shim's PID, stdio,
   parent and signal dispositions, so exit codes and signals pass through
   with no forwarding code, and the whole cost is one `execve` after a warm
   cache read.
2. **Commands that hold the per-repo lease while git runs will spawn git and
   wait**, building the same command. Designing that path belongs to the
   lease work. Without unsafe code or a signal crate, it can report a signal
   death only as `128 + signo`, the shell convention.
3. **The shim exits `78` (`EX_CONFIG`) when it cannot resolve the real git**,
   and `126` or `127`, the way a shell does, when the resolved git cannot be
   executed. Each failure prints one `drawbar:` line on stderr that names
   the cause and the fix.
4. **An explicit override that names the shim or a copy of it fails
   resolution.** This applies to `DRAWBAR_REAL_GIT` and `AGENT_GIT_REAL`.
   Following such an override would loop, and quietly running the next
   candidate would hide the misconfiguration from whoever set it. An
   override that is missing, relative, not executable, or fails its probe
   still falls through to the next candidate.

## Consequences

- Shim overhead on `git --version` is one process start plus a cache read,
  about 0.3 ms median on the machine it was measured on.
- Git starts with `SIGPIPE` at its default disposition, because Rust's
  process spawning resets it before `exec`, so `git log | head` ends quietly
  the same way it does without the shim.
- Someone who points `DRAWBAR_REAL_GIT` at `$(command -v git)` after
  installing the shim gets a `78` and a message naming the variable, where
  the earlier resolver would have silently run `/usr/bin/git`.
- If the lease path does not re-raise signals, a signal death will look
  different through it than through the exec path. Adopting a signal crate
  there would close that gap and is the trigger to revisit point 2.
