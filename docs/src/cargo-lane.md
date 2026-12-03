# cargo-lane

`contrib/cargo-lane` is the cargo counterpart of the git shim. It is a
`cargo` wrapper for a machine where several coding agents build in parallel.
It keeps `cargo mutants` and the bigger `cargo test` and `clippy` runs from
piling onto one desktop, and sends each run to wherever it costs least: the
local machine, a [boat](https://boat.dev) sandbox, or GitHub Actions. It is
bash, not part of the `drawbar` binary, and is installed on its own.

## Where each run goes

| Run | Goes to | Why |
|---|---|---|
| `cargo build`, `run`, `check` and every other subcommand | local, untouched | Short, and an editor or agent is waiting on them. |
| `cargo test`, `nextest`, `clippy`, the machine is quiet | local | Fastest when nothing else is building. |
| The same, from an agent session, while the machine is busy | one boat sandbox | Moves the load off the desktop for about a cent a run. |
| `cargo mutants` with up to `mutants_local_max` (40) mutants | the local lane | One run at a time, in a cgroup with no swap. |
| `cargo mutants` with more, under `mutants_remote_max_dollars` ($0.50) | boat, sharded | A whole-crate drawbar run takes 17 minutes for about $0.11. |
| `cargo mutants` over the cap and over `mutants_local_hard_max` (200) | refused, exit 75 | Grade it on GitHub Actions, which is free for public repositories. |
| Nightly whole-crate grading | GitHub Actions | `mutants-nightly.yml`, skipped when the commit is already graded. |

"Busy" means at least `offload_min_rustc` (8) `rustc` processes, a load
average of `offload_min_load` (1.25) per CPU, or less than
`offload_min_mem_avail_gib` (6) GiB available. Offload covers only the
repositories listed in `offload_repos`, and only calls from an agent session
(`CLAUDECODE`, `T3CODE_THREAD_ID` or `CODEX_THREAD_ID` set). IDE-style calls
pass straight through: `--message-format`, `--no-run`, `--target-dir`,
`--manifest-path`, `--list` and `--fix`. A run that boat cannot start runs
locally instead.

## The local mutants lane

Every local `cargo mutants` run takes an exclusive `flock` on
`~/.local/state/cargo-lane/mutants.lock` and runs inside
`systemd-run --user --scope -p MemoryMax=12G -p MemorySwapMax=0`, with
`CARGO_BUILD_JOBS=4` and `--jobs` lowered to 2. A second run does not queue:
it exits 75 at once and names the run that holds the lane, so an agent can
narrow its run or try later instead of stacking another build. Set
`mutants_lane_wait` to a number of seconds to wait instead.

A finished run is cached for `mutants_cache_hours` (6) under a key built from
the commit, the uncommitted diff, the untracked files and the arguments, so an
agent that asks again for the same tree gets the same `mutants.out` back
without a rebuild. `CARGO_LANE_FORCE=1` skips the cache. Only runs that
finished grading (exit 0, 2, 3 or 4, with an `outcomes.json`) are cached.

## Boat

`mutants-remote` packs the worktree, uncommitted changes included, starts one
sandbox per shard with `--no-env`, and merges the shards into
`mutants.out/` as if cargo-mutants had run locally. `boat-cargo` does the same
for one `cargo test` or `clippy` and streams its output. Both:

- pack only what `git ls-files --cached --others --exclude-standard` lists,
  leaving out `.env*`, `*.pem`, `credentials*`, nested repositories and
  `mutants.out`;
- start from the saved snapshot `golden-<repo>` when it exists, which holds a
  built `target/` for the default branch, and from `rust-base` otherwise;
- wait for the sandbox to finish hydrating before they copy files in, since
  files restored from a snapshot carry whole-second mtimes until then and
  cargo misses rebuilds;
- delete every sandbox they started, on success, failure or interrupt;
- refuse to start a sandbox when fewer than `min_plan_hours` (40) of the plan's
  included hours are left.

`cargo-lane golden OWNER/REPO...` rebuilds the golden snapshots. The installer
adds a daily `cargo-lane-golden.timer` for the repositories in
`golden_repos`; enable it with
`systemctl --user enable --now cargo-lane-golden.timer`.

## GitHub Actions

`mutants-nightly.yml` grades the whole crate in 8 shards on `ubuntu-latest`
every night and on demand. When it finishes, it posts a `mutants/full` commit
status on the commit. A boat run of the whole crate on a clean checkout of a
pushed commit posts the same status. The nightly run checks for it first and
skips a commit that is already graded, so one commit is never graded twice.
To grade a pushed branch for free:

```sh
gh workflow run mutants-nightly.yml -R OttoOps/drawbar --ref my-branch -f force=true
```

## Installing

```sh
contrib/cargo-lane/install.sh
cargo-lane status
```

The installer copies the scripts to `~/.local/opt/cargo-lane`, links `cargo`,
`cargo-lane`, `mutants-remote` and `boat-cargo` into `~/.local/bin`, and writes
`~/.config/cargo-lane/config` from `config.example` if there is none.
`~/.local/bin` has to come before `~/.cargo/bin` on `PATH`. It refuses to
replace a file it did not install. `install.sh --uninstall` removes the links,
the copy and the timer, and leaves the config and state.

The shim finds the real `cargo` further down `PATH`, skipping any copy of
itself, or uses `CARGO_LANE_REAL`. `CARGO_LANE=off` passes every call straight
through. Each routing decision is appended to
`~/.local/state/cargo-lane/decisions.jsonl`, and `cargo-lane status` shows the
last ten with the current lane holder and load.

## Configuration

`~/.config/cargo-lane/config` holds `key=value` lines. Unknown keys are
ignored with a warning. See `contrib/cargo-lane/config.example` for every key
and its default. `mutants_seconds_per_mutant` holds measured shard-seconds per
mutant on boat `large`, per repository, and drives the cost estimate.

See [ADR 0012](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0012-route-cargo-runs-by-cost-across-local-boat-and-actions.md).
