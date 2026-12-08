---
status: accepted
date: 2026-12-08
---

# Record leased repositories as symlinks, so worktree commands find them

## Context and problem statement

`drawbar worktree audit` and `prune` cover the repositories in
`worktree.roots`. With no config file that list is empty, so a fresh install
audits nothing and prints "no repositories to audit" (issue #95), while agents
on the same machine leave dozens of linked worktrees behind. The user would
have to list every repository by hand, and keep the list current as agents
clone new ones.

How do `drawbar worktree` commands find the repositories that have linked
worktrees, with no hand-written config?

## Decision drivers

- A fresh install with no config file audits the repositories that agents work
  in.
- The shim's per-call cost stays where it is. The common, unleased call does no
  new work.
- Recording never stops git from running.
- No machine-specific path in the code or the defaults, and no scan of the
  user's home directory.
- Scheduled maintenance (issue #94) can read the same list.
- An explicit `worktree.roots` still decides.

## Considered options

1. The shim records each repository it takes a lease in, as one symlink per
   repository in a state directory, named by a hash of the common directory.
2. The shim appends each leased repository to one list file, read and
   deduplicated on each call.
3. `drawbar worktree` scans the home directory, or a configured directory, for
   `.git/worktrees`.
4. `drawbar install` seeds `worktree.roots` in the config file.

## Decision outcome

Chosen: option 1, because the shim already learns each repository's common
directory before it takes the lease, and one `symlink` call both records a new
repository and detects one already recorded.

- The registry is `$XDG_STATE_HOME/drawbar/repositories`, or
  `~/.local/state/drawbar/repositories` when `XDG_STATE_HOME` is unset or not
  an absolute path. It is created `0700` on first use.
- The shim writes to it, and `drawbar worktree` and `drawbar status` read it,
  only when it is a directory, not a link, that this user owns and that group
  and others cannot open, and when no other user can change a directory above
  it, as named, as resolved, or at any link it resolves through: the rule the
  release cache follows, extended to each link's target. Otherwise
  another user could add a repository for `prune` to act on, or read the
  paths of the user's repositories.
- Before a leased command waits for the lease, the shim canonicalizes the
  common directory and calls `symlink(<common-dir>, <registry>/<name>)`, where
  `<name>` is `<hash>-<dev>-<ino>-<born>`: the 64-bit FNV-1a hash of the path's
  bytes, then the directory's device, inode and birth time in nanoseconds,
  all in hex. A repository on a file system that keeps no birth time is not
  recorded, since an inode alone can be reused. `EEXIST` means it is
  already recorded. Every other error is ignored.
- Unleased commands record nothing, so the common call is unchanged.
- `drawbar worktree audit` and `prune` read the registry when the config file
  does not set `worktree.roots`. They keep each absolute target whose
  directory still has the identity the link's name records and whose
  `worktrees/` directory has an entry. A repository that was removed, or has
  no linked worktree, is skipped. So is a new repository made or moved later
  to a recorded path, until drawbar takes a lease in it, so `prune` never acts
  on a repository the shim did not lease in. A file in the repository, such as
  the lease lock file, would not do: anything can create one. A target that cannot be checked for any other reason
  is reported, and the command exits `1`. `worktree.roots = []` turns
  discovery off.
- `drawbar status` shows the roots and whether they came from the config file
  or from discovery.
- `drawbar::registry` exposes `dir`, `recorded` and `discoverable` for
  other commands, such as scheduled maintenance.

### Consequences

- A repository shows up after its first leased command (`fetch`, `pull`, `gc`,
  `maintenance`, `repack`, `pack-refs`, `prune`, `remote prune` or `update`,
  `worktree prune`) through the shim. One that only ever ran unleased commands
  is not found; naming it on the command line or in `worktree.roots` still
  works.
- A hash collision between two repositories' paths with the same identity
  cannot happen, since one directory has one path once canonicalized.
- A repository on a file system that keeps no birth time, such as some network
  and FUSE file systems, is never discovered; name it in `worktree.roots` or on
  the command line. ext4, XFS, btrfs and tmpfs keep a birth time.
- The identity travels with each discovered root. Discovery checks it when it
  lists the roots, the audit checks it again after reading the repository and
  fails a root whose common directory no longer has it, and `prune` compares
  the common directory's identity with the plan's under the repository's lease
  before it removes a worktree or runs `git worktree prune`. A common directory
  replaced at any point before that check is skipped, for configured roots
  too.
- A repository leased at one path, then replaced and leased again, leaves one
  stale link per identity. Each costs one `read_link` and one `stat` per
  audit.
- The registry is never pruned. Entries for removed repositories cost one
  `read_link` and one failed `stat` per audit. Revisit if a machine
  accumulates thousands.
- `drawbar uninstall` leaves the registry, as it leaves the caches.

## Pros and cons of the other options

### One list file

- Good, because the list is one human-readable file.
- Bad, because every leased call reads the whole file to learn whether its
  repository is new, and concurrent appends need a lock or produce duplicates.

### Scan for `.git/worktrees`

- Good, because it needs no state and finds repositories that never ran a
  leased command.
- Bad, because a scan of a home directory is slow and unbounded, and a
  configured scan directory is the hand-written config this issue removes.

### Seed `worktree.roots` at install

- Good, because the config file shows the list.
- Bad, because install cannot know which repositories agents will use, and the
  seeded list goes stale as soon as an agent clones a new one.
