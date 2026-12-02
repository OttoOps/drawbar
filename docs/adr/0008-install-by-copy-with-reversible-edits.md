# 0008: Install by copy, with every replaced file kept and every config edit reversible

- Status: Accepted
- Date: 2026-12-02

## Context

`drawbar install` puts the shim in front of git for every agent and service on
the machine, and `drawbar uninstall` has to hand system git back and leave the
user's files as they were. Four things make that harder than copying a file:

- Agents keep running git while install runs, so there is no quiet moment to
  swap files in.
- `~/.local/bin/git` may already hold something: the agent-git prototype's
  symlink to `~/.local/opt/agent-git/git`, or a user's own wrapper.
- The global git config file belongs to the user and is often a symlink into
  a dotfiles repository.
- `git config` set followed by unset does not return a file byte for byte. With
  git 2.43, it adds a newline to a last line that had none, keeps an `[init]`
  header when a comment follows it, and deletes an empty `[init]` header the
  user wrote.

## Decision

1. **Run a copy.** Install copies the running binary to
   `~/.local/opt/drawbar/drawbar` through a temporary file and a rename, so a
   `cargo clean` or a rebuild never breaks git, and an upgrade is one rename.
2. **Swap links by rename.** Each link in `~/.local/bin` is created under a
   temporary name and renamed over the old path, so a git call during install
   runs either the old file or the shim.
3. **Check, then change.** Install reads every `~/.local/bin` entry and the
   config value before it writes anything, so a refusal leaves the home
   directory untouched.
4. **Replace only on request, and keep what was replaced.** An entry drawbar
   did not make is replaced only with `--force`, or with `--adopt-legacy` when
   it is a symlink that the filesystem resolves to the same file as
   `~/.local/opt/agent-git/git`. drawbar never compares link text for this,
   because a symlinked `~/.local/bin` or a `..` after a symlink can make
   matching text point at another file, so a legacy link whose wrapper is
   already gone needs `--force`. Install never replaces a directory. It
   hard-links the old entry into `~/.local/opt/drawbar/displaced/` before the
   swap. Uninstall renames it back and deletes it again when it is a symlink
   whose target is gone.
5. **Append a fixed block and record it.** When the global config file leaves
   `init.defaultRefFormat` unset, as `git config --includes --get` reads it,
   install appends `[init]\n\tdefaultRefFormat = files\n`, adding a newline
   first when the last line has none. It picks the file the way
   `git config --global` does. Before the append, it writes
   `~/.local/opt/drawbar/gitconfig.marker` with the file's path, whether
   install created the file, and whether it added that newline. A value the
   user set is left alone.
6. **Write config the way git does.** drawbar creates `<file>.lock`
   exclusively before it reads the file and renames the lock over the file
   to commit, and checks the marker and the value again once it holds the
   lock, so no `git config` write can land between drawbar's read and its
   write. A symlinked config file is locked and written at its target.
7. **Strip the exact bytes.** Uninstall removes the recorded bytes when the
   file still ends with them, and deletes the file when install created it and
   nothing else is left. When the user has edited the file so the block is no
   longer at its end, uninstall falls back to
   `git config --unset init.defaultRefFormat '^files$'`, which removes the
   value only while it is still `files`.
8. **Never set `worktree.useRelativePaths`.** Worktrees created with relative
   paths turn on `extensions.relativeWorktrees`, which git older than 2.48
   refuses to read, and Ubuntu 24.04 ships git 2.43.
9. **Uninstall finishes.** Each step runs even when an earlier one fails, and
   every failure is reported, so one bad entry does not leave the rest
   installed.

## Consequences

- A rebuilt binary reaches `PATH` only after `drawbar install` runs again.
- The replaced entries and the marker live in `~/.local/opt/drawbar`. Deleting
  that directory by hand loses them, and uninstall can no longer restore
  `~/.local/bin/git` or remove the config block.
- The hard link needs `~/.local/bin` and `~/.local/opt` on one filesystem.
  When they are not, install stops with the old entry still in place, after
  it has copied the binary.
- A stale `<config>.lock` left by a crashed git stops install and uninstall
  until the user removes it, as it stops git.
- After the git fallback in step 7, the config file is semantically restored
  but not byte for byte.
