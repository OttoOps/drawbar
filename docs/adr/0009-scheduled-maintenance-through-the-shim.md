# 0009: Scheduled maintenance runs each repository through the shim

- Status: Accepted
- Date: 2026-12-02

## Context

Agents run with `-c gc.auto=0`, so no repository gets housekeeping unless
something schedules it. `git maintenance start` would install git's own
timers, but each of those runs `git for-each-repo --config=maintenance.repo
maintenance run`. `for-each-repo` starts each child git from git's exec path.
It never goes through `~/.local/bin/git`, so a scheduled repack would run
without the per-repo lease and collide with agents fetching in the same clone,
which is the race the lease exists to stop.

A systemd unit that names one repository per `ExecStart` would go through the
shim, but every user would have to edit the unit for each clone they add, and
the list would drift from git's own `maintenance.repo` registry.

## Decision

1. **A drawbar subcommand walks the registry.** `drawbar maintenance` reads
   `maintenance.repo` with `git config --get-all --type=path`, run by the
   resolved real git from `/`, so it sees the global and system values that
   `git maintenance register` writes, with `~` expanded, and never a
   repository's local config. Paths given on the command line replace the
   registry.
2. **Each run goes through the shim.** For each repository, drawbar starts its
   own executable with argv[0] `git` and the arguments
   `-C <repo> maintenance run --auto`. That is shim mode, so the run takes the
   repository's lease exactly as an agent's `git maintenance` call does, waits
   on the same timeout, and exits `75` when it cannot get the lease. Starting
   the running executable keeps that route working whatever `PATH` holds, and
   after `~/.local/bin/git` has been removed.
3. **One repository's failure does not stop the rest.** A missing directory is
   skipped with a line on stdout. A failed run is reported, the next
   repository still runs, and the command exits `1` at the end.
4. **Units ship in the binary.** The four unit files live in `deploy/`, and
   `include_str!` builds them into drawbar, so `install --timers` writes the
   units that match the binary it installs. Each file starts with the line
   `# drawbar unit:`, which marks it as drawbar's.
5. **Every service runs the shim's environment.** Both services set
   `LimitNOFILE=1048576` and
   `Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin`, and run
   `%h/.local/bin/drawbar`. Timers have no exec environment, so the rule
   applies to the services.
6. **Schedules.** Maintenance runs hourly with up to 10 minutes of random
   delay. `gc-daemons` runs daily with up to 30 minutes. Both timers are
   `Persistent=true`, so a run missed while the machine was off happens at
   the next boot.
7. **Install checks the user manager first.** `install --timers` refuses,
   before it changes anything, when a unit file at one of drawbar's names is
   not drawbar's or `systemctl --user show-environment` fails. It then writes
   the units, runs `daemon-reload`, and runs `enable --now` on both timers.
8. **Uninstall keeps the units until systemd lets go of them.** Uninstall runs
   `systemctl --user disable --now` on drawbar's timers before it removes any
   unit file. When that fails, it keeps the files and reports the error, so a
   later uninstall can disable them. Removing them first would leave enabled
   timers with dangling `timers.target.wants` links. While a timer file stays,
   uninstall also keeps the `~/.local/bin` links and the binary copy that its
   service runs, and still removes the config block. A unit file without
   drawbar's first line is left alone.
9. **Tests replace `systemctl`.** `DRAWBAR_SYSTEMCTL` names the program, as
   `DRAWBAR_MAKE` does for `build-git`, so no test reaches the real user
   manager.

## Consequences

- A repository gets scheduled maintenance only after
  `git maintenance register` adds it to the registry, or after a drop-in
  passes its path to `drawbar maintenance`.
- Maintenance in a busy clone waits for the lease, up to the configured
  timeout, then fails that run with `75` until the next hour.
- `install --timers` refuses on a machine without a running systemd user
  manager, as in WSL without systemd.
- Edits to the installed unit files are lost on the next `install --timers`.
  Customize them with `systemctl --user edit` drop-ins, which drawbar does
  not touch.
- Uninstall can leave the unit files, the links and the binary in place when
  `systemctl` fails, and reports that it did.
