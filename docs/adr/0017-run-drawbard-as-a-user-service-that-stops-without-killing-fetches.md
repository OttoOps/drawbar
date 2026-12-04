---
status: accepted
date: 2026-12-03
---

# Run drawbard as a systemd user service that stops without killing its fetches

## Context and problem statement

ADR 0014 made `drawbar daemon` fail open: with no daemon, each fetch takes its
lease. Something still has to start the daemon, keep it running, replace it
after an upgrade, and take it away on uninstall, as `install --timers` does for
the maintenance units (ADR 0009). A daemon runs fetches for other processes,
so stopping it must not fail them. systemd's default `KillMode=control-group`
sends `SIGTERM` to every process in the unit, the git fetches included, and
each caller waiting on a fetch would then get a fetch killed by `SIGTERM`.

A daemon from an older release speaks an older protocol and refuses every
request, so after an upgrade every fetch silently takes the lease until
someone restarts it.

## Decision drivers

- No fetch fails because the daemon stopped, restarted or was uninstalled.
- Install and uninstall stay opt-in and reversible, as ADR 0008 and 0009 require.
- An upgrade does not leave an old daemon refusing every fetch.
- A user can see whether drawbard runs and speaks this drawbar's protocol.

## Considered options

1. A `Type=simple` user service with `KillMode=mixed`, written by
   `install --drawbard`.
2. Socket activation: a `drawbard.socket` unit that starts the daemon on the
   first connection.
3. The same service with systemd's default `KillMode=control-group`.

## Decision outcome

Chosen: option 1, because `KillMode=mixed` lets the daemon's own `SIGTERM`
handling finish every fetch, and the daemon already owns its socket, its
directory and its lock.

- `deploy/drawbard.service` starts with `# drawbar unit:` and is built into the
  binary. It runs `%h/.local/bin/drawbar daemon` with `XDG_RUNTIME_DIR=%t`,
  `PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin` and
  `LimitNOFILE=1048576`, under `KillMode=mixed`, `TimeoutStopSec=10min`,
  `Restart=on-failure` and `RestartSec=2s`, and is `WantedBy=default.target`.
- `drawbar install --drawbard` refuses, changing nothing, when a
  `drawbard.service` is not drawbar's, `systemctl --user show-environment`
  fails, or `systemctl --user show -p FragmentPath` names a file other than
  drawbar's, such as one in a `user.control` directory that systemd searches
  first. `--timers` makes the same check for its units. It writes the unit, runs `daemon-reload`, `enable drawbard.service`
  and `restart drawbard.service`, so the daemon runs the copy just installed.
- `drawbar install` without the flag runs `systemctl --user try-restart
  drawbard.service` when drawbar wrote that unit. A failure there is reported
  and does not fail the install, since every fetch still works through the
  lease.
- `drawbar uninstall` runs `disable --now` on drawbard's unit with the timers,
  before it removes any unit file, and keeps the files, the links and the
  binary when that fails, as ADR 0009 does for the timers. It leaves running a
  unit that systemd loads from another file. It then removes
  `$XDG_RUNTIME_DIR/drawbar`, its socket and its lock file only when the
  directory passes the shim's trust checks and uninstall can take the lock
  without waiting, creating the lock file when it is missing. A daemon takes
  that lock before it binds its socket, so uninstall never removes a running
  daemon's socket.
- `drawbar status` and `drawbar doctor` probe the socket with a request every
  daemon refuses before it runs anything, and read the daemon's protocol from
  the first byte of the answer, which a daemon of any version writes even when
  it cannot read the request. Doctor's `drawbard.daemon` check warns when the
  unit is installed but nothing listens, nothing answers on the socket, the
  socket fails the shim's trust checks, or the daemon speaks another protocol.
- `deploy/install.sh` passes `--drawbard` on and refuses it on macOS, as it
  does `--timers`.

### Consequences

- `systemctl --user stop drawbard.service` waits for the fetches the daemon is
  running, up to 10 minutes, and new fetches take the lease meanwhile. After
  10 minutes systemd kills the daemon and its fetches, and the callers run
  their own fetches under the lease.
- A process a fetch leaves behind in the unit's cgroup is killed when the
  daemon exits.
- The daemon is not started on macOS, or on Linux without a systemd user
  manager. It runs there only when the user starts it, as
  `docs/src/drawbard.md` describes.
- Edits to the installed unit file are lost on the next `install --drawbard`.
  Customize it with `systemctl --user edit` drop-ins.

## Pros and cons of the other options

### Socket activation

- Good, because no daemon runs until the first fetch.
- Bad, because systemd would own the socket and its directory, so the
  daemon's private-directory, instance-lock and stale-socket handling (ADR
  0014) would have to change, and the shim's trust checks would apply to a
  socket the daemon did not create.
- Bad, because systemd keeps the socket bound while the daemon stops, so a
  fetch that arrives then starts the daemon again and waits for it.

### The default `KillMode=control-group`

- Good, because nothing the daemon started outlives a stop.
- Bad, because every fetch in flight dies of `SIGTERM` on a stop, a restart or
  an uninstall, and every caller waiting on it fails.
