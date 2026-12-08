# Auditing worktrees

`drawbar worktree audit` lists the linked worktrees of each repository in
`worktree.roots`, with what you need to know before you remove one:

```console
$ drawbar worktree audit
/home/acme/src/widgets (base origin/main)
  WORKTREE                     BRANCH        MERGE         SIZE       WARNINGS                        ARTIFACTS
  /home/acme/wt/widgets-cache  feat/cache    merged        1.2 GiB    -                               target 1.1 GiB
  /home/acme/wt/widgets-docs   docs/install  patch-merged  2.1 MiB    -                               -
  /home/acme/wt/widgets-ui     feat/ui       unmerged 3    412.7 MiB  dirty (2 changed, 1 untracked)  web/node_modules 398.0 MiB
  /home/acme/wt/widgets-wip    feat/wip      unmerged 1    38.4 MiB   unpushed 1, session (pid 4102)  target 31.2 MiB
  /home/acme/wt/widgets-old    fix/old       merged        -          missing                         -
```

With no config file, the audit covers the repositories that the drawbar shim
has taken a lease in and that have linked worktrees. Before a leased command
such as `git fetch`, `git pull` or `git gc` waits for the lease, the shim
records its repository's common directory as a symlink in
`$XDG_STATE_HOME/drawbar/repositories`, or
`~/.local/state/drawbar/repositories` when `XDG_STATE_HOME` is unset or not an
absolute path. Unleased commands record nothing, and a recording that fails
never stops git
([ADR 0024](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0024-record-leased-repositories-as-symlinks-for-worktree-discovery.md)).
The registry is used only when it is a directory that only you can open, under
directories no other user can change, including every directory and link its
path resolves through. Each entry records the repository's
directory identity (device, inode and birth time) as well as its path, and a
recorded repository is audited only while its path still has that identity and
it has a linked worktree. A repository whose common directory is its main worktree's `.git` is audited from that worktree, as a configured root would be. The audit checks the identity again after reading the
repository, and `drawbar worktree prune` checks it once more under the
repository's lease before it removes anything. One that was removed is skipped, and so is a new
repository made or moved later to the same path, until drawbar takes a lease in
it. A repository on a file system that keeps no birth time, such as some network
file systems, is not recorded; name it in `worktree.roots`.
`drawbar status` lists the roots in force and whether they were discovered.

To choose the repositories yourself, set them in the
[config file](configuration.md), which turns discovery off:

```toml
[worktree]
roots = ["~/src/widgets", "/srv/acme/gadgets"]
```

Each root is a repository: its main worktree, any of its linked worktrees, or
a bare repository. A repository reached from two roots is listed once.
Repositories named on the command line, as in
`drawbar worktree audit ~/src/widgets`, replace the configured roots for that
run. The main worktree is never listed, since it is not a cleanup candidate.
To remove the worktrees the audit finds clean, see
[Pruning worktrees](worktree-prune.md).

## Columns

| Column | Meaning |
|---|---|
| `WORKTREE` | The linked worktree's path. |
| `BRANCH` | Its branch, or `(detached <commit>)`. |
| `MERGE` | Its branch against the repository's default branch (below). |
| `SIZE` | Its size on disk. A trailing `+` means some of it could not be read, so the size is a lower bound and the worktree is `unchecked`. |
| `WARNINGS` | Why to look before removing it (below), or `-`. |
| `ARTIFACTS` | Its three largest untracked `target/`, `node_modules/` and `.venv/` directories. |

The default branch is the one `refs/remotes/origin/HEAD` points to, else the
first of `origin/main`, `origin/master`, `main` and `master` that exists. The
header line names it.

| Merge state | Meaning |
|---|---|
| `merged` | Its `HEAD` is reachable from the default branch. |
| `patch-merged` | Each of its commits has a patch-identical commit on the default branch, as after a rebase merge. |
| `unmerged N` | `N` of its commits have no counterpart on the default branch. A merge commit the default branch lacks always counts, since a merge can carry changes of its own. |
| `no-base` | The repository has none of the default-branch refs. |
| `unknown` | It has no commit, or git failed (the error is printed under the table). |

| Warning | Meaning |
|---|---|
| `missing` | Its directory is gone; `git worktree prune` would drop it. |
| `locked` | It is locked with `git worktree lock`; the reason follows when it has one. |
| `dirty` | It has uncommitted changes: tracked paths changed, and untracked paths that are not ignored. |
| `unpushed N` | `N` commits that its upstream lacks, or, when it has no upstream or the upstream is gone, that no remote-tracking branch holds. When the default branch is a remote-tracking branch, a commit whose change it already holds does not count, so a branch that was rebase-merged and then deleted on the remote has nothing unpushed. |
| `session` | Processes of yours have their working directory inside it. |
| `unchecked` | A check could not run, so the audit cannot vouch for it: its path holds something else or cannot be read, part of it could not be read for its size, git failed, or processes cannot be listed on this platform. The reasons are printed under the table. |

Before it reads inside a worktree, audit checks that its path still holds
it: a directory, not a symbolic link, whose `.git` file names this
repository's administrative directory for the worktree, that directory names
the path back, and its `HEAD` and branch are the ones `git worktree list` gave.
A path that now holds another repository, another
worktree or a link is reported as replaced, and one that cannot be read as
unreadable, including a `.git` or `gitdir` file it cannot read. Either way
audit reads nothing inside it, attributes no session to it, and marks it
`unchecked`, so a stale entry never borrows another directory's status or
size. Audit checks again after it has read the worktree, and a path whose
directory changed in between, as when another process moves or replaces the
worktree during the audit, is reported as replaced and its readings dropped. Only a path where nothing exists is `missing`.

The size counts allocated blocks, as `du` does, stays on the worktree's
filesystem, never follows a symbolic link, and counts a file with several hard
links once. An artifact directory is measured whole: a `node_modules` inside a
`node_modules` is part of its parent. An artifact directory that holds a
tracked file is left out.

## JSON

`--json` prints one object: `roots`, the paths scanned, and `repositories`,
one entry per repository with its `root`, `path` (the main worktree), `bare`,
`base` (the default branch's full ref name, or `null`), `error` (why the root
could not be read, or `null`) and `worktrees`. Each worktree has:

- `path`, `head`, `branch` (a full ref name or `null`), `detached`, `exists`
  (whether anything is at the path);
- `presence`: `present`, `missing`, `replaced` or `unreadable`, as above;
- `locked` (`null`, or `{"reason": ...}`) and `prunable` (git's reason, or `null`);
- `merge`: `state` as in the table and `commits`, the unmerged count;
- `changes` (`tracked` and `untracked` counts) and `dirty`;
- `upstream` (`ref` and `gone`, or `null`) and `unpushed`;
- `sessions`: each process's `pid` and `command`, or `null` where processes
  cannot be listed or the path no longer holds the worktree;
- `size_bytes`, `size_complete`, and `artifacts`, each with its `path`
  relative to the worktree and its `bytes`, largest first;
- `warnings`, the names from the table above, and `errors`, the checks that
  failed.

A value that could not be read, such as `changes` for a missing worktree, is
`null`.

## What it runs

Audit only reads. It runs the resolved real git, not the shim, with
`--no-optional-locks`, `-c core.fsmonitor=false` and `GIT_NO_LAZY_FETCH=1`,
without inherited `GIT_DIR`-style or pathspec variables, so it neither
rewrites an index nor starts an `fsmonitor` daemon, and it never fetches, not
even the missing objects of a partial clone: merge and push states are as of
your last fetch. It takes the real git from a fresh resolve cache, as
`drawbar status` does, and otherwise resolves it without writing the cache. A worktree's upstream is read in the worktree, so
per-worktree config applies. Changes inside a submodule count as changes even
when `diff.ignoreSubmodules` or a submodule's `ignore` setting hides them from
`git status`. Session markers come from `/proc/<pid>/cwd`,
which shows only your own processes; on other platforms there is no process
list, so every worktree is `unchecked`. The table escapes control characters
in paths and reasons.

It exits `0` when every repository was read, `1` when a root could not be
read, the list of leased repositories or one in it could not be read, no real git resolves,
or the config file was ignored, and `2` for a bad argument. With no
repositories to audit, it says why and exits `0`.
