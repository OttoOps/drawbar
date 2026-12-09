---
status: accepted
date: 2026-12-09
---

# Prune only repositories no other user can change

## Context and problem statement

`drawbar worktree prune` removes a linked worktree when what it reads from the
repository's common git directory says the worktree is clean, merged and
pushed: refs, the worktree's index, `worktrees/<name>/locked`, and the upstream
config. Another user who can write that directory could make a worktree look
that way, and prune would delete it. Since `drawbar install --prune-worktrees`
(ADR 0030), prune also runs once a day with nobody watching. Codex raised this
on #131, and issue #132 tracks it.

ADR 0016's `protocol::trusted_dir` already decides whether another user could
change a path, for drawbard's working directories. It rejects any directory
whose group can write to it. Under a `002` umask with one group per user, every
repository is group-writable, so that rule alone would skip almost every
repository on such a machine.

## Decision drivers

- Prune, by hand or on its timer, reads no refs or worktree state from a common
  directory another user can write.
- A repository under a `002` umask with a private group still prunes.
- drawbard's rule from ADR 0016 does not change.
- The crate denies `unsafe_code`, so group lookups through libc's `getgrgid`
  are out.

## Considered options

1. Before any git runs, follow the repository's path to its git directory and
   common directory, check every step and everything in both, and accept group
   write access when the group is the user's private group, read from
   `/etc/passwd` and `/etc/group`, and the entry has no ACL.
2. Use `trusted_dir` as it is, on the common directory alone.
3. Ask the name service through `getent` for the group's members.

## Decision outcome

Chosen: option 1, because it closes the hole for the files inside the
repository, the path to it and the `.git` indirections git follows, and keeps
the common `002` setup working.

- `worktree::trust::repository` runs in `discover` for prune and for the
  reclaimable count in `drawbar status`, before any git runs in the root. It
  walks up from the root to the first `.git`, or to a directory git takes for a
  git directory, follows a `gitdir:` line and a `commondir` file, and checks the
  root's path, each entry it follows, each directory they lead to, and
  everything in the git directory and the common directory. Once git has listed
  the worktrees, the common directory it names must be the one checked. The
  root's path is checked as given, through any symlink in it, so no other user
  can point it at another repository between the check and git. A
  repository that fails is reported as `skipped, untrusted:` with the first path
  and why, and is not a failure.
- The directories on each path pass `protocol::trusted_dir_with_group`: ADR
  0016's rule, except that a group-writable directory whose group is private
  and that has no POSIX access ACL passes.
- Everything inside the git directory and common directory belongs to root or
  this user and has no other-write bit, and no group-write bit unless its group
  is private and it has no ACL. A sticky bit does not help there. Each symlink
  inside must lead to something that exists, through directories that pass the
  first rule.
- The private group is the user's primary group when `/etc/group` lists it with
  no other member and no other `/etc/passwd` user has it as primary group. A
  `+` or `-` line in either file, a user missing from `/etc/passwd`, or a group
  missing from `/etc/group` means no private group.
- The files count only when `/etc/nsswitch.conf` names no other source for
  `passwd` and `group` than `files` and `compat`; `systemd` while every
  service in `/run/systemd/userdb` is one of systemd's own (`DropIn`,
  `DynamicUser`, `Home`, `Machine`, `Multiplexer`, `NameServiceSwitch`,
  `NamespaceResource`), which serve users with ids of their own, or GDM's
  `org.gnome.DisplayManager`, whose greeter users take the `gdm`,
  `gdm-greeter` or `gnome-initial-setup` group, which is therefore never private;
  and `sss` while `/var/lib/sss/pipes/nss` does not exist, so sssd cannot
  answer. Every modern distribution lists `systemd`, and Ubuntu lists `sss`
  whether or not sssd runs, so refusing those names outright would leave no
  private group anywhere. Any other source, or any other userdb service, such
  as Samba serving Active Directory users through `nss-systemd`, lets someone
  outside the machine decide who shares a GID, so there is then no private
  group. A userdb record root drops under `/etc`, `/run` or `/usr/lib` is root's
  choice, and drawbar already trusts root.
- ACLs are read through `system.posix_acl_access` on Linux. Where drawbar does
  not read ACLs, a group-writable entry always fails.
- The walk stops at the deadline of the `Git` it runs for, so the reclaimable
  count keeps its bound.
- `protocol::trusted_dir` and drawbard's use of it are unchanged.

### Consequences

- A repository shared through a group with other members, such as one with
  `core.sharedRepository = group`, is never pruned.
- On a system with LDAP, winbind, NIS, a running sssd or a userdb service the
  list does not name, no group is private, so a group-writable repository is
  skipped. A new local userdb service needs adding to the list.
  Setting a `022` umask, or removing group write access, makes it prune again.
- The walk stats every entry in the git directory and common directory,
  objects included. That is quick for a daily timer and a hand run, and grows
  with the number of loose files.
- The check does not cover each linked worktree's own directory. Another user
  who can write there can already delete the worktree's files.
- Prune's walk up from the root can differ from git's in a setup it does not
  model, such as a filesystem boundary that git stops at without
  `GIT_DISCOVERY_ACROSS_FILESYSTEM`. Git then names another common directory,
  or none, and prune skips or fails the repository.
- `drawbar worktree audit` only reports, and does not run the check.
- A test that ran prune in a user namespace, where `/` belongs to an unmapped
  user, now runs it in a chroot on a tmpfs the namespace owns.

## Pros and cons of the other options

### `trusted_dir` on the common directory alone

- Good, because it reuses ADR 0016's rule with no new code.
- Bad, because under a `002` umask it skips nearly every repository, which
  makes the timer useless on such machines.
- Bad, because it does not look at the files inside the directory, such as a
  group-writable `config` or ref.

### Ask the name service through `getent`

- Good, because it would see groups from LDAP and other services.
- Bad, because `getent passwd` does not list every user on many LDAP setups, so
  it cannot prove that no other user has the group as primary group.
- Bad, because it starts a process for a lookup that the files answer on the
  usual desktop.
