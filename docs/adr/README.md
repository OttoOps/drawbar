# Architecture Decision Records

Settled, non-obvious architecture choices for `drawbar`, written in MADR style.
Accepted ADRs are immutable - supersede, never edit.

| ID | Title | Status | Date |
|---|---|---|---|
| [0001](0001-compiled-git-shim-and-per-repo-lease.md) | Compiled Git shim with per-repo flock lease and scoped fsmonitor | Accepted | 2026-12-01 |
| [0002](0002-exec-based-shim-passthrough.md) | Exec-based shim passthrough and a fixed resolution exit status | Accepted | 2026-12-01 |
| [0003](0003-toml-config-that-fails-open.md) | TOML config file that fails open to the defaults | Accepted | 2026-12-01 |
| [0004](0004-fsmonitor-qualification-from-the-index-header.md) | Qualify repositories for fsmonitor from the index header | Accepted | 2026-12-01 |
| [0005](0005-spawn-and-wait-lease-with-signal-forwarding.md) | Spawn-and-wait lease path that forwards and re-raises signals | Accepted | 2026-12-01 |
| [0006](0006-find-fsmonitor-daemons-through-proc.md) | Find fsmonitor daemons and their repositories through /proc | Accepted | 2026-12-02 |
| [0007](0007-build-git-from-a-verified-tarball.md) | Build Git from a verified tarball, staged and guarded | Accepted | 2026-12-02 |
| [0008](0008-install-by-copy-with-reversible-edits.md) | Install by copy, with every replaced file kept and every config edit reversible | Accepted | 2026-12-02 |
| [0009](0009-scheduled-maintenance-through-the-shim.md) | Scheduled maintenance runs each repository through the shim | Accepted | 2026-12-02 |
| [0010](0010-adopt-the-t3-codemode-release-pipeline.md) | Adopt the t3-codemode release pipeline | Accepted | 2026-12-02 |
| [0011](0011-run-macos-tests-on-demand-and-gate-the-helper-scripts.md) | Run macOS tests when a change can behave differently there, and gate the helper scripts in ci | Accepted | 2026-12-02 |
