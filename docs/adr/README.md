# Architecture Decision Records

Settled, non-obvious architecture choices for `drawbar`. Accepted ADRs are
immutable - supersede, never edit.

## Format

ADRs 0001 to 0010 predate the template below. They use a plainer shape (a
`- Status:` and `- Date:` list, then Context, Decision and Consequences), and
stay as written. New ADRs use [MADR 4](https://adr.github.io/madr/), the same
template as t3-codemode and Inspan: YAML front matter for the status and date,
then the sections below. Number a new ADR with the next free `NNNN` and add it
to the index. An ADR that replaces an earlier one names it in its own context
and in the index's Status column, and the earlier file stays as it is.

````markdown
---
status: proposed | accepted | rejected | deprecated | superseded by NNNN
date: YYYY-MM-DD
---

# Short title: the problem solved and the solution chosen

## Context and problem statement

What forces the decision, in a few sentences. State the problem as a question
or a situation, not the answer.

## Decision drivers

- A requirement or constraint the choice has to meet.
- Another one.

## Considered options

1. The option chosen.
2. A second option.
3. A third option.

## Decision outcome

Chosen: option 1, because ...

What the decision changes, as a list of specifics a reader can check against
the code.

### Consequences

- What gets easier.
- What gets harder, or what to revisit and when.

## Pros and cons of the other options

### The second option

- Good, because ...
- Bad, because ...

### The third option

- Good, because ...
- Bad, because ...
````

## Index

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
| [0011](0011-run-macos-tests-on-demand-and-gate-the-helper-scripts.md) | Run macOS tests when a change can behave differently there, and gate the helper scripts in ci | Accepted; the job its script tests run in is superseded by 0047 | 2026-12-02 |
| [0012](0012-route-cargo-runs-by-cost-across-local-boat-and-actions.md) | Route cargo runs by cost across the desktop, boat and GitHub Actions | Accepted | 2026-12-03 |
| [0013](0013-gate-merges-on-a-codex-review-status.md) | Gate merges on a Codex review status instead of CodeRabbit's approval | Superseded by 0032 | 2026-12-03 |
| [0014](0014-coalesce-equivalent-fetches-in-a-fail-open-daemon.md) | Coalesce equivalent fetches in a per-user daemon that fails open to the lease | Accepted | 2026-12-03 |
| [0015](0015-carry-the-lease-wait-and-directory-identity-in-drawbard-requests.md) | Carry the lease wait and the working directory's identity in drawbard requests | Accepted | 2026-12-03 |
| [0016](0016-serve-only-working-directories-no-other-user-can-change.md) | drawbard serves only working directories no other user can change | Accepted | 2026-12-03 |
| [0017](0017-run-drawbard-as-a-user-service-that-stops-without-killing-fetches.md) | Run drawbard as a systemd user service that stops without killing its fetches | Accepted | 2026-12-03 |
| [0018](0018-update-in-place-from-a-verified-release.md) | Update in place from a verified release, reusing install and the installed units | Accepted | 2026-12-04 |
| [0019](0019-reuse-warm-boat-sandboxes-for-offloaded-cargo-runs.md) | Reuse warm boat sandboxes for offloaded cargo runs | Accepted | 2026-12-04 |
| [0020](0020-start-no-git-that-outlives-a-drawbard-fetch.md) | Start no git that outlives a drawbard fetch | Accepted | 2026-12-08 |
| [0021](0021-tell-systemd-when-drawbard-listens.md) | Tell systemd when drawbard listens, so its start returns only then | Accepted; supersedes the `Type=simple` in 0017 | 2026-12-08 |
| [0022](0022-stop-idle-fsmonitor-daemons-by-git-dir-activity.md) | Stop idle fsmonitor daemons, judged by their git dir's modification time | Accepted | 2026-12-08 |
| [0023](0023-record-lease-waits-and-drawbard-requests-in-a-private-event-log.md) | Record lease waits and drawbard requests in a private, bounded event log | Accepted | 2026-12-08 |
| [0024](0024-record-leased-repositories-as-symlinks-for-worktree-discovery.md) | Record leased repositories as symlinks, so worktree commands find them | Accepted | 2026-12-08 |
| [0025](0025-maintain-the-leased-repositories-with-linked-worktrees.md) | Maintain the leased repositories with linked worktrees | Accepted; supersedes the first consequence of 0009 | 2026-12-08 |
| [0026](0026-remove-the-leased-repository-record-on-uninstall.md) | Remove the leased-repository record on uninstall, and recheck it before maintenance | Accepted; supersedes the last consequence of 0024 and parts of 0025 | 2026-12-08 |
| [0027](0027-seed-a-new-worktrees-target-by-reflink-from-a-sibling.md) | Seed a new worktree's target by reflink from a sibling worktree | Accepted | 2026-12-08 |
| [0028](0028-prefer-a-golden-create-over-a-slower-resume.md) | Prefer a golden create over a slower resume | Accepted; supersedes the acquire order of 0019 | 2026-12-08 |
| [0029](0029-check-maintenance-coverage-and-stamp-each-run-in-the-repository.md) | Check maintenance coverage in doctor, and stamp each run in the repository | Accepted | 2026-12-08 |
| [0030](0030-prune-worktrees-on-a-timer-only-on-request.md) | Prune worktrees on a timer only on request, with its own install flag | Accepted | 2026-12-08 |
| [0031](0031-prune-only-repositories-no-other-user-can-change.md) | Prune only repositories no other user can change | Accepted | 2026-12-09 |
| [0032](0032-choose-the-pull-request-reviewer-without-an-adr.md) | Choose the pull request reviewer without an ADR | Accepted; supersedes 0013 | 2026-12-09 |
| [0033](0033-retire-pool-slots-when-the-free-resume-window-closes.md) | Retire pool slots when the free-resume window closes | Accepted; supersedes the retirement periods of 0019 | 2026-12-09 |
| [0034](0034-record-cargo-lane-run-outcomes-and-drift.md) | Record cargo-lane run outcomes, bypasses and install drift | Accepted | 2026-12-09 |
| [0035](0035-record-key-part-ids-and-environment-names-in-drawbard-records.md) | Record an id for each key part, and the environment's names, in drawbard's records | Accepted; extends 0023 and supersedes its rotation lock | 2026-12-09 |
| [0036](0036-serve-working-directories-only-my-private-group-can-write.md) | drawbard serves working directories only this user's private group can write | Accepted; supersedes 0016's group rule and a line of 0031 | 2026-12-09 |
| [0037](0037-share-fetches-across-worktrees-under-a-repository-key.md) | Share fetches across the worktrees of a clone under a repository key | Accepted; supersedes 0014's key and `FETCH_HEAD` rules for the requests it covers | 2026-12-12 |
| [0038](0038-keep-the-fetch-lease-for-joining-worktrees.md) | Keep the fetch lease for joining worktrees | Accepted. Supersedes the second lease acquisition for joiners in 0037 | 2026-12-13 |
| [0039](0039-narrow-repository-key-config-and-record-part-ids.md) | Narrow the repository key's config digest and record config and upstream part ids | Accepted; supersedes the config-digest, upstream-key and repository-key `parts` rules of 0037 | 2026-12-14 |
| [0040](0040-keep-cargo-lane-off-runs-in-the-slice.md) | Keep `CARGO_LANE=off` runs in the slice, and name the uncapped bypass | Accepted; supersedes 0034's fast, fail-open `CARGO_LANE=off` | 2026-12-16 |
| [0041](0041-make-drawbar-the-contention-layer-under-one-install.md) | Make drawbar the contention layer for git, builds and sandboxes, under one install | Accepted; supersedes 0008's replace-only-on-request rule for a marked contrib cargo-lane install's links, 0012's shim location (`contrib/cargo-lane/bin/cargo` first on `PATH`), 0019's own reaper, config keys, start reserves and bash consequence, 0018 step 7's hands-off rule for a contrib cargo-lane install's units, and 0034's install-drift checks and `cargo-lane doctor`; extends 0033's retirement rule to every pooled sandbox, and 0018's preflight with a floor at the first release that carries the lane | 2026-12-17 |
| [0042](0042-retry-a-busy-offload-once-and-never-fall-back-to-a-busy-desktop.md) | Retry a busy offload once on another sandbox, and never fall back to a busy desktop | Accepted; supersedes the local fallback of 0012 and 0019 for runs that offloaded because the machine was busy | 2026-12-16 |
| [0043](0043-count-pool-starts-in-flight-and-end-holds-with-their-holder.md) | Count pool starts in flight, and end each hold with its holder | Accepted; settles the start count, holds and reaper limits ADR 0041 left open | 2026-12-17 |
| [0044](0044-hand-a-pooled-sandbox-back-only-for-the-agent-that-leased-it.md) | Hand a pooled sandbox back only for the agent that leased it | Accepted; settles the `boat` shim's hand back, credential and install rules ADR 0041 left open | 2026-12-17 |
| [0045](0045-draw-the-cargo-lanes-sandboxes-from-the-pool.md) | Draw the cargo lane's sandboxes from the pool | Accepted; supersedes 0044's rule that a call from cargo-lane's scripts reaches the real boat unchanged | 2026-12-17 |
| [0046](0046-count-all-supported-head-reviews.md) | Count all supported reviews of the head commit | Accepted. Supersedes the reviewer selection rule of 0032 | 2026-12-21 |
| [0047](0047-run-the-ci-script-tests-in-their-own-job.md) | Run the tests in `tests/ci` in their own ci job | Accepted; supersedes 0011's step in the `platform` job | 2026-12-21 |
| [0048](0048-save-build-caches-from-main-only.md) | Save build caches from `main` only, and build releases without one | Accepted | 2026-12-21 |
| [0049](0049-run-browser-commands-on-boat-from-the-agent-class.md) | Run browser commands on boat, in sandboxes of the agent class | Accepted; extends 0041's update rule to link lane scripts an earlier release did not have | 2026-12-22 |
| [0050](0050-build-macos-releases-on-linux.md) | Build the macOS release binaries on Linux | Accepted | 2026-12-22 |
| [0051](0051-limit-agent-sandboxes-by-size-and-group-and-follow-usage.md) | Limit agent sandboxes by size and group, and follow the usage that is left | Accepted; adds to the agent limits of 0041 and the start checks of 0043 | 2026-12-22 |
| [0052](0052-speed-up-release-builds.md) | Speed up release builds by dropping ThinLTO, apt-get, and serial release hops | Accepted | 2026-12-22 |
| [0053](0053-require-boat-for-agent-work.md) | Require Boat for agent builds and tests on an opted-in workstation | Accepted, supersedes parts of 0012, 0040, 0042 and 0049 in this mode | 2026-12-22 |
| [0054](0054-bind-managed-installs-to-the-reviewed-plan.md) | Bind managed installs to the reviewed plan | Accepted; adds a managed mode to the install of 0008 and the update of 0018 | 2026-12-22 |
| [0055](0055-end-a-fetch-that-stalls-while-it-holds-the-lease.md) | End a fetch that stalls while it holds the lease | Accepted; adds a limit to the lease of 0001 and 0005 and the fetches of 0014 | 2026-12-23 |
| [0056](0056-build-browser-goldens-from-a-checkout.md) | Build browser goldens from a checkout | Accepted; amends how 0049 builds a snapshot, and supersedes its public-only consequence | 2026-12-25 |
