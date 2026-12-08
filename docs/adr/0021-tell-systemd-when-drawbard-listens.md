---
status: accepted
date: 2026-12-08
---

# Tell systemd when drawbard listens, so its start returns only then

This supersedes the `Type=simple` in ADR 0017's chosen option. The rest of ADR
0017 stands.

## Context and problem statement

ADR 0017 runs drawbard as a `Type=simple` user service. systemd counts such a
service as started once it has forked the process, before `drawbar daemon` has
taken its lock and bound its socket. `drawbar install` and `drawbar update`
restart the service with `systemctl --user try-restart`, and update then runs
`drawbar doctor` at once. Doctor probes the socket in the gap before the new
daemon binds it, warns that nothing listens, and tells the user to restart a
daemon that is healthy a moment later, as issue #81 reports. Anything else that starts the
service and then expects the socket has the same race.

How does a start or restart of drawbard return only once its socket answers?

## Decision drivers

- `systemctl --user start`, `restart` and `try-restart` return once the socket
  answers, so `install` and `update`, and their doctor report, see the daemon
  listening.
- No new dependency, and no change for a daemon run by hand or under another
  service manager.
- A daemon that fails to start still fails the start, with its own message.

## Considered options

1. A `Type=notify` unit, with the daemon sending `READY=1` to `$NOTIFY_SOCKET`
   once its socket listens.
2. Keep `Type=simple` and add an `ExecStartPost=` that waits a bounded time for
   the socket to appear.
3. Keep the unit, and have `update` wait a bounded time for the socket after it
   restarts drawbard, before it runs doctor.

## Decision outcome

Chosen: option 1, because the daemon itself knows when it listens, and systemd
then holds every start of the unit, from any caller, until that moment.

- `deploy/drawbard.service` is `Type=notify`, with systemd's default
  `NotifyAccess=main`, so only the daemon's own process can say it is ready.
- `drawbar daemon` sends the datagram `READY=1` to `$NOTIFY_SOCKET` after it has
  bound its socket and set up its signal handling, and before it accepts the
  first connection. A name starting with `@` is a Linux abstract socket; any
  other name must be an absolute path. The message is written with the standard
  library's Unix datagram socket, with no new crate.
- With `NOTIFY_SOCKET` unset or empty, as when the daemon is run by hand, it
  sends nothing. When the send fails, the daemon logs it and keeps serving;
  systemd then fails the start after its start timeout.
- `install --drawbard`, `install` and `install --refresh-units`, and so
  `drawbar update`, keep their `restart` and `try-restart` calls, which now
  return once the new daemon listens.

### Consequences

- The doctor report that ends `drawbar update` sees the restarted daemon
  listening.
- A drawbar that sends no `READY=1`, 0.14.0 and older, never finishes starting
  under this unit. systemd fails the start after its start timeout, 90 seconds
  by default, and `Restart=on-failure` starts it again. `drawbar update
  --version` to an older release is not affected, because the older drawbar's
  own `install --refresh-units` rewrites the unit to its `Type=simple` copy.
  `deploy/install.sh --version` to an older release runs a plain `drawbar
  install`, which keeps the unit; running that drawbar's `drawbar install
  --refresh-units` afterwards puts its own unit back.
- A newer drawbar under an older `Type=simple` unit has no `NOTIFY_SOCKET` and
  behaves as before, until `install --refresh-units` or `drawbar update`
  rewrites the unit.

## Pros and cons of the other options

### An `ExecStartPost=` that waits for the socket

- Good, because it works with a drawbar of any version.
- Bad, because a socket file is not proof of a listener. A stale socket from a
  killed daemon is already there, so the wait would end before the new daemon
  binds.
- Bad, because the unit would carry a shell loop and a timeout of its own.

### A bounded wait in `drawbar update`

- Good, because the unit stays as it is.
- Bad, because only update would wait, and `install`, `install --drawbard` and a
  user's own `systemctl --user restart` would still return before the socket
  listens.
