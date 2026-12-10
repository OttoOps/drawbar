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
changes nothing. [`drawbar status`](status-and-doctor.md#the-reclaimable-count)
shows the totals of the `--merged --branches` plan without the list. `--dry-run` (`-n`) asks for the dry run explicitly and cannot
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

## Repositories other users can write

Prune reads the facts it acts on from the repository's common git directory:
its refs, each worktree's index and `locked` file, and its config. Another user
who can write there could make a worktree of yours look clean, merged and
pushed. So before any git runs in a repository, prune checks the path to it,
the way git finds the repository from there, and the repository's contents. It
skips a repository that fails, with the first path that failed and why:

```console
$ drawbar worktree prune --merged
/srv/shared/gadgets: skipped, untrusted: other users can write to /srv/shared/gadgets/.git
```

Prune starts at the repository's path, as configured, named or leased, and
follows what git would: the first `.git` at or above it, the `gitdir:` line
when `.git` is a file, and the `commondir` file of a linked worktree's
administrative directory. The check passes when:

- every directory and symlink from `/` down to the repository's path as it
  is configured, named or leased, and down to each directory those files lead
  to, belongs to root or you, and any of them
  another user can write to has the sticky bit, as `/tmp` does,
- the `.git`, `gitdir` and `commondir` entries belong to root or you, and no
  other user can write to them, and
- everything inside the git directory and the common directory belongs to root
  or you, and no other user can write to it. Prune follows a symlink in it,
  which must lead to something that exists, through directories that pass the
  first point.

Group write access passes when the group is your private group, your primary
group with no other user in it, read from `/etc/passwd` and `/etc/group`, and
the entry has no POSIX ACL. Those files must list every user and group:
`/etc/nsswitch.conf` may name only `files` and `compat` for `passwd`,
`group` and `initgroups`, `systemd` while every service in `/run/systemd/userdb` is one of
systemd's own or GDM's, whose greeter users get the `gdm`, `gdm-greeter` or
`gnome-initial-setup` group, never a private one, and `sss` while sssd is not running, with no socket at
`/var/lib/sss/pipes/nss`. With LDAP, winbind, NIS, a running sssd or another
userdb service, such as Samba's, another user could share your group without
the files showing it, so no group is private. Nor is it while a process of
another user still holds it, as one started before that user left the group
does, or while `/proc` cannot show every process with your ids: under a
`hidepid` option, from inside a container's PID or user namespace, or on a
Linux kernel older than 5.8. On a system that gives each user their own group
and a `002` umask, your repositories are group-writable and still pruned. A
repository shared through a group with other members, such as one set up with
`core.sharedRepository = group`, is skipped, and so is a group-writable one on a
system with one of those name services, or one that grants write access through an
ACL. Prune names no worktree and deletes no branch in a skipped repository.

The check leaves each linked worktree's own directory alone, since another user
who can write into it can already delete its files.

A skipped repository is not a failure. `drawbar status` leaves it out of the
[reclaimable count](status-and-doctor.md#the-reclaimable-count), and stops the
check at the count's deadline like the rest of the count.
`drawbar worktree audit` does not run the check, since it only reports.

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
   a branch; only `--branches` does, below.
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

## Deleting branches whose upstream is gone

`--branches` adds a pass over each repository's local branches, after its
worktrees. It looks at every branch whose upstream is a remote-tracking branch
that is gone, as after the remote branch was deleted when its pull request
merged and a `git fetch --prune` removed it. Branches with no upstream, with a
live upstream, or with a local branch as upstream are left alone and not
listed. Prune reads upstreams from the repository's shared config, so a branch
whose upstream is set only in one worktree's own config
(`extensions.worktreeConfig`) is left alone too, and so is a symbolic branch
that points at another one.

```console
$ drawbar worktree prune --merged --branches
/home/acme/src/widgets (base origin/main)
  would remove /home/acme/wt/widgets-cache (feat/cache, merged, 1.2 GiB)
  skipped /home/acme/wt/widgets-ui: dirty (2 changed, 1 untracked)
  would delete branch feat/cache (merged, upstream origin/feat/cache gone)
  would delete branch fix/typo (patch-merged, upstream origin/fix/typo gone)
  skipped branch feat/ui: checked out in /home/acme/wt/widgets-ui
  skipped branch spike/idea: unpushed 2, not merged (unmerged 2)

dry run: would remove 1 of 2 worktrees and delete 2 of 4 branches; pass --apply to do it
```

A branch is deleted only when all of these hold. No `--allow` lifts any of
them:

| Skip | Why |
|---|---|
| `checked out in <path>` | A worktree, the main one included, has it checked out. In a bare repository, `HEAD` names it. |
| `being rebased in a worktree` | A worktree is in the middle of rebasing it, or of a `rebase --update-refs` that moves it when it finishes. |
| `being bisected in a worktree` | A worktree started a bisect from it. |
| `unpushed N` | `N` of its commits are on no remote, counted as the audit counts them: with a remote default branch, a commit whose change that branch already holds is not counted. |
| `not merged` | Its tip is not `merged` or `patch-merged` into the default branch. For a branch, `patch-merged` is stricter than in the audit: `git cherry` ignores whitespace when it matches a commit with its copy, so prune also compares each patch byte for byte, less its `index` lines and hunk line numbers. A commit whose copy differs only in whitespace counts as unmerged and unpushed. |
| `it is the default branch` | It is the default branch, or the local branch of the remote default branch. |
| `unchecked` | Git failed while checking it. |

A branch checked out in a worktree that this run removes is no longer checked
out once the worktree is gone, so with `--apply` prune deletes it in the same
run. A dry run counts it the same way.

With `--apply`, the pass takes the repository's lease and holds it until the
last branch is checked and deleted. It lists the worktrees and branches again
under the lease, then deletes each branch with
`git update-ref --no-deref -d refs/heads/<branch> <tip>`, so git refuses a branch that
moved after prune checked it. A `checkout`, `switch` or `worktree add` takes no
lease, so prune reads every worktree's `HEAD` again after the deletion. If a
worktree took the branch up meanwhile, prune creates the branch again at the
same tip and reports it as skipped, though the branch's reflog does not come
back. A checkout that reads the branch before the deletion and writes its
`HEAD` after prune's second read is not seen, as with `git branch -D`.

Prune leaves each deleted branch's `branch.<name>` config section, such as its
upstream, in place. Another process could create a branch of the same name and
write that section between the deletion and a removal, and prune would delete
the new branch's settings.

To find the worktrees that hold a branch, prune reads the main worktree's
`HEAD`, `git worktree list`, and the `HEAD`, `rebase-merge/head-name`,
`rebase-merge/update-refs`, `rebase-apply/head-name` and `BISECT_START` files
in each administrative directory. A reftable repository keeps a worktree's branch in its reftable and
writes `refs/heads/.invalid` in the `HEAD` file, so prune asks git which branch
that `HEAD` names. When one of these names a symbolic branch, the branch it
points at is held too, even if the symbolic branch now dangles. If any of these
cannot be read, no branch in that repository is deleted.

If the lease stays held, a worktree list or branch list fails, or a deletion
fails, the line says `branches not checked` or `failed branch` and why, and
prune exits `1`. A signal stops the pass before the next deletion.

## On a timer

`drawbar install --prune-worktrees` writes two systemd user units and enables
the timer, on Linux:

| Service | Runs | Timer | Schedule |
|---|---|---|---|
| `drawbar-worktree-prune.service` | `drawbar worktree prune --merged --branches --apply` | `drawbar-worktree-prune.timer` | Daily, up to an hour late |

The service names no repository, so it covers `worktree.roots`, or the leased
repositories the audit discovers when `worktree.roots` is unset, as a plain
`drawbar worktree prune` does. It passes no `--allow`, so every skip above
holds: a dirty, unpushed, locked or in-session worktree stays, and so does a
branch that is checked out, being rebased or bisected, unpushed or not merged.
It runs the [untrusted check](#repositories-other-users-can-write) as a hand
run does.
The `session` skip reads every process of yours from `/proc`, not only the
timer's own, so an agent or shell working inside a worktree keeps it. The timer is persistent, so a run
missed while the machine was off happens at the next boot. The service runs at
`Nice=10` with idle I/O scheduling, with the same `PATH` and `LimitNOFILE` as
the [maintenance timers](scheduled-maintenance.md). Each run's lines go to the
journal: `journalctl --user -u drawbar-worktree-prune.service`.

`--timers` does not install this timer. The maintenance timers only tidy
repositories, while this one deletes worktrees, their ignored files and
branches, so it runs only where you ask for it with its own flag
([ADR 0030](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0030-prune-worktrees-on-a-timer-only-on-request.md)).
`drawbar update` rewrites the units when they are installed and never adds
them. `drawbar uninstall` disables the timer, stops a run in progress, which
then ends as after a `SIGTERM` above, and removes both units, and
install refuses and uninstall leaves alone a file at one of those names that
drawbar did not write, as for the maintenance timers. To stop the runs and
keep drawbar installed, run
`systemctl --user disable --now drawbar-worktree-prune.timer`, then
`systemctl --user stop drawbar-worktree-prune.service` to end a run in
progress.

## Exit status

Prune exits `0` when every repository was read and every removal it tried
worked, `1` when a repository could not be read, a daemon could not be
stopped, the lease stayed held, a removal or branch deletion failed, no real
git resolves, or the config file was ignored, and `2` for a bad argument. When
a signal stops it, prune dies of that signal. A skipped worktree, branch or
untrusted repository is not a failure. When the config file is ignored, prune removes and deletes
nothing, even with `--apply`.
