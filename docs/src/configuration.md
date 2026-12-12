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
suppress_auto_gc = true    # run agent calls with -c gc.auto=0

[drawbard]
coalesce_ttl_secs = 0      # seconds a successful fetch also answers later equivalent fetches
share_worktrees = false    # share equivalent fetches across the worktrees of one clone
key_ignore_env = []        # variables, or prefixes ending in *, a shared fetch leaves out

[worktree]
# roots = []               # repositories whose linked worktrees `drawbar worktree` audits and prunes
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

`idle_hours` decides which daemons `drawbar gc-daemons` stops as idle, and
`drawbar doctor` counts the same idle daemons in `daemons.fsmonitor`; see
[Idle daemons](fsmonitor-daemons.md#idle-daemons).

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

A missing file means the defaults. When the file is unreadable, is not a
regular file such as a FIFO or a directory, is not valid TOML, or holds an unknown key or a
bad value, the loader ignores the whole file, returns the defaults, and prints
one `drawbar: ignoring ...` line on stderr that names the file and the problem.
The shim reads the file on every call. See [ADR 0003](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0003-toml-config-that-fails-open.md).
