# Contributing

Bug reports, fixes, tests, documentation and platform ports are welcome.
drawbar is pre-1.0, so CLI flags, config keys and daemon protocols may still
evolve. Start with the
[contribution guide](https://github.com/OttoOps/drawbar/blob/main/.github/CONTRIBUTING.md).
It covers the DCO signoff every commit carries (`git commit -s`), how pull
requests merge, and what stays out of code, fixtures and docs.

Report vulnerabilities privately through the
[security policy](https://github.com/OttoOps/drawbar/blob/main/.github/SECURITY.md).
Participation follows the
[Code of Conduct](https://github.com/OttoOps/drawbar/blob/main/.github/CODE_OF_CONDUCT.md).
The code is under the
[Apache 2.0 license](https://github.com/OttoOps/drawbar/blob/main/LICENSE).

## Checks

Run the checks CI runs, from the repository root:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo build --locked
```

CI runs the Rust checks on x86_64 and arm64 Linux and adds macOS for
platform-sensitive changes. Documentation-only pull requests and pure release
bumps skip them.

## Pool start budget

On x86_64 Linux, run the same proof check as CI from the repository root.

```bash
tests/kani.sh
```

You need rustup with its Cargo proxy on `PATH`, Bash, curl, tar, sha256sum and
jq. Allow about 2 GiB of temporary space and network access. The script checks
the Kani 0.68.0 archive (CBMC 6.11.0) against its pinned SHA-256, installs the
matching `nightly-2026-08-21` and fetches the locked dependencies. It uses a private
directory under `TMPDIR` (default `/var/tmp`) and removes it on exit. Normal
builds and tests stay on their usual toolchain.

The check requires both proofs to pass and all seven boundary cases to be
reachable. The [harnesses](https://github.com/OttoOps/drawbar/blob/main/src/pool/budget/proofs.rs)
compare the production code with sums computed in `u128`.

- A request fits exactly when its count, the starts already in flight and the
  reserve together fit the daily balance. All four inputs range over every
  `u64` value. The CLI separately requires a positive count.
- For two live records and two completed records, the pool charges all live
  starts and those completed at or after the limits read began. Counts and
  timestamps span all of `u64`. The reported total caps at `u64::MAX`.
  This proof uses an unwind bound of 3 with unwinding checks enabled.

The proofs cover arithmetic on a snapshot. They do not establish that locks,
clocks, process liveness or boat supplied the right snapshot, or cover arbitrary
list lengths. Run `cargo test --locked --test pool` for the CLI and fake boat.

The x86_64 Linux job runs the proof step on pushes to `main` and on pull
requests and merge groups that touch the pool, its config, the library root,
the Cargo files, the proof script or the CI workflow. It has a five-minute
timeout. See [ADR 0046](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0046-prove-the-pool-start-budget-with-kani.md)
for the cost and scope.

## Commits and pull requests

Pull requests merge with **Rebase and merge**, so each commit stands on its
own:

- a Conventional Commit subject, 50 characters at most, in the imperative mood,
- a DCO signoff (`git commit -s`),
- a passing build and test suite.

Squash fixup commits before review ends. The `DCO` check must pass alongside
`check`.

## Architecture decisions

Record settled, non-obvious architecture choices as MADR ADRs under
`docs/adr/` and index them in `docs/adr/README.md`. Accepted ADRs are
immutable: supersede, never edit. The existing ones are listed under
[Architecture decisions](adr.md).

## This site

`docs/build.sh` builds the site into `docs/book/` with mdBook 0.5.4. CI builds
it on every pull request, checks its links with lychee, and deploys it to
GitHub Pages from `main`. The pages are Markdown under `docs/src/`, and
`docs/src/SUMMARY.md` lists them in order. To build locally, install
[mdBook](https://rust-lang.github.io/mdBook/) and run:

```bash
docs/build.sh
```

Point `MDBOOK` at an `mdbook` binary that is not on `PATH`.
