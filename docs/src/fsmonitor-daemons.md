# Stopping `fsmonitor` daemons

`drawbar gc-daemons` lists your running `git fsmonitor--daemon` processes, one
line each, and stops the ones `drawbar` no longer wants running or that have
sat idle:

```console
$ drawbar gc-daemons
4102 kept /home/acme/src/monorepo: left running
4177 below-threshold /home/acme/src/widgets (212 tracked files, under 3000): stopped
4230 excluded /home/acme/src/vendored (fsmonitor.exclude): stopped
4288 idle /home/acme/wt/llm-eval (no git activity for 19h, idle_hours is 12): stopped
4391 orphaned /home/acme/wt/old-branch (working tree is gone): stopped with SIGTERM
```

Each line gives the PID, the verdict, the working tree, and what happened.

| Verdict | Meaning | Stopped |
|---|---|---|
| `orphaned` | Its git dir or working tree is gone, or the working tree path now holds another directory, as after a move. | Yes |
| `excluded` | An `exclude` entry covers the repository, or `mode` is `"never"`. | Yes |
| `below-threshold` | `mode` is `"auto"`, no `include` entry covers the repository, and its index holds fewer than `min_tracked_files` entries. | Yes |
| `idle` | The repository still qualifies, or its index cannot be read, but it has had no git activity for `idle_hours`. See [Idle daemons](#idle-daemons). | Yes |
| `kept` | The rules in [Which repositories get `fsmonitor`](fsmonitor-scoping.md) still qualify the repository, or its index cannot be read, and it had git activity within `idle_hours`, `idle_hours` is `0`, or its git dir cannot be read. | No |
| `unknown` | `drawbar` cannot tell which repository the daemon serves, as when a daemon in a deeply nested repository has lost its working tree. | No |

The verdicts come from the rules the shim uses, so the two never disagree
about a repository. `drawbar` stops a daemon whose repository still exists
with `git fsmonitor--daemon stop`, run by the resolved real git. It sends an
orphaned daemon, or one still running five seconds after that, `SIGTERM` by
its exact PID, through a pidfd, only after it checks that the PID still has
the same owner, command line, and start time. It never
matches processes by name with `pkill -f`, and it only looks at your own
processes.

- `--dry-run`, or `-n`, lists the daemons and stops nothing.
- Paths after the options limit the run to daemons whose repository lies at or
  below one of them, as in `drawbar gc-daemons ~/src/acme`.

It exits `0` when nothing failed, `1` when a daemon could not be stopped,
`/proc` could not be read, or the config file was ignored, and `2` for a bad
argument. While the config file is ignored it stops nothing, so a typo cannot
stop the daemons your `include` list keeps. It reads Linux `/proc` and needs
Linux 5.3 or newer; on other platforms it prints that it is not supported.

## Idle daemons

Each daemon holds an inotify watch for every directory in its working tree,
thousands in a large repository, and every program you run draws from the
same per-user limit, `fs.inotify.max_user_watches`. A daemon for a worktree
nobody has touched in hours holds those watches for nothing, so `gc-daemons`
stops it once the repository has had no git activity for
[`fsmonitor.idle_hours`](configuration.md), 12 by default. The next git
command there that gets `fsmonitor` starts a new daemon, so the only cost is
that command's first full scan. Set `idle_hours = 0` to keep qualifying
daemons running however long they sit idle.

Git activity is the newest modification time of the daemon's own git dir
(`.git`, or `.git/worktrees/<name>` for a linked worktree), its `index`, its
`HEAD`, and its `fsmonitor--daemon/cookies` directory. Every query a daemon
answers creates and removes a cookie file in that cookie directory, including
the read-only `git --no-optional-locks status` that editors and shell prompts
run, and every command that writes the index or moves `HEAD` renames a lock
file into the git dir, so `git status`, `git add`, `git commit` and
`git checkout` all count. Reading the four times costs four `stat` calls per
daemon. A
command that never asks the daemon or writes there, such as `git log` or
`git rev-parse`, does not count. A linked worktree has its own git dir, so
activity in one worktree keeps only that worktree's daemon. The main
worktree's git dir is also the common git dir, so a command in a linked
worktree that writes a file there, such as `packed-refs`, counts as activity in
the main worktree too.

`drawbar install --timers` runs `gc-daemons` every hour, so an idle daemon
stops within about an hour of crossing `idle_hours`.

## Repositories that turn on `fsmonitor` themselves

A repository that turns `core.fsmonitor` on in its own git config gets its
daemon back the next time git runs there, so list it in `include` if you want
it kept. `include` keeps it from the tracked-file threshold, not from the idle
check; only `idle_hours = 0` keeps an idle daemon running. [ADR 0006](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0006-find-fsmonitor-daemons-through-proc.md) says
how `drawbar` finds each daemon's repository.
