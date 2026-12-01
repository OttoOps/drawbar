# 0001: Compiled Git shim with per-repo flock lease and scoped fsmonitor

- Status: Accepted
- Date: 2026-12-01

## Context

Running 8 to 30 coding agents concurrently in linked worktrees of a shared Git
clone produces two distinct local problems:

1. **Client-side shared-state races.** Concurrent `git fetch --prune` calls lose
   compare-and-swap updates on `refs/remotes/origin/*` (`cannot lock ref ... is
   at A but expected B`), and surprise `git gc --auto` runs contend on pack and
   ref locks. Neither a custom Git server nor `core.filesRefLockTimeout` fixes
   these client-side compare-and-swap races, and Git's `reftable` backend makes
   multi-worktree ref contention worse by funneling all ref writes through one
   stack lock.
2. **Wrapper tax and daemon sprawl from a shell prototype.** An initial bash
   wrapper proved that a per-common-dir `flock` lease eliminates fetch lock
   failures (6.4% to 0% under 16-agent stress with moving `main`) and that
   user-local Git `>= 2.55` with Linux `fsmonitor` cuts `git status` on
   35,000-file trees from ~55-84 ms to ~15-19 ms. However, measuring the shell
   wrapper across smaller repositories exposed two regressions:
   - Bash startup plus per-invocation binary probing added ~7 ms to every Git
     command, making `git status` in small repos ~3.8x slower (9.9 ms vs
     2.6 ms).
   - Unconditionally passing `-c core.fsmonitor=true` spawned dozens of
     `git fsmonitor--daemon` processes on small repositories and active build
     trees (up to ~49 MB RSS each) for zero speedup, with no orphan cleanup.
   - Background services and orchestrators whose `PATH` places `/usr/bin` ahead
     of `~/.local/bin` bypassed the wrapper and raced with agent shells.

## Decision

1. **Ship a single compiled Rust binary (`drawbar`) with dual invocation.**
   Symlinked as `~/.local/bin/git`, it runs in shim mode with sub-millisecond
   overhead by caching the resolved real `git` path and version. Invoked as
   `drawbar`, it provides `install`, `uninstall`, `build-git`, `status`,
   `doctor`, `bench`, and `gc-daemons`.
2. **Keep upstream Git, forges, and `git-lfs` unchanged.** `drawbar` does not
   replace Git or introduce a custom server. It pins `init.defaultRefFormat=files`
   and never enables `worktree.useRelativePaths` (which breaks older system Git
   callers such as Ubuntu's 2.43).
3. **Serialize shared-state commands per `<common-dir>` with `flock` and
   suppress mid-swarm auto-GC.** Commands that mutate shared refs or packs
   (`fetch`, `pull`, `gc`, `maintenance`, `repack`, `pack-refs`, `prune`,
   `remote prune`, `remote update`, `worktree prune`) acquire an exclusive
   `flock` on `<common-dir>/drawbar-lease.lock` (default timeout 120 s, exit 75
   on timeout with a `fuser` diagnostic). Agent calls pass `-c gc.auto=0`, and a
   scheduled user timer runs `git maintenance run --auto` under the same lease.
4. **Scope `fsmonitor` injection to large or opted-in repositories.** Inject
   `-c core.fsmonitor=true -c core.untrackedCache=true` only when the real Git
   is `>= 2.55` and the repository exceeds the configured tracked-file threshold
   or is explicitly opted in. Never write `core.fsmonitor` to shared Git config
   files.
5. **Defer single-flight fetch coalescing (`drawbard`) to Phase 2.** Phase 1
   delivers the zero-daemon compiled shim, scoped `fsmonitor`, maintenance
   timer, and `doctor` checks. Phase 2 layers an optional user daemon over the
   same shim with fail-open fallback to the Phase 1 `flock` lease.

## Consequences

- Every repository on a machine benefits from one shared installation with
  one-command rollback (`drawbar uninstall` or `rm ~/.local/bin/git`).
- Small repositories keep native millisecond Git latency without spawning
  unneeded `fsmonitor--daemon` processes, while large repositories get fast
  `fsmonitor`-backed status.
- Semantic merge/rebase conflicts when multiple agents edit the same files are
  explicitly out of scope for `drawbar`; those belong to the orchestrator's
  scheduling and merge workflow.
