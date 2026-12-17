# Architecture decisions

Settled, non-obvious architecture choices are recorded as ADRs in the
repository's `docs/adr/` directory. Accepted ADRs are immutable: a later ADR
supersedes one rather than editing it. ADRs 0001 to 0010 predate the template;
new ones use MADR 4. The
[index](https://github.com/OttoOps/drawbar/blob/main/docs/adr/README.md) lists
them all and has the template.

- [ADR 0001: Compiled Git shim with per-repo flock lease and scoped fsmonitor](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0001-compiled-git-shim-and-per-repo-lease.md)
- [ADR 0002: Exec-based shim passthrough and a fixed resolution exit status](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0002-exec-based-shim-passthrough.md)
- [ADR 0003: TOML config file that fails open to the defaults](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0003-toml-config-that-fails-open.md)
- [ADR 0004: Qualify repositories for fsmonitor from the index header](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0004-fsmonitor-qualification-from-the-index-header.md)
- [ADR 0005: Spawn-and-wait lease path that forwards and re-raises signals](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0005-spawn-and-wait-lease-with-signal-forwarding.md)
- [ADR 0006: Find fsmonitor daemons and their repositories through /proc](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0006-find-fsmonitor-daemons-through-proc.md)
- [ADR 0007: Build Git from a verified tarball, staged and guarded](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0007-build-git-from-a-verified-tarball.md)
- [ADR 0008: Install by copy, with every replaced file kept and every config edit reversible](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0008-install-by-copy-with-reversible-edits.md)
- [ADR 0009: Scheduled maintenance runs each repository through the shim](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0009-scheduled-maintenance-through-the-shim.md)
- [ADR 0010: Adopt the t3-codemode release pipeline](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0010-adopt-the-t3-codemode-release-pipeline.md)
- [ADR 0011: Run macOS tests when a change can behave differently there, and gate the helper scripts in ci](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0011-run-macos-tests-on-demand-and-gate-the-helper-scripts.md)
- [ADR 0012: Route cargo runs by cost across the desktop, boat and GitHub Actions](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0012-route-cargo-runs-by-cost-across-local-boat-and-actions.md)
- [ADR 0013: Gate merges on a Codex review status instead of CodeRabbit's approval](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0013-gate-merges-on-a-codex-review-status.md)
- [ADR 0014: Coalesce equivalent fetches in a per-user daemon that fails open to the lease](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0014-coalesce-equivalent-fetches-in-a-fail-open-daemon.md)
- [ADR 0015: Carry the lease wait and the working directory's identity in drawbard requests](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0015-carry-the-lease-wait-and-directory-identity-in-drawbard-requests.md)
- [ADR 0016: drawbard serves only working directories no other user can change](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0016-serve-only-working-directories-no-other-user-can-change.md)
- [ADR 0017: Run drawbard as a systemd user service that stops without killing its fetches](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0017-run-drawbard-as-a-user-service-that-stops-without-killing-fetches.md)
- [ADR 0018: Update in place from a verified release, reusing install and the installed units](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0018-update-in-place-from-a-verified-release.md)
- [ADR 0020: Start no git that outlives a drawbard fetch](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0020-start-no-git-that-outlives-a-drawbard-fetch.md)
- [ADR 0021: Tell systemd when drawbard listens, so its start returns only then](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0021-tell-systemd-when-drawbard-listens.md)
- [ADR 0022: Stop idle fsmonitor daemons, judged by their git dir's modification time](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0022-stop-idle-fsmonitor-daemons-by-git-dir-activity.md)
- [ADR 0023: Record lease waits and drawbard requests in a private, bounded event log](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0023-record-lease-waits-and-drawbard-requests-in-a-private-event-log.md)
- [ADR 0024: Record leased repositories as symlinks, so worktree commands find them](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0024-record-leased-repositories-as-symlinks-for-worktree-discovery.md)
- [ADR 0025: Maintain the leased repositories with linked worktrees](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0025-maintain-the-leased-repositories-with-linked-worktrees.md)
- [ADR 0026: Remove the leased-repository record on uninstall, and recheck it before maintenance](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0026-remove-the-leased-repository-record-on-uninstall.md)
- [ADR 0027: Seed a new worktree's target by reflink from a sibling worktree](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0027-seed-a-new-worktrees-target-by-reflink-from-a-sibling.md)
- [ADR 0028: Prefer a golden create over a slower resume](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0028-prefer-a-golden-create-over-a-slower-resume.md)
- [ADR 0029: Check maintenance coverage in doctor, and stamp each run in the repository](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0029-check-maintenance-coverage-and-stamp-each-run-in-the-repository.md)
- [ADR 0030: Prune worktrees on a timer only on request, with its own install flag](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0030-prune-worktrees-on-a-timer-only-on-request.md)
- [ADR 0032: Choose the pull request reviewer without an ADR](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0032-choose-the-pull-request-reviewer-without-an-adr.md)
- [ADR 0033: Retire pool slots when the free-resume window closes](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0033-retire-pool-slots-when-the-free-resume-window-closes.md)
- [ADR 0034: Record cargo-lane run outcomes, bypasses and install drift](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0034-record-cargo-lane-run-outcomes-and-drift.md)
- [ADR 0035: Record an id for each key part, and the environment's names, in drawbard's records](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0035-record-key-part-ids-and-environment-names-in-drawbard-records.md)
- [ADR 0036: drawbard serves working directories only this user's private group can write](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0036-serve-working-directories-only-my-private-group-can-write.md)
- [ADR 0037: Share fetches across the worktrees of a clone under a repository key](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0037-share-fetches-across-worktrees-under-a-repository-key.md)
- [ADR 0038: Keep the fetch lease for joining worktrees](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0038-keep-the-fetch-lease-for-joining-worktrees.md)
- [ADR 0039: Narrow the repository key's config digest and record config and upstream part ids](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0039-narrow-repository-key-config-and-record-part-ids.md)
- [ADR 0040: Keep `CARGO_LANE=off` runs in the slice, and name the uncapped bypass](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0040-keep-cargo-lane-off-runs-in-the-slice.md)
- [ADR 0041: Make drawbar the contention layer for git, builds and sandboxes, under one install](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0041-make-drawbar-the-contention-layer-under-one-install.md)
- [ADR 0042: Retry a busy offload once on another sandbox, and never fall back to a busy desktop](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0042-retry-a-busy-offload-once-and-never-fall-back-to-a-busy-desktop.md)
