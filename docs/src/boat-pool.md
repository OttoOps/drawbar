# The boat pool

`drawbar pool` keeps one machine-wide pool of boat sandboxes
for every agent on the machine, as
[ADR 0041](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0041-make-drawbar-the-contention-layer-under-one-install.md)
decided. The pool keeps one count of the day's boat starts, runs one reaper and
applies one retirement rule
([ADR 0033](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0033-retire-pool-slots-when-the-free-resume-window-closes.md))
to every sandbox it holds. The pool needs Linux. On other platforms
`drawbar pool` says so and exits 1.

The pool calls the real boat CLI by absolute path, from `boat` in the `[pool]`
table (see [Configuration](configuration.md)). When that key is unset, it uses
the first executable `boat` on `PATH` that is outside `~/.local/bin`, under any
path that leads there, and is not the drawbar binary itself, so it never calls a
shim in place of the real CLI.
The pool keeps its state in `$XDG_STATE_HOME/drawbar/pool`
(`~/.local/state/drawbar/pool` when `XDG_STATE_HOME` is unset or not an
absolute path), a private directory that holds `pool.json` and its locks.

## Classes and the day's starts

The pool holds three classes. Each keeps its own reserve against the one count
of starts that `boat limits` reports:

| Class | What it holds | Reserve |
| --- | --- | --- |
| `cargo` | cargo-lane's slots, `pool-cargo-<owner>--<repo>-NN`, per repository, so each keeps its warm `target/` (ADR 0019) | 60 |
| `agent` | every other agent's sandboxes, `pool-any-<shape>-NN`, pooled by the shape of their `boat new` | 150 |
| `mutants` | no sandbox, only a share of the starts for a mutants batch's one-shot sandboxes | 250 |

A class starts a sandbox only while more starts than its reserve are left
today. Starts the pool has begun but boat may not have counted yet are taken
off that number first, so two acquires never spend the same start
([ADR 0043](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0043-count-pool-starts-in-flight-and-end-holds-with-their-holder.md)). A mutants
batch counts all of its starts against its reserve before its first one, and
stops starting while an agent is waiting for a sandbox.

Every class also stops when boat says no sandbox can start, when boat's start
window is full, when no start is left this hour or this minute, or when fewer
than `min_plan_hours` included boat hours are left. When `boat limits` gives no
answer, or no daily count, no class starts a sandbox.

## Handing out and taking back

The lane, the `boat` shim and a mutants batch call `drawbar pool acquire` and
`drawbar pool release`. Each prints one JSON object on stdout and its progress
on stderr.

```text
drawbar pool acquire agent [--ttl SECS] [--wait SECS] [--holder-pid PID] [-- BOAT-NEW-ARGS...]
drawbar pool acquire cargo --repo OWNER/REPO --from SNAPSHOT [--prefer-create]
                           [--avoid-id ID] [--avoid-slot NAME] [--wait SECS] [--holder-pid PID]
drawbar pool acquire mutants --count N [--holder-pid PID]
drawbar pool release REF [--retire]
```

`--holder-pid` names the process that holds what the acquire hands out, and
the hold ends when that process exits. Without it, an agent sandbox's lease ends
after `--ttl` seconds (`pool.agent.lease_secs` by default, at most
`pool.agent.lease_max_secs`, and at least 300 when that maximum allows it), or once `pool.agent.lease_idle_secs` pass
with no use recorded since its acquire, and a cargo slot's after
`pool.cargo.ttl_secs`. A mutants batch keeps its starts
counted until its holder exits or 15 minutes pass, by which time boat counts the
starts it made. `release` ends a hold at once. With the `lease` token an acquire
printed, it ends that lease and no later one, so a release that comes after the
lease ended changes nothing and prints `"released":null`. With a sandbox's id or
name it ends whatever lease the sandbox has now, and with a batch's token it
ends the batch. `release --retire` also deletes the sandbox.

An acquire exits 0 and prints what it handed out:

```json
{"id":"bx_1","name":"pool-cargo-acme--widgets-01","class":"cargo","via":"created","start":true,
 "waited":0,"hydrated":false,"leaseUntil":1796385600,"holderPid":4242,
 "lease":"lease-4242-1796383800123456789","from":"golden-widgets","repo":"acme/widgets","slot":"01"}
```

`via` is `running`, `resumed` or `created`, and `start` says whether it spent a
boat start. An agent sandbox carries `shape` and `options` in place of `repo`
and `slot`. A mutants batch prints `{"class":"mutants","token":...,"count":N}`.

An acquire that cannot be served now exits 75 and prints
`{"error":...,"retry":...,"sandbox":...,"slot":...}`. `retry` is true when boat
failed on one sandbox, which `sandbox` and `slot` name, so a retry with
`--avoid-id` and `--avoid-slot` may get another
([ADR 0042](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0042-retry-a-busy-offload-once-and-never-fall-back-to-a-busy-desktop.md)).
An acquire the pool never serves, such as a `boat new` with `--count` other
than 1, or with `--host`, `--org`, `--personal` or `--api-url`, which pick a
machine, account or server the pool's own boat calls would not use, or a cargo
acquire for a repository with no slots, exits 77. A usage error exits 2.

An agent acquire reuses a running sandbox of the same shape first. When
`pool.agent.max_running` sandboxes run, it stops the one idle longest. It then
resumes a stopped sandbox of the shape. Once the pool holds
`pool.agent.max_members`, it deletes the stopped sandbox unused longest to make
room, and then creates one. It waits up to
`--wait` seconds (`pool.agent.wait_secs`) for one to come free, with a note on
stderr every 30 seconds.

A cargo acquire takes a running slot of the repository first. Then, with
`--prefer-create`, it creates a slot from `--from` in place of a resume
([ADR 0028](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0028-prefer-a-golden-create-over-a-slower-resume.md)),
replacing a stopped slot when no number is free. Otherwise it resumes the
stopped slot used last, and creates one in the first free number when none
resumes. It extends a running slot's TTL before handing it out, and never
creates the slot `--avoid-slot` names. A repository has `pool.cargo.slots` slots, or
the number `pool.cargo.repo_slots` gives it. The pool matches `OWNER/REPO`
without regard to case, as GitHub does. A slot's name holds the repository in
lowercase, with `/` written `--` and each `-`, `.` and `_` written `-d`, `-p`
and `-u`, so two repositories never share a slot name: `acme/foo-bar` gets
`pool-cargo-acme--foo-dbar-01`, and `acme-foo/bar` gets
`pool-cargo-acme-dfoo--bar-01`. An acquire deletes only its own
repository's slots: one numbered above that count, and one marked for
deletion.

## Reaping

`drawbar pool reap` lists boat's sandboxes once and, for each pooled sandbox
nobody holds:

- ends a lease whose sandbox stopped, and an agent lease no process holds that
  went unused for `pool.agent.lease_idle_secs`;
- stops a running sandbox idle for more than `pool.hot_idle_secs`;
- deletes a stopped sandbox created more than `pool.retire_age_secs` ago or
  stopped more than `pool.stopped_retire_secs` ago, and one the pool
  marked for deletion, such as one whose earlier delete failed;
- forgets a sandbox boat no longer lists.

It applies the same rule to a stopped sandbox with a pool name that the pool
does not know, and deletes a stopped one-shot `cargo-lane-run-*` sandbox once it
has been stopped longer than `pool.stopped_retire_secs`. It never stops a
running sandbox it does not know. It leaves a sandbox an acquire or release
changed since the list, and before each stop or delete it checks that no other
process took the sandbox, asks boat about it again, and leaves it when it
changed. Each line of
its output names what it did and why; `--json` prints them as one object. Only
one reap runs at a time: a second one exits 0 at once.

## Status

`drawbar pool status` shows today's starts, each class's reserve and whether it
may start a sandbox now, the acquires waiting, and every sandbox in the pool
with its state. `--json` prints the same as one object. It exits 1 when the
pool's state, boat's limits or boat's list cannot be read.
