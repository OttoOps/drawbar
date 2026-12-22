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
table (see [Configuration](configuration.md)). When `pool.boat` is set, drawbar
uses only that path and fails if it is not executable, is drawbar itself, or
runs through `~/.local/bin/boat`, without falling back. When `pool.boat` is
unset, runtime calls (`drawbar pool` and the `boat` shim) try:

1. the link `drawbar install` recorded at `~/.local/opt/drawbar/real-boat`, so
   agents and systemd services run the same CLI whatever their `PATH`;
2. the first executable `boat` on `PATH` outside `~/.local/bin`;
3. `~/.ascii/bin/boat`, where Boat's own installer places the CLI by default.

`drawbar install` searches in the install order instead: `pool.boat`, then
`PATH` outside `~/.local/bin`, then `~/.local/opt/drawbar/real-boat`, then
`~/.ascii/bin/boat`. Every candidate skips drawbar itself and any path that runs
through `~/.local/bin/boat` (including symlinked directories and symlink
chains), so the pool never calls a shim in place of the real CLI. Run install
again after you move the CLI or want another one.
The pool keeps its state in `$XDG_STATE_HOME/drawbar/pool`
(`~/.local/state/drawbar/pool` when `XDG_STATE_HOME` is unset or not an
absolute path), a private directory that holds `pool.json` and its locks.
`pool.json` keeps one-shot sandboxes under their own key, so a drawbar from
before ADR 0045 still reads the file after a downgrade. That drawbar drops the
one-shot records, and the reaper of a later one deletes those sandboxes once
they stop.

## Classes and the day's starts

The pool holds three classes. Each keeps its own reserve against the one count
of starts that `boat limits` reports:

| Class | What it holds | Reserve |
| --- | --- | --- |
| `cargo` | cargo-lane's slots, `pool-cargo-<owner>--<repo>-NN`, per repository, so each keeps its warm `target/` (ADR 0019), and the one-shot sandboxes of its other runs and golden builds | 60 |
| `agent` | every other agent's sandboxes, `pool-any-<shape>-NN`, pooled by the shape of their `boat new`, and those of [browser-lane](browser-lane.md) | 150 |
| `mutants` | no sandbox, only a share of the starts for a mutants batch's one-shot sandboxes | 250 |

A one-shot sandbox, `cargo-lane-run-*`, `cargo-lane-mutants-*` or
`cargo-lane-golden-*`, serves one run and is never handed out again
([ADR 0045](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0045-draw-the-cargo-lanes-sandboxes-from-the-pool.md)).

A class starts a sandbox only while more starts than its reserve are left
today. Starts the pool has begun but boat may not have counted yet are taken
off that number first, so two acquires never spend the same start
([ADR 0043](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0043-count-pool-starts-in-flight-and-end-holds-with-their-holder.md)). A mutants
batch counts all of its starts against its reserve before its first one, and
stops starting while an agent is waiting for a sandbox.

Every class also stops when Boat says no sandbox can start, when the start
window is full or when the hour or minute has too few starts after other
requests in flight. Missing limits, a missing daily count or an invalid
configuration stop new work.

With `pool.min_plan_hours` above zero, Drawbar reserves included runtime for
each sandbox through auto-stop. It counts machine size, running sandboxes,
starts already in progress and the proposed job. It checks the combined
estimate under the shared lock before a start, resume or extension. It
refuses a paid start, a missing balance or a projected balance below the
reserve. For example, with 41 hours left and a 40-hour reserve, one
`default` sandbox can get an hour. A second concurrent request for the same
hour must wait. A `large` sandbox needs two hours of credit for that lease.

`drawbar pool status --json` reports `plan.hoursRemaining`, `plan.hoursCommitted`,
`plan.minPlanHours` and `plan.paidStart`. The estimate covers this pool.
Keep provider overages disabled for an account-wide spending limit.
Setting `min_plan_hours = 0` opts out of this included-hours protection.

[Agent routing](agents.md) uses the installed home for configuration and
state. Independent project XDG directories therefore share leases and quotas.

### Limits of the agent class

`pool.agent.max_running` limits how many agent sandboxes run.
`pool.agent.max_running_size` also limits what they add up to, in boat's
`default` size: `small` counts 0.5, `default` 1, `large` 2, and `xlarge` or a
type drawbar does not know 6. So `max_running = 48` with `max_running_size = 48`
allows 48 `default`, 24 `large`, or a mix. An acquire for a sandbox bigger than
the whole limit, grown as far as `max_growth` lets it, exits `77`.

An acquire with `--group NAME` also counts against `[pool.agent.groups.NAME]`,
so one kind of work cannot take everything. `max_held` limits how many sandboxes
the group's callers hold at once; an idle one does not count. `start_reserve`
and `hour_reserve` replace the class's when they are higher.
[browser-lane](browser-lane.md) uses the group `browser`.

The pool asks `boat limits` right before every start. It does not wait for a
cutoff: while less than `pool.agent.ease_below` percent (50) of the day's or the
hour's starts is left, `max_running`, `max_running_size` and `max_held` shrink in
a straight line, down to nothing at the reserve. With 231 starts an hour and no
`hour_reserve`, all are in force down to 115 left, half of each at 58, and a
quarter at 29. They also shrink when a smaller part of the plan's hours is left
than of its last 30 days. The lowest of these applies, one sandbox may always
run, and the limits grow back as boat frees starts. An acquire that gets a
running sandbox spends no start and is never held back by this, and no running
sandbox is stopped because of it.

boat's included hours are lost at the end of the plan's month. With
`pool.agent.max_growth` above 1, the pool uses more of them: while a larger part
of the hours is left than of the month, and at least half of the day's and the
hour's starts, `max_running`, `max_running_size`, `max_members`, `max_held` and,
for agent sandboxes, `pool.hot_idle_secs` grow by that ratio, up to `max_growth`
times. With 73% of the hours left for 44% of the month, each is 1.65 times its
setting. The reaper reads `boat limits` every minute for this, and a reading
older than 5 minutes no longer counts. Lowering `max_growth` limits a cached
reading immediately. Existing leases can finish
([ADR 0051](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0051-limit-agent-sandboxes-by-size-and-group-and-follow-usage.md)).

## Handing out and taking back

cargo-lane's scripts call `drawbar pool acquire` and `drawbar pool release`
for every sandbox they use, and the `boat` shim does the same in its own
process. Each prints one JSON object on stdout and its progress on stderr.

```text
drawbar pool acquire agent [--group NAME] [--ttl SECS] [--wait SECS] [--holder-pid PID]
                           [-- BOAT-NEW-ARGS...]
drawbar pool acquire cargo --repo OWNER/REPO --from SNAPSHOT [--prefer-create]
                           [--avoid-id ID] [--avoid-slot NAME] [--wait SECS] [--ttl SECS]
                           [--holder-pid PID]
drawbar pool acquire mutants --count N [--holder-pid PID]
drawbar pool acquire oneshot --name NAME --from SNAPSHOT [--type TYPE] [--ttl SECS]
                             [--batch TOKEN] [--holder-pid PID]
drawbar pool release REF [--retire | --snapshot NAME]
drawbar pool note LEASE --manifest SHA256
drawbar pool snapshots
```

`--holder-pid` names the process that holds what the acquire hands out, and
the hold ends when that process exits. Without it, an agent sandbox's lease ends
after `--ttl` seconds (`pool.agent.lease_secs` by default, at most
`pool.agent.lease_max_secs`, and at least 300 when that maximum allows it), or once `pool.agent.lease_idle_secs` pass
with no use recorded since its acquire, and a cargo slot's or one-shot
sandbox's after `--ttl` seconds (`pool.cargo.ttl_secs` by default). A mutants batch keeps its starts
counted until its holder exits or 15 minutes pass, by which time boat counts the
starts it made. `release` ends a hold at once. With the `lease` token an acquire
printed, it ends that lease and no later one, so a release that comes after the
lease ended changes nothing and prints `"released":null`. With a sandbox's id or
name it ends whatever lease the sandbox has now, and with a batch's token it
ends the batch. `release --retire` also deletes the sandbox, and so does any
release of a one-shot sandbox. `release LEASE --snapshot NAME` stops the
one-shot sandbox of that lease, waits up to 10 minutes for boat to report it
stopped, saves it as the snapshot `NAME`, and deletes it whether or not the save
worked. `note LEASE --manifest SHA256` records the digest of the manifest
cargo-lane synced into the slot that lease holds, and the slot's next grant
returns it as `manifest`. `snapshots` lists the snapshots boat shows the pool's
boat config, named and saved, as `{"snapshots":["rust-base","golden-widgets"]}`,
and exits `75` when boat fails.

An acquire exits 0 and prints what it handed out:

```json
{"id":"bx_1","name":"pool-cargo-acme--widgets-01","class":"cargo","via":"created","start":true,
 "waited":0,"hydrated":false,"leaseUntil":1796385600,"holderPid":4242,
 "lease":"lease-4242-1796383800123456789","from":"golden-widgets","repo":"acme/widgets","slot":"01"}
```

`via` is `running`, `resumed` or `created`, and `start` says whether it spent a
boat start. An agent sandbox carries `shape` and `options` in place of `repo`
and `slot`. A mutants batch prints `{"class":"mutants","token":...,"count":N}`.
A one-shot acquire prints the same object with `class` `oneshot`, `via`
`created`, and no `repo` or `slot`.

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
`pool.agent.max_running` sandboxes run, or one more would pass
`pool.agent.max_running_size`, it stops the one idle longest. It then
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
resumes. It extends a running slot's TTL before handing it out, and resumes,
creates and extends with `--ttl` seconds, `pool.cargo.ttl_secs` by default. A
running slot boat cannot extend is deleted, or forgotten when boat no longer
lists it, and the acquire exits 75 with `retry` true and that slot named; one
that stopped meanwhile stays, for a later resume. It never creates the slot
`--avoid-slot` names. A repository has `pool.cargo.slots` slots, or
the number `pool.cargo.repo_slots` gives it. The pool matches `OWNER/REPO`
without regard to case, as GitHub does. A slot's name holds the repository in
lowercase, with `/` written `--` and each `-`, `.` and `_` written `-d`, `-p`
and `-u`, so two repositories never share a slot name: `acme/foo-bar` gets
`pool-cargo-acme--foo-dbar-01`, and `acme-foo/bar` gets
`pool-cargo-acme-dfoo--bar-01`. An acquire deletes only its own
repository's slots: one numbered above that count, and one marked for
deletion. While every slot is busy it waits up to `--wait` seconds
(`pool.cargo.wait_secs`), and once the `--holder-pid` process exits it stops
waiting and starts nothing.

A one-shot acquire creates a new sandbox named `--name` from `--from`, of
`--type` (`pool.cargo.type` by default), with `--no-env`. Its start
counts against the cargo class's reserve, or, with `--batch`, is one of the
starts that mutants batch counted. A `boat new` that fails exits 75 with `retry`
true whatever boat's error, since a one-shot run retries on a new sandbox
([ADR 0042](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0042-retry-a-busy-offload-once-and-never-fall-back-to-a-busy-desktop.md)),
and a sandbox whose holder exits while boat starts it is deleted at once. A
name the pool already holds exits 77.

## The boat shim

On Linux, `drawbar install` links `~/.local/bin/boat` to the drawbar binary when
it finds the real boat CLI, and the binary run as `boat` is the shim every agent
calls (see [Installing](installing.md)). An agent that has never heard of the
pool runs `boat new`, uses the sandbox, and runs `boat delete <id>`, and gets a
pooled sandbox:

| Command | What the shim does |
| --- | --- |
| `boat new [OPTIONS]` | an agent acquire of the shape its options give, waiting up to `pool.agent.wait_secs`. It prints the sandbox's id, or with `--json` boat's `created` and `ready` events plus a `pool` object with the lease, and on stderr how it got the sandbox, that it may hold files from earlier runs, and when its lease ends |
| `boat run [OPTIONS] -- CMD` | an agent acquire held by the shim's own process, `boat push` of `--push`, `boat exec` of the command, and a release, exiting with the command's code |
| `boat delete ID`, `boat stop ID` | hands a pool sandbox back to the pool, without stopping or deleting it, when the caller holds its lease; stops a sandbox the pool does not hold and leaves its disk to boat. One id only, without `--org`, `--api-url` or `--label` |
| billing, key and account commands | refused, exit `77` |
| every other command | the real boat, by its absolute path, in the caller's environment |

A sandbox the pool hands out may hold files from an earlier run. `boat run`
removes the `--push` destination before it pushes, and runs the command there
unless `--cwd` says otherwise. When it cannot remove the destination, it pushes
and runs nothing and exits `1`.

**Waits and refusals.** A `boat new` or `boat run` that waits says so on stderr
every 30 seconds, and one that gives up exits `75`, as an acquire does. The shim
refuses, with exit `77` and a line that says to tell the machine's owner what
you need, `billing`, `wallet`, `org`, `api-key`, `app`, `webhook`, `telemetry`,
`ai`, `login`, `logout`, `onboard`, `data-retention`, `ci`, `env`, `host`,
`desktop`, `browser`, `prompt`, `steer`, `interrupt`, `network`, `share`,
`unshare`, `key`, `dpa` and `subprocessors`, except their bare forms and
subcommands that only read, such as `boat billing`, `boat env list` and
`boat api-key usage`. It also refuses `boat snapshot delete`, `rm`, `share` and
`unshare`; `resume`, `fork`, `rename` and `extend` of a pool sandbox, whose
machine time the pool counts itself; a `boat new` or
`boat run` the pool never serves; a `--org` or `--api-url` before `new` or
`run`; a `stop` or `delete` with no sandbox, or with `--org`, `--api-url` or
`--label`; a `stop` or `delete` of a cargo-lane slot or one-shot sandbox or a
`golden-*` sandbox; and `recover` of a pool sandbox another agent leases. When the pool's
state cannot be read, `resume`, `fork`, `rename`, `extend`, `recover` and the commands that
work in a sandbox, such as `exec`, exit `75`, and so does a command in a pool
sandbox when the pool cannot record its use. `-h` and `--help` reach boat
whatever the command, and so does `boat stop --status`, which only reports an
earlier stop.

**Handing back.** A `boat new` records which agent leased the sandbox: its
session (`T3CODE_THREAD_ID`, `CLAUDE_CODE_SESSION_ID` or `CODEX_THREAD_ID`,
the first one set), or its working directory when it has none. `boat delete`
and `boat stop` end the lease only for that agent. For anyone else, or after
the lease ended, they change nothing, say so, and exit `0`, so a late
`boat delete` never takes a sandbox another agent now holds
([ADR 0044](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0044-hand-a-pooled-sandbox-back-only-for-the-agent-that-leased-it.md)).
The same holds for a sandbox with a pool name that this state does not hold. The
reaper stops and retires the sandbox later. While a `boat run` of yours holds a
sandbox, `boat delete` and `boat stop` leave it alone and exit `0`: the run hands
it back when its command ends. A command that works in a
sandbox you lease, such as `boat exec`, `ssh`, `scp`, `push`, `forward` or
`files`, counts as use, and the lease does not end, idle, by time or when the
sandbox stops, while that command runs. Such a command exits `75` when the
sandbox changed hands between the shim reading it and recording its use. The
pool deletes a sandbox you hand back while such a command still runs in it, one
whose `boat run` was killed before it handed it back, and one made with
`--no-env`, since boat clears credential files only when it creates a sandbox.
None of them reaches another agent.

**Names.** The pool names its sandboxes itself. A name you give `boat new` with
`--name` still works in your later commands: the shim turns it into the
sandbox's id for the agent that chose it, in the sandbox argument of each
command and in `boat scp`'s `NAME:` paths.

**The pool's boat config.** The pool's own boat calls run with
`XDG_CONFIG_HOME` set to `pool.boat_config_home`, when set, and
`BOAT_NO_UPDATE=1`. Every other command runs in the caller's environment. Put
the boat key that can start, stop and delete sandboxes in the pool's directory
and give agents' own boat config a narrower one, and only the pool decides when
a sandbox starts, stops or is deleted. The directory must be owned by you and
writable by nobody else; otherwise each call that needs the pool exits `75`.

**cargo-lane.** cargo-lane gets its slots and one-shot sandboxes from the pool
with `drawbar pool acquire`, so its own `boat` calls, such as `boat exec` and
`boat ssh` in a slot, go through the shim as any agent's do, in the caller's
environment. The boat config agents use must let them run there. The lane
asks `drawbar pool status` whether a start may happen and `drawbar pool
snapshots` which snapshot to start from, so both answers come from the pool's
boat config
([ADR 0045](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0045-draw-the-cargo-lanes-sandboxes-from-the-pool.md)).

`drawbar install` also installs `drawbar-pool-reap.timer`, which runs
`drawbar pool reap` every minute. `drawbar doctor` checks the shim, that it
comes first on `PATH`, the pool's boat config, the reaper timer and the pool's
state; see [Status and doctor](status-and-doctor.md#health-checks).

### Migrating from another boat pool

`drawbar update`, `drawbar install --refresh-units` and a plain
`drawbar install` never replace a `~/.local/bin/boat` drawbar did not make and
never touch another pool's systemd units
([ADR 0018](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0018-update-in-place-from-a-verified-release.md)).
When another pool owns `~/.local/bin/boat`, `drawbar doctor` fails `pool.shim`
so agents do not silently bypass drawbar's pool. Choose one of two paths:

- **Switch to drawbar's pool (without running two reapers).** First disable the
  old pool's reaper timer and stop any in-flight run of its service yourself:

  ```sh
  systemctl --user disable --now <old-reaper>.timer
  systemctl --user stop <old-reaper>.service
  ```

  Drawbar never disables or stops foreign units automatically; stopping the
  service after disabling its timer ensures no running reaper overlaps with
  `drawbar-pool-reap.timer` and stops or deletes sandboxes drawbar hands out.
  If the real boat CLI is at a non-standard location outside `PATH` and
  `~/.ascii/bin/boat`, set `boat = "/absolute/path/to/boat"` under `[pool]` in
  `~/.config/drawbar/config.toml` (outside `~/.local/bin`). Then run
  `drawbar install --force`, which records the real CLI at
  `~/.local/opt/drawbar/real-boat`, moves the old `~/.local/bin/boat` into
  `~/.local/opt/drawbar/displaced/boat` (`drawbar uninstall` puts it back), and
  enables `drawbar-pool-reap.timer`.
- **Keep the old pool.** Set `enabled = false` under `[pool]` in
  `~/.config/drawbar/config.toml`. Drawbar leaves the existing
  `~/.local/bin/boat` and its reaper untouched, and `drawbar doctor` passes
  `pool.shim`.

## Reaping

`drawbar pool reap` lists boat's sandboxes once and, for each pooled sandbox
nobody holds:

- ends a lease whose sandbox stopped, and an agent lease no process holds that
  went unused for `pool.agent.lease_idle_secs`, unless a command the boat shim
  started still runs in the sandbox;
- stops a running sandbox idle for more than `pool.hot_idle_secs`, or longer for
  an agent sandbox while [the agent limits have grown](#limits-of-the-agent-class);
- deletes a stopped sandbox created more than `pool.retire_age_secs` ago or
  stopped more than `pool.stopped_retire_secs` ago, and one the pool
  marked for deletion, such as one whose earlier delete failed;
- forgets a sandbox boat no longer lists, or lists under a name other than its
  pool name, leaving a renamed one to whoever renamed it.

It applies the same rule to a stopped sandbox with a pool name that the pool
does not know, and deletes a stopped one-shot sandbox it does not hold,
`cargo-lane-run-*`, `cargo-lane-mutants-*` or `cargo-lane-golden-*`, once it has
been stopped longer than `pool.stopped_retire_secs`. It never stops a
running sandbox it does not know. It leaves a sandbox an acquire or release
changed since the list, and before each stop or delete it checks that no other
process took the sandbox, asks boat about it again, and leaves it when it
changed. Each line of
its output names what it did and why; `--json` prints them as one object. Only
one reap runs at a time: a second one exits 0 at once.

## Status

`drawbar pool status` shows today's starts, each class's reserve and whether it
may start a sandbox now, how much of the agent class's limits is in use and
whether they have grown or are eased, what each group holds, the acquires
waiting, and every sandbox in the pool with its state. `--json` prints the same
as one object. It exits 1 when the pool's state, boat's limits or boat's list
cannot be read.
