# 0010: Adopt the t3-codemode release pipeline

- Status: Accepted
- Date: 2026-12-02

## Context

drawbar ships a binary that replaces `git` on agent machines, so every release
must be built for each target, checked, signed on macOS, and traceable to the
commit it came from. Cutting one by hand means bumping the version, writing
the changelog, pushing a tag on the merge commit, and running the build. Any
of those steps can be skipped without anything noticing.

`OttoOps/t3-codemode` already runs a pipeline that removes those steps:
t3-codemode ADR-0017 (release PRs from release-plz) and t3-codemode ADR-0026
(macOS runners only when a change can behave differently on macOS). Both are
recorded there at tag `v0.29.0`.

## Decision

drawbar adopts that pipeline as of t3-codemode `v0.29.0`, with `t3cm`
replaced by `drawbar`. Both ADRs apply here as written, except for the
deltas below.

1. **Release PRs.** On every push to `main`, `release-plz release-pr` runs.
   When there are unreleased commits, it opens or updates a
   `release`-labeled PR that bumps `Cargo.toml` and `Cargo.lock`
   and adds the release to `CHANGELOG.md`. `release-plz.toml` sets git-only
   mode, `v{{ version }}` tags, `release_always = false`,
   `git_release_enable = false`, `semver_check = false` and
   `features_always_increment_minor = true`. The crate is not published
   (`publish = false`).
2. **The tag is the release.** Merging the release PR makes `release-plz
   release` push `v<version>`. That tag starts `release.yml`, which checks the
   tag against `Cargo.toml`, builds all six targets, signs and notarizes the
   macOS binaries, writes `SHA256SUMS`, proves the install path, attests the
   build, and publishes the GitHub Release with notes from the matching
   `CHANGELOG.md` entry.
3. **A GitHub App token.** Both release-plz jobs authenticate with a token
   from the release GitHub App (`vars.RELEASE_APP_CLIENT_ID`,
   `secrets.RELEASE_APP_PRIVATE_KEY`), because a tag or PR made with the
   default `GITHUB_TOKEN` starts no other workflow. The jobs run only when
   `github.repository_owner == 'OttoOps'`, so a repository outside `OttoOps`
   skips them.
4. **The first release is 0.1.0.** drawbar has no `v*` tag yet, so the first
   release PR releases the current `0.1.0` and changes only `CHANGELOG.md`.
   Release PRs after `v0.1.0` exists bump all three files.

### Deltas from t3-codemode

- **Linux and macOS only.** drawbar builds no Windows target and ships no
  `install.ps1`.
- **The installer hands off.** `deploy/install.sh` downloads or takes a local
  archive, verifies it against `SHA256SUMS`, unpacks it, and runs
  `drawbar install` or `drawbar uninstall` (ADR 0008). It installs nothing by
  itself.
- **macOS scope.** `macos_scope.py` leaves `ci.yml` and `build.rs` out of the
  paths that always need macOS: drawbar's `ci.yml` runs on Linux only, and
  drawbar has no `build.rs`. `release.yml`, `deploy/install.sh`, the script
  itself, macOS-named paths, and files that branch on the target OS still
  bring in the macOS runners.
- **A `scripts` job.** `release.yml` runs the helper scripts' unit tests in
  `tests/ci/`, because `ci.yml` treats `.github/` as non-code and would skip
  them.
- **The install job checks the shim.** After installing from the fake
  release host, it confirms `command -v git` is `~/.local/bin/git`, that
  `git --version` goes through it, and that `drawbar status --json` reports a
  fresh cache. The Linux reinstall passes `--timers`, so
  `systemd-analyze --user verify` covers the installed units (ADR 0009).

## Consequences

- A release needs no local step: merging the release PR is the release.
- The release needs repository setup outside the code: the App variable and
  secret, the `release` environment with the Apple signing secrets, and the
  `release` label. Until the App variable and secret exist, the release-plz
  workflow fails on every push to `main`.
- The first release PR touches only `CHANGELOG.md`, so `is_release_bump.py`
  does not count it as a pure bump. Neither `ci.yml` nor `release.yml` treats
  that file as a build input, so the PR runs no build, and the `v0.1.0` tag
  run builds everything.
- Changes to t3-codemode's pipeline after `v0.29.0` do not reach drawbar on
  their own. Porting one is a new change here, and a decision that departs
  from these ADRs is a new ADR.
