---
status: accepted
date: 2026-12-22
---

# Speed up release builds by dropping ThinLTO, apt-get, and serial release hops

## Context and problem statement

After ADR 0050 moved macOS compilation onto Linux ARM runners, the four tag
releases `v0.35.0` through `v0.36.2` still took 179 s to 289 s end to end
(201.5 s median, 217.8 s mean). Measuring every job and step in those runs
showed four causes:

1. **Linux `apt-get` installs (8-41 s per Linux job).** `release.yml` ran
   `sudo apt-get update && sudo apt-get install -y mold [musl-tools]` on all
   four Linux targets, stalling for 41 s on `v0.36.1` when the Ubuntu mirror
   slowed down. `ci.yml` already installs `mold` in ~1 s via pinned
   `rui314/setup-mold`, and every crate in `Cargo.lock` is pure Rust, so rustc's
   bundled musl CRT objects link statically with `mold` without `musl-tools`.
2. **Cross-crate ThinLTO in `[profile.dist]`.** Profiling on four local cores
   (`taskset -c 0-3`, cold, `RUSTC_WRAPPER=""`, `mold`) showed baseline
   `lto = "thin", codegen-units = 4` took 19.51 s (4.68 s deps, 7.73 s
   `libdrawbar`, 7.42 s `bin drawbar`, with `-Ztime-passes` reporting 7.87 s
   in `LLVM_thinlto` alone).
3. **One combined `build` matrix blocking `sign-macos`.** `sign-macos` waited
   for all six targets, including `x86_64-unknown-linux-gnu` (40-58 s build
   plus up to 41 s `apt-get`), even though it only signs the two
   `ubuntu-24.04-arm` macOS archives.
4. **Four serial post-build hops and a second macOS runner.** After
   `sign-macos` finished, a tag release still queued and ran `checksums`
   (13.5 s median), `install (ubuntu-latest)` (27 s), a second `macos-15`
   runner for `install (macos-15)` (17.5 s median, 90 s on `v0.36.0` after an
   81 s macOS runner wait), `attest` (22.5 s), and `publish` (17 s) - 61 s to
   146 s of serial work after signing was already done.

How can a tag release finish in roughly half the time without giving up
hermetic cache-free release builds (ADR 0048), shim latency, Apple signing and
notarization, build attestations, or any install check?

## Decision drivers

- Cut end-to-end tag release time toward 50% (around 100 s) without dropping
  any check, signature verification, or platform target.
- Keep `release.yml` free of `rust-cache` (ADR 0048).
- Do not regress `git` shim latency or inflate archive size.
- Keep signing secrets isolated: delete the temporary keychain and key files
  before executing the built binary or running the install smoke test.

## Considered options

1. Replace `apt-get` with pinned `rui314/setup-mold`, switch `[profile.dist]`
   to a hybrid no-LTO profile, split Linux and macOS builds, run the Linux
   install check in parallel with signing, run the tag macOS install check at
   the end of `sign-macos` after deleting the signing keychain, and write
   `SHA256SUMS` + attest + publish in `publish`.
2. Optimize only `Cargo.toml` and `setup-mold`, leaving the serial post-build
   pipeline unchanged.
3. Add `Swatinem/rust-cache` to `release.yml` warmed from `main` (reversing
   ADR 0048).

## Decision outcome

Chosen: option 1.

- **Hybrid `[profile.dist]` in `Cargo.toml`.** Set `opt-level = "s"`,
  `strip = true`, `lto = "off"`, `codegen-units = 16`, with
  `[profile.dist.package."*"] opt-level = 3` so dependencies (`rustix`,
  `serde_json`, `sha2`, `toml`, `memchr`) keep `-O3`. On four local cores,
  cold build time drops from 19.51 s to 15.59 s (-20%; uncontended 12.89 s),
  the binary shrinks from 4.02 MB to 3.94 MB, and the gzipped binary shrinks
  from 1.79 MB to 1.62 MB (-9.5%). Rotated 100-run shim benchmarks show no
  latency regression (`git --version` 1.61 ms vs 1.62 ms; `git status
  --porcelain` 3.35 ms median / 7.43 ms p95 vs 3.40 ms / 8.22 ms). `panic =
  "unwind"` is kept so `drawbard` worker threads and `Drop` guards remain
  isolated on panic (`panic = "abort"` saved only 0.5 s).
- **Linux build tools.** `build-linux` installs `mold` via pinned
  `rui314/setup-mold@339e96b4ff1f3bd865856ba4cbbe8818a7acb038` (`make-default:
  false`), matching `ci.yml`, with no `apt-get` and no `musl-tools`. Every
  Linux target still checks `readelf -p .comment "$BIN" | grep -q 'mold '`.
- **Split `build-linux` and `build-macos`.** `sign-macos` depends only on
  `[version, build-macos]`, starting as soon as the two ARM-built macOS
  archives finish.
- **Parallel Linux install and single-Mac tag sign+install.** Shared install
  checks live in `.github/actions/install-smoke`. `install-linux` depends on
  `[version, build-linux]` and runs in parallel with `sign-macos`. On `v*`
  tags, `sign-macos` deletes the temporary keychain and `.p12`/`.p8` files
  (`if: always()`) *before* running the quarantined binary, repackaging and
  uploading both signed archives in one artifact, sparse-checking out the
  installer scripts, and running `install-smoke` with `is-tag: "true"` (which
  enforces `Developer ID Application` and `spctl`). On pull requests,
  `install-macos` still runs on its own `macos-15` runner without touching the
  `release` environment.
- **Combined `publish` on tags.** `publish` (`needs: [version, build-linux,
  build-macos, install-linux, sign-macos]`, `if: startsWith(github.ref,
  'refs/tags/v')`) downloads all six archives, fails closed unless all six
  expected filenames are present with no extras, writes and checks
  `SHA256SUMS`, uploads `SHA256SUMS`, runs `actions/attest-build-provenance@v4`
  against `dist/SHA256SUMS`, and creates the GitHub Release.

### Consequences

- Good: tag releases drop from four serial post-build hops to one, use one
  `macos-15` runner instead of two, avoid Ubuntu mirror stalls, and ship
  ~9.5% smaller `.tar.gz` archives.
- Good: `sign-macos` now deletes the temporary keychain before executing the
  quarantined binary, tightening credential hygiene.
- Good: ADR 0048 stays intact - release builds remain hermetic and add no
  Actions cache pressure.
- Bad: if a future dependency adds C code compiled for `*-linux-musl`, the
  musl build in `release.yml` will fail on that PR until `musl-tools` is
  restored for it.
- Bad: `install-linux` and `install-macos` verify against a single-target
  `SHA256SUMS` generated from the archive under test, while `publish` verifies
  the combined six-archive `SHA256SUMS` with `sha256sum -c` before attesting
  and publishing.

## Pros and cons of the other options

### Option 2: optimize only the compiler profile and `setup-mold`

- Good: smaller workflow diff.
- Bad: leaves 61-146 s of serial post-build hops and the second `macos-15`
  runner wait untouched, capping overall speedup near 15-20%.

### Option 3: add `Swatinem/rust-cache` to `release.yml`

- Good: saves ~4-10 s of dependency compilation per target.
- Bad: reverses ADR 0048, requires six extra builds on every push to `main` to
  warm tag caches, and breaks the property that a release binary holds only
  what its own run compiled.
