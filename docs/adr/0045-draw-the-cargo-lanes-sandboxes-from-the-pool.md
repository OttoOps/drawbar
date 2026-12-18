---
status: accepted
date: 2026-12-17
---

# Draw the cargo lane's sandboxes from the pool

This settles how cargo-lane's scripts get and give back every boat sandbox
they use, as ADR 0041's scope made cargo-lane's slots one class of the
machine-wide pool. It supersedes ADR 0044's rule that cargo-lane keeps its own
path to the real boat. ADR 0041, ADR 0042, ADR 0043 and the rest of ADR 0044
stand.

## Context and problem statement

ADR 0041 moved the pool into the drawbar binary, with one count of the day's
starts, one reaper and one `[pool]` table. cargo-lane's scripts still kept
their own slot state, locks and reaper. `boat-cargo` listed, resumed, created,
extended and deleted its slots itself, and `mutants-remote` counted its batch
against `boat limits` under a start lock of its own. `cargo-lane golden`
created and saved its own sandbox, and `cargo-lane pool reap` ran from
`cargo-lane-pool.timer`. To let them, ADR 0044 had the `boat` shim pass any
call from a `cargo-lane/bin/` script to the real boat unchanged.

The pool's count therefore missed the lane's starts, so an agent's `boat new`
and a lane offload could spend the same start. Two reapers acted on the
account, and the shim trusted any process whose command line named a lane
script.

How does the lane get its sandboxes from the pool, and what does it still do
itself?

## Decision drivers

- One count of the day's starts, one reaper and one config table for every
  pooled sandbox.
- A slot keeps its warm `target/` per repository (ADR 0019), and the lane keeps
  its sync, failure handling and routing (ADR 0042).
- A sandbox the lane got is given back, or deleted, whatever way its run ends.
- No `boat` call is trusted for where it comes from.

## Considered options

1. The lane asks the binary: every sandbox it uses comes from
   `drawbar pool acquire` and goes back through `drawbar pool release`.
2. The lane keeps its own slots and reports each start to the pool.

## Decision outcome

Chosen: option 1, because only the pool then starts, stops or deletes a
sandbox, and the lane's bash loses its slot state, locks and reaper.

- **Slots.** `boat-cargo` gets a slot with
  `drawbar pool acquire cargo --repo OWNER/REPO --from SNAPSHOT --ttl SECS
  --holder-pid PID`, adding `--prefer-create` when recent golden creates beat
  resumes (ADR 0028) and `--avoid-id` and `--avoid-slot` on a retry (ADR
  0042). `--ttl` is the lane's `offload_ttl`, which the pool gives every
  resume, create and extend of the slot, in place of the lane's own
  `boat extend`; `pool.cargo.ttl_secs` serves callers that pass none. The
  pool's state records each slot's repository, and the lane records the
  manifest it synced with `drawbar pool note LEASE --manifest SHA256`, which the
  next grant of that slot returns. A run hands its slot back with
  `drawbar pool release LEASE`, and one that failed before cargo started with
  `--retire`, which deletes it.
- **A slot boat cannot extend** is named for a retry. The pool deletes it, or
  forgets it when boat no longer lists it, and the acquire exits 75 with
  `retry` true and the slot in `sandbox` and `slot`. One that stopped meanwhile
  stays, for a later resume.
- **One-shot sandboxes.** A run the pool does not cover, each mutants shard and
  each golden build get a new sandbox from
  `drawbar pool acquire oneshot --name NAME --from SNAPSHOT --type TYPE --ttl
  SECS --holder-pid PID`. That sandbox is a member of a fourth class,
  `oneshot`, which boat creates with `--no-env` and the pool never hands out
  again. Its start counts against the cargo
  class's reserve, or is one of a mutants batch's counted starts with
  `--batch TOKEN`. A create that fails is named for a retry whatever boat's
  error, as ADR 0042 has a one-shot run retry on a new sandbox. A sandbox whose
  holder exits while boat starts it is deleted at once. Its release deletes it.
  `pool.json` keeps one-shot records under their own key, which a drawbar from
  before this ADR ignores, so a downgrade can still read the pool.
- **Mutants batches.** `mutants-remote` counts its shards with
  `drawbar pool acquire mutants --count N --holder-pid PID` against the
  mutants reserve (250), each shard draws its start from that batch, and the
  batch is released once every shard has drawn.
- **Golden builds.** `cargo-lane golden` builds in a one-shot sandbox and
  saves it with `drawbar pool release LEASE --snapshot golden-REPO`, which stops
  the sandbox, waits for boat to report it stopped, saves the snapshot, and
  deletes the sandbox whether or not the save worked.
- **Cancellation.** The lane runs each `drawbar pool` call in the background and
  reads its answer with a shell builtin, so a trapped signal ends the wait at
  once. The pool then sees its holder gone and gives back, or deletes, what that
  call got. A cargo acquire that waits for a busy slot stops once its holder
  exits and starts nothing.
- **One reaper.** `drawbar-pool-reap.timer` reaps the lane's slots and one-shot
  sandboxes. `cargo-lane pool reap`, `cargo-lane pool status` and
  `cargo-lane-pool.service` and `.timer` are gone. `drawbar install` and
  `drawbar update` stop and remove the units drawbar wrote, move the ones
  `contrib/cargo-lane/install.sh` wrote into the displaced directory with the
  rest of a lane they take over (ADR 0008, ADR 0018), and leave and name any
  other. `drawbar doctor` warns, as `lane.retired`, while one is installed.
- **One config table.** The lane reads no pool setting of its own beyond the
  ones it still decides with: `pool`, `pool_start_reserve` as the cargo
  reserve it reports, `pool_disk_wipe_pct`, `pool_resume_window_hours` and
  `pool_resume_min_runs`. The binary keeps cargo-lane's other old pool names
  only to convert an old config into `[pool]`.
- **No bypass.** The shim no longer passes a lane script's calls to the real
  boat. The lane's `boat exec`, `ssh`, `info` and `usage` go through the shim
  as any agent's do, in the caller's environment, and a `boat stop` or
  `boat delete` of a lane slot or one-shot sandbox exits 77.
- **The pool answers what a start depends on.** Before it packs a tree for a
  one-shot run, a mutants batch or a golden build, the lane asks
  `drawbar pool status --json` whether the class may start a sandbox. It picks
  the snapshot each new sandbox starts from, `golden-<repo>` or
  `snapshot_base`, from what `drawbar pool snapshots` lists. Both answers
  come from the pool's boat config and `[pool]` settings, the ones the acquire
  uses. The lane no longer reads `boat limits`, `boat snapshots` or
  `min_plan_hours` itself.

### Consequences

- Good: an agent's `boat new` and a lane offload draw from one pool and one
  count of starts, and one reaper covers both.
- Good: the lane's bash loses its slot files, slot and start locks, its
  reaper, and every `boat new`, `resume`, `extend`, `stop` and `delete`.
- Good: the shim trusts no caller for its command line.
- Bad: the lane needs the drawbar binary for every sandbox. Without it, a run
  that would offload runs as boat cannot serve it (ADR 0042), and a mutants
  batch grades locally.
- Bad: the boat config the lane's calls see is the caller's, so a narrower key
  for agents must still allow `exec`, `ssh`, `info` and `usage`.
- Bad: a lane script's `boat exec` and `ssh` in a slot are recorded as uses of
  its lease, which costs a write to the pool's state each.

### What this supersedes

- ADR 0044 had a `boat` call from a script under a `cargo-lane/bin/`
  directory, directly or through a wrapper, reach the real boat unchanged with
  the pool's credential. This ADR replaces that rule, and the lane's calls go
  through the shim as any agent's do.

## Pros and cons of the other options

### The lane keeps its own slots and reports each start

- Good: the lane's acquire and failure paths stay as they were.
- Bad: two processes start, stop and delete sandboxes, so the count, the reaper
  and the retirement rule stay split, and the shim keeps trusting the lane's
  command line.
