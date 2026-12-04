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
