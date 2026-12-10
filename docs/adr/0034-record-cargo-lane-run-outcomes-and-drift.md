---
status: accepted
date: 2026-12-09
---

# Record cargo-lane run outcomes, bypasses and install drift

## Context and problem statement

On 2026-12-09 an offloaded `cargo test` for Inspan ran on `pool-cargo-inspan-06`
whose disk was 139 of 157 GB and failed with `No space left on device`. Two
agents then reran locally with `CARGO_LANE=off`, outside `cargo-lane.slice`,
driving the desktop load to about 30 on 16 cores. Afterwards, nothing on the
desktop could explain what happened:

- `decisions.jsonl` showed only `"decision":"offload"` for the failed run.
- `runs.jsonl` held two lines for two days of use because the installed copy in
  `~/.local/opt/cargo-lane` predated the run recorder and nothing reported
  that it lagged the checkout it came from.
- Even with the recorder, an infrastructure failure inside a slot (ENOSPC, OOM
  kill, lost `boat exec`/`ssh`, or a failed sync) was recorded as `outcome:"done"`
  with a non-zero exit code, indistinguishable from a normal failing test, and
  dropped stderr and the slot's disk and memory state.
- `bin/cargo` returned before logging anything when `CARGO_LANE=off` or
  `CARGO_LANE_ACTIVE` was set, leaving the uncapped local reruns invisible.

How should cargo-lane record run outcomes, bypasses and install drift so
offloaded and local failures can be diagnosed after the fact without adding
latency to the happy path or leaking secrets into persistent logs?

## Decision drivers

- Distinguish `ok`, `test-failure`, `infra` and `cancelled` on every recorded
  run, while preserving existing pre-run outcomes (`busy`, `refused`, `cached`,
  `lost`) and the one-record-per-run invariant.
- Keep zero extra `boat ssh` round trips on successful runs and reuse the
  existing non-zero exit probe for end-of-run slot stats.
- Bound persisted stderr and redact secrets before writing `runs.jsonl`.
- Keep `CARGO_LANE=off` and `CARGO_LANE_ACTIVE` fast and fail-open while still
  recording every bypass and whether it ran inside `cargo-lane.slice`.
- Surface install drift without false positives from unrelated commits outside
  `contrib/cargo-lane/`.
- Provide a single command for humans and agents to inspect recent failures
  without writing `jq` pipelines.

## Considered options

1. Classify outcomes in `runs.jsonl` with bounded, redacted infra diagnostics,
   log bypasses in `decisions.jsonl`, record install provenance in
   `.cargo-lane-install` with `status`/`doctor`/daily-reaper checks, and add
   `cargo-lane runs`.
2. Ship every run's full stdout/stderr to per-run log files under
   `~/.local/state/cargo-lane/logs/` and parse them on demand.
3. Rely on `journalctl` and `boat` server-side logs instead of desktop state.

## Decision outcome

Chosen: option 1, because post-mortem diagnosis needs self-contained desktop
records that survive sandbox deletion (ADR 0033 retires stopped slots after
10 minutes) without creating unbounded per-run log trees or leaking secrets.

Specifically:

- **Run outcomes in `runs.jsonl`.** `cl_run_record` replaces the generic `done`
  and `error` outcomes with `ok` (exit 0), `test-failure` (non-zero cargo exit
  with no infra signature), `infra` (unexpected signal 129-192 including OOM
  kill 137, missing cargo 126/127, failure before cargo started, partial sharded
  mutants failure, and on boat runs also ENOSPC, child rustc/linker SIGKILL or
  SIGBUS in stderr, boat or ssh lost, and sync failure), and `cancelled`
  (`TERM`, `HUP`, `INT`). Local runs remain attached directly to the caller's
  terminal without piping stderr to preserve TTY behavior, so a local ENOSPC or
  child rustc OOM that cargo wraps into exit 101 stays `test-failure`.
  Pre-run outcomes (`busy`, `refused`, `cached`, `lost`) stay unchanged, and an
  abandoned record with `cargo_end` but an unknown (`null`) exit status is
  classified as `lost` rather than `test-failure`. Transport error patterns are
  matched only when cargo's exit status could not be recovered or during sync,
  so test output containing `Connection reset by peer` or `Broken pipe` does
  not misclassify a completed test failure as `boat-lost`.
- **Bounded infra diagnostics and slot resource snapshots.** `pool-sync.sh`
  emits `stats_start` (disk and memory percent and MiB, tolerating minimal `df`
  output) and an exit-trap `stats_end` on sync failure. On non-zero `boat exec`
  exit, the remote wrapper writes end stats to `~/.cargo-lane/stats.<token>`
  and the existing `boat ssh` result probe reads it or falls back to a live
  `df`/`/proc/meminfo` probe when the disk is 100% full or the wrapper was
  killed. On `infra` failures (and preserved across local fallback after a
  failed sync or exec), `runs.jsonl` records `infra_reason`, `slot_start`,
  `slot_end`, and `stderr_tail` (last 40 lines, capped at 4096 bytes, ANSI and
  control characters stripped, tokens, Authorization/Bearer headers, URL
  credentials, secret assignments and PEM private keys redacted).
- **Bypass logging.** `bin/cargo` parses the subcommand before checking
  `CARGO_LANE=off` and `CARGO_LANE_ACTIVE`, and appends one `"decision":"bypass"`
  line (`cmd`, `cwd`, `pid`, `reason`, `in_slice` read from `/proc/$$/cgroup`)
  to `decisions.jsonl` without a `run` id or config reload, then `exec`s real
  `cargo`. `cargo-lane status` filters bypass entries out of its ten-line
  `recent decisions:` view so high bypass volume cannot displace routing
  decisions, while reporting daily bypass counts in its own summary line.
- **Install drift and `cargo-lane doctor`.** `install.sh` writes `source`,
  `commit`, `dirty` and `installed_at` into `.cargo-lane-install`. Drift checks
  compare installed `bin/`, `lib/` and `systemd/` against `source` and check
  `git diff` under `source` when the commit moved, so unrelated commits outside
  `contrib/cargo-lane/` do not warn. Every git command runs with
  `--no-optional-locks -c core.fsmonitor=false` (and `git status` runs only
  when files already differ at the same commit) so minutely reaper ticks never
  contend with index locks or keep an idle `fsmonitor--daemon` alive (ADR 0022).
  `cargo-lane status` and `cargo-lane doctor` warn on drift, missing source or
  an empty legacy marker; `cargo-lane pool reap` logs the drift warning at most
  once every 24 hours via `~/.local/state/cargo-lane/drift-warned` to stderr
  and `decisions.jsonl`.
- **Readable query command.** `cargo-lane runs [--since DUR] [--failed] [--json]`
  reaps lost runs, filters `runs.jsonl`, formats outcomes, `boat_failure`, slot
  disk/memory deltas and `stderr_tail`, and summarizes bypasses in the window.

### Consequences

- Good: an offloaded ENOSPC, OOM kill, lost ssh or sync failure is immediately
  distinguishable from a test failure and keeps the slot's disk/memory change
  and sanitized stderr tail even after the slot is retired.
- Good: uncapped `CARGO_LANE=off` runs leave a clear audit trail showing they
  ran outside `cargo-lane.slice`.
- Good: stale installs surface in `status`, `doctor` and once a day in the pool
  reaper log.
- Bad: `runs.jsonl` lines for `infra` failures are larger (up to ~4.5 KiB) than
  normal rows, and neither `decisions.jsonl` nor `runs.jsonl` rotates on its
  own yet.
- Bad: regex-based secret redaction cannot catch arbitrary unstructured secrets
  printed by tests; bounding `stderr_tail` to 40 lines / 4 KiB and recording it
  only on `infra` failures limits exposure.

## Pros and cons of the other options

### Per-run full log files on disk

- Good: preserves full compiler and test output for every run.
- Bad: grows quickly under parallel agent workloads, requires its own retention
  and cleanup, and widens the surface for accidentally persisting secrets from
  ordinary test runs.

### Rely on journalctl and boat server-side logs

- Good: no extra desktop log fields.
- Bad: boat sandboxes are retired 10 minutes after stopping (ADR 0033), taking
  their local state with them, and `CARGO_LANE=off` runs never touch systemd
  scopes or boat at all.
