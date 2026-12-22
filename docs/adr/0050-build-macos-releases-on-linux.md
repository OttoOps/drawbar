---
status: accepted
date: 2026-12-22
---

# Build the macOS release binaries on Linux

## Context and problem statement

About five macOS runners serve every OttoOps repository, and jobs wait for one.
A release compiled both macOS targets on a Mac. Over the 30 releases up to
v0.34.3, the longer wait for those two runners averaged 37 s and reached 284 s.
Linux runners are plentiful by comparison.

The macOS binaries load `libSystem` and `libiconv` and no Apple framework. Every
dependency is Rust, so nothing needs Apple's SDK or C compiler.

`ci` also compiles on a Mac, in `check (macos-15)`, before it runs the tests
there.

## Decision drivers

- A release still runs on the oldest macOS it supports today: 11.0 on Apple
  silicon and 10.12 on Intel.
- Every check a macOS build gets today still runs.
- Both the time a Mac is held and the time until the checks pass count.

## Considered options

1. Keep compiling on Macs.
2. Compile releases on Linux with `cargo-zigbuild`, as inspan does.
3. Compile releases and the `ci` tests on Linux.

## Decision outcome

Chosen: option 2. `.github/actions/macos-cross` installs `cargo-zigbuild` and Zig
at pinned versions and hashes on an ARM Linux runner, and `release.yml` builds
both macOS targets there. Macs sign, notarize and run the install test.

- **Oldest macOS.** Zig targets macOS 15 unless told otherwise, so the action sets
  `MACOSX_DEPLOYMENT_TARGET` for each target. `check_macho.py` fails a binary
  that needs another version, is for another processor, or loads a library that
  not every Mac has.
- **Running it.** The build job no longer runs the Apple silicon binary. The
  install test runs the same archive on a Mac in the same workflow run.
- **Dropping Intel.** Remove `x86_64-apple-darwin` from `release.yml`, the action
  and `check_macho.py`.

### Why the tests still compile on a Mac

A trial compiled the `ci` tests on Linux and ran them on a Mac. The same 680
tests passed. In ten Mac runs, clippy and compiling took 20 to 34 s of a job that
lasts 158 to 239 s, and the tests took the rest. Fetching the compiled tests took
4 s, and the Linux job they wait for took 42 s. So a Mac would be held for about
25 s less, and the checks would finish about 20 s later, for two more jobs and a
script. Running the test binaries two at a time cut the test step from 167 s to
123-128 s, but three at a time failed three tests in one of two runs.

### Consequences

- Good: a release no longer waits for a Mac to compile, and holds two fewer.
- Bad: a pull request can't notarize, so the next tag is the first time Apple
  sees an Intel Drawbar binary built this way. inspan and Sidepull have
  notarized Apple silicon ones. If signing fails, nothing is published.
- Bad: `ci` tests a binary that Apple's linker made, and a release ships one that
  Zig's made. Only the install test runs the released one.
- Bad: releases depend on two more build tools, and Dependabot doesn't update
  them.
- Bad: the binaries name the macOS 27 SDK, which is newer than the runner's Xcode.
  macOS can turn on newer behaviour for such a binary.
