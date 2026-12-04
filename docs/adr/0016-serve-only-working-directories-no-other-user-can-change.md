---
status: accepted
date: 2026-12-03
---

# drawbard serves only working directories no other user can change

This supersedes the consequence in ADR 0015 that a checkout replaced between
the daemon's directory check and the start of the fetch still gets the fetch,
for checkouts another user could replace.

## Context and problem statement

ADR 0015 has the shim send the device and inode of its working directory, and
the daemon check, by the directory's path, that the path still names it before
it asks git for the common directory and again just before the fetch. Git then
starts in that path, which the kernel resolves again. Another user who can
rename a directory on the path can put their own repository there between the
check and the start of git. Git then reads that repository's config, so a
remote with an SSH URL and a `core.sshCommand` of theirs runs as the caller.
The shim's check after the answer comes too late to stop it.

## Decision drivers

- No other user can choose the repository a git started by drawbard reads.
- A caller drawbard does not serve still fetches, under its own lease.
- The crate denies `unsafe_code`.

## Considered options

1. Refuse a request whose working directory passes through a directory another
   user owns or can write to without the sticky bit.
2. Start git from an open descriptor for the directory the daemon checked.

## Decision outcome

Chosen: option 1.

- After its other checks, the daemon refuses a request whose working directory
  fails `protocol::trusted_dir`, the test the socket's directory already
  passes: every directory and symlink on the path belongs to root or this
  user, and every directory on it that another user can write to has the
  sticky bit. Every git the daemon starts for the request, the queries a
  joining caller runs included, comes after that check.
- No other user can then rename any directory on the path, or put another
  directory at it, so the path names the same directory whenever git starts.

### Consequences

- A fetch from a directory another user owns, or that sits in a tree other
  users can write to without the sticky bit, such as a group-writable shared
  checkout, always runs under its own lease, as with no daemon.
- A checkout this user replaces between the daemon's check and the start of
  the fetch still gets the fetch, as ADR 0015 records.
- `-C` and `--git-dir` paths in the arguments are not checked. Git resolves
  them as it would for the caller's own fetch under the lease.

## Pros and cons of the other options

### Start git from a descriptor

- Good, because git would start in the checked directory whatever its path
  names, for every caller.
- Bad, because a child starts in a directory given by descriptor only through
  `fchdir` between fork and exec, which the standard library offers only
  through `unsafe` `pre_exec`.
- Bad, because changing the daemon's own directory around each spawn instead
  moves it for every thread at once.
