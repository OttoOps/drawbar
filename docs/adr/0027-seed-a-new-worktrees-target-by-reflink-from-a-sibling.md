---
status: accepted
date: 2026-12-08
---

# Seed a new worktree's target by reflink from a sibling worktree

## Context and problem statement

Agents work one pull request per git worktree, and every new worktree starts
with no `target/`. Its first local build compiles every dependency again,
though a sibling worktree of the same repository built the same
dependencies minutes before. sccache shortens that build but does not remove
it: cargo still schedules every unit, runs every build script, links, and
compiles what sccache cannot cache, such as proc-macros.

The desktop's home is btrfs, which can reflink: a copy that shares the
source's data blocks costs no disk until one side rewrites a file, and takes
about a second for a whole `target/`. How should cargo-lane give a new
worktree a sibling's artifacts, without ever building on artifacts that are
wrong for it or slowing a run that has nothing to gain?

## Decision drivers

- A seed must never fail or block the run it precedes.
- A seed must never come from another user's tree or another repository.
- Artifacts from another toolchain are useless, and copying them only
  costs time.
- A seeded worktree must never build with another worktree's code. cargo
  judges a workspace crate fresh by comparing its sources' modification
  times with the build's, through package-relative paths, so a copied build
  looks fresh to a worktree whose files are older than it.
- No full copies: on a filesystem that cannot reflink, a byte copy of a
  multi-gigabyte `target/` costs more disk and time than it saves.
- A worktree that already has a `target/` pays nothing.

## Considered options

1. Before a local run in the slice, reflink the newest qualifying sibling's
   `target/` into a workspace that has none, and skip in every other case.
2. Share one `CARGO_TARGET_DIR` across the worktrees of a repository.
3. Rely on sccache alone.

## Decision outcome

Chosen: option 1, because it gives cargo the dependencies already built
while every worktree keeps a target directory of its own.

- `cl_scope_exec`, the one path every local run in the slice takes, calls
  `cl_seed_target` before cargo starts. Offloaded runs, the mutants lane and
  `cargo install` are not seeded.
- The cheap check comes first: when `target/` exists next to the nearest
  workspace manifest, the seed costs a few `stat` calls.
- A run with `--target-dir`, `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`,
  `--config`, `--manifest-path` or `-C` is skipped. Otherwise
  `cargo metadata --offline --locked` names the workspace root, the target
  directory and the path packages; a failure, or a target directory other
  than `target/` beside the workspace root, skips the seed. cargo-lane's own
  config reading is only the fast path, since cargo accepts config forms it
  does not parse.
- Candidates come from `git worktree list`. Each must have its `target/` at
  the same path below its worktree root, with no symlink on the way; be owned,
  with its worktree, by the user; report the same worktree root and git
  common dir from its own `git rev-parse`; and hold in `.rustc_info.json` the
  `rustc -vV` output of the `rustc` this run uses, run through
  `rustup run <toolchain>` when the command names a `+toolchain`, so the
  name resolves as rustup resolves it for cargo's children.
- The newest candidate by directory time comes first. Its `.cargo-lock` files
  are taken without waiting and held for the copy; a candidate whose lock is
  held is passed over.
- One small file is reflinked first. When that fails, nothing else is
  copied. The copy goes to a hidden directory beside `target/` that holds
  a `.cargo-lane-seed` marker file, which the seed holds an `flock` on
  until it exits. Before it is made, the user's own marked directories of
  that name untouched for ten minutes whose marker lock can be taken, left
  by a seed that was killed, are removed. A live seed keeps its lock
  whatever its timeout, and an unmarked path with the same prefix, or one
  whose marker is a symlink, is never removed. A copy holding any file dated after it was made is
  discarded, since touching the worktree cannot make its crates newer than
  those files.
- The whole seed runs in its own process group under `timeout`, with a
  `seed_timeout` limit (120 seconds by default), so a slow `cargo metadata`,
  `git` or `find` is bounded as well as the copy. While the seed runs, the
  shim's own INT, TERM and HUP traps are set aside: any of those signals stops the
  seed's group, restores those traps and raises the signal again, so the
  run ends as it would have without a seed and is recorded as cancelled.
- Before the copy is renamed into place, every file in the worktree that
  `git ls-files --cached --others --exclude-standard` lists, outside any
  `target/`, and every file in each path package's directory inside the
  worktree, which covers submodules and nested repositories, gets the
  current time as its modification time. The copy's fingerprints for every
  path package are deleted too, in both of cargo's layouts
  (`<profile>/.fingerprint/<package>-*` and
  `<profile>/build/<package>/*/fingerprint`), because a gitignored source,
  such as a generated file at the worktree root, keeps its old time and
  would leave the copied unit looking fresh. Without a fingerprint cargo
  rebuilds the unit, so every workspace crate rebuilds. When either step
  fails, the copy is discarded.
- The rename never replaces a `target/` that appeared meanwhile, even an
  empty one: `mv -n`, then a check that the copy moved.
- Each seed and each skip after the cheap check is recorded in
  `decisions.jsonl`. `seed_target=off` turns seeding off, and an agent
  session's config can turn it off but not on.

### Consequences

- A new worktree's first build compiles the workspace crates and whatever
  units the sibling never built: Inspan's first `cargo build` went from 72 s
  and 252 crates to 51 s and 1 crate. Measurements are in
  `docs/src/cargo-lane.md`.
- The touch makes git re-read the worktree's files once, at the next
  `git status`, and an editor holding one of them open may report it
  changed on disk.
- Seed and sccache together: the seed decides first, and sccache serves what
  is left.
- The newest sibling is not always the richest: one that only ran
  `cargo build` gives a first `cargo clippy` nothing. Revisit the ranking if
  that shows up in `decisions.jsonl`.
- Reflinked extents stay shared until cargo rewrites them, so deleting a
  sibling frees less disk than `du` shows.

## Pros and cons of the other options

### A shared target directory per repository

- Good, because every worktree's build reuses every other's at once.
- Bad, because cargo holds one lock per target directory, so parallel
  agents' builds in one repository would queue behind each other.
- Bad, because two worktrees on different commits keep invalidating each
  other's workspace artifacts.

### sccache alone

- Good, because it is already installed and needs no new code.
- Bad, because cargo still runs build scripts, links and compiles every
  crate sccache cannot cache, so a cold build stays far slower than a seeded
  one.
