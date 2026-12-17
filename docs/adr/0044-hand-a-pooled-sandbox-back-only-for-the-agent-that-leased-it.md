---
status: accepted
date: 2026-12-17
---

# Hand a pooled sandbox back only for the agent that leased it

This settles what drawbar's `boat` shim does with `boat stop` and `boat delete`
on a sandbox the pool holds, which boat credential its calls use, and how
`drawbar install` places the shim. ADR 0041 made the drawbar binary the `boat`
on `PATH` and left these rules open. ADR 0041 and ADR 0043 stand.

## Context and problem statement

An agent gets a sandbox from the shim with `boat new`, which prints the
sandbox's id, and is done with it when it runs `boat delete <id>` or
`boat stop <id>`. The pool hands the same sandbox to the next agent that asks
for its shape, so a delete must not delete it, and a stop must not stop it under
another agent.

ADR 0043 gave each lease a token, and `drawbar pool release` with that token
ends that lease and no later one. An agent does not know the token: it knows the
id `boat new` printed, and it runs `boat delete` with that id when it is done,
which can be long after its lease ended and the pool gave the sandbox to another
agent. `drawbar pool release <id>` ends whatever lease the sandbox has now, so
the shim cannot map `boat delete <id>` to it.

The shim also calls the real boat for every command it does not handle. The
pool's own calls start, stop and delete sandboxes, and agents should not be able
to do the same by calling the real boat directly.

How does the shim hand a sandbox back on `boat stop` or `boat delete`, and whose
boat credential does each call use?

## Decision drivers

- No call from one agent ends, stops or deletes a sandbox another agent holds.
- An agent that never heard of the pool works unchanged: `boat new`, use the
  sandbox, `boat delete <id>`.
- Only the pool decides when a sandbox it holds starts, stops or is deleted.
- `drawbar install` and `drawbar update` never fail because a machine has
  another `boat` shim.

## Considered options

1. Release by id: `boat delete <id>` ends whatever lease the sandbox has now.
2. Release by token: `boat new` prints the lease token, and `boat delete`
   takes it.
3. Release by caller: the lease records which agent took it, and
   `boat delete <id>` ends it only for that agent.

## Decision outcome

Chosen: option 3, because it hands back on the command an agent already runs
and never ends another agent's lease.

- **The lease records its caller.** An agent's `boat new` records an owner on
  the lease: a digest of the first agent session variable set
  (`T3CODE_THREAD_ID`, `CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`), or of the
  working directory when none is. `boat stop <id>` and `boat delete <id>` on a
  pool sandbox end its lease only when the sandbox is leased and the caller's
  owner matches. Otherwise they change nothing, say that the caller holds no
  lease on it, and exit 0, since what the agent asked for, to be done with the
  sandbox, already holds. A pooled sandbox is never stopped or deleted for an
  agent: the pool's reaper stops and retires it.
- **A command running in a sandbox keeps its lease.** The shim records each
  `boat exec`, `ssh`, `scp`, `push`, `forward` or `files` it runs in a leased
  pool sandbox as a user of the lease, by its process, which the real boat
  keeps when the shim hands over to it. While a user runs, the lease does not
  end, idle, by time or when the sandbox stops, so a build longer than the lease
  is never handed to another agent under it. The shim records the user under
  the state lock only while the name or id it was given still names the lease
  it named when the shim read it, and exits 75 when that changed, so a command
  never runs in a sandbox another agent leased in between. When the lease ends
  anyway, as when the agent hands the sandbox back with a `boat forward` still
  running, the pool deletes the sandbox, which ends that command as a real
  `boat delete` would, and gives the next agent another one.
- **A `boat run` keeps its sandbox until its command ends.** The shim's own
  process holds that lease and hands it back, so a `boat stop` or `boat delete`
  from the same agent meanwhile changes nothing, says so and exits 0. When that
  process dies before it hands the sandbox back, nothing tells the pool whether
  the command still runs there, so the pool deletes the sandbox.
- **The shape of a hand back is checked.** `boat stop` and `boat delete` take
  one sandbox id. With `--org`, `--api-url` or `--label`, which pick another
  account, server or set of sandboxes, they exit 77, and with more than one id
  they exit 2, so nothing is handed back that the caller did not name.
  `boat stop --status`, which reports an earlier stop and stops nothing, reaches
  boat.
- **A sandbox named as the pool names its own is the pool's.** When the state
  does not hold it, as for a caller with another `XDG_STATE_HOME`, `boat stop`
  and `boat delete` leave it as they leave one another agent leases.
- **`boat recover`** restarts a sandbox, so on a pool sandbox it reaches boat
  only for the agent that leases it, and exits 77 for anyone else. `resume`,
  `fork` and `rename` of a pool sandbox exit 77 for everyone. All four, and the
  commands that work in a sandbox, exit 75 when the pool's state cannot be read,
  since the shim cannot tell then whether they name a pool sandbox.
- **A `--no-env` sandbox is used once.** boat clears credential files from a
  sandbox only when it creates one, so the pool marks a sandbox made with
  `--no-env` for deletion when its lease ends, and the next `--no-env` acquire
  gets a new one. One an earlier drawbar left free is marked too.
- **Names follow the caller too.** `boat new --name X` records `X` on the lease,
  and the shim resolves `X` to that sandbox only for the same owner, so two
  agents that pick the same name each reach their own sandbox.
- **Sandboxes the pool does not hold** are only stopped, so boat keeps their
  disk for its 14 days, and a protected name, such as a cargo-lane slot or run
  or a golden snapshot sandbox, is refused with exit 77.
- **The owner guards against mistakes.** Every agent runs as the same user and
  can set any variable, so the owner keeps an agent from handing back another's
  sandbox by mistake, as a late `boat delete` would, and does not stop one that
  sets out to.
- **The pool's calls use the pool's credential.** Every boat call the pool
  makes runs with `XDG_CONFIG_HOME` set to `[pool] boat_config_home` and with
  `BOAT_NO_UPDATE=1`. The shim runs every other command in the caller's
  environment, so the boat config agents see can hold a key that cannot start,
  stop or delete sandboxes, and only the pool's key can. drawbar does not make
  or scope either key. The directory must be owned by the user and writable by
  nobody else, or every pool call exits 75 and `drawbar doctor` fails. Unset,
  the pool uses boat's default config, as the caller does.
- **cargo-lane keeps its own path for now.** A `boat` call from a script under a
  `cargo-lane/bin/` directory, directly or through `timeout`, `env`, `setsid`,
  `flock`, `nice` or `stdbuf`, reaches the real boat unchanged, with the pool's
  credential, because the lane manages its slots itself until it asks the pool
  for them. What a lane script runs, such as cargo or a test, is not the lane,
  so its own `boat` calls go through the pool.
- **Install places the shim and never fails over it.** `drawbar install` links
  `~/.local/bin/boat` and enables the pool's reaper timer when it finds the real
  boat CLI and `pool.enabled` is not false. When a `boat` drawbar did not make
  is there, install says so and leaves both off without `--force`, and with it
  keeps the old one in the displaced directory and names the other pool's reaper
  as a step to take. It leaves both off, even with `--force`, when the real boat
  it finds is at `~/.local/bin/boat` or runs through it, since the link would
  make the shim call itself. `pool.enabled = false` takes both off at the next
  install.
  `drawbar install --refresh-units`, and so `drawbar update`, adds neither, as
  ADR 0018 step 7 says.
- **Install records the real boat.** ADR 0041 has install take the real boat's
  path from the config or from `PATH`. The reaper's service, cargo-lane's
  services and some agents run with a `PATH` that lacks it or finds another
  `boat` first, so install keeps what it found as the link
  `~/.local/opt/drawbar/real-boat`. With no `[pool] boat`, the pool uses that
  one ahead of `PATH`, so the shim and the reaper act through one CLI. A fixed
  `PATH` in each unit would have to be computed at install and lost at every
  refresh. `drawbar doctor` fails when the reaper's service would find no boat,
  or another one than the shim runs.
- **The old shim's config is not converted.** ADR 0041 converts only
  cargo-lane's config. Each key of the old `boat` shim's config has a `[pool]`
  key, and its credential is a directory the machine's owner names in
  `boat_config_home`, so install converts nothing and reads nothing of the old
  shim.

### Consequences

- Good: a late `boat delete` never takes a sandbox another agent is using.
- Good: an agent that runs `boat new`, `boat exec` and `boat delete` gets a
  pooled sandbox with no change to how it calls boat.
- Bad: an agent that loses its session variable, or runs `boat delete` from
  another directory when it has none, cannot hand its sandbox back, which then
  stays leased until its lease ends or goes idle.
- Bad: the owner of a lease is the agent session, so two subagents in one
  session share their leases and names.
- Bad: a command left running in a sandbox, such as a forgotten `boat ssh`,
  keeps its lease until it exits.
- Bad: every `--no-env` sandbox spends a start, and so does a `boat run` that is
  killed.
- Bad: a machine moving from another `boat` shim sets `boat_config_home` by
  hand.

## Pros and cons of the other options

### Release by id

- Good: needs no record of the caller.
- Bad: a `boat delete` that comes after its lease ended, for example after a
  long build, hands back the sandbox another agent now holds, and the pool gives
  it to a third agent while the second still uses it.

### Release by token

- Good: the token already ends that lease and no later one (ADR 0043).
- Bad: agents run `boat delete <id>` with the id `boat new` printed. A token
  works only for callers that know about the pool, which is what the shim is for
  not needing.
