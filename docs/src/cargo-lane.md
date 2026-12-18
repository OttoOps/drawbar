# cargo-lane

`contrib/cargo-lane` is the cargo counterpart of the git shim. It is a
`cargo` wrapper for a machine where several coding agents build in parallel.
It keeps `cargo mutants` and the bigger `cargo test` and `clippy` runs from
piling onto one desktop, and sends each run to wherever it costs least: the
local machine, a [boat](https://boat.dev) sandbox, or GitHub Actions. It is
bash, carried inside the `drawbar` binary, and `drawbar install` installs it
with the git shim, as [Installing](#installing) says
([ADR 0041](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0041-make-drawbar-the-contention-layer-under-one-install.md)).

## Where each run goes

| Run | Goes to | Why |
|---|---|---|
| `cargo build`, `check`, `doc`, `bench`, `install` and friends | local, in the slice | An editor or agent is waiting on them, and their output is needed here. |
| `cargo metadata`, `fmt`, `run` and every other subcommand | local, untouched | Light, or the program itself. |
| `cargo test`, `nextest`, `clippy`, the machine is quiet | local, in the slice | Fastest when nothing else is building. |
| The same, from an agent session, while the machine is busy | a warm boat sandbox from the repository's pool | Moves the load off the desktop for about a cent a run. |
| The same, when boat fails before cargo starts | one more sandbox; then local once the machine is no longer busy, or exit 75 | The run left because the machine was busy (see [When boat cannot serve a run](#when-boat-cannot-serve-a-run)). |
| `cargo mutants` with up to `mutants_local_max` (40) mutants | the local lane | One run at a time, in a cgroup with no swap. |
| `cargo mutants` with more, under `mutants_remote_max_dollars` ($0.50) | boat, sharded, when `mutants_remote` is `auto` and more than `mutants_remote_start_reserve` (250) starts remain today; otherwise the local lane | A whole-crate drawbar run takes 17 minutes for about $0.11. |
| `cargo mutants` over the cap and over `mutants_local_hard_max` (200) | refused, exit 75 | Grade it on GitHub Actions, which is free for public repositories. |
| Nightly whole-crate grading | GitHub Actions | `mutants-nightly.yml`, skipped when the commit is already graded. |
| Any of the above with `CARGO_LANE=local` (or `off`) | local: tests in the slice after a local slot, mutants on the local lane, builds in the slice | A test that needs this machine. See [Keeping a run here](#keeping-a-run-here-and-the-bypass). |
| Any call with `CARGO_LANE=bypass` | the real `cargo`, outside the slice | Debugging the shim. |

"Busy" means any of:

- at least `offload_min_rustc` (8) `rustc` processes;
- less than `offload_min_mem_avail_gib` (6) GiB available;
- a load average per CPU of the repository's `LOAD` (default
  `offload_min_load`, 1.25);
- the repository's `RUNS` (default `offload_min_scopes`, 2) other cargo runs
  active in the slice. A scope whose only live processes are `sccache` is not
  a run (see [The sccache server](#the-sccache-server)).

`offload_repos` lists `OWNER/REPO[:LOAD[:RUNS]]`, so each repository gets
thresholds that match its suite:

| Suite (full `cargo test`) | Here, idle | On boat, from the golden snapshot | Entry |
|---|---|---|---|
| Inspan, 1,949 tests | 125 s after a one-file change, 251 s cold | 155 s, $0.003 | `OttoOps/inspan:0:0` |
| drawbar, 276 tests | 12 s | 32 s, $0.0006 | `OttoOps/drawbar:1.0:2` |

One local Inspan run pushes the load average to 24-30 on 16 CPUs, stalls on
memory (PSI memory 64%), and uses about 12 GiB. A second one at the same
time would not fit. Inspan's entry `:0:0` sets a load of 0 and 0 other runs,
which every machine meets, so every Inspan run from an agent session offloads.
On a running pool slot such a run takes about 3 minutes, and it leaves all 16
CPUs and about 12 GiB to the desktop. drawbar's suite is light, and boat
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
stays on the sandbox. A run that boat cannot serve goes as
[When boat cannot serve a run](#when-boat-cannot-serve-a-run) says.

Agent runs that stay local share `local_slots` slots (default 2). That covers runs
below the thresholds, repositories not in `offload_repos`, and runs boat cannot
serve that may still run here, as
[When boat cannot serve a run](#when-boat-cannot-serve-a-run) says. A run that
finds every slot taken waits up to `local_slot_wait` seconds (default 1800), then
exits 75. The slot lock is not passed to cargo, so a process a test leaks cannot
hold a slot.

### Keeping a run here, and the bypass

A test that needs a local service, or a file outside the worktree, fails on
boat. `CARGO_LANE=local` keeps it on this machine. The run never goes to boat,
and otherwise routes as any local run:

- `test`, `nextest` and `clippy` wait for a local slot and run in the slice;
- `mutants` runs on the local lane, as it does when boat cannot grade it,
  reuses a cached result only when the local lane graded it, and a run over
  the cost cap and over `mutants_local_hard_max` is still refused;
- builds run in the slice, as they always do;
- light subcommands pass straight through.

`decisions.jsonl` records the run as `local` with the reason
`CARGO_LANE=local`, and records a mutants run as `local-lane` with the same
reason. A run that would stay local without a slot anyway keeps that path and
its own reason, which covers `offload=off`, a call from outside an agent
session while `offload` is not `always`, and an IDE-style flag. `CARGO_LANE=off` is the same mode, so an agent
that types it out of habit still builds in the slice
([ADR 0040](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0040-keep-cargo-lane-off-runs-in-the-slice.md)).

`CARGO_LANE=bypass` is for debugging the shim. It runs the real `cargo`
directly, outside the slice, with no CPU quota or memory cap, and records a
`bypass` decision, as [Finding the real cargo](#finding-the-real-cargo) describes. Any other value of
`CARGO_LANE` routes as if it were unset.

### When boat cannot serve a run

Boat can fail before cargo starts: no slot or start is free, a sandbox does
not start, hydrate or take the worktree, or `boat exec` never starts cargo.
What happens next depends on why the run left the desktop.

With `offload=always` the run did not leave because the machine was busy, so
it runs locally through the local slots.

A run that offloaded because the machine was busy never falls back to it
while it stays busy ([ADR 0042](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0042-retry-a-busy-offload-once-and-never-fall-back-to-a-busy-desktop.md)):

1. When boat failed on a sandbox it was listing, starting, resuming or using,
   cargo-lane tries once more on another sandbox. That covers a pool slot that
   does not hydrate, extend, sync or start cargo, a pool resume or create that
   fails with an error other than `rate_limited`, `limit_reached` or
   `no_ready_machine`, an unreadable `boat list`, and a one-shot sandbox that
   does not start, whatever the error, or does not hydrate or take the copy.
   The retry passes the failed sandbox's id and pool slot to the pool, which
   skips any sandbox with that id or listed under that slot's name, so the
   retry cannot take it even when its delete failed or boat never reported its
   id; a one-shot retry always starts a new sandbox. A failure before boat had
   a sandbox to give is not retried: every slot busy for `pool_wait`, no start
   left above the reserve, one of those three errors from a pool resume or
   create, `boat limits` failing or refusing a start, the start lock held, a
   missing `boat` or `jq`, or a tree that cannot be packed.
2. When boat still cannot serve the run, cargo-lane checks the machine again
   with the repository's thresholds. If it is no longer busy, the run takes a
   local slot. Otherwise it exits 75 without starting cargo, naming both
   reasons: 75 means "not here, not now", so run it again later.

A repository whose thresholds are `:0:0`, such as Inspan's, is busy on every
check, so its runs exit 75 whenever boat cannot serve them.

`decisions.jsonl` records each step under the run's `run` id. A retry is
`"decision":"retry"`, with the first failure as `reason`, the failed pool
slot as `sandbox` and the failed sandbox's id as `sandbox_id` when boat
reported one. The run's last entry is its
final route: `offload` when the run stayed on boat; `local`, whose `reason`
ends in `this machine is no longer busy`; or `"decision":"busy"`, with what
still makes the machine busy as `reason` and the last failure as
`boat_failure`.
The run's completion record keeps `boat_failure`, `stderr_tail`, `slot_start`
and `slot_end` from one attempt: the last one when boat could not serve the
run, or the failed first one when the retry ran cargo without writing its
own. A run that exits 75 here has the outcome `busy`.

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
- `CPUQuota` at half of the CPUs, in the drop-in the installer writes
  (`cargo-lane.slice.d/50-cargo-lane-cpu.conf`): agent builds and tests
  together never take every core, so the desktop keeps half of the
  machine however many agents build at once.

Four agents each starting a cold build of a large crate can no longer take
WSL2 down: the worst case is a failed build. Change the limits with
`systemctl --user edit cargo-lane.slice`. `scope = "off"` under `[lane.cargo]`, or
`CARGO_LANE_SYSTEMD=0`, runs builds without a scope. When `XDG_RUNTIME_DIR` is unset, as in
Codex shells, cargo-lane uses `/run/user/$UID`. Without a reachable user
systemd there, builds run directly and `decisions.jsonl` records them as
`unscoped`. Nested cargo
calls, such as the ones cargo-mutants makes, stay in their parent's scope.

### The sccache server

When a build's rustc wrapper is `sccache`, the first wrapped compile starts
the sccache server, which stays in the cgroup of the run that started it.
Inside a run's scope, that shared server keeps the scope alive long after the
run ends, counts as a cargo run, and has its memory charged to that one run,
where the OOM killer can pick it.

To keep the server out of run scopes, the installer adds
`cargo-lane-sccache.service`, which runs
`SCCACHE_NO_DAEMON=1 sccache --start-server` in `cargo-lane.slice` with
`LimitNOFILE=1048576` and `OOMPolicy=continue`. Before cargo-lane scopes a
build or a mutants run whose wrapper is `sccache`, it starts that unit, which
returns once the server listens, so the run's compiles use the unit's server
instead of starting one in the run's scope. The server stops itself after
sccache's idle timeout, and the next build starts it again.

On a cache miss for a crate sccache can cache, the server runs `rustc` itself,
so that compile runs in the unit, under the slice's limits and outside the
run's scope and the mutants lane's `MemoryMax`. A compile sccache cannot cache,
such as an incremental build of a workspace member, stays in the run's scope.
`OOMPolicy=continue` keeps the server and the other runs' compiles going when
the OOM killer stops one of those compiles. The unit runs the `sccache` it finds
on its `PATH`, which includes the directory `sccache` was in when you
installed; when the wrapper names an `sccache` the unit cannot find, the unit
fails to start and the build starts its own server as before. The wrapper is `RUSTC_WRAPPER` or
`RUSTC_WORKSPACE_WRAPPER`, their `CARGO_BUILD_` forms, or `build.rustc-wrapper`
or `build.rustc-workspace-wrapper` in the nearest `.cargo/config` or
`.cargo/config.toml`, or in `$CARGO_HOME`'s, with their `include` files read
in cargo's order; a `--config` flag on the command line is not read.
An unscoped build, or one whose `scope_slice` is not `cargo-lane.slice`, does
not start the unit, so the server it starts stays in that build's scope and
slice.

The unit's server reads its settings from sccache's config file and the user
manager's environment, so an `SCCACHE_*` variable exported in the shell that
ran cargo does not reach it. Set those variables for the unit with
`systemctl --user edit cargo-lane-sccache.service`. A
client whose `SCCACHE_SERVER_PORT` differs from the unit's starts its own
server, as before.

A scope whose only live processes are `sccache`, such as a server stranded by
an older cargo-lane or one that started before the unit, is not counted as a
run. `contention` skips it, and `cargo-lane status` lists it under
`stranded sccache` instead of `running`. `sccache --stop-server` clears one,
and the next build starts the unit.

#### What the cache holds

`cargo-lane status` prints an `sccache stats:` line with the hit rate, the
hits, misses and requests sccache could not cache, and the cache's size
against its limit. The counts cover the time since the server started or
`sccache --zero-stats` last cleared them, so they start again after each idle
exit. When nothing listens on `SCCACHE_SERVER_PORT` (default 4226), the line
says the server is not running, and `cargo-lane status` does not run
`sccache`, which keeps it from starting a server in your shell's cgroup. With
`SCCACHE_SERVER_UDS` set, a missing socket file means the same. Otherwise
`cargo-lane status` runs `sccache`, and when the stats come back empty it
says there are no compiles yet or the server is not running: sccache reports
the same empty stats for a server that has not compiled anything and for a
socket nothing answers on. A missing `sccache` or `jq`, or stats that cannot
be read, each get a line that says so.

sccache caches library crates built without incremental compilation. In a
cargo build those are the dependency crates. These compiles never reach the
cache:

- workspace members, which the dev and test profiles build with
  `-C incremental` (`incremental` among sccache's non-cacheable reasons);
- build scripts and other binaries (`crate-type`).

A build with a warm `target` directory compiles only those, so a server that
has seen only such builds reports no hits and every request non-cacheable.
That is the expected result for a warm `target`, not a broken wrapper.

Each worktree has its own `target`, and the cache key of a crate that reads
its build script's `OUT_DIR` includes that path. Such a crate misses in every
new worktree, and so do the crates built on it. In drawbar these are
`serde_core` and, through it, `serde_json`, `serde_spanned`, `toml` and
`toml_datetime`. In a second drawbar worktree, the first local `cargo test`
took 20 of its 25 cacheable dependency crates from the cache. The 5 misses were
the crates listed above.

## Seeding a new worktree's target

A new git worktree starts with no `target/`, so its first build compiles
every dependency again, though a sibling worktree of the same repository
built them minutes before. When cargo-lane is about to put a run in the
slice and the workspace has no `target/`, it asks
`cargo metadata --offline --locked --all-features` for the workspace root,
the target directory and the path packages, those an optional dependency
brings in included, and, when the target directory is `target/`
beside the workspace root, copies a sibling's `target/` in with
`cp --reflink=always`. On a filesystem that can reflink,
such as btrfs or XFS, the copy shares the sibling's data blocks: it takes no
extra disk until either tree rewrites a file, and about a second. cargo then
finds the dependencies already built and compiles only the workspace crates.

cargo decides whether a workspace crate is fresh by comparing its source
files' modification times with the build's, through paths relative to the
package, so a copied build looks fresh to a worktree whose files are older
than it, even where the two worktrees' sources differ. Before the copy is
put in place, cargo-lane sets the modification time of every file in this
worktree that git tracks or would track (`git ls-files --cached --others
--exclude-standard`, leaving out any `target/`) to now, and of every file in
the directory of each path package inside the worktree, which covers members
in a submodule or a nested repository. A file git ignores, such as a
generated source at the worktree root, keeps its time, so cargo-lane also
deletes the copy's fingerprints for every path package: each
`<profile>/.fingerprint/<package>-*` directory, and in cargo's newer layout
each `<profile>/build/<package>/*/fingerprint`. With no fingerprint, cargo
rebuilds the unit whatever the times say, so every workspace crate and its
build script run again. When either step fails, the copy is discarded.

The source is the most recently built `target/` among the repository's other
worktrees (`git worktree list`), newest by the latest directory time in its
top three levels, that:

- sits at the same path below its worktree root as the workspace below this
  one;
- belongs to the same repository: that worktree's own
  `git rev-parse --git-common-dir` is this one's, so a stale entry whose path
  now holds another repository is skipped;
- is owned by you, as is its worktree;
- is writable by no other user, and neither is any directory on its path.
  Every file and directory in the tree is owned by you or root and has no write bit
  for others; a directory on its path is owned by you or root and has no
  write bit for others unless it is sticky, as `/tmp` is. A group write bit
  passes only when the group holds no one but you: no other member, and no
  other user with it as primary group (`getent group` and `getent passwd`),
  and the entry has no ACL (`ls -l` shows no `+`). An ACL that lets someone
  else write always shows as a group write bit, so this covers ACL grants.
  A group whose user list cannot be read counts as shared. A symlink in the
  tree must point inside it. A source that fails this is passed over for
  the next one;
- was built by the same toolchain: its `.rustc_info.json` holds the
  `rustc -vV` output of the `rustc` this run uses (`RUSTC`, `build.rustc` or
  `rustc`, run through `rustup run <toolchain>` when the command names a
  `+toolchain`, as rustup runs the `rustc` cargo calls). cargo does not write that
  file when `RUSTC_WRAPPER` is set but empty, so such a build is never a
  source;
- is not building. cargo-lane takes each profile's `.cargo-lock` without
  waiting and holds it for the copy, so a build that starts in the sibling
  meanwhile waits for the copy to finish. A sibling whose lock is held is
  passed over for the next one.

The copy never fails the run. The whole seed, from `cargo metadata` to the
rename, runs under a `seed_timeout` limit (120 seconds by default); a seed
still running then is stopped and the run goes on unseeded. Ctrl-C, a TERM
or a HUP during the seed stops the seed and the run. cargo-lane reflinks one small file first; when the filesystem cannot reflink
it (ext4, tmpfs, or a sibling on another filesystem), nothing is copied. The
copy goes into a hidden `.cargo-lane-seed.*` directory beside `target/` and
is renamed into place only once it is complete, the worktree's files are
touched, and the copy and its path pass the same write check as the source,
and never over a `target/` that appeared meanwhile, even an empty
one. A failed copy, a stopped seed or a lost race leaves nothing behind
that the next seed does not clear: each seed directory holds a
`.cargo-lane-seed` marker file, locked for as long as its seed runs, and a
later seed removes only your own marked directories untouched for ten
minutes whose lock it can take. Nothing else with that prefix is touched. A source with any file dated after the
copy is discarded: touching the worktree could not make its crates newer
than those artifacts, so cargo would reuse them. Either way cargo
runs next. `decisions.jsonl` records each seed as `seeded`, with its source
and time, and each skip as `seed-skipped`, with the reason.

Runs that are not seeded:

- a run with its own target directory: `--target-dir`, `CARGO_TARGET_DIR`,
  `CARGO_BUILD_TARGET_DIR`, or any other the `cargo metadata` above reports,
  and any run with `--config`, `--manifest-path` or `-C`, whose target
  cargo-lane does not work out;
- a workspace where that `cargo metadata` fails, such as one with no
  `Cargo.lock`, one whose lock file is out of date, or one with a dependency
  not yet downloaded, an optional one included;
- a workspace where a path package declares a path dependency that
  `cargo metadata` does not list, such as an optional dependency of a
  package outside the workspace that only a `--features <package>/<feature>`
  enables, since its fingerprints and files could not be reset;
- `cargo install`, which builds in a directory of its own;
- runs outside a git worktree, runs offloaded to boat, and the mutants lane,
  whose builds happen elsewhere;
- every run with `seed_target=off` or `CARGO_LANE=bypass`.

The newest sibling is not always the one with the most to give. A sibling
that only ran `cargo build` has no `clippy` or `check` artifacts, so a first
`cargo clippy` seeded from it still checks every dependency.

### With sccache

With both on, the seed wins. It runs before cargo starts, and cargo then
finds the dependencies fresh and never calls `rustc`, or its `sccache`
wrapper, for them. What the seed leaves is mostly the workspace crates,
which sccache does not cache (see [What the cache holds](#what-the-cache-holds)),
so after a seed sccache has little to do. When there was nothing to seed
from, sccache serves the cold build's dependency crates. A cold build that
sccache serves still runs every build script, links, compiles the crates
sccache cannot cache, such as proc-macros, and misses on the crates whose
cache key holds the new worktree's `OUT_DIR`; a seeded one does none of that.

First build in a new worktree on btrfs, 16 CPUs, with other agents' work
running (load average 3 to 8 for drawbar, 17 to 24 for Inspan):

| Build | Cold, no sccache | Cold, sccache | Seeded |
|---|---|---|---|
| drawbar, `cargo build --all-targets` | 5.6 s, 26 crates | 4.4-5.4 s, 26 crates | 4.4-4.6 s, 1 crate |
| Inspan, `cargo build` | 72 s, 252 crates | 73 s, 252 crates | 51 s, 1 crate |

The crate left is the repository's own, which is most of the time in both:
Inspan's build script compiles helper binaries of its own. The copy itself
took a second or less.

`seed_target = "off"` under `[lane.cargo]` turns seeding off, and `seed_timeout` sets
the limit in seconds. See
[ADR 0027](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0027-seed-a-new-worktrees-target-by-reflink-from-a-sibling.md).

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
`mutants.out/` as if cargo-mutants had run locally. It starts them only while
more than `mutants_remote_start_reserve` (250) boat starts remain today,
counting every shard, so 8 shards need at least 258 left. It reads
`boat limits` and creates the shard sandboxes under the pool's start lock,
which it waits up to 60 s for, so a concurrent start cannot spend the reserve
in between. Each shard's create holds the lock until its `boat new` returns,
even when the shard's shell is killed mid-create, so the lock is not free
before every create has ended, at most about 10 minutes. A run cancelled with
INT, TERM or HUP lets go of its own hold on the lock, then stops its shards
and waits up to about 12 minutes for them. A shard whose create is still
running deletes the sandbox once `boat new` returns. Before its final cleanup,
every run, finished or cancelled, waits up to about 10 minutes until the start
lock is free, so a create left running by a killed shard has ended and its
sandbox is deleted too. The cleanup then gives `boat list` and each
`boat delete` 60 s. With fewer starts left, or when `boat limits` fails, says no
sandbox can start, shows a full start window or fewer than `min_plan_hours`,
or the lock stays held, it exits 75 before it starts a sandbox, and cargo-lane
grades the run on the local lane, as it does whenever boat fails before
grading. That leaves the day's last 250 starts to offloaded test runs, whose
pool stops starting sandboxes at `pool_start_reserve` (60).

`boat-cargo` runs one `cargo test`, `nextest` or `clippy` on a warm sandbox
from the repository's pool and streams its output (see
[The sandbox pool](#the-sandbox-pool)). A run for a repository the pool does
not cover, as the next section lists, and every run with `pool=off`, gets a
fresh sandbox instead, as `mutants-remote` does. With the pool on, that
one-shot run waits up to 60 s for the pool's start lock and keeps
`pool_start_reserve` as a pool start does. With `pool=off`, cargo-lane only
checks that boat can start a sandbox at all.

Both tools:

- pack only what `git ls-files --cached --others --exclude-standard` lists,
  leaving out `.env*`, `*.pem`, `credentials*`, nested repositories and
  `mutants.out`;
- start each new sandbox from the saved snapshot `golden-<repo>` when it
  exists, which holds a built `target/` for the default branch, and from
  `rust-base` otherwise;
- wait for the sandbox to finish hydrating before they copy files in, since
  files restored from a snapshot carry whole-second mtimes until then and
  cargo misses rebuilds;
- refuse to start a sandbox when fewer than `min_plan_hours` (40) of the plan's
  included hours are left.

Each tool deletes a fresh sandbox when its run ends, on success, failure or
interrupt. A pool slot stays for the next run.

### The sandbox pool

Each repository in `offload_repos` has up to `pool_max` slots: the count
`pool.cargo.repo_slots` gives it in `~/.config/drawbar/config.toml`, else
`pool.cargo.slots` (4). A run deletes any slot numbered above a lowered
count. Two entries with the same repository name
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
`--no-env` and an auto-stop of `pool_ttl` (7200) seconds. `offload_type`
applies only to one-shot runs; a slot is always `large`. Each slot has a lock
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
   5 seconds, or every second while another run holds the start lock;
5. otherwise boat cannot serve the run (see
   [When boat cannot serve a run](#when-boat-cannot-serve-a-run)).

Steps 2 and 3 swap when recent resumes were slower than golden creates. When
no running slot is free and a stopped one is, the run reads the repository's
completion records from the last `pool_resume_window_hours` (168) hours of
[the run log](#the-run-log): those whose `sandbox` is one of this repository's
slots and that have a `ready_ms`. With at least `pool_resume_min_runs` (5)
records of each `path`, `resumed` and `golden`, and a median `ready_ms` for
`resumed` above the median for `golden`, it creates from `golden-<repo>`
instead of resuming:

- in a free slot number, while the repository has fewer than `pool_max`;
- otherwise in the number of the least recently used stopped slot. It deletes
  that slot first, after the start check below has passed, so a run that may
  not start a sandbox never deletes one. When that delete fails, the run
  clears the slot's deletion mark and resumes it instead.

With fewer records, resumes as fast as golden creates or faster, no
`golden-<repo>` snapshot, or `pool_resume_window_hours=0`, the order above
holds. Once golden creates win, few new resumes are recorded, so after
`pool_resume_window_hours` without enough of them the run resumes again and
measures afresh.

Steps 2 and 3 are budgeted as a boat start, so they run only while
`boat limits` reports `canStart`, no full start window, more than
`pool_start_reserve` (60) starts left today, a free start this hour and this
minute, and at least `min_plan_hours` included hours. A count that
`boat limits` leaves out counts as none left. One lock under `~/.local/state/cargo-lane/pool/` covers that check and
the start that follows, for every repository and for `mutants-remote`, so
concurrent runs cannot spend the reserve between them. Before
each run cargo-lane resets the slot's auto-stop to `offload_ttl` (3600)
seconds, so an idle slot stops on its own within an hour of its last run.
When the run ends the slot stays running for the next one.

A reused slot must never build stale code, whichever worktree or branch the
run comes from, so the upload is synced, not touched. On the sandbox,
cargo-lane first stops whatever is left of an earlier run on the slot. It
stops every process that carries an earlier run's token in an environment it
can read, with the slot's `HOME`. For a run that never finished, it also stops
each process in that run's process group that carries the token, whatever its
`HOME`. A run records its process group on the slot while cargo runs and
removes the record when cargo exits, so only a run stopped before then leaves
one. A process that a finished run left behind with another `HOME`, or with its
environment hidden, keeps running. Then it unpacks the worktree into a staging
directory and hashes every file, and compares the hashes with the manifest of
the tree already in `~/<repo>`. A slot with no manifest, such as one fresh
from the snapshot, hashes its tree first, and a file whose size, mtime, ctime
or mode no longer matches the manifest, such as a `Cargo.lock` a build
rewrote, is hashed again. Files whose content or permissions changed, and
new files, are copied in with the current time as their mtime, as are the
files a changed symlink now points at; files the worktree no longer has are
deleted, as is any socket, FIFO or other special file a run left; `target/`
is left alone; the new manifest is written. Before that, when the slot's disk
is at least `pool_disk_wipe_pct` (70) percent full, the sync removes
`~/<repo>/target` and says so, and that run builds cold (ADR 0033). A hash or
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
  the slot's name. A later run that finds it in `boat list` before the next
  reap uses it as that slot. The reaper forgets the slot's file, which has no
  sandbox id, and after that the next run finds no record and deletes the
  sandbox;
- any other failure before cargo starts, such as a failed hydrate, extend or
  sync, a slot with no runnable cargo, or a `boat exec` that never started
  cargo, deletes the slot, as does an exec that fails without a cargo exit
  code cargo-lane can read back from the slot, and the run goes as
  [When boat cannot serve a run](#when-boat-cannot-serve-a-run) says;
- a cargo failure is the run's result, and the slot stays;
- an interrupted run marks itself cancelled on the slot, so a cargo it
  already dispatched never starts, and stops its process group; the next sync
  stops each process still left in that run's group that carries its token,
  such as one a test started in the background, before it changes a file. It
  leaves any other process in the group running, such as one that cleared its
  environment or an unrelated process that took the group's ID after the run
  ended, and once no process in the group carries the token it drops the
  run's record and goes on. It deletes the slot instead when a process in the
  group runs as the same user but hides its environment, so its token cannot
  be read.

Each pool offload in `decisions.jsonl` has `"decision":"offload"` with its
`run`, `cmd`, `reason` and `repo`, and names its `sandbox`, how it got it (`via`:
`running`, `resumed` or `created`), whether it was budgeted as a `start` (a
resume boat serves on the same machine may not be charged), and how many
seconds it `waited`. When the run compared resumes with golden creates, the
entry carries `resume_check`: the window in `hours`, `resumed_runs`,
`resumed_p50_ms`, `golden_runs`, `golden_p50_ms`, the `choice` (`golden` or
`resume`) and its `reason` (`resumes slower`, `resumes not slower`,
`fewer than N runs of each` or `no golden snapshot`); the run's completion
record carries the same object. cargo-lane logs a one-shot run with the pool on as
`"via":"one-shot"`, with no `sandbox`, `start` or `waited`, before it asks
boat, so a `local`, `retry` or `busy` entry follows when boat cannot start
the sandbox. The
entry for a run with `pool=off` has no `via`. `pool=off` turns the pool off.

#### The reaper and pool status

`cargo-lane pool reap` runs every minute from `cargo-lane-pool.timer`. It
reads `boat list` once and acts only on sandboxes named
`pool-cargo-<repo>-NN`; every other sandbox on the account is left alone. It
skips a slot whose lock a run holds, and one a run took after the list was
read. Otherwise:

- a running slot the desktop has a record of, idle for more than
  `pool_hot_idle` (180) seconds since its last use or its creation,
  whichever is later, is stopped with
  `boat stop`. Each run resets the slot's auto-stop, so boat's auto-stop
  time shows when a run last touched it; when that is more than a minute
  after the recorded last use, or boat reports no auto-stop time, a run the
  reaper cannot see may hold the slot, and it is left to its auto-stop. So is
  a running slot with no record, such as one boat created without reporting
  its id;
- a stopped slot created more than `pool_retire_age` (86400) seconds ago, or
  stopped for more than `pool_stopped_retire` (600) seconds, is deleted
  (ADR 0033: boat keeps a stopped sandbox's machine for 10 minutes, and a
  later resume costs a start and rehydrates the disk on a new machine, no
  faster than a golden create), as is any slot an earlier run marked for deletion but could not
  delete. When boat does not report a slot's creation or stop time, the rule
  that needs that time does not apply to it;
- a stopped one-shot sandbox (`cargo-lane-run-<repo>-<time>-<pid>`) whose
  run died before it could delete it is deleted once it has been stopped for
  `pool_stopped_retire` seconds;
- a slot file under `~/.local/state/cargo-lane/pool/<repo>/` whose sandbox
  `boat list` no longer shows is removed.

Before each stop or delete the reaper reads the sandbox again with
`boat info`, and leaves it for the next pass if its name or state changed
since the list. Before it stops or deletes a running slot it also checks the
auto-stop time in that fresh reply, so a run that extended the slot after the
list still keeps it; a slot whose `boat info` fails is skipped too. A reaper
that cannot read `boat list`, including one that gets no output at all,
changes nothing and exits 1, as it does when a stop or delete fails, or when
it cannot open its lock, create a slot directory or write a slot's mark, so
`systemctl --user status cargo-lane-pool` shows the failure. A reap that
finds another one running exits 0 at once. Each stop, delete and forgotten
slot is logged to `decisions.jsonl` with `"cmd":"pool-reap"`, a `decision`
of `stop`, `delete` or `forget`, the slot's `sandbox` name, its `id` and a
`reason`. A slot a run deletes, such as one whose snapshot expired, is not
logged there.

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

`cargo-lane pool status` prints the pool settings (`pool`, `pool_max`,
`pool_hot_idle`, `pool_retire_age`, `pool_stopped_retire`,
`pool_resume_window_hours`, `pool_resume_min_runs`), today's boat starts, used and left, with
`pool_start_reserve`, and one line per slot, or `slots: none`: its sandbox id,
boat state, whether a run holds it, how long it has been idle (`-` while a run
holds it), and its last use. A slot file whose sandbox boat no longer lists is
shown too, until the next reap removes it. It exits 1 when `boat limits` or
`boat list` fails.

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

A repository whose build needs system packages that `rust-base` lacks (such as
`-dev` libraries a `build.rs` finds with `pkg-config`) commits
`.cargo-lane/golden-setup.sh`. The golden build runs it with `bash` from the
repository root, before compiling; the sandbox user has passwordless `sudo`,
so the script can `apt-get install` what the build needs.

## GitHub Actions

`mutants-nightly.yml` grades the whole crate in 8 shards on `ubuntu-latest`
every night and on demand. When it finishes, it posts a `mutants/full` commit
status on the commit. A boat run of the whole crate on a clean checkout of a
pushed commit posts the same status only when it tests every mutant. A run with
`--check`, `--list` or `--list-files` posts none, and neither does a run
narrowed with `--in-diff`, `--file`, `--re`, `--exclude`, `--exclude-re`,
`--package` or `--shard`, in long, short or alias form. The nightly run checks for it first and
skips a commit that is already graded, so one commit is never graded twice.
To grade a pushed branch for free:

```sh
gh workflow run mutants-nightly.yml -R OttoOps/drawbar --ref my-branch -f force=true
```

## Installing

On Linux, `drawbar install` installs the lane with the git shim when the
systemd user manager answers:

```sh
drawbar install
cargo-lane status
```

It writes the scripts the binary carries to
`~/.local/opt/drawbar/lane/<version>-<digest>/cargo-lane`, a directory named
for the release and a digest of those files, which nothing changes once it is
written. It links `cargo`, `cargo-lane`, `mutants-remote` and `boat-cargo` in
`~/.local/bin` to the drawbar binary, as it links `git`, and installs
`cargo-lane.slice` with its CPU drop-in, the golden and pool reaper services
and timers, and the sccache server's service in `~/.config/systemd/user`, each
with drawbar's `# drawbar unit:` header first. It enables no timer.
`~/.local/bin` has to come before `~/.cargo/bin` on `PATH`.

Called as `cargo`, the binary runs the lane's `cargo` script by its absolute
path, with `CARGO_LANE_SHIM` naming the drawbar binary, so the script skips it
when it looks for the real `cargo` further down `PATH`. Each run holds a shared
lock on its lane directory while it runs. `drawbar install` and
`drawbar uninstall` remove an older lane directory only when no run holds it,
and name each one they keep. They remove only a directory drawbar wrote, which
holds its `.drawbar-lane` marker and the lane's files and nothing else. A process a run starts that outlives the run, such
as an sccache server the run started itself, holds that lock until it exits.
When the lane directory is missing, the next call writes it again.

When an entry in the lane's way is not drawbar's, such as a `cargo` in
`~/.local/bin` that does not link to drawbar or a lane unit without drawbar's
header, or when the user manager does not answer, `drawbar install` leaves the
lane off, says why, and installs the rest. `--force` replaces a `cargo` link
that is not drawbar's, and `drawbar uninstall` puts it back. A lane that
`contrib/cargo-lane/install.sh` installed is not in the way: install takes it
over, as [Taking over an older lane](#taking-over-an-older-lane) describes. On
macOS, `drawbar install` installs the git shim only.

`drawbar install --refresh-units`, which `drawbar update` runs, carries an
installed lane over to the new binary. It writes the new binary's lane
directory before it swaps the binary, so `cargo` runs the old lane or the new
one at every moment. It rewrites each lane unit drawbar wrote that differs from
the binary's copy, and runs `systemctl --user daemon-reload` when it rewrote one
or systemd reports that a unit changed since it last loaded it. It enables,
disables, starts and stops nothing. It then removes the older lane directories
no run holds, and `cargo-lane status` reports the new release on its first
line. It takes over an older lane as install does. On a machine with no lane it
adds none, and says to run `drawbar install` to add one, as `drawbar doctor`
does.

While the lane is installed, `drawbar update --version` and `deploy/install.sh`
refuse a release older than v0.31.0, the first whose lane reads its settings
from `config.toml`, and any release whose `drawbar install --help` does not name
`~/.local/bin/cargo`. After install took over an older lane, they also refuse a
release whose `drawbar install --help` does not say it keeps the units it
replaces for uninstall to put back, since an older release would remove those
units without putting them back. To install such a release, set
`enabled = false` under `[lane]` and run `drawbar install` first, which removes
the lane and puts back one it took over.

To switch the lane off, set `enabled = false` under `[lane]` in
`~/.config/drawbar/config.toml` and run `drawbar install` again, which removes
the lane:

```toml
[lane]
enabled = false
```

The lane reads its settings from `[lane.cargo]` and `[pool]` in the same
file, as [Configuration](#configuration) describes, and runs on their defaults
until you set them: every build, test and lint in `cargo-lane.slice`, nothing
sent to boat. When `~/.config/cargo-lane/config` exists, `drawbar install`
moves its keys into `config.toml` before it swaps the binary, prints each key it
moved or left out, and renames the old file to `config.moved-to-drawbar` once
the lane is in place. The old lane reads the old file until the swap and the new
binary reads `config.toml` after it, so no run sees a setting change. When it cannot move them,
install fails and leaves the old file for the next install; when `config.toml`
is broken, a file cannot be read, or the moved keys would take `config.toml`
past 64 KiB, it fails before it changes anything.

The reaper, golden and sccache services run `~/.local/bin/cargo-lane` with
`PATH` set to `~/.local/bin`, the directory `boat` was found in when you
installed, `~/.cargo/bin`, `/usr/local/bin`, `/usr/bin`, `/bin` and the
directory `sccache` was found in; run `drawbar install` again if you move
`boat` or `sccache`. When `boat` on `PATH` is a wrapper that lets only trusted
callers stop or delete `pool-cargo-` sandboxes, it has to trust the lane's
`bin/cargo-lane`, which runs the reaper, and `bin/boat-cargo`, which deletes a
slot that failed; both paths contain `/cargo-lane/bin/`. Enable the reaper with
`systemctl --user enable --now cargo-lane-pool.timer`; without it an idle slot
keeps running until its auto-stop.

`drawbar uninstall` disables both timers, stops the golden refresh, the reaper
and the sccache server's service, removes the units, the links and every lane directory no run
holds, and leaves the real `cargo` first on `PATH`. When disabling or stopping
a unit fails, it keeps the units, the links and the binary, so a later uninstall
can stop them. When install took over an older lane, uninstall puts that lane
back instead, as [Taking over an older lane](#taking-over-an-older-lane)
describes.

### Taking over an older lane

Before drawbar carried the lane, `contrib/cargo-lane/install.sh` installed it
on its own: it copied the scripts to a directory, `~/.local/opt/cargo-lane` by
default, marked it with a `.cargo-lane-install` file, linked `cargo`,
`cargo-lane`, `mutants-remote` and `boat-cargo` in `~/.local/bin` into it, and
wrote the six lane units and the slice's CPU drop-in. drawbar no longer ships
that installer. `drawbar install`, and `drawbar update` through it, take such a
lane over:

- A link is replaced only when the filesystem resolves it to the script of the
  same name in the `bin` directory of a marked install. A link that resolves
  anywhere else is not drawbar's, so install leaves the lane off and names it.
- A lane unit is replaced only when it is as `install.sh` wrote it from that
  install's copy of the units, and so is
  `cargo-lane.slice.d/50-cargo-lane-cpu.conf`, which install writes again from
  the current CPU count. A unit you changed is not drawbar's, so install leaves
  the lane off and names it. The slice's other drop-ins stay, and install names
  them.
- Each link, unit and drop-in it replaces moves to
  `~/.local/opt/drawbar/displaced`, the units and the drop-in under
  `displaced/units`. Install leaves the lane off when one is there already.
- `~/.config/cargo-lane/config` moves into `config.toml`, as for any install,
  and the lane's state in `~/.local/state/cargo-lane` stays.
- The old install's directory stays where it is. `drawbar uninstall` puts the
  old lane back from it, so keep it while you may uninstall.

`drawbar uninstall`, or `enabled = false` under `[lane]` followed by
`drawbar install`, puts the old lane back as it was: its links, units and
drop-in come back from the displaced directory, its timers stay enabled, and
`config.moved-to-drawbar` is renamed back to `config`.

### Finding the real cargo

The shim finds the real `cargo` further down `PATH`, skipping any copy of
itself and any binary `CARGO_LANE_SHIM` names, or uses `CARGO_LANE_REAL` when
that is neither. `CARGO_LANE=bypass`, and the
`CARGO_LANE_ACTIVE` that nested cargo calls see, pass the call straight through
to the real `cargo`, and still append one `"decision":"bypass"` line to
`~/.local/state/cargo-lane/decisions.jsonl` with `cmd`, `cwd`, `pid`, `reason`
and `in_slice` (whether `/proc/$$/cgroup` is inside `cargo-lane.slice`), without
attaching a `run` id. The `reason` is `CARGO_LANE=bypass` or
`CARGO_LANE_ACTIVE`. A nested call that also sees `CARGO_LANE` set to `off`,
`local` or `bypass` names both, as in `CARGO_LANE=local,CARGO_LANE_ACTIVE`. Each routing decision is appended to
`~/.local/state/cargo-lane/decisions.jsonl`, and `cargo-lane status` shows the
last ten non-bypass decisions with the current lane holder, the load, any
bypasses in the last day, and the sccache hit rate.

### `cargo-lane status` and `drawbar doctor`

- `cargo-lane status` prints the drawbar release that runs the lane and the
  lane's directory first, as in
  `release: drawbar 0.31.0 (~/.local/opt/drawbar/lane/0.31.0-<digest>/cargo-lane)`.
- `drawbar doctor` checks the lane: that it is installed, or how to add it; that
  the lane directory the installed binary runs holds the files it carries; the
  tools the scripts run (`bash`, `jq`, `flock` and `systemd-run`); the links in
  `~/.local/bin`, `cargo` on `PATH` and the real cargo after it; that the lane's
  units are drawbar's and loaded; the slice, `cargo-lane-pool.timer` while runs
  go to pooled sandboxes, the settings, cargo-lane's old config, and the state
  directory; and it counts the last day's runs and bypasses.
  [Status and doctor](status-and-doctor.md#health-checks) lists each `lane`
  check.
- `cargo-lane doctor` has no checks of its own. It says on stderr that
  `drawbar doctor` checks the lane now, and runs `drawbar doctor` with its
  arguments through the drawbar binary that ran the lane. Run outside drawbar,
  it says to run `drawbar doctor` and exits 2. The boat start count it read
  from `boat limits` is in `cargo-lane status` and `drawbar pool status`.

## The run log

Each routed run (`test`, `nextest`, `clippy` and `mutants`, and a direct
`boat-cargo` call) gets a run id. Every record it adds to `decisions.jsonl`
carries the id as `run`, and when the run ends, one completion record with the
same `run` is appended to `~/.local/state/cargo-lane/runs.jsonl`. A build that
logs a decision, such as `unscoped`, or `local` under `CARGO_LANE=local`, gets
a completion record too; a build that logs nothing gets neither. The reaper's and bypass records carry no `run`.

| Field | Meaning |
|---|---|
| `cmd` | The cargo subcommand. |
| `outcome` | `ok` (cargo ran and exited 0), `test-failure` (cargo ran and exited non-zero without an infrastructure signature), `infra` (unexpected signal 129-192 including OOM kill 137, missing cargo 126/127, failure before cargo started, partial sharded mutants failure, and on boat runs also ENOSPC, child rustc/linker SIGKILL or SIGBUS, boat or ssh lost, and sync failure; local runs stay attached to the caller's terminal without piping stderr, so a local ENOSPC or child rustc OOM that cargo reports as exit 101 is recorded as `test-failure`), `cancelled` (the run got `TERM`, `HUP` or `INT`), `busy` (no local slot or mutants lane, or boat could not serve a run that offloaded because the machine was busy, and it still was), `refused` (over the mutants cost cap and hard max), `cached` (a reused mutants result), or `lost` (see below; an abandoned record whose exit status could not be recovered is also `lost`). |
| `exit` | The run's exit status. |
| `where` | `local`, `boat` or `cache`. |
| `path` | `local`; on boat a pool slot that was `running`, `resumed`, or newly created from the repository's golden snapshot (`golden`) or from `snapshot_base` (`created`); a fresh sandbox deleted afterwards (`one-shot`); or `shards` for sharded mutants grading. |
| `ready_ms` | Milliseconds from the shim's call until cargo started, including slot waits, packing, syncing and any failed boat attempt. |
| `cargo_ms` | Milliseconds cargo ran. On boat it is the whole `boat exec` that runs cargo, so connecting to the sandbox counts here and not in `ready_ms`; for `shards` it runs from the first shard's `cargo mutants` start to the end of grading, so packing and starting sandboxes count in `ready_ms`. |
| `sandbox`, `snapshot` | The pool slot, and the snapshot a new sandbox started from. |
| `resume_check` | The comparison of resumes with golden creates that picked the slot, as in its `offload` entry (see [The sandbox pool](#the-sandbox-pool)). |
| `boat_failure` | Why boat could not serve the run, such as `could not pack ...`, `boat exec ... cargo's result could not be read`, or `boat has no sandbox starts left until ...`; after a retry, the last failure. `where` then says where it ran instead: `boat` when a retry served it, none when it exited 75. |
| `infra_reason` | Present on `infra` outcomes: `enospc`, `oom`, `oom-or-sigkill`, `signal`, `boat-lost`, `sync-failure`, `cargo-not-found`, or `shard-failed`. |
| `stderr_tail` | Present on boat and sync `infra` failures (and kept across a retry, a local fallback or an exit 75 after a failed boat sync or exec): the last 40 lines (capped at 4096 bytes) of stderr with internal markers, ANSI escapes and control characters stripped and tokens, credentials, Authorization/Bearer headers, URL passwords and PEM private keys replaced with `[REDACTED]`. |
| `slot_start`, `slot_end` | Present on boat `infra` failures (and kept across a retry, a local fallback or an exit 75 after a failed sync or exec): the sandbox's disk and memory snapshot at the start and end of the run (`disk_pct`, `disk_used_mib`, `disk_total_mib`, `mem_pct`, `mem_used_mib`, `mem_total_mib`, omitting any field the host's `df` or `/proc/meminfo` did not report). |
| `signal` | The signal that cancelled the run. |

The process that started the run waits for cargo, or for `boat-cargo`, and
passes `TERM`, `HUP` and `INT` on to it, so a cancel, a fallback to local and a
refusal each still end with a completion record. Facts gathered on the way
live in `~/.local/state/cargo-lane/runs.d/<run>` until then. A run whose
process was killed outright (`SIGKILL`) leaves that file behind; the next routed run
to finish, `cargo-lane status` or `cargo-lane runs`, turns it into a `lost`
record once its process is gone, or after two days. A completion record that
cannot be appended, for example on a full disk, stays in `runs.d` with its exit
status, and the same sweep writes it later.

`cargo-lane runs [--since DUR] [--failed] [--json]` prints recent outcomes from
`runs.jsonl` (default `--since 24h`; accepts `Ns`, `Nm`, `Nh`, `Nd`, `Nw` or a
UTC ISO-8601 timestamp). `--failed` shows only non-`ok`, non-`cached` runs and
runs that carried a `boat_failure`. For failures it also prints the working
directory, any `boat_failure`, the `slot_start` to `slot_end` disk and memory
change, and `stderr_tail`, followed by a summary of any `bypass` entries in the
same window and the last five uncapped bypasses outside `cargo-lane.slice`.
`--json` emits the matching `runs.jsonl` objects verbatim.

`cargo-lane status` prints, for the runs that ended in the last day, each
`where/path` with its run count, the p50 and p90 of `ready_ms` and `cargo_ms`
in seconds, and its outcomes, then how often each `boat_failure` happened, and
any bypass count for the last day. It also prints the boat sandbox starts left
today, this hour and this minute from `boat limits --json`, and how many of
today's are left before `pool_start_reserve`. Reusing pool slots is what keeps
runs under that limit. When `boat` is not installed, `boat limits` fails, or its
answer has no daily start count, the line says `unknown` and why.

## Configuration

The lane's settings live in `~/.config/drawbar/config.toml`: its own under
`[lane.cargo]`, and its boat pool's under `[pool]`, which it shares with
boat's other pool clients. [Configuration](configuration.md) lists every key
with its default and maps cargo-lane's old pool keys to `[pool]`. This page
names each setting as cargo-lane's messages and `cargo-lane pool status` do: by
its key under `[lane.cargo]`, or by its old key for a pool setting, with
`key=value` for a value.

The binary reads the file each time it runs a lane script and hands the
script every setting; the scripts read no config file. A file that cannot be read, or
that holds one unknown key or bad value, is ignored whole: the lane runs on its
defaults, each call prints one `drawbar:` line, and `drawbar doctor` warns.
So do settings that come to more than 64 KiB once the binary writes them out
for the scripts. The defaults
route every build, test and lint into `cargo-lane.slice` and send nothing to
boat: `offload_repos` and `golden_repos` are empty, so nothing offloads and no
golden snapshot is rebuilt, and `mutants_remote` is `off`. The slice's limits
are in its unit file, so no setting, and no broken file, lifts them.
`mutants_seconds_per_mutant` holds measured shard-seconds per mutant on boat
`large`, per repository name, and drives the cost estimate.

`CARGO_LANE_CONFIG` names another file in the same format, read for the lane
only; only its lane settings apply. Outside an agent session it replaces
`config.toml`. In an agent session (`CLAUDECODE`, `T3CODE_THREAD_ID` or
`CODEX_THREAD_ID` set) it can only tighten `config.toml`, or the defaults when
that file is missing or ignored: `offload` can only
move up from `off` to `auto` to `always`, `scope` from `off` to `auto` to
`on`, and `mutants_remote` only to `auto` (any other value keeps mutants
local); `local_slots`, `offload_min_rustc`, `offload_min_scopes`,
`offload_min_load`, the mutants job counts and
`mutants_local_max`/`mutants_local_hard_max` can only go down;
`offload_min_mem_avail_gib` can only go up; `seed_target` can only be turned
`off`; `seed_timeout` can only go down, and not below 1; and `offload_repos`,
`scope_slice` and `mutants_lane_memory_max` cannot change. Each refused key is
reported once per run on stderr and in `decisions.jsonl` as
`override-refused`. Other keys apply as written. An override that does not
exist, cannot be read, or holds an unknown key or a bad value is ignored whole
and `config.toml` stays in force, with one `drawbar: ignoring ...` line on each
call.

Nothing reads cargo-lane's old `~/.config/cargo-lane/config`, which held
`key=value` lines in the old names. `drawbar install` and `drawbar update` move
its keys into `config.toml` once, as [Configuration](configuration.md)
describes.

See [ADR 0012](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0012-route-cargo-runs-by-cost-across-local-boat-and-actions.md),
[ADR 0019](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0019-reuse-warm-boat-sandboxes-for-offloaded-cargo-runs.md),
[ADR 0028](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0028-prefer-a-golden-create-over-a-slower-resume.md),
[ADR 0033](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0033-retire-pool-slots-when-the-free-resume-window-closes.md),
[ADR 0034](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0034-record-cargo-lane-run-outcomes-and-drift.md)
and [ADR 0040](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0040-keep-cargo-lane-off-runs-in-the-slice.md).
