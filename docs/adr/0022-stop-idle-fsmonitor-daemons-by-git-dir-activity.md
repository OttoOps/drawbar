---
status: accepted
date: 2026-12-08
---

# Stop idle fsmonitor daemons, judged by their git dir's modification time

## Context and problem statement

Each `git fsmonitor--daemon` holds an inotify watch for every directory in its
working tree, about 4,400 in a large repository, and every program the user
runs draws from the same per-user `fs.inotify.max_user_watches`. On one
machine, 15 daemons in agent worktrees held 65.5k of 131,072 watches. ADR 0006
lets `drawbar gc-daemons` stop only daemons that are orphaned, excluded or
below the tracked-file threshold, and its timer ran daily, so a daemon in a
worktree nobody touches keeps its watches until the worktree is removed.
Issue #102 asks for an `idle` verdict.

How does `gc-daemons` tell, cheaply and without asking the daemon, that a
qualifying daemon's worktree has had no git activity for some hours?

## Decision drivers

- Cheap: a few `stat` calls per daemon, no git process, no IPC to the daemon.
- Per worktree: activity in one linked worktree must not keep every other
  worktree's daemon alive.
- Counts the commands a daemon serves, `git status` above all, even when they
  write nothing.
- Keeps a daemon whenever its activity cannot be read.

## Considered options

1. The newest modification time of the daemon's own git dir, its `index`, its
   `HEAD`, and its `fsmonitor--daemon/cookies` directory.
2. The modification times of `index`, `HEAD` and `logs/HEAD` only.
3. Ask the daemon for its last request time.
4. The access time of the working tree or the git dir.

## Decision outcome

Chosen: option 1, because every query a daemon answers creates and removes a
cookie file in `<git dir>/fsmonitor--daemon/cookies`, which moves that
directory's modification time even for a read-only
`git --no-optional-locks status`, and every command that writes the index or
moves `HEAD` renames a `.lock` file into the git dir itself. Git 2.55 does this
for both a main worktree's `.git` and a linked worktree's
`.git/worktrees/<name>`.

- `fsmonitor.idle_hours` in the config file, default 12; `0` turns the
  verdict off.
- `gc_daemons::classify` returns `Verdict::Idle` for a daemon whose repository
  the shim's rules still qualify (or whose index cannot be read) and whose
  newest activity time is at least `idle_hours` old. An activity time it
  cannot read, or one in the future, keeps the daemon.
- `idle` stops the daemon the way the other stopping verdicts do. The next
  git command there that gets `fsmonitor` starts a new daemon.
- `drawbar-gc-daemons.timer` runs hourly, up to 5 minutes late.
- `drawbar doctor` counts idle daemons in `daemons.fsmonitor` but does not
  warn for them, since the timer stops them.

### Consequences

- A worktree left alone for `idle_hours` releases its watches within about an
  hour, with no change to git or to the shim's per-call path.
- The first fsmonitor command after a stop pays a full scan while the new
  daemon starts.
- Commands that neither ask the daemon nor write into the git dir, such as
  `git log`, do not count as activity.
- The main worktree's git dir is also the common git dir, so a command in a
  linked worktree that writes a file there, such as `packed-refs`, counts as
  activity in the main worktree. This keeps a daemon, never stops one.

## Pros and cons of the other options

### `index`, `HEAD` and `logs/HEAD` only

- Good, because those files change only on real writes.
- Bad, because `git status` with a warm daemon often writes nothing, so a
  worktree an editor polls all day would look idle.

### Ask the daemon

- Good, because the daemon knows its own last request.
- Bad, because git exposes no such query, and asking over the IPC socket is
  itself a request.

### Access times

- Good, because any read would count.
- Bad, because `relatime` and `noatime` mounts update them rarely or never,
  and the daemon's own scans would count as activity.
