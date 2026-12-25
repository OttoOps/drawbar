---
status: accepted
date: 2026-12-25
---

# Build browser goldens from a checkout

This amends how ADR 0049 builds a browser snapshot. The rest of ADR 0049 stands.

## Context and problem statement

`browser-lane golden` cloned the repository from GitHub inside a sandbox that
holds no login, so it failed for every private repository. A browser run of the
same repository already sends its worktree from this machine. How does the lane
build the snapshot of a private repository without a login in the sandbox?

## Decision drivers

- No login of the account is in a sandbox that runs project code (ADR 0049).
- Files leave the machine only for repositories in `lane.browser.repos`, and
  without the files a run leaves out.
- `cargo-lane-golden.timer` starts outside any checkout and still refreshes the
  snapshot every day.
- A run sends only what its sandbox lacks, and writes nothing to the user's
  repository.

## Considered options

1. Send the default branch's files from a checkout on this machine.
2. Give the sandbox a GitHub token for the clone and remove it before the
   snapshot is saved.
3. Send the default branch's own commit, with its history or as a shallow pack.

## Decision outcome

Chosen: option 1.

- **The checkout.** `golden` takes the current directory when its `origin` is the
  named repository, whatever the case of the name. Otherwise it takes the
  checkout that a run or a golden of that repository last used. The lane records
  that one as a link in `browser-checkouts/` in its state directory. The link
  leads to the repository's common git directory, so it survives the removal of a
  linked worktree. `golden` reads `origin` again before it uses the link.
- **The approval.** `golden` sends files only when `lane.browser.repos` holds the
  checkout's `origin` with the same capitals. A run and `drawbar agents status`
  compare it that way too.
- **The files.** They come from the default branch as this checkout last fetched
  it, found as `drawbar worktree audit` finds it. Uncommitted changes and other
  branches stay here, and so do tracked `.env*`, `*.pem` and `credentials*`
  files.
- **The commit.** The bundle holds one commit with no parent. Its author, date
  and message depend only on the default branch's commit, which the message
  names. A run makes the same commit again in its temporary object directory and
  sends only what differs from it.
- **The login check.** It runs in the sandbox before the first file is sent, and
  again before the packages are installed.
- **The clone.** A repository that is not approved, or has no checkout here, is
  still cloned from GitHub. When the clone fails, the lane names the command that
  fixes it.

### Consequences

- Good: private repositories work, and the sandbox still holds no login.
- Good: a run after a golden sends as little as it did after a clone.
- Bad: the snapshot is only as new as the checkout's last fetch. A run installs
  its own packages when the lockfile differs.
- Bad: a run sends the whole tree when its repository lacks the default branch's
  commit that the snapshot came from. That happens in a second clone that has not
  fetched it, or when a release changes which files stay here. The next golden
  ends it.
- Bad: the snapshot of a private repository holds its files until a new golden
  replaces it or the owner deletes it.
- `cargo-lane golden` still clones without a login, so it still needs a public
  repository.

## Pros and cons of the other options

### A token in the sandbox

- Good: the snapshot always has the newest default branch.
- Bad: npm install scripts run in that sandbox, and a token that is not removed
  is saved in the snapshot that every later run starts from.

### The default branch's own commit

- Good: every clone that has the commit can use it as a base.
- Bad: its tree holds the tracked files that must stay here, and a git bundle
  cannot mark a commit as shallow, so it would carry the history too.
