# 0006: Find fsmonitor daemons and their repositories through /proc

- Status: Accepted
- Date: 2026-12-02

## Context

ADR 0004 scopes `fsmonitor` to large or opted-in repositories, but daemons
started before that, or in repositories that have since shrunk, been excluded,
moved, or deleted, keep running. `drawbar gc-daemons` has to find each
`git fsmonitor--daemon` process, tell which repository it serves, judge that
repository by the shim's rules, and stop it without touching any other process.

Neither a daemon's working directory nor its arguments name its repository.
The working directory is `$HOME`, and the arguments are only
`fsmonitor--daemon run --detach`. `pkill -f` and `pgrep -f` match any process
whose command line contains the pattern, including the caller's own shells,
and a PID read from `/proc` can be reused by an unrelated process before a
signal reaches it.

## Decision

1. **Find daemons by exact PID.** Read each `/proc/<pid>` whose real and
   effective uid are the user's, keep those whose `cmdline` is `git ...
   fsmonitor--daemon run`, and record each one's start time from `stat`.
2. **Name the git dir from the listening socket.** A daemon binds
   `<git dir>/fsmonitor--daemon.ipc`, and `/proc/<pid>/net/unix` keeps that
   path for the socket inode in `/proc/<pid>/fd`, even after the directory is
   moved or deleted. The working tree is the parent of a `.git` git dir, or
   the path a linked worktree's `gitdir` file names.
3. **Fall back to the environment for long paths.** When the path does not
   fit in a socket address, git binds the bare name from inside the git dir.
   Then an absolute `GIT_DIR` in `/proc/<pid>/environ` names the git dir, or
   the repository is discovered from `PWD` the way the shim discovers it.
   Either way the daemon needs a root watch to confirm the result.
4. **Confirm with the root watch.** A daemon adds its working tree root
   first, so the inotify watch with descriptor 1 in `/proc/<pid>/fdinfo` is
   that root; when it is gone, the daemon has no root watch. Its device and
   inode must match the working tree found above. On a btrfs subvolume `stat`
   reports a different device number than fdinfo does, so the same inode on
   another device still matches, except inode 256, which every subvolume root
   shares; that case is `unknown`. An absolute `GIT_WORK_TREE` in the
   environment that matches the root watch is the working tree. A repository
   found from the environment that does not match is `unknown` and left
   running. A working tree whose path holds a
   different directory than the one the daemon watches is `orphaned`.
5. **Judge with the shim's rules.** `fsmonitor::judge` decides for both the
   shim and `gc-daemons`, so the two never disagree on which repositories
   qualify.
6. **Stop gently, then by pidfd.** `gc-daemons` stops a daemon whose
   repository exists with `git fsmonitor--daemon stop` from the resolved real
   git. It sends an orphaned daemon, or one still running afterwards,
   `SIGTERM` through a pidfd opened before the PID's owner, command line and start time are
   checked again, so a PID that changes hands after the check is never
   signaled. `rustix` wraps both syscalls, so the crate still has no `unsafe`
   code.
7. **Stop nothing on a bad config file.** The shim fails open to the defaults;
   `gc-daemons` lists with the defaults but stops nothing and exits `1`, so a
   typo cannot stop daemons the user's `include` list keeps.

## Consequences

- `gc-daemons` spawns no process to find or judge a daemon, and matches none
  by name.
- The command is Linux-only and needs Linux 5.3 or newer for pidfds. Other
  platforms get a one-line "not supported" message.
- A daemon in a different network namespace, or one whose socket sits in a
  `fsmonitor.socketDir`, may not show its socket path. `gc-daemons` then finds
  it from its environment, or reports it as `unknown` and leaves it running.
- A daemon that bound the bare socket name has no path left once its working
  tree is moved or deleted, so `gc-daemons` reports it as `unknown`, leaves it
  running, and leaves it out of a run scoped to paths.
- Stopping a daemon loses no data: git starts a new one the next time a
  qualifying command runs in that repository.
