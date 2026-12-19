---
status: accepted
date: 2026-12-19
---

# Prove the pool start budget with Kani

## Context and problem statement

ADR 0043 charges starts in flight against one daily balance. Saturating
`reserve + count` let a batch spend the reserve when the balance was
`u64::MAX`. Adding counts from a snapshot could also overflow before the
budget check. How can we check both rules across the full range of the
counters without putting a verifier in the build?

## Decision drivers

- Check the Rust that decides admission and counts starts.
- Keep the verifier and its compiler out of ordinary builds and releases.
- Keep the cost small enough for the existing required `check` in ADR 0011.

## Considered options

1. Keep only example tests through the CLI and the state methods.
2. Prove the whole verdict, including its formatted errors.
3. Prove the daily comparison and the counts on a bounded snapshot.

## Decision outcome

We chose option 3. The `cfg(kani)` harnesses compare checked subtraction and
saturating counts with independent `u128` sums. They use no assumptions.
The daily comparison is loop-free. The snapshot has two active and two
completed records, enough to exercise addition within and across the two
sets and a completion at the instant of the read. Unwinding checks stay on.

`tests/kani.sh` runs the two harnesses on x86_64 Linux with a checksum-pinned
[Kani release](https://github.com/model-checking/kani/releases/tag/kani-0.68.0)
and its own Rust toolchain. CI runs it as a separate step for changes to
the pool or its validation inputs and on pushes to `main`. The script checks
the JSON report because an unreachable cover goal alone can leave Kani's
exit status at zero.

### Consequences

- On one development machine the clean check took about 18 seconds including
  downloads. With the tools and build cached, the median of five Cargo runs
  was 3 seconds. CI allows five minutes for the step.
- A toolchain or dependency update may require a new bundle and checksum.
  Recheck the report format and the boundary cases when updating Kani.
- Mutation grading skips only the proof module. Cargo-mutants otherwise
  generates mutations there that ordinary tests cannot see.
- The proof says nothing about larger snapshots, lock ordering, process
  identity, clock accuracy or the freshness of boat's counters. The ordinary
  tests still exercise the callers and what a refusal leaves on disk.

## Pros and cons of the other options

### Example tests alone

They cover the CLI and its status codes cheaply. The original tests missed
both overflow cases.

### The whole verdict

It would also check how the verdict combines the other gates. A local probe
spent 36 seconds in CBMC expanding formatting paths and reached about 2.8 GiB
of resident memory before we stopped it.
