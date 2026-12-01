# Contributing to drawbar

Bug reports, fixes, tests, documentation, and platform ports are welcome.
`drawbar` is pre-1.0, so CLI flags, config keys, and daemon protocols may still
evolve.

Participation follows the [Code of Conduct](CODE_OF_CONDUCT.md). Report
suspected vulnerabilities through the private route in the
[security policy](SECURITY.md).

## Contributor signoff

Every human author, the maintainer included, must certify their contributions
under the [Developer Certificate of Origin 1.1](https://developercertificate.org/).
Read it before adding a `Signed-off-by` trailer to each commit you author:

```sh
git commit -s -m "fix: describe the change" --trailer "Github-Issue:#123"
```

Leave out the issue trailer when no issue applies.

**Your identity.** `-s` records your name and email from Git configuration, so
check that they identify you before committing. A DCO signoff is a rights
attestation separate from a cryptographic commit signature.

**AI-assisted contributions.** A human must review the result, its sources and
licenses, and their own authority to submit it, then authorize their own
signoff. A tool must not add someone else's certification without that
authorization.

**Fixing a missing signoff.**

```sh
git commit --amend --no-edit --signoff
git push --force-with-lease
```

**Before merge.** The `DCO` check must pass alongside `check`. Every human
commit in the PR must carry a `Signed-off-by` matching its author's email; bot
commits are exempt.

## How changes land

Pull requests merge with **Rebase and merge**: commits replay linearly onto
`main` with no merge commit. Each commit should stand on its own:

- a Conventional Commit subject (50-char limit, imperative mood),
- a DCO signoff (`-s`),
- a passing build and test suite.

Squash fixup commits before review ends.

## Local checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
```

## Architecture decisions (ADRs)

Record settled, non-obvious architecture choices as MADR ADRs under `docs/adr/`
and index them in `docs/adr/README.md`. Accepted ADRs are immutable - supersede,
never edit.

## Publication checks

Keep these out of code, fixtures, docs, and issue text:

- secrets, tokens, and credentials,
- machine-specific absolute paths,
- personal data or private email addresses,
- private repository names.

Test fixtures use made-up names such as `acme/widgets`.

## Find or propose work

Search [existing issues](https://github.com/OttoOps/drawbar/issues) before
opening one. Issues use the `## Flow` metadata block (`Parent`, `Blocked by`,
`Track`, `Priority`, `Touches`) so automated workflow tools can read the
dependency graph.
