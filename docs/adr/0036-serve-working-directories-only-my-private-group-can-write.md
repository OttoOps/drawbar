---
status: accepted
date: 2026-12-09
---

# drawbard serves working directories only this user's private group can write

This supersedes ADR 0016's rule that drawbard refuses every working directory
with a group-writable directory on its path, and the line in ADR 0031 that
drawbard's use of `protocol::trusted_dir` does not change. It also adds the
`initgroups` database to the name-service sources ADR 0031 checks, and a check
of the live processes, to ADR 0031's private group, and has drawbard hold the
caller's working directory and the repository open while it serves a request.

## Context and problem statement

ADR 0016 has drawbard refuse a request whose working directory passes through
a directory another user owns or can write to without the sticky bit, through
`protocol::trusted_dir`. That test treats every group-writable directory as
writable by another user. Agent shells on a desktop with one group per user
run with a `002` umask, so the worktrees they create are mode `775`, and their
group is the user's own primary group with no other members. drawbard refuses
their fetches with `cwd-not-private`, and each such fetch takes the lease on
its own and never shares a fetch. In a day of event-log records, all 125
refusals were `cwd-not-private`, about 12% of the requests drawbard logged.

ADR 0031 already decides when a group-writable directory is no other user's to
change: its group is this user's private group and it has no POSIX access ACL.
`protocol::trusted_dir_with_group` applies that rule to a path.

## Decision drivers

- No other user can choose the repository a git started by drawbard reads,
  as in ADR 0016.
- A worktree made under a `002` umask with a private group gets its fetches
  shared.
- One rule, not two, decides which group-writable directories are this user's
  alone.
- A user removed from the group, whose processes live on, cannot choose the
  repository drawbard's git reads.
- The crate denies `unsafe_code`.

## Considered options

1. Check the working directory with `trusted_dir_with_group` and this user's
   private group, read as ADR 0031 reads it.
2. Keep ADR 0016's rule, and have agents create worktrees under a `022` umask.
3. Accept any group-writable directory whose group is this user's primary
   group, without checking for other members or an ACL.

## Decision outcome

Chosen: option 1, because a directory only a private group can write is no
other user's to rename or replace, and ADR 0031 already reads that group.

- drawbard's `only_mine` checks the request's working directory with
  `protocol::trusted_dir_with_group` and `worktree::trust::my_private_group`,
  in place of `protocol::trusted_dir`. A directory on the path passes when it
  belongs to root or this user and no other user can write to it: no
  other-write bit without the sticky bit, and a group-write bit only when its
  group is this user's private group and it has no POSIX access ACL.
- The private group is ADR 0031's: the user's primary group when
  `/etc/group` lists no other member, no other `/etc/passwd` user has it as
  primary group, and `/etc/nsswitch.conf` lets no other source add one. It is
  read for each request that needs it, so a member added to the group takes
  effect on the next fetch. drawbard first tries ADR 0016's rule, and reads the
  private group only when the path has a group-writable directory.
- A group stays private only while no thread of another user, root aside,
  holds it as its real, effective, saved, filesystem or supplementary group,
  read from `/proc/<pid>/task/<tid>/status`. A user removed from the group
  keeps it in every process started before, and such a process could swap a
  directory on the path. The scan is not a snapshot: a process that ends its
  own threads at the right moment, or wraps the PID space, can hide a holder
  from it, so it narrows when a group counts as private and the pinned
  directory below is what keeps a swap from reaching git. The scan fails
  closed: no group is private unless this process runs
  in the initial PID namespace and the initial user namespace
  (`/proc/self/ns/pid` and `/proc/self/ns/user` have Linux's fixed inodes
  `0xEFFFFFFC` and `0xEFFFFFFD`), `/proc/self` names this process, and the
  mount `/proc` resolves to, found by the mount id `statx` gives, is a `proc`
  mount with no `hidepid` option other than `0` or `off`. In another user
  namespace the ids `/proc` and the file system show are mapped, so they need
  not match `/etc/passwd` and `/etc/group`. A status file that cannot be read
  for a reason other than the thread having exited fails it too. This applies
  to prune too.
- The `initgroups` line of `/etc/nsswitch.conf`, which names where a user's
  supplementary groups come from, is held to the same sources as `passwd` and
  `group`. With `initgroups: files ldap`, an LDAP user could be given this
  user's group at login without `/etc/group` showing it, so no group is
  private. This applies to prune too.
- After the check, drawbard opens the working directory and refuses it as
  `cwd-replaced` unless its device and inode are the ones the caller sent.
  On Linux it then names the directory `/proc/self/fd/<n>`, so every git it
  starts begins in the directory it opened, as the caller's own git begins in
  the directory the caller has open. Before it opens the repository, after
  the lease, and right before the fetch, drawbard checks again that the path
  still names that directory, as under ADR 0016, so a
  directory put at the path, or the opened directory moved under other
  parents, is refused as `cwd-replaced`. A `-C` in the request resolves from
  the opened directory, as it would for the caller's own git. The repository's
  common directory, as git names it from there, is opened the same way, the
  lease lock is taken through it, and after the lease the repository counts
  as unchanged only when git names the same device and inode. A `-C` with an
  absolute path, the paths git itself follows inside the worktree, such as its
  `.git` file, and the parents git searches upward for a repository resolve
  as they would for the caller's own git. For a linked worktree git names the
  common directory by an absolute path into the main checkout, so the lease
  is taken there by that path.
- Only a request that sends its working directory's device and inode, as the
  shim does, is checked against the private group. Without them drawbard
  cannot tell the directory it opened is the caller's, so it applies ADR
  0016's rule.
- A directory another user owns, one another user can write to without the
  sticky bit, one a group with other members can write to, and a
  group-writable one with an access ACL are still refused as
  `cwd-not-private`. Every git the daemon starts for a request still comes
  after that check.
- `protocol::trusted_dir` is unchanged, and still guards the socket's
  directory and the event log's.

### Consequences

- A fetch from a mode-`775` worktree in this user's private group is served
  and shared like any other.
- On a system with LDAP, winbind, NIS, a running sssd or a userdb service ADR
  0031 does not list, no group is private, so drawbard refuses
  group-writable working directories as it did under ADR 0016.
- Where drawbar does not read ACLs, every group-writable directory is still
  refused.
- After a user leaves the group, their processes started before keep it, and
  group-writable working directories are refused until the last one exits.
  Under `hidepid`, or when drawbard runs in a container's PID or user
  namespace, they are always refused.
- On Linux, drawbard needs `/proc` to name a directory it holds open. Where
  `/proc/self/fd` does not resolve to it, every request is refused as
  `unresolvable-path`, and the caller fetches under its own lease. Elsewhere
  drawbard starts git by the path, relies on the check right before the
  fetch, and no group is private.
- The mount id needs `STATX_MNT_ID`, which Linux has had since 5.8. On an
  older kernel, such as RHEL 8's 4.18, no group is private, and drawbard
  refuses group-writable working directories as it did under ADR 0016.
- A request from a group-writable working directory reads
  `/etc/nsswitch.conf`, `/etc/passwd`, `/etc/group`, the userdb service
  directory and the status of every thread on the machine, about 40 ms for
  3,000 threads. A request from a directory ADR 0016's rule passes reads none
  of them.

## Pros and cons of the other options

### Keep ADR 0016's rule and change the umask

- Good, because drawbard's check stays the simplest one.
- Bad, because drawbar does not control the umask of the tools that make
  worktrees, so the fetches from the worktrees they make stay unshared.

### Trust the primary group without checking it

- Good, because it reads no files.
- Bad, because a primary group can have other members, or an ACL can let
  another user write through the group bits, and either could then replace the
  directory before git starts.
