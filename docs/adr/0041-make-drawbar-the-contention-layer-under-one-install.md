---
status: accepted
date: 2026-12-17
---

# Make drawbar the contention layer for git, builds and sandboxes, under one install

## Context and problem statement

drawbar started as the git shim that keeps 10 or more agents in linked worktrees
of one clone from failing on each other's ref and pack updates. On the same
machines, agents now contend for the CPU, memory and boat sandbox starts that
builds take. One Rust test or clippy run takes most of a 16-CPU desktop, and a
swarm of 10 or 20 agents builds at the same moment, which is how my desktop
keeps reaching a load of 30.

`contrib/cargo-lane` is the answer for cargo. It caps local builds in
`cargo-lane.slice`, sends heavy runs to boat or GitHub Actions by cost (ADR
0012), and keeps warm sandboxes in a pool per repository (ADR 0019, ADR 0028,
ADR 0033). It is bash with an installer of its own, which `drawbar install` and
`drawbar update` never touch. That split causes three problems on an agent
machine.

- The installed lane drifts from its source. An install made from 8e0ecc3 on
  2026-12-12 was still running on 2026-12-17, three cargo-lane commits behind,
  until I reinstalled it by hand in the middle of a load incident (#200). ADR
  0034 reports drift in `cargo-lane status` and `doctor` and once a day in the
  reaper's log, but almost every cargo call on this machine comes from an agent,
  and agents do not reinstall machine tools.
- Two pools hand out boat sandboxes. cargo-lane's pool has its own reaper and a
  reserve of 60 starts. A separate `boat` shim outside this repository pools
  every other agent's sandboxes, with its own reaper, its own retirement and a
  reserve of 150, and each reserve assumes it owns the starts the other one
  spends.
- The lane took 49 fixes in 66 commits between 2026-12-03 and 2026-12-16. Two
  more bugs are open: stale run records that fail pool syncs (#198), and a
  fallback that builds on the desktop at the moment the lane judged it too busy
  for one (#199). A third, a `CARGO_LANE=off` that agents used to skip boat and
  got an uncapped build along with it (#201), was fixed under ADR 0040.

What is drawbar responsible for on an agent machine, how does a toolchain beyond
cargo join, how is all of it installed, updated and configured, and does the
lane and the pool move into the Rust binary to get there?

## Decision drivers

- Everything drawbar puts on `PATH` comes from the binary that installs it, and
  so from one verified release through one update path (ADR 0018) on a release
  install, so no installed part can lag the binary.
- `git`, `cargo` and `boat` on `PATH` resolve at every moment of an install,
  update or uninstall, because agents keep calling them while one runs.
- A broken config never fails a call and never lifts the build cap (ADR 0003).
- A new toolchain joins the lane without a new installer, config file or slice.
- The behavior that cargo-lane's 49 fixes and 298 tests pin down survives the
  move.
- drawbar stays per user and unprivileged, and leaves upstream git, cargo and
  boat unchanged.

## Considered options

Scope:

1. drawbar is the contention layer: git, the build lane and the sandbox pool,
   under one install.
2. cargo-lane stays in `contrib/` with its own installer, which reinstalls
   itself from its source checkout on drift, as #200 proposed.
3. cargo-lane and the pool move to a repository and a release of their own.

Implementation:

1. Port the lane and the pool into the Rust binary.
2. Ship the lane and the pool as scripts in the release archive, beside the
   binary.
3. Ship the lane as scripts in the release, and write the machine-wide pool in
   Rust.

## Decision outcome

### Scope

Chosen: scope option 1, because git, builds and sandboxes on one machine share
an install, an update path and a trust boundary, and keeping them apart is what
let the lane drift.

drawbar arbitrates what concurrent agents on one machine contend for:

- **Shared git state:** the per-repository lease, drawbard's shared fetches,
  scheduled maintenance, scoped fsmonitor, and worktree audit and prune, as
  today.
- **CPU and memory:** a build lane that runs local builds, tests and lints in
  one capped slice, limits how many run at once, and sends heavy runs to boat or
  GitHub Actions by cost (ADR 0012). Light subcommands such as `metadata`, `fmt`
  and `run` pass straight through, and `CARGO_LANE=bypass` runs the real cargo
  outside the slice, as ADR 0012 and ADR 0040 decided.
- **Sandbox starts:** one machine-wide boat pool. drawbar's `boat` shim is the
  `boat` on `PATH` for every agent, and cargo-lane's slots become one class of
  sandbox in it, so there is one reaper, one retirement rule (ADR 0033) and one
  count of the day's starts. Within that class, slots stay per repository, which
  keeps the warm `target/` that ADR 0019 chose a pool per repository for. Each
  class of sandbox keeps the start reserve it has today, counted against that
  one count: 60 for cargo-lane's slots, 150 for every other agent's sandboxes,
  and 250 for a mutants batch, which checks all of its starts against it before
  the first one. A class that can wait, such as a mutants batch, stops starting
  sandboxes before a class an agent is waiting on.

The limits on scope stay as they are. drawbar runs as the user, installs nothing
system-wide, does not patch or replace git, cargo or boat, and leaves semantic
conflicts between agents to the orchestrator. The lane and the pool need
systemd, so on macOS drawbar installs the git shim only, as it does today.

### Other toolchains

cargo is the first toolchain in the lane. Another one joins through the same
five parts, all shipped in a drawbar release and installed by `drawbar install`,
with no installer of its own:

1. **A shim:** a link in `~/.local/bin` named for the tool, to the drawbar
   binary, which runs the toolchain's lane script. The script finds the real
   tool further down `PATH` and skips itself, as the cargo shim does.
2. **A classifier:** the toolchain names which of its commands pass straight
   through, which build and run as a scope in the slice, and which are heavy
   enough to route.
3. **Routing by cost:** the shared router holds the local slots, the contention
   check, the offload decision, the `local` and `bypass` modes of ADR 0040, and
   exit 75 when a run belongs elsewhere. The toolchain supplies its cost signal
   per repository, as cargo's `LOAD:RUNS` thresholds and mutant counts do.
4. **The slice:** every toolchain's routed local runs share one slice, so the
   cap holds for all of them together, whatever builds them.
5. **Offload:** the toolchain supplies the remote command and how its golden
   snapshot is built, while packing the worktree without secrets, the pool, the
   sync and the run record are shared. A toolchain whose runs need this machine,
   such as tests against a local service, supplies no offload and gets the slice
   and the local slots.

Its settings are a `[lane.<toolchain>]` table in the one config.

### Install and update

- `drawbar install` on Linux, with a systemd user manager it can reach, installs
  the git shim, the lane's shims, the slice, the sccache service, and the
  golden-snapshot service with its daily timer, which it enables when the config
  names repositories to refresh, as ADR 0012's daily refresh needs. When it
  finds the real boat CLI, it also installs the `boat` shim and enables the
  pool's reaper timer, since a pool without its reaper leaves idle sandboxes
  running and billed until their auto-stop. A switch in the config leaves the
  lane or the pool off a machine that does not want them, and
  `drawbar uninstall` removes all of it.
- The `boat` shim calls the real boat CLI by absolute path. Install takes that
  path from `[pool] boat` in the config or, when the key is unset, from the
  first `boat` on `PATH` outside `~/.local/bin`, where drawbar's links and other
  shims live. A `boat` in `~/.local/bin` that drawbar did not make, such as
  another pool's shim, is replaced only with `--force`, as ADR 0008 says, and
  kept in the displaced directory, so `drawbar uninstall` puts it back. drawbar
  does not stop that other pool's reaper, so install's output names the step,
  and `drawbar doctor` fails while a `boat` other than drawbar's link comes
  first on `PATH`.
- Every file the lane and the pool install comes from the binary that installs
  them, so a release install gets them through ADR 0018's checksum and
  attestation checks and a source build gets the files of the commit it was
  built from. Their unit files carry drawbar's `# drawbar unit:` header, so
  `drawbar update` refreshes them with the rest.
- Every shim on `PATH`, `cargo` and `boat` as much as `git`, links to the
  binary, so the binary's swap by rename (ADR 0008) moves them all at once and
  none of them ever resolves to nothing. The binary writes the lane's scripts
  into a directory named for its version and a digest of the files it carries,
  through a temporary directory and a rename, and nothing changes the directory
  after that. It runs the scripts from there by absolute path, so a run keeps
  reading the files it started with, and two source builds of the same version
  get two directories. Each run holds a shared lock on its directory while it
  runs, and install removes an older directory only when it can take that lock
  exclusively without waiting, so no install deletes files a live run still
  reads.
- `drawbar update` carries every component that is installed, and also takes
  over a cargo-lane that `contrib/cargo-lane/install.sh` installed, which it
  recognizes by its `.cargo-lane-install` marker. It replaces a link only when
  the filesystem resolves it to a file inside the marked install, as ADR 0008
  checks a legacy link, and a unit only when it is one of the six that install
  wrote, along with the `cargo-lane.slice.d/50-cargo-lane-cpu.conf` drop-in it
  wrote, which drawbar writes again from the current CPU count. Other drop-ins
  stay. It keeps every link, unit and drop-in it replaces in drawbar's displaced
  directory (ADR 0008), leaves that install's directory in place, converts its
  config as `drawbar install` would, and keeps its state. Anything else stays
  where it is, and update names it. A machine that runs the lane today moves
  over with no manual step, and `drawbar uninstall` puts the old install back as
  it was. On a machine with no lane, update adds none, as ADR 0018 step 7 says,
  and its output and `drawbar doctor` say how to add one. The change that ships
  this removes `contrib/cargo-lane/install.sh`.
- While the lane or the pool is installed, `drawbar update --version` refuses a
  release older than the first one that carries them, as it already refuses one
  older than `--refresh-units`, because an older binary run as `cargo` or `boat`
  would treat the call as one of its own commands. Its message says to switch
  them off in the config and run `drawbar install` first, and
  `deploy/install.sh --version` refuses the same release the same way.
- `drawbar doctor` checks the lane and the pool, which replaces
  `cargo-lane doctor`, and fails when the binary's lane directory is missing or
  differs from what the binary carries.

The drift in #200, a lane that follows a checkout nobody updates, cannot happen,
because every lane file comes from the binary that runs it. An install that
stops part way can leave the lane behind the binary until ADR 0018's resume or
another `drawbar install` writes it again, and doctor reports it meanwhile.

### Config

- One file, `~/.config/drawbar/config.toml` (ADR 0003), gains a `[lane]` table,
  a `[lane.<toolchain>]` table for each toolchain, and a `[pool]` table. The
  keys of `~/.config/cargo-lane/config` and of the `boat` shim's config move
  there. `drawbar install` converts an existing cargo-lane config once and
  reports each key it moved, and nothing reads the old file after that.
- The binary is the only parser. Any part of the lane or the pool that stays a
  script reads its settings from the binary after validation, so one set of
  rules decides what the file means.
- The file fails open as ADR 0003 says. A file that cannot be read, or that
  holds one bad key, is ignored whole, every component runs on its defaults, and
  each call prints one `drawbar:` line that names the problem. The lane's
  defaults run every build the lane routes in the slice and offload nothing, and
  the slice's limits live in its unit file, so a broken config cannot lift the
  cap. A call that cannot reach the systemd user manager runs its build unscoped
  and records it as `unscoped`, as `scope=auto` does today, and that stays the
  default, since refusing the build would fail every call on a machine whose
  user manager is down.
- cargo-lane's override for agent sessions stays, as a second file that an
  environment variable names. The binary reads it with the same parser, and it
  keeps today's rules: in an agent session it can only tighten the machine
  config, and each key that would loosen it is refused and reported. An override
  that cannot be read, or that holds a bad key, is ignored whole, which leaves
  the machine config in force, and each call prints one `drawbar:` line about
  it.

### Implementation

Chosen: implementation option 3, because it ends the drift with the code that
already holds 49 fixes, and rewrites only the pool, which has to be rewritten in
any language.

- **The lane stays bash and ships inside the binary.** The binary carries
  cargo-lane's scripts and unit files, as it already carries its own unit files,
  and `drawbar install` writes them out. The lane is part of the binary, so it
  passes ADR 0018's checksum and attestation checks with it, and the trust chain
  does not change. `drawbar doctor` checks for the tools the lane needs at run
  time, which are `bash`, `jq`, `flock` and `systemd-run`, and the lane's tests
  stay in `tests/ci/test_cargo_lane.py`.
- **The pool is written in Rust, in the binary.** cargo-lane's pool is about
  1,270 lines of bash, counting `boat-cargo`, and the `boat` shim is 1,074 lines
  of Python. Merging the two is a rewrite in any language, so it goes into the
  binary, which already has ADR 0003's typed config, JSON parsing for boat's
  answers, `drawbar install`, and integration tests. The binary linked as
  `~/.local/bin/boat` is the shim, as it is `git` when linked as
  `~/.local/bin/git`, and the lane asks the binary for a slot and hands it back
  in place of `lib/pool.sh`.
- **Cleanup becomes a guard.** In Rust, a held slot, the start lock and a run
  record are released when their owner goes out of scope, where bash needs a
  trap on every exit path. Half of #198 is a bug of that kind, a run record that
  a normal exit leaves behind. No guard can clean up the other half, a stale
  record that an interrupted run leaves in a reused sandbox, so the pool's sync
  drops a record when no live process carries its run's token, as #198 asks.

Sorted by kind, the 49 fixes show which bugs a port would have prevented:

| Kind | Fixes | A port would have prevented |
|---|---|---|
| Sandbox lifecycle and locks against boat's state | 21 | 2: a sandbox left behind on an early exit (e07991e), and a cleanup trap that read the sandbox's name only when it fired (49ad8bd) |
| Routing and coverage policy | 10 | none |
| Quoting, paths and installer hardening | 5 | 1: a `set -e` that an `&&` list switched off (52c91f7) |
| Parsing other tools' output | 4 | none |
| Config validation and override rules | 3 | 1: pool numbers nobody validated, which ADR 0003's typed parse rejects (f5e81bf) |
| sccache unit, seed safety, cosmetic | 6 | none |

Four of the 49 are the kind a port prevents, and so is the leftover record in
#198. Option 3 already prevents two of them and #198's record, because it
removes `install.sh` (52c91f7), parses the config in the binary (f5e81bf), and
rewrites the pool, where #198 lives. What porting the lane adds over option 3 is
the two cleanup traps, in the golden build and in `mutants-remote`'s shards
(e07991e, 49ad8bd), for a rewrite of the 2,177 lines of bash outside the pool
and the tests that cover them. The rest, like #199 and #201, are logic and
policy that move with the code into any language. A later ADR revisits the
lane's language when a second toolchain joins it, or when the lane keeps taking
fixes at the rate of its first two weeks after it ships in the binary.

### Consequences

- Good: one install and one update carry git, the lane and the pool, and the
  lane can no longer run days behind the release it came from.
- Good: one pool keeps one count of the day's boat starts, so no reserve spends
  starts another one counted on.
- Good: a new toolchain arrives in a release, as a table in the config, with no
  installer to keep in step.
- Bad: a machine that installs drawbar for git gets a cargo shim, and its local
  cargo builds, tests and lints run in a slice capped at half the CPUs and half
  the memory, unless the config switches the lane off. Outside an agent machine
  that cap is unexpected, so the install output says the lane was installed and
  how to switch it off.
- Bad: one typo in the file now resets git, lane and pool settings to their
  defaults together. That is ADR 0003's rule applied to a bigger file, noisy on
  purpose, since every call prints the warning until the file is fixed.
- Bad: the shims for `cargo` and `boat` widen drawbar's trust boundary, and
  `.github/SECURITY.md`'s scope grows to cover them in the change that ships
  each one.
- Bad: the lane and the pool need systemd, so macOS keeps the git shim only.
- Bad: until a later ADR ports the lane, drawbar is Rust and bash, with `jq` and
  `flock` at run time, and the lane calls the binary for its settings and its
  slots. That boundary needs its own tests in #204 and #205.
- Bad: each cargo call starts the drawbar binary before the lane's bash, one
  more process start per call, which is small next to any cargo build.

### What this supersedes

- **ADR 0012:** the first bullet of its decision outcome, that
  `contrib/cargo-lane/bin/cargo` is the shim first on `PATH`. The cargo shim is
  now the one `drawbar install` puts there from the release. Its routing rules,
  slice limits, mutants lane and Actions grading stand.
- **ADR 0019:** the pool's own reaper, which is `cargo-lane pool reap` on
  `cargo-lane-pool.timer` and acts only on `pool-cargo-` names, its key table in
  cargo-lane's config, and `pool_start_reserve` and `mutants-remote`'s batch
  reserve as reserves of cargo-lane's own. The machine-wide pool keeps one
  reaper, one `[pool]` table and one count of the day's starts. Its consequence
  that the pool adds bash for slot state, locks, a reaper timer and failure
  paths is superseded too, since the pool moves into the Rust binary.
  Per-repository slots, acquire, sync, failure handling and routing stand.
- **ADR 0008:** point 4's rule that an entry drawbar did not make is replaced
  only on request, for the links of a marked contrib cargo-lane install that
  update takes over. The same-file check and the displaced copy stand.
- **ADR 0018:** step 7's rule that update never touches a unit drawbar did not
  write, for the units of a cargo-lane that `contrib/cargo-lane/install.sh`
  installed, which update takes over once along with that install's links and
  config. The rest of step 7, that update adds nothing the user does not have,
  stands. Its preflight also gains the refusal of a release older than the lane
  while the lane or the pool is installed.
- **ADR 0034:** its install-drift decision and the consequence that stale
  installs surface in `status`, `doctor` and the reaper log. That decision
  covers the source, commit and dirty state in `.cargo-lane-install`, the git
  checks against the source checkout, the reaper's daily drift warning, and
  `cargo-lane doctor`. `drawbar doctor` checks the installed lane against the
  binary's version instead. Run outcomes, bypass logging and `cargo-lane runs`
  stand.
- **ADR 0033** is extended, not superseded: its retirement rule now covers every
  sandbox in the machine-wide pool. ADR 0028 stands, for cargo-lane's class of
  slots.

## Pros and cons of the other options

### Port the lane and the pool into the Rust binary

- Good, because the whole layer becomes one binary with one parser and one set
  of integration tests, needs no `bash`, `jq` or `flock` at run time, and swaps
  its shims with the binary in one rename (ADR 0008).
- Bad, because the drift stays until the port lands, and over option 3 the port
  rewrites 2,177 lines of lane bash and their tests to prevent two more of the
  49 bugs, the cleanup traps in e07991e and 49ad8bd. The other bugs, such as
  boat's state racing the reaper or a run offloaded at the wrong load, move with
  the logic, and a rewritten test that drops one of those cases lets its bug
  back in.

### Ship the lane and the pool as scripts

- Good, because it is the least new code, and it ends the drift as soon as the
  packaging ships.
- Bad, because the merged pool is still new code, written in bash or shipped as
  the Python shim with `python3` added to what the lane needs at run time, and
  sandbox lifecycle and locks are the lane's largest group of fixes, 21 of the
  49.

### cargo-lane keeps its own installer and reinstalls from source

- Good, because it is the smallest change and keeps the lane's code where it is.
- Bad, because the lane on `PATH` would come from whatever a working checkout
  holds, which skips the checksum and attestation checks the binary passes (ADR
  0018).
- Bad, because it leaves two installers, two configs and two pools.

### A repository and release of their own

- Good, because drawbar's git layer and its release stay as small as they are.
- Bad, because it moves the drift to the line between two releases, and an agent
  machine still needs two installs, two update paths and two configs to be
  whole.
