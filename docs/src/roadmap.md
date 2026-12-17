# Roadmap

- **Phase 1 (`track: phase-1`):** Compiled `git` shim with cached real-git
  resolution, per-repo `flock` lease, scoped `fsmonitor`, `build-git` /
  `install` / `uninstall`, scheduled maintenance, and `drawbar doctor` / `bench`.
- **Phase 2 (`track: phase-2`):** Optional `drawbard` user daemon for
  single-flight `git fetch` coalescing across concurrent workers, with
  fail-open fallback to the Phase 1 lease. It runs as `drawbar daemon`,
  installed as a systemd user service by `drawbar install --drawbard`, and
  `drawbar status` and `doctor` report it. See [Running drawbard](drawbard.md).
- **Phase 3 (`track: phase-3`):** Cross-repo `drawbar worktree audit` / `prune`
  with safe `fsmonitor--daemon` teardown and build-artifact disk reporting.
- **Phase 4 (`track: swarm-efficiency`):** drawbar as the contention layer
  ([ADR 0041](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0041-make-drawbar-the-contention-layer-under-one-install.md)):
  cargo-lane installed and updated by drawbar from the verified release, one
  machine-wide boat sandbox pool for every agent, and a lane that toolchains
  beyond cargo can join.
