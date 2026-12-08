# Pruning worktrees

`drawbar worktree prune` removes the linked worktrees that
[`drawbar worktree audit`](worktree-audit.md) finds safe to remove. It reads
the same repositories: those in `worktree.roots`, the ones named on the
command line, or, with `worktree.roots` unset, the leased repositories with
linked worktrees that the audit discovers.

```console
$ drawbar worktree prune --merged
/home/acme/src/widgets (base origin/main)
  would remove /home/acme/wt/widgets-cache (feat/cache, merged, 1.2 GiB)
  would remove /home/acme/wt/widgets-docs (docs/install, patch-merged, 2.1 MiB)
  skipped /home/acme/wt/widgets-ui: dirty (2 changed, 1 untracked), not merged (unmerged 3)
  skipped /home/acme/wt/widgets-wip: unpushed 1, session (pid 4102), not merged (unmerged 1)
  would remove /home/acme/wt/widgets-old (fix/old, merged, missing)

dry run: would remove 3 of 5 worktrees; pass --apply to remove them
```

Prune is a dry run unless you pass `--apply`. A dry run prints the plan and
changes nothing. `--dry-run` (`-n`) asks for the dry run explicitly and cannot
be combined with `--apply`.

## What it removes

Prune removes a linked worktree only when the audit gives it no
[warning](worktree-audit.md#columns) other than `missing`. Each of these keeps
it in place:

| Skip | Why |
|---|---|
| `dirty` | It has uncommitted changes, or untracked files that are not ignored. |
| `unpushed N` | `N` of its commits are on no remote, as the audit counts them. |
| `locked` | It is locked with `git worktree lock`. |
| `session` | A process of yours is working inside it. |
| `unchecked` | A check could not run, or its path no longer holds it. |
| `not merged` | With `--merged`, its branch is not `merged` or `patch-merged`. |
| `another repository or filesystem is inside it` | A directory in it holds a `.git` of its own, such as another worktree or a clone in an ignored directory, or is a bare repository, with `HEAD`, `objects` and `refs` of its own, or is a mount point, including a bind mount from the same filesystem (read from `/proc/self/mountinfo`). Removing the worktree would delete it. This has no override. |

`--merged` limits prune to worktrees whose branch the default branch already
holds. Without it, prune also removes a clean worktree whose commits are all on
a remote but not merged; its branch stays, so nothing is lost.

A worktree whose directory is gone (`missing`) is removed from git's list like
any other, under the same rules: a missing worktree that is locked, or whose
commits are unpushed, stays.

Ignored files, such as `target/` and `node_modules/`, go with the worktree.
That is the point of pruning.

## Overrides

`--allow <skip>` removes worktrees that prune would skip for that one reason.
It takes `dirty`, `unpushed`, `locked` or `session`, and you repeat it for
more than one: `--allow dirty --allow locked`, or `--allow=dirty`. Each one
loses something:

- `--allow dirty` removes the uncommitted changes with the worktree, through
  `git worktree remove --force`.
- `--allow unpushed` keeps the branch and its commits, but a detached worktree's
  commits are left with no ref.
- `--allow locked` unlocks a locked worktree and removes it. If the removal
  fails, prune locks it again with its reason.
- `--allow session` removes the directory under the processes working in it.

`unchecked` has no override. When the audit cannot vouch for a worktree, prune
leaves it alone. On platforms without a process list, every worktree is
`unchecked`, so prune removes nothing there.

## How it removes a worktree

With `--apply`, prune works through each worktree it would remove:

1. It takes the repository's [lease](per-repo-lease.md), waiting as long as
   the shim would, and holds it until the worktree is removed. No
   shared-state command through the shim, such as a `git fetch --prune` that
   deletes the remote branch a commit lives on, runs in between. If the lease
   stays held, the worktree stays and prune reports a failure.
2. It lists the repository's worktrees again and checks that the worktree's
   record is unchanged: the same `HEAD`, branch and lock. Then it audits the
   worktree again, with a fresh process list and a fresh list of mount
   points, and skips it if anything now keeps it.
3. It stops every `fsmonitor` daemon that serves the worktree: one that
   watches the worktree's directory, matched by its device and inode as well
   as its path, and whose git directory is the worktree's own administrative
   directory in this repository. It stops it the way
   [`drawbar gc-daemons`](fsmonitor-daemons.md) stops one:
   `git fsmonitor--daemon stop` through the real git, then `SIGTERM` through a
   pidfd after the process is checked again. If a daemon cannot be stopped,
   the worktree stays and prune reports a failure.
4. It checks the path once more: the same directory, still holding the
   worktree, with no new mount point or process inside it.
5. It runs `git worktree remove` through the real git, from the main worktree.
   It passes `--force` only for a worktree the audit found dirty under
   `--allow dirty`, so git's own check still refuses one that turned dirty in
   the meantime. Prune never deletes a directory itself, and it never deletes
   a branch.
6. It stops any `fsmonitor` daemon that started in the worktree while it was
   being removed, now that its working tree or git directory is gone. If one
   cannot be stopped, the line says `removed ..., but` and why, the worktree
   counts as removed and as failed, and prune exits `1`.

The last check and `git worktree remove` are separate steps, because git has
no way to remove a worktree only if nothing changed. A mount, a nested
repository or a process that appears inside the worktree in the moment
between them is not seen.

After the removals in a repository, prune runs `git worktree prune` under the
lease to clear stale administrative files. It skips that step, and says so,
when `git worktree prune` would also drop a worktree that prune kept.

A `SIGTERM`, `SIGINT`, `SIGHUP` or `SIGQUIT` sent to prune while it removes
goes on to the git it is running, and prune keeps the lease until that git
exits. It then stops without touching the next worktree and dies of the same
signal. A signal that arrives before `git worktree remove` starts keeps the
worktree in place, locked again if prune unlocked it.

Each line says what happened: `would remove`, `removed` (with any daemon it
stopped), `skipped` (with the reasons), or `failed` (with git's error). The
last line counts the removals.

## Exit status

Prune exits `0` when every repository was read and every removal it tried
worked, `1` when a repository could not be read, a daemon could not be
stopped, the lease stayed held, a removal failed, no real git resolves, or the config file was
ignored, and `2` for a bad argument. When a signal stops it, prune dies of that signal. A skipped worktree is not a failure. When
the config file is ignored, prune removes nothing, even with `--apply`.
