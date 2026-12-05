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
| `cargo build`, `check`, `doc`, `bench`, `install` and friends | local, in the slice | An editor or agent is waiting on them, and their output is needed here. |
| `cargo metadata`, `fmt`, `run` and every other subcommand | local, untouched | Light, or the program itself. |
| `cargo test`, `nextest`, `clippy`, the machine is quiet | local, in the slice | Fastest when nothing else is building. |
| The same, from an agent session, while the machine is busy | a warm boat sandbox from the repository's pool | Moves the load off the desktop for about a cent a run. |
| `cargo mutants` with up to `mutants_local_max` (40) mutants | the local lane | One run at a time, in a cgroup with no swap. |
| `cargo mutants` with more, under `mutants_remote_max_dollars` ($0.50) | boat, sharded | A whole-crate drawbar run takes 17 minutes for about $0.11. |
| `cargo mutants` over the cap and over `mutants_local_hard_max` (200) | refused, exit 75 | Grade it on GitHub Actions, which is free for public repositories. |
| Nightly whole-crate grading | GitHub Actions | `mutants-nightly.yml`, skipped when the commit is already graded. |

"Busy" means any of:

- at least `offload_min_rustc` (8) `rustc` processes;
- less than `offload_min_mem_avail_gib` (6) GiB available;
- a load average per CPU of the repository's `LOAD` (default
  `offload_min_load`, 1.25);
- the repository's `RUNS` (default `offload_min_scopes`, 2) other cargo runs
  active in the slice.

`offload_repos` lists `OWNER/REPO[:LOAD[:RUNS]]`, so each repository gets
thresholds that match its suite:

| Suite (full `cargo test`) | Here, idle | On boat, from the golden snapshot | Entry |
|---|---|---|---|
| Inspan, 1,949 tests | 125 s after a one-file change, 251 s cold | 155 s, $0.003 | `OttoOps/inspan:0.5:1` |
| drawbar, 276 tests | 12 s | 32 s, $0.0006 | `OttoOps/drawbar:1.0:2` |

One local Inspan run pushes the load average to 24-30 on 16 CPUs, stalls on
memory (PSI memory 64%), and uses about 12 GiB. A second one at the same
time would not fit. So Inspan offloads as soon as one other cargo run is
active or the load reaches half the CPUs. drawbar's suite is light, and boat
slows it down, so it offloads only once the load reaches the CPU count or two
other cargo runs are active. Offload covers only the listed repositories, and only
calls from an agent session
(`CLAUDECODE`, `T3CODE_THREAD_ID` or `CODEX_THREAD_ID` set). A copy of a
repository without `.git`, such as a reviewer's export in `/tmp`, is matched by
the `repository` URL in its root `Cargo.toml` (the workspace root, the same
tree that is packed) and packed by its `.gitignore`, plus any ignored
`Cargo.lock`. A copy with neither `.git` nor `.gitignore` runs locally. IDE-style calls
pass straight through: `--message-format`, `--no-run`, `--manifest-path`,
`--list` and `--fix`. An offloaded run drops `--target-dir`, since its build
stays on the sandbox. A run that boat cannot serve runs locally instead.

Agent runs that stay local share `local_slots` slots (default 2). That covers runs
below the thresholds, repositories not in `offload_repos`, and runs boat cannot
start, for example once the plan's daily sandbox starts are used up. A run that
finds every slot taken waits up to `local_slot_wait` seconds (default 1800), then
exits 75. The slot lock is not passed to cargo, so a process a test leaks cannot
hold a slot.

## The slice

Every local run that builds goes into one systemd user slice,
`cargo-lane.slice`, as its own scope (`cargo-lane-<subcommand>-<pid>.scope`).
The slice caps all of them together:

- `MemoryHigh=40%` of RAM: past this, the kernel reclaims and slows the
  builds in the slice instead of the rest of the machine.
- `MemoryMax=50%`: past this, the OOM killer stops the largest process in the
  slice (a `rustc` or a runaway test), and that one cargo run fails. Nothing
  outside the slice is touched.
- `MemorySwapMax=0`: builds never push the desktop into swap.
- `CPUWeight=50`: when the CPUs are contended, the desktop and other services
  get twice the share of an agent build.
- `CPUQuota` at half of the CPUs, in the drop-in `install.sh` writes
  (`cargo-lane.slice.d/50-cargo-lane-cpu.conf`): agent builds and tests
  together never take every core, so the desktop keeps half of the
  machine however many agents build at once.

Four agents each starting a cold build of a large crate can no longer take
WSL2 down: the worst case is a failed build. Change the limits with
`systemctl --user edit cargo-lane.slice`. `scope=off` in the config, or
`CARGO_LANE_SYSTEMD=0`, runs builds without a scope. When `XDG_RUNTIME_DIR` is unset, as in
Codex shells, cargo-lane uses `/run/user/$UID`. Without a reachable user
systemd there, builds run directly and `decisions.jsonl` records them as
`unscoped`. Nested cargo
calls, such as the ones cargo-mutants makes, stay in their parent's scope.

## The local mutants lane

Every local `cargo mutants` run takes an exclusive `flock` on
`~/.local/state/cargo-lane/mutants.lock` and runs inside
its own scope inside the slice with `MemoryMax=12G` and `MemorySwapMax=0`, with
`CARGO_BUILD_JOBS=4` and `--jobs` lowered to 2. A second run does not queue:
it exits 75 at once and names the run that holds the lane, so an agent can
narrow its run or try later instead of stacking another build. Set
`mutants_lane_wait` to a number of seconds to wait instead.

The cap is not hypothetical: one drawbar mutant allocates without bound, and
every local run of the shard that holds it peaked at exactly the 12 GiB cap
before the OOM killer stopped that mutant's test, which cargo-mutants then
counts as caught.

A finished run is cached for `mutants_cache_hours` (6) under a key built from
the commit, the uncommitted diff, the untracked files and the arguments, so an
agent that asks again for the same tree gets the same `mutants.out` back
without a rebuild. `CARGO_LANE_FORCE=1` skips the cache. Only runs that
finished grading (exit 0, 2, 3 or 4, with an `outcomes.json`) are cached.

## Boat

`mutants-remote` packs the worktree, uncommitted changes included, starts one
sandbox per shard with `--no-env`, and merges the shards into
`mutants.out/` as if cargo-mutants had run locally. `boat-cargo` runs one
`cargo test`, `nextest` or `clippy` on a warm sandbox from the repository's
pool and streams its output (see [The sandbox pool](#the-sandbox-pool)). With
`pool=off` it starts a fresh sandbox for the run instead, as `mutants-remote`
does. Both:

- pack only what `git ls-files --cached --others --exclude-standard` lists,
  leaving out `.env*`, `*.pem`, `credentials*`, nested repositories and
  `mutants.out`;
- start from the saved snapshot `golden-<repo>` when it exists, which holds a
  built `target/` for the default branch, and from `rust-base` otherwise;
- wait for the sandbox to finish hydrating before they copy files in, since
  files restored from a snapshot carry whole-second mtimes until then and
  cargo misses rebuilds;
- delete every sandbox they started for one run, on success, failure or
  interrupt;
- refuse to start a sandbox when fewer than `min_plan_hours` (40) of the plan's
  included hours are left.

### The sandbox pool

Each repository in `offload_repos` has up to `pool_max` slots (12 for Inspan,
8 for drawbar, 4 for any other), and a run deletes any slot numbered above a
lowered `pool_max`. Two entries with the same repository name
under different owners would share sandbox names, so those repositories, and
any `boat-cargo` call for a repository not in `offload_repos` or from a tree
without git, whose repository comes from an unverified `Cargo.toml`, or for a
repository named `.cargo-lane`, which would collide with the slot's state, keep the
one-sandbox-per-run path. The desktop records which `OWNER/REPO` each slot
was created for, and a run for any other repository, or for a slot with no
record, deletes the slot instead of reusing it. The sandbox keeps a second
record, as does a golden snapshot `cargo-lane golden` builds (an older
snapshot is checked by its clone's `origin`), and the sync refuses a slot
whose record names another repository. A slot is one `large` sandbox named
`pool-cargo-<repo>-NN`, created on demand from `golden-<repo>` with
`--no-env` and an auto-stop of `pool_ttl` (7200) seconds. Each slot has a lock
and a small JSON file under `~/.local/state/cargo-lane/pool/<repo>/`; the lock
is held for the whole run, so two runs never share a slot. `boat list` is the
truth for whether a slot exists and whether it is running; the JSON caches its
id, creation time, last use, the digest of the tree it last received, and
the sha256 of the manifest that sync left on the slot. The next sync trusts
that manifest only when it still matches, so a build that rewrites it on the
sandbox just makes the next sync hash every file again.

An offloaded run takes a slot in this order, the most recently used first
within each step:

1. a running slot nobody holds, which spends no start;
2. a stopped slot, resumed with `boat resume --ttl 7200`;
3. a new slot, while the repository has fewer than `pool_max`;
4. if every usable slot is busy, including one another run is still starting,
   it waits up to `pool_wait` (600) seconds for one to free up, checking every
   5 seconds;
5. otherwise it runs locally, through the local slots.

Steps 2 and 3 are budgeted as a boat start, so they run only while
`boat limits` shows more than `pool_start_reserve` (60) starts left today and
a free start this hour and this minute, and at least `min_plan_hours` included
hours. One lock under `~/.local/state/cargo-lane/pool/` covers that check and
the start that follows, for every repository, so concurrent runs cannot spend
the reserve between them. Before
each run cargo-lane resets the slot's auto-stop to `offload_ttl` (3600)
seconds, so an idle slot stops on its own within an hour of its last run.
When the run ends the slot stays running for the next one.

A reused slot must never build stale code, whichever worktree or branch the
run comes from, so the upload is synced, not touched. On the sandbox,
cargo-lane first stops whatever is left of an earlier run on the slot: its
process group, and any process that still carries an earlier run's token after
leaving that group. Then it unpacks the worktree into a staging
directory and hashes every file, and compares the hashes with the manifest of
the tree already in `~/<repo>`. A slot with no manifest, such as one fresh
from the snapshot, hashes its tree first, and a file whose size, mtime, ctime
or mode no longer matches the manifest, such as a `Cargo.lock` a build
rewrote, is hashed again. Files whose content or permissions changed, and
new files, are copied in with the current time as their mtime, as are the
files a changed symlink now points at; files the worktree no longer has are
deleted, as is any socket, FIFO or other special file a run left; `target/`
is never touched; the new manifest is written. A hash or
listing that fails stops the sync before it changes anything. Unchanged files
keep their old mtimes, so cargo rebuilds exactly what changed, and a changed
file is rebuilt even when its mtime on the desktop is older than the slot's
last build.

When boat fails:

- a resume that fails with `snapshot_data_expired` deletes that slot and tries
  the next;
- `rate_limited`, `limit_reached` and `no_ready_machine` move on to the next
  step;
- a create that fails after boat reported the new sandbox's id deletes that
  sandbox; if boat allocated one without reporting its id, it is left under
  the slot's name, and a later run that finds it running or stopped in
  `boat list` uses it as that slot;
- any other failure before cargo starts, such as a failed hydrate, extend or
  sync, a slot with no runnable cargo, or a `boat exec` that never started
  cargo, deletes the slot and runs locally, as does an exec that fails without
  a cargo exit code cargo-lane can read back from the slot;
- a cargo failure is the run's result, and the slot stays;
- an interrupted run marks itself cancelled on the slot, so a cargo it
  already dispatched never starts, and stops its process group; the next sync
  stops anything still left in an earlier run's group, such as a process a
  test started in the background, before it changes a file, and deletes the
  slot when any live member of a recorded group cannot be confirmed as part
  of that run, such as one that cleared its environment.

Each offload in `decisions.jsonl` names its `sandbox`, how it got it (`via`:
`running`, `resumed` or `created`), whether it was budgeted as a `start` (a
resume boat serves on the same machine may not be charged), and how many
seconds it `waited`. `pool=off` turns the pool off.

#### The reaper and pool status

`cargo-lane pool reap` runs every minute from `cargo-lane-pool.timer`. It
reads `boat list` once and acts only on sandboxes named
`pool-cargo-<repo>-NN`; every other sandbox on the account is left alone. It
skips a slot whose lock a run holds, and one a run took after the list was
read. Otherwise:

- a running slot the desktop has a record of, idle for more than
  `pool_hot_idle` (180) seconds since its last use, is stopped with
  `boat stop`. Each run resets the slot's auto-stop, so boat's auto-stop
  time shows when a run last touched it; when that is more than a minute
  after the recorded last use, or boat reports no auto-stop time, a run the
  reaper cannot see may hold the slot, and it is left to its auto-stop. So is
  a running slot with no record, such as one boat created without reporting
  its id;
- a stopped slot created more than `pool_retire_days` (7) days ago, or
  stopped for more than 13 days (boat keeps a stopped sandbox's data for 14),
  is deleted, as is any slot an earlier run marked for deletion but could not
  delete. When boat does not report a slot's creation or stop time, the rule
  that needs that time does not apply to it;
- a slot file under `~/.local/state/cargo-lane/pool/<repo>/` whose sandbox
  `boat list` no longer shows is removed.

Before each stop or delete the reaper reads the sandbox again with
`boat info`, and leaves it for the next pass if its name or state changed
since the list. Before it stops or deletes a running slot it also checks the
auto-stop time in that fresh reply, so a run that extended the slot after the
list still keeps it. A reaper that cannot read `boat list`, including one that
gets no output at all, changes nothing and exits 1, as it does when a stop or
delete fails, so `systemctl --user status cargo-lane-pool` shows the failure.
Each stop, delete and forgotten slot is logged to `decisions.jsonl` with
`"cmd":"pool-reap"`.

`boat stop` returns while the sandbox is still `stopping`. A run treats a
slot in that state as busy, as it does one a run holds: it takes another
slot or waits, and can resume this one once boat lists it as stopped. The
reaper marks a slot in its JSON before and after it calls `boat stop`. A run
that finds the mark on a slot listed as running asks `boat info` again, and
uses the slot only if boat still reports it running under the slot's name, so a stop that boat
accepted is never raced, whether the stop call failed or the reaper died. A
run whose slot record names another sandbox than its list, and that cannot
confirm the listed one with `boat info`, leaves the slot alone too. If the
timer is off or the reaper dies, each slot still stops on its auto-stop, at
most `offload_ttl` (3600) seconds after its last run.

The reaper sees which slots runs hold through the locks under
`~/.local/state/cargo-lane/pool/`. When you move cargo-lane's state with
`XDG_STATE_HOME` or `CARGO_LANE_STATE`, set the same value for the systemd
user manager (`systemctl --user set-environment` or `environment.d`).
Otherwise the reaper reads another directory and stops only slots that
directory still has a record of, and only when boat shows no run has touched
them since.

`cargo-lane pool status` prints today's boat starts, used and left, and one
line per slot: its sandbox id, boat state, whether a run holds it, how long
it has been idle, and its last use. A slot file whose sandbox boat no longer
lists is shown too, until the next reap removes it.

A slot trusts every branch of its repository, as the desktop does. It keeps
`~/.cargo`, `target/` and anything else a build leaves in its home between
runs, so a build script or test from one branch can change what a later run
from another worktree builds or reports. The owner check keeps other
repositories off the slot, but nothing resets it between branches of one
repository. The sync finds what an earlier run left behind by its process
group and its run token, so a process that starts its own session and clears
its environment keeps running into the next run. A local `cargo test` has the
same exposure, since a build script runs unconfined there and every worktree
shares `~/.cargo/bin`. For a repository whose branches you do not trust, such
as one that builds outside contributors' pull requests, set `pool=off`, which
gives every offloaded run a fresh sandbox.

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
`cargo-lane`, `mutants-remote` and `boat-cargo` into `~/.local/bin`, installs
`cargo-lane.slice`, the golden timer and the pool reaper's timer in
`~/.config/systemd/user`, and writes
`~/.config/cargo-lane/config` from `config.example` if there is none.
`~/.local/bin` has to come before `~/.cargo/bin` on `PATH`. It refuses to
replace a file it did not install, and it refuses a prefix with a quote,
backslash or newline in it, which a systemd unit cannot run. When `boat` on
`PATH` is a wrapper that lets only trusted callers stop or delete
`pool-cargo-` sandboxes, it has to trust the installed `bin/cargo-lane`;
with the default prefix that path contains `/cargo-lane/bin/`. Enable the
reaper with `systemctl --user enable --now cargo-lane-pool.timer`; without it
an idle slot keeps running until its auto-stop. `install.sh --uninstall`
first stops the reaper's timer and any reap in progress. If the user manager
cannot stop them, it restarts the timer and exits without changing anything
else. Then it disables both timers and removes the links, the copy and the
units, and leaves the config and state.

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

See [ADR 0012](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0012-route-cargo-runs-by-cost-across-local-boat-and-actions.md)
and [ADR 0019](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0019-reuse-warm-boat-sandboxes-for-offloaded-cargo-runs.md).
