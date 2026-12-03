---
status: accepted
date: 2026-12-02
---

# ci runs macOS tests when a change can behave differently there, and gates the helper scripts

This supersedes the "macOS scope" and "A scripts job" deltas in ADR 0010. The
rest of ADR 0010 stands.

## Context and problem statement

drawbar ships signed macOS binaries and branches on the target OS in
`src/main.rs`, `src/doctor.rs`, `src/doctor/repos.rs` and `src/shim.rs`. ADR 0010
adopted the t3-codemode pipeline with two deltas that left those branches
untested before a tag:

- `macos_scope.py` dropped `ci.yml` from the paths that need macOS, on the
  ground that `ci.yml` ran on Linux only. So `ci` never ran `cargo test` on
  macOS, and a macOS-only break first showed on the tag's build and install.
- The helper scripts' unit tests in `tests/ci/` ran in a `scripts` job in
  `release.yml`. That job is not a required check, and `ci.yml` treated
  `.github/` as non-code, so a change to `is_release_bump.py` or
  `macos_scope.py` merged with its tests unrun.

Beyond those two deltas, `ci.yml` also drifted from the reference: it
installed mold with `apt-get`, built twice (`cargo test`, then `cargo build`),
kept full debug info, and did not skip pure release-plz version bumps.

## Decision drivers

- A change that can break on macOS gets checked on macOS before it merges.
- A tag never waits behind pull request jobs for a macOS runner (t3-codemode
  ADR-0026).
- The scripts that decide what CI runs are tested by a required check.
- The required checks stay `check` and `DCO`, so the ruleset needs no edit.

## Considered options

1. Keep ADR 0010: Linux-only `ci`, and the `scripts` job in `release.yml`.
2. Run macOS on every code pull request.
3. Adopt t3-codemode's `ci.yml` as written: macOS on demand through
   `macos_scope.py`, the helper-script tests inside `ci`, and the release-bump
   skip.

## Decision outcome

Chosen: option 3.

- `ci.yml`'s `changes` job sets the `platform` matrix to
  `ubuntu-latest`, `ubuntu-24.04-arm` and `macos-15` when
  `.github/scripts/macos_scope.py` answers true, and to the two Linux runners
  otherwise. A push to `main` has no base and checks Linux only, as before.
- `macos_scope.py` counts `.github/workflows/ci.yml` among the paths that
  always need macOS, next to `release.yml`, `deploy/install.sh` and the script
  itself. Files that name macOS or branch on the target OS still count, as in
  ADR 0010. `tests/ci/test_macos_scope.py` asserts the `ci.yml` case.
- The `platform` job runs `python3 -m unittest discover -s tests/ci -v` on
  `ubuntu-latest`. The `changes` job counts `.github/scripts/*.py` and
  `tests/ci/**` as code, so a change to a helper script or its tests runs the
  full `platform` job.
- `changes` runs `is_release_bump.py` first. A pure release-plz version bump
  sets `code=false`, so `platform` is skipped and `check` passes.
- The `platform` job installs mold with the SHA-pinned `rui314/setup-mold`
  action, sets `CARGO_PROFILE_DEV_DEBUG` and `CARGO_PROFILE_TEST_DEBUG` to
  `line-tables-only`, and drops the second `cargo build`. The mold check
  reads `target/debug/drawbar`, which `cargo test` already built. Checkouts set
  `persist-credentials: false`.
- The aggregate job keeps the name `check`, so the ruleset's `check` and `DCO`
  still match. The matrix jobs are `check (<os>)` and are not required.
- `release.yml` drops its `scripts` job and the `tests/ci/**` path filter. The
  scripts' tests now run in `ci`, behind `check`, so the job only repeated
  them without gating anything.
- The macOS runs exposed Linux-only assumptions in the tests. The sandboxes
  resolve `temp_dir()` through `canonicalize`, because macOS reports the
  working directory as `/private/var/...` while the lexical path comparisons
  in the shim see `/var/...`. The test that reads `/proc/<pid>/fd` runs on
  Linux only, and the liveness check uses `kill -0`. No product code changed.

### Consequences

- Good: a change to `src/main.rs`, `src/doctor.rs`, `src/doctor/repos.rs`,
  `src/shim.rs`, any other file with a `target_os` branch, the installer or the
  workflows runs the whole suite on macOS before it merges.
- Good: a broken helper script fails a required check, not a tag.
- Good: release-plz version bumps start no builds.
- Bad: a change to `ci.yml` or `macos_scope.py` now takes a macOS runner, and
  every change to a file that holds one OS branch does too.
- Bad: a macOS-only break in a file with no OS branch (a dependency's own
  macOS bug pulled in through `Cargo.lock`, say) still first shows on the tag.
  Rerun the failed jobs after the fix, or cut a patch release.
- Bad: tests that read `/proc` do not run on macOS, so the macOS run covers
  fewer of those paths than the Linux one.

## Pros and cons of the other options

### Keep ADR 0010

- Good: no macOS runner time on pull requests.
- Bad: macOS-only breaks surface on the tag, after the merge, when a fix
  costs a patch release.
- Bad: the scripts that pick the matrix can regress unnoticed, because their
  tests do not gate a merge.

### Run macOS on every code pull request

- Good: the simplest rule; nothing to scope.
- Bad: macOS runners are the scarce ones, and a tag waits behind the pull
  requests that hold the pool (t3-codemode ADR-0026). Most drawbar changes
  behave the same on Linux and macOS.
