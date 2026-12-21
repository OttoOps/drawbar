---
status: accepted
date: 2026-12-21
---

# Run the tests in tests/ci in their own ci job

This supersedes the step of ADR 0011 that ran `tests/ci/` inside the `platform`
job on `ubuntu-latest`. The rest of ADR 0011 stands.

## Context and problem statement

ADR 0011 put the helper scripts' tests at the end of the `platform` job. The
cargo lane's tests moved in later, and the step grew to 256-312 s of a 392-470 s
job over seven runs between 2026-12-18 and 2026-12-21. It starts only after the
Rust checks finish, and no other job runs that long.

## Considered options

1. Leave the step in `platform`.
2. Give `tests/ci/` its own job, which builds the `drawbar` binary the cargo
   lane's tests run.
3. Give it its own job, and pass it the binary from `platform` as an artifact.

## Decision outcome

Chosen: option 2. Option 3 would start the tests only after `platform` uploads
the binary, which brings back most of the wait.

- The `scripts` job runs on `ubuntu-latest` under the same condition as
  `platform`: whenever `changes` reports code.
- The required `check` job needs both. It passes when both succeed, or when
  both are skipped because the change has no code.
- `scripts` sets the same toolchain, linker and profile variables as
  `platform`, and restores that job's cache through `shared-key: platform`. It
  never saves one, so the repository stores no second copy.

### Consequences

- Good: a pull request waits for the slower of the two jobs, not their sum.
- Bad: `drawbar` is built twice per run, and a change to the variables that go
  into the cache key has to be made in both jobs, or `scripts` builds cold.
