# 0007: Build Git from a verified tarball, staged and guarded

- Status: Accepted
- Date: 2026-12-02

## Context

The shim scopes `fsmonitor` to a real git of 2.55 or newer, and most
distributions ship an older one. `drawbar build-git` builds a newer Git into
`~/.local/opt/git-<version>`, where the shim's resolver can find it. Four
things can go wrong on a shared workstation:

- A corrupted or tampered tarball builds and installs without complaint.
- An unbounded `make -j` on a machine that already runs agents and inference
  servers exhausts memory and takes the machine down.
- A git built with `NO_CURL` in the environment or a `config.mak` has no
  `git-remote-https`, so every HTTPS fetch fails later and far from the
  cause.
- A build that fails halfway leaves a broken tree at the path the resolver
  looks at.

## Decision

1. **Pin digests in the binary.** `PINNED` in `src/build_git.rs` holds the
   SHA-256 of each supported tarball, copied from kernel.org's signed
   `sha256sums.asc`. A version or tarball with no pinned digest builds only
   when `--sha256` supplies one. drawbar does not fetch the checksum file at
   build time, because a digest fetched from the same mirror as the tarball
   proves nothing about the tarball.
2. **Hash the bytes that are unpacked.** The download, or a copy of
   `--tarball`, lands in a scratch directory under the cache dir. drawbar
   hashes that copy and unpacks the same copy, so a file that changes after
   it is checked never reaches `tar`. A mismatch stops the build before
   anything is unpacked.
3. **Download with `curl` and unpack with `tar`.** Both are already on any
   machine that builds Git. drawbar adds the `sha2` crate for hashing and no
   HTTP or archive crates.
4. **Bound the build.** `make` runs with `-j4` by default, set by `--jobs`.
   Before any download or build, drawbar reads `MemAvailable` from
   `/proc/meminfo` and refuses to start below 4 GiB, set by
   `--min-free-ram`. `--min-free-ram 0` skips the check where `/proc` does
   not exist.
5. **Build without optional dependencies.** Every `make` call passes
   `NO_TCLTK=YesPlease` and `NO_GETTEXT=YesPlease`, so the build needs neither
   Tcl nor `msgfmt`. Agents need neither `gitk` nor translated messages.
6. **Stage, verify, then rename.** `make install` runs with `DESTDIR` set to a
   staging directory next to the destination, with `prefix` set to the final
   path so the installed git finds its own helpers. drawbar checks that
   `libexec/git-core` holds `git-remote-https` and `git-fsmonitor--daemon`,
   then renames the staged tree onto `~/.local/opt/git-<version>`. A build
   that lacks a helper, or fails at any step, removes its scratch and staging
   directories and leaves the destination untouched.
7. **Never overwrite.** drawbar refuses to build when the destination exists.
   The user removes it to rebuild.
8. **Let tests replace `make`.** `DRAWBAR_MAKE` names the make program. Tests
   point it at a script that records its arguments and fakes the install, so
   the suite never downloads or compiles Git.

## Consequences

- Each new Git release needs a code change to pin its digest. Until then,
  `--sha256` builds it.
- The memory floor is checked once, at the start. A build that other
  processes squeeze later can still run short. `--jobs` bounds what the build
  itself uses.
- The build needs the usual Git build dependencies: a C compiler, `make`, and
  the zlib, OpenSSL and libcurl headers. Without the libcurl headers, `make`
  stops with the compiler's error before the helper check runs.
- `--sha256` is a trust decision the user makes. drawbar checks the tarball
  against it and nothing else.
