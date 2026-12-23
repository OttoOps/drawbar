# Configuration

`drawbar` reads an optional TOML file at
`$XDG_CONFIG_HOME/drawbar/config.toml`, or `~/.config/drawbar/config.toml` when
`XDG_CONFIG_HOME` is unset or relative. Every key is optional, and these are the
defaults:

```toml
[fsmonitor]
mode = "auto"              # "auto", "always" or "never"
min_tracked_files = 3000   # index entries at which "auto" turns fsmonitor on
include = []               # repository paths that always get fsmonitor
exclude = []               # repository paths that never get it
idle_hours = 12            # hours without git activity before gc-daemons stops a daemon; 0 never does

[lease]
timeout_secs = 120         # how long fetch, gc and the like wait for the lease
fetch_stall_secs = 60      # seconds without progress after which a leased fetch is ended; 0 never ends one
suppress_auto_gc = true    # run agent calls with -c gc.auto=0

[drawbard]
coalesce_ttl_secs = 0      # seconds a successful fetch also answers later equivalent fetches
share_worktrees = false    # share equivalent fetches across the worktrees of one clone
key_ignore_env = []        # variables, or prefixes ending in *, a shared fetch leaves out

[worktree]
# roots = []               # repositories whose linked worktrees `drawbar worktree` audits and prunes

[pool]
enabled = true             # false: `drawbar install` takes the boat shim and the pool's reaper off
# boat = ""                # the real boat CLI; unset, the one `drawbar install` recorded, else the
                           # first `boat` on PATH outside ~/.local/bin, else ~/.ascii/bin/boat
# boat_config_home = ""    # XDG_CONFIG_HOME of the pool's own boat calls; unset, boat's default config
hot_idle_secs = 180        # seconds a free sandbox runs before the reaper stops it
retire_age_secs = 86400    # a stopped sandbox created longer ago than this is deleted
stopped_retire_secs = 600  # a sandbox stopped longer than this is deleted
min_plan_hours = 40        # included VM-hours to keep after projected runtime through auto-stop

[pool.agent]
start_reserve = 150        # boat starts left today below which agent sandboxes stop starting
hour_reserve = 0           # the same for the starts left this hour
max_running = 12           # agent sandboxes running at once
# max_running_size = 24    # what those may add up to: small 0.5, default 1, large 2, xlarge 6;
                           # unset, only their number counts
ease_below = 50            # percent of the day's or hour's starts below which the running limits
                           # shrink with what is left; 0 keeps them fixed
max_growth = 1             # how many times over these limits and hot_idle_secs may grow while the
                           # plan's hours would be left over at the end of the month, 1 to 10
max_members = 24           # agent sandboxes kept, running or stopped
lease_secs = 3600          # lease of a sandbox no process holds, unless the acquire sets --ttl
lease_max_secs = 14400     # the longest lease an acquire gets
lease_idle_secs = 1800     # a lease no process holds ends after this long unused
wait_secs = 900            # how long an acquire waits for a sandbox to come free

# [pool.agent.groups.browser]  # limits of the acquires with --group browser, as browser-lane's
# max_held = 9             # sandboxes the group holds at once; unset, only the class's limits count
# start_reserve = 300      # used when higher than the class's
# hour_reserve = 60        # used when higher than the class's

[pool.cargo]
start_reserve = 60         # boat starts left today below which cargo-lane slots and one-shot
                           # sandboxes stop starting
slots = 4                  # slots per repository, 0 to 99; 0 refuses its acquires
repo_slots = {}            # per-repository slot counts, as "OWNER/REPO" = N, in any case
ttl_secs = 7200            # boat TTL of a slot or one-shot sandbox when the acquire sets no --ttl,
                           # and the lease of one no process holds
wait_secs = 600            # how long an acquire waits for a slot
type = "large"             # boat machine type of a new slot, and of a one-shot sandbox without --type

[pool.mutants]
start_reserve = 250        # boat starts a mutants batch leaves after all of its starts

[lane]
enabled = true             # false: drawbar install leaves the cargo lane off, and removes it when installed

[lane.cargo]
offload = "auto"           # "auto", "off" or "always": whether agent test and clippy runs go to boat
offload_repos = []         # "OWNER/REPO", "OWNER/REPO:LOAD" or "OWNER/REPO:LOAD:RUNS" whose runs may go
offload_min_load = 1.25    # load average per CPU at which a listed repository's runs go
offload_min_scopes = 2     # other cargo runs in the slice at which they go
offload_min_rustc = 8      # rustc processes at which any listed repository's runs go
offload_min_mem_avail_gib = 6  # GiB available below which any listed repository's runs go
offload_type = "large"     # boat machine type of a one-shot sandbox
offload_ttl = 3600         # boat TTL each offloaded run sets, in seconds
pool = "auto"              # "off": a one-shot sandbox per offloaded run, not a pool slot
pool_disk_wipe_pct = 70    # slot disk use, in percent, at which a run starts with no target/; 0 never
pool_resume_window_hours = 168  # hours of runs that decide a golden create over a resume; 0 always resumes
pool_resume_min_runs = 5   # resumes and golden creates that window needs
local_slots = 2            # agent runs that stay here at once
local_slot_wait = 1800     # seconds a run waits for a local slot before it exits 75
scope = "auto"             # "auto", "on" or "off": run builds, tests and lints in the slice
scope_slice = "cargo-lane.slice"  # the slice they run in
seed_target = "auto"       # "off": never copy a sibling worktree's target/ into a new one
seed_timeout = 120         # seconds a seed may take
snapshot_base = "rust-base"  # boat snapshot a sandbox starts from when no golden snapshot is newer
golden_repos = []          # "OWNER/REPO" whose golden snapshots the daily timer refreshes
status_post = "auto"       # "off": mutants-remote posts no commit status
mutants_remote = "off"     # "auto": grade mutants runs above mutants_local_max on boat
mutants_remote_type = "large"  # boat machine type of a mutants shard
mutants_remote_shards = 8  # most shards one run uses
mutants_remote_per_shard = 40  # mutants per shard
mutants_remote_ttl = 14400 # seconds a shard may run
mutants_remote_max_dollars = 0.5  # cost above which a mutants run stays here
mutants_seconds_per_mutant = { default = 10, drawbar = 6.5, inspan = 45, t3-codemode = 45 }  # by repository name
mutants_local_max = 40     # mutants above which a run may go to boat
mutants_local_hard_max = 200  # mutants above which a run over the cost cap exits 75
mutants_lane_memory_max = "12G"  # memory cap of the local mutants lane
mutants_lane_build_jobs = 4  # CARGO_BUILD_JOBS in the local mutants lane
mutants_lane_max_jobs = 2  # most cargo-mutants --jobs there
mutants_lane_wait = 0      # seconds a mutants run waits for the lane
mutants_cache_hours = 6    # hours a mutants result answers the same run again

[lane.browser]
repos = []                 # "OWNER/REPO" whose browser runs may go to boat
type = "default"           # boat machine type of a sandbox
ttl = 3600                 # seconds a sandbox may run
workers = 4                # --workers for a `playwright test` that names none, 1 to 99
```

Paths in `include`, `exclude` and `roots` are absolute or start with `~/`.
`roots` is read by `drawbar worktree`; see
[Auditing worktrees](worktree-audit.md) and [Pruning worktrees](worktree-prune.md).
`drawbar maintenance` also covers each root; see
[Scheduled maintenance](scheduled-maintenance.md).
When the file does not set `roots`, `drawbar worktree` covers the repositories
the shim has taken a lease in that have linked worktrees, which the shim
records in `$XDG_STATE_HOME/drawbar/repositories`
(`~/.local/state/drawbar/repositories` when `XDG_STATE_HOME` is unset or not an
absolute path). Setting `roots`, even to `[]`, turns that discovery off for
`drawbar worktree`. `drawbar maintenance` covers those repositories either way.
`drawbar status` shows the roots in force and where they came from. The
worktree prune timer that `drawbar install --prune-worktrees` installs prunes
the same repositories; see [Pruning worktrees](worktree-prune.md#on-a-timer).

The `[pool]` table configures the machine-wide boat pool; see
[The boat pool](boat-pool.md). `boat` and `boat_config_home` are absolute or
start with `~/`. `boat_config_home` names the directory that holds the boat
key the pool's own calls use, so the key agents see can be one that cannot
start, stop or delete sandboxes; it must be owned by you and writable by
nobody else (see [The boat shim](boat-pool.md#the-boat-shim)). `enabled` is
read by `drawbar install`, which leaves the shim and the reaper off, or takes
them off, while it is false. A
sandbox is deleted once either retirement period passes, as
[ADR 0033](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0033-retire-pool-slots-when-the-free-resume-window-closes.md)
decided. A broken file leaves every class on its default reserve.

`idle_hours` decides which daemons `drawbar gc-daemons` stops as idle, and
`drawbar doctor` counts the same idle daemons in `daemons.fsmonitor`; see
[Idle daemons](fsmonitor-daemons.md#idle-daemons).

`fetch_stall_secs` is read by the shim on every call for the fetches it runs, and
by `drawbar daemon` when it starts for the ones drawbard runs, so restart
drawbard after you change it. See
[A fetch that stalls](per-repo-lease.md#a-fetch-that-stalls).

`coalesce_ttl_secs` is read by `drawbar daemon` when it starts, so restart
drawbard after you change it (`systemctl --user restart drawbard.service`; see
[Running drawbard](drawbard.md)). At `0`, only fetches still running are
shared. Leave it at `0` unless one caller in one worktree repeats a fetch within
seconds: a reused answer comes from a fetch that finished up to that many
seconds earlier, and on a busy day of agent swarms a 30 s TTL would have
answered under 1% of fetches. See
[Choosing coalesce_ttl_secs](drawbard.md#choosing-coalesce_ttl_secs) and
[ADR 0014](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0014-coalesce-equivalent-fetches-in-a-fail-open-daemon.md).

`share_worktrees` and `key_ignore_env` are read by `drawbar daemon` when it
starts too. `share_worktrees = true` lets equivalent fetches from different
worktrees of one clone share one fetch, and drawbard then writes each other
caller's `FETCH_HEAD`. `key_ignore_env` lists environment variables, such as
an agent harness's session variables, that such a fetch leaves out of its key
and out of the environment git runs with. Each entry is a name, or a prefix
followed by `*`. See
[Sharing fetches across worktrees](drawbard.md#sharing-fetches-across-worktrees).

`enabled` under `[lane]` is read by `drawbar install`. Set it to `false` and run
`drawbar install` again to remove the cargo lane; the git shim stays.

`[lane.cargo]` holds the cargo lane's settings, under the names cargo-lane's old
config gave them; [cargo-lane](cargo-lane.md) says what each one does. The
pool's settings moved to `[pool]`, as
[ADR 0041](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0041-make-drawbar-the-contention-layer-under-one-install.md)
decided, and the pool applies them to the lane's slots and one-shot sandboxes
([ADR 0045](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0045-draw-the-cargo-lanes-sandboxes-from-the-pool.md)):

| cargo-lane's old key | Key now |
| --- | --- |
| `pool_hot_idle` | `pool.hot_idle_secs` |
| `pool_retire_age` | `pool.retire_age_secs` |
| `pool_stopped_retire` | `pool.stopped_retire_secs` |
| `min_plan_hours` | `pool.min_plan_hours` |
| `pool_start_reserve` | `pool.cargo.start_reserve` |
| `pool_max` | `pool.cargo.slots`, and `pool.cargo.repo_slots` for each repository it names |
| `pool_ttl` | `pool.cargo.ttl_secs` |
| `pool_wait` | `pool.cargo.wait_secs` |
| `mutants_remote_start_reserve` | `pool.mutants.start_reserve` |

The other pool keys stay in `[lane.cargo]`, because they are the lane's choices
about its own runs, not the pool's: `pool` picks a pool slot or a one-shot
sandbox, `pool_disk_wipe_pct` acts on the run's sync, and
`pool_resume_window_hours` and `pool_resume_min_runs` decide whether the lane
asks for a golden create. `offload_type` and `offload_ttl` stay too: they set a
one-shot sandbox's type and every run's TTL, which the lane passes to the pool,
so a slot resumed, created or extended for a run gets `offload_ttl`. The pool
creates slots as `pool.cargo.type`, and uses `pool.cargo.ttl_secs` only for a
caller that passes no TTL.

`[lane.browser]` holds the settings of `browser-lane`, which runs browser
commands on boat for the repositories in `repos`; see
[browser-lane](browser-lane.md).

[Agent routing](agents.md) can require Boat for heavy work without changing
upload permissions. `drawbar agents allow cargo` and `drawbar agents allow
browser` add the current origin to the respective lists from an operator
terminal. Use `drawbar agents status` to check a new working copy.

In standard mode the defaults run every build, test and lint the lane routes in
`cargo-lane.slice` and send nothing to boat: `offload_repos` and
`golden_repos` are empty, and `mutants_remote` is `"off"`, where cargo-lane's
default was `auto`. A repository gets `pool.cargo.slots` slots unless
`pool.cargo.repo_slots` names it, so the 12 slots for Inspan and 8 for drawbar
that cargo-lane gave them by default now take an entry there. The slice's limits
are in its unit file, not here, so no setting lifts them.

The lane's scripts never read a config file. Run as `cargo` or another lane
script, the binary reads this file and hands the script every setting it uses.
`CARGO_LANE_CONFIG` names a second file in this format that overrides this one
for the lane, as cargo-lane's override did: outside an agent session it
replaces this file; in a detected agent session it can only tighten this file, or the defaults when this
file is missing or ignored, as [cargo-lane](cargo-lane.md#configuration) lists. Only the
settings above apply from it. An override that cannot be read, or that holds an
unknown key or a bad value, is ignored whole and this file stays in force, with
one `drawbar: ignoring ...` line on each call.

`drawbar install`, and `drawbar update` through it, moves the keys of an existing
`~/.config/cargo-lane/config` into this file once, before it swaps the binary, as the table above maps
them, and prints each key it moved and each one it left out, with the reason: a
key this file already sets keeps this file's value, and a key drawbar does not
know or a value it would not accept stays behind, as does a pool number that
cargo-lane itself replaced with its default, such as `pool_retire_age=0`. It adds lines and changes
none, under each table's header when the file has one, else in a table at the
end, and it writes nothing unless the result reads back with every moved value.
A new file gets the old file's permissions and group, and an existing one loses
any group or other permission the old file did not grant, counting a directory
above the old file that kept it from other users. Either one loses its
group permissions when its group cannot match the old file's. Once the lane is
in place, it renames the old file to `config.moved-to-drawbar`. The old lane
reads the old file until the swap and the new binary reads this file after it,
so no run sees a setting change, and nothing reads the old file again.
`drawbar uninstall`, and an install that removes the lane, rename it back. When it cannot read
the old file or this file, ignores this file, or the moved keys would take this
file past 64 KiB, install stops before it changes anything; when it cannot
write this file or rename the old one, install fails. Either way the old file
stays for the next install. While that renamed file exists, a later install leaves a new
`~/.config/cargo-lane/config` alone and says so.

A missing file means the defaults. When the file is unreadable, is not a
regular file such as a FIFO or a directory, is not valid TOML, or holds an unknown key or a
bad value, the loader ignores the whole file, returns the defaults, and prints
one `drawbar: ignoring ...` line on stderr that names the file and the problem.
The shim reads the file on every call. See [ADR 0003](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0003-toml-config-that-fails-open.md).
