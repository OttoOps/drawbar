# 0004: Qualify repositories for fsmonitor from the index header

- Status: Accepted
- Date: 2026-12-01

## Context

ADR 0001 scopes `fsmonitor` to large or opted-in repositories. The shim has
to decide that on every `git` call, before it `exec`s the real git, so the
decision must cost microseconds and must never be why a call fails. Asking git with
`git rev-parse` or `git ls-files | wc -l` would spawn a process on every call,
which costs milliseconds in a shim built to add well under one. Users also need a rule they can predict for
`fsmonitor.include` and `fsmonitor.exclude`, including for the linked
worktrees agents work in.

## Decision

1. **Find the repository the way git does, without git.** Walk up from the
   working directory, after applying each `-C`, to a `.git` directory or a
   `.git` file whose `gitdir:` names a linked worktree's git dir. `--git-dir`
   and `GIT_DIR` replace the walk, and may name a `.git` file too.
   `--work-tree` and `GIT_WORK_TREE` are honored, and a relative
   `GIT_INDEX_FILE` resolves against the working tree, as git does. The shim
   resolves `-C` to the physical directory git would enter, and resolves `.`
   and `..` in every other path lexically.
2. **Count tracked files from the index header.** Read the first 12 bytes of
   the index: `DIRC`, a version from 2 to 4, and the big-endian entry count.
   The shim opens each file non-blocking and reads it only when it is a
   regular file, so a FIFO cannot hang `git`.
3. **Fail open.** No repository, a missing or unreadable index, or a bad
   header means no flags, in every mode.
4. **Prefix matching, exclude wins.** An entry covers the repository whose
   working tree is that path or below it, compared by path component. A
   linked worktree is also covered by entries covering its main working tree,
   found through the git dir's `commondir` file. The shim checks exclude
   before include, and include qualifies a repository in `auto` mode whatever its
   size.
5. **Respect the caller.** A caller that sets `core.fsmonitor` with `-c`,
   `--config-env`, `GIT_CONFIG_PARAMETERS` or `GIT_CONFIG_KEY_<n>` gets no
   flags. The flags go in front of the caller's arguments, so a caller's own
   `-c core.untrackedCache=...` still wins.

## Consequences

- The whole check costs about 10 µs in a standard repository and 26 µs in a
  linked worktree three directories below its top level, well under the
  0.2 ms budget. Those are medians over 2000 runs of a release build on one
  workstation.
- With a split index, `core.splitIndex`, or a sparse index, the header counts
  fewer entries than the repository tracks, so such a repository can fall
  under the threshold. List it in `include`.
- Lexical matching does not resolve symlinks: an entry written through a
  symlinked directory does not match the physical working directory.
- The flags override a repository's own `core.fsmonitor`, such as a Watchman
  hook path; such a repository belongs in `exclude`. Reading every config
  file on each call to detect that would cost more than the check itself.
- Injected `-c` values reach git's child processes through
  `GIT_CONFIG_PARAMETERS`, so submodules of a qualifying superproject get
  `fsmonitor` too.
