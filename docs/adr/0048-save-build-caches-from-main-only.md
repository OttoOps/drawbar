---
status: accepted
date: 2026-12-21
---

# Save build caches from main only, and build releases without one

## Context and problem statement

On 2026-12-21 the repository held 346 Actions caches, 10.8 GB in all. GitHub
evicts a repository's least recently used caches above 10 GB, so the ones pull
requests need compete with ones nothing reads. GitHub lets a run restore caches
saved on its own ref, its base branch or the default branch, and
`release.yml` never runs on `main`. So:

- Each tag saved six build caches (about 200 MB) that only a re-run of the same
  tag could read: 178 caches in all, about 5.8 GB. One of the last 58 successful
  tag runs, a re-run of v0.1.0, restored any.
- A pull request could save four Linux build caches or six with macOS
  included (about 200 MB for all six). Only later runs of the same pull
  request could read them. Pure version bumps skipped the build entirely.
- Each pull request that ran `check (macos-15)` saved a macOS cache (about 35
  MB), because `ci` runs on Linux only on `main`.

Medians of the restore, build and save steps, from the last 60 successful runs
of each workflow:

| Job | With a cache | Without |
|---|---|---|
| `build` in `release.yml`, by target | 23-29 s | 27-42 s |
| `check (macos-15)`, restore and all cargo steps | 196 s | 189 s |

## Considered options

1. Keep saving from every ref.
2. Save from `main` only, and add a `main` run of the release build to fill its
   caches.
3. Save from `main` only, and build releases without a cache.

## Decision outcome

Chosen: option 3. A tag's first run never restored a build cache, so it loses
nothing. Option 2 costs six builds per push to `main` to save each later build
3-13 s.

- `ci.yml` saves the `platform` cache when the ref is `refs/heads/main`. Pull
  requests restore it.
- `release.yml` has no `rust-cache` step.
- `mutants-nightly.yml` is unchanged. Its scheduled runs save one cache from
  `main`. A run started by hand on another ref still saves one there.

### Consequences

- Good: `ci.yml` and `release.yml` add no build caches from tags or pull requests.
- Good: a release binary holds only what its own run compiled.
- Bad: a second run of `release.yml` on one pull request or tag builds its
  dependencies again, 3-13 s per job.
- Bad: a pull request that changes `Cargo.lock`, or runs after a new stable
  Rust and before the next push to `main`, rebuilds the affected dependencies
  on every run.
