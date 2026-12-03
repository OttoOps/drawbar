---
status: accepted
date: 2026-12-03
---

# Route cargo runs by cost across the desktop, boat and GitHub Actions

## Context and problem statement

Several coding agents work in parallel worktrees on one WSL2 desktop that
also serves inference. Each agent runs `cargo test`, `clippy` and
`cargo mutants` when it sees fit. A whole-crate `cargo mutants` run builds
the crate once per mutant: 1,248 mutants for drawbar and 2,638 for Inspan.
Two of those at once, next to the agents' own builds, exhaust memory and
stall the machine. Nothing stopped an agent from starting one, or a second,
or from grading the same tree twice.

Three other places can run the work:

- [boat](https://boat.dev) sandboxes, at $0.036 an hour for `default` and
  $0.072 for `large` past the plan's included hours, start from a snapshot in
  about 3 seconds. Measured on drawbar and Inspan:
  - `large` builds Inspan from cold in 89 to 104 seconds.
  - It runs Inspan's 1,949 tests in 335 seconds for under a cent.
  - It grades all 1,248 drawbar mutants on 8 sandboxes in 17 minutes for
    $0.114.
- GitHub Actions is free for public repositories, but a run waits for a push
  and a runner.
- The GitLab OSS group mirrors the projects but runs no pipelines.

## Decision drivers

- Agent builds must never exhaust the desktop's memory, however many run at
  once.
- One machine-wide limit on local mutation runs, whatever the agent.
- Keep heavy runs off the desktop when it is busy, without slowing runs when
  it is idle.
- Spend money only where free compute cannot do the job: nightly and
  on-demand whole-crate grading belongs on free Actions runners.
- No agent has to know the routing rules, and a run never fails because a
  remote is down.
- No secrets leave the machine.

## Considered options

1. A `cargo` shim that routes each run by size, load and estimated cost, with
   GitHub Actions for whole-crate grading and a commit status to hand results
   between them.
2. Run every mutation and test job on GitHub Actions, and none locally.
3. Run everything on boat.
4. A queue in front of the local machine only: one cargo job at a time.
5. GitLab CI as the free lane instead of GitHub Actions.

## Decision outcome

Chosen: option 1.

- `contrib/cargo-lane/bin/cargo` is first on `PATH`. `test`, `nextest`,
  `clippy` and `mutants` go to `cargo-lane route`. `CARGO_LANE=off` turns it
  off.
- Every local run that builds (`build`, `check`, `doc`, `bench`, `install`,
  and the routed subcommands when they run here) runs as a scope in
  `cargo-lane.slice`, which caps them together at `MemoryHigh=40%`,
  `MemoryMax=50%` of RAM, no swap, and `CPUWeight=50`. Light subcommands
  (`metadata`, `fmt`, `run`) pass straight through.
- Local `cargo mutants` runs take one machine-wide `flock`, never wait for it
  by default (exit 75 when busy), run in a `systemd-run --user --scope` with
  `MemoryMax=12G` and `MemorySwapMax=0`, and build with 4 jobs and at most 2
  cargo-mutants jobs.
- A run is counted with `cargo mutants --list` first:
  - Up to 40 mutants: the local lane.
  - More, and boat's estimate is at most $0.50: boat, one `large` sandbox per
    40 mutants up to 8.
  - Over $0.50 but at most 200: the local lane.
  - Over $0.50 and over 200: refused with the `gh workflow run` command that
    grades it on Actions.
- Finished runs are cached for 6 hours by commit, diff, untracked files and
  arguments.
- `cargo test`, `nextest` and `clippy` from an agent session, in a repository
  listed in `offload_repos`, run on one boat sandbox when the machine is busy.
  Otherwise, or when boat cannot start, they run locally. Busy means 8
  `rustc`, under 6 GiB available, or each repository's own load and
  concurrent-run thresholds:
  - Inspan's full suite takes 125 s here warm and 155 s on boat. One local
    run loads all 16 CPUs and about 12 GiB, so Inspan offloads at a load of
    0.5 per CPU or one other cargo run.
  - drawbar's suite takes 12 s here and 32 s on boat, so it offloads at 2.5
    per CPU or four other runs.
- Sandboxes start with `--no-env`, receive a tarball of tracked and
  non-ignored files without `.env*`, `*.pem` and `credentials*`, wait for
  hydration, and are deleted by name on every exit path. No sandbox starts
  with fewer than 40 included plan hours left.
- `mutants-nightly.yml` grades the whole crate in 8 shards on Actions every
  night, on demand, and on pull requests that change it. It posts a
  `mutants/full` commit status. A whole-crate boat run of a clean, pushed
  commit posts the same status, and the nightly run skips a commit that has
  one.
- A daily user timer refreshes the `golden-<repo>` boat snapshots, which hold
  a built `target/` for the default branch.

### Consequences

- Good: however many agents build at once, their builds share one memory
  cap. The worst case is a failed build, not a dead WSL2 VM.
- Good: at most one local mutation run at any time, with a hard memory cap
  and no swap, so a runaway mutant cannot take the desktop down. One drawbar
  mutant does allocate without bound and hit the 12 GiB cap on every run.
- Good: whole-crate grading costs nothing on Actions, and a boat run in the
  daytime saves the nightly run for that commit.
- Good: an idle machine pays nothing and loses no speed; routing only
  happens under load.
- Bad: when the slice is full, the OOM killer fails one agent's build with
  `signal: 9`, which the agent has to read as "retry", not as a code bug.
- Bad: it is bash beside a Rust project, with its own tests in
  `tests/ci/test_cargo_lane.py`, and depends on `jq`, `flock`, `systemd-run`
  and the boat CLI.
- Bad: the cost thresholds come from one night of measurements on two
  repositories. `mutants_seconds_per_mutant` needs a new figure when a test
  suite gets much slower.
- Bad: offloaded runs read only the worktree, so a test that needs a local
  service or a file outside the repository fails on boat. List only
  repositories whose tests are self-contained in `offload_repos`.

## Pros and cons of the other options

### Everything on GitHub Actions

- Good: free, and nothing runs on the desktop.
- Bad: needs a push before any check, so an agent cannot test uncommitted
  work, and a runner queue adds minutes to every iteration.

### Everything on boat

- Good: fast, and no queue.
- Bad: pays for what Actions does for free. Inspan's whole-crate grading
  alone is about $2.40 a run on boat.

### Local queue only

- Good: no remote, no cost.
- Bad: one job at a time serialises the agents behind each other's test runs,
  and a whole-crate mutation run holds the queue for hours.

### GitLab CI

- Good: the OSS program's shared runners are free too, so it could absorb
  overflow if Actions queues ever become the bottleneck.
- Bad: the GitLab projects are stale mirrors with no pipelines. Using them
  needs push mirroring, a second CI definition to keep in step, and a way to
  carry results back to GitHub commits, all for capacity Actions already has.
