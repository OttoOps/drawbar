# 0003: TOML config file that fails open to the defaults

- Status: Accepted
- Date: 2026-12-01

## Context

Scoped `fsmonitor` and the per-repo lease (ADR 0001) need a handful of user
settings: the `fsmonitor` mode, its tracked-file threshold, per-repo include
and exclude lists, the lease timeout, and whether to suppress auto-GC. The
shim may read them on every `git` call, so loading them has to cost
microseconds, and a broken config file can never be the reason an agent's
`git` call fails.

The crate had no dependencies until now, and a hand-written parser for a
small TOML subset would keep it that way. Users write this file by hand,
though, and a subset parser would accept and reject different files than
every other TOML tool they use, around quoting, escapes, multi-line arrays,
inline tables and dotted keys.

## Decision

1. **Parse with the `toml` crate and walk the table by hand.** `drawbar`
   builds `toml` with `default-features = false` and only `std`, `parse` and
   `serde` enabled. That parses full TOML 1.1 into a `toml::Table` and pulls
   in `serde_core` without derive macros or a serializer. `drawbar` reads
   each key out of the table itself, so every error names the key and the
   bad value.
2. **Read one file, once, with a size cap.** The file is
   `$XDG_CONFIG_HOME/drawbar/config.toml`, else
   `~/.config/drawbar/config.toml`, and a missing file costs one failed
   `open`. `drawbar` rejects a file over 64 KiB before parsing it. Loading
   never writes a file and never spawns a process.
3. **Fail open to the full set of defaults.** When the file cannot be read,
   is not UTF-8, is not valid TOML, or holds an invalid value or an unknown
   key, `drawbar` ignores the whole file and prints one `drawbar:` line on
   stderr that names the file, the problem and the fix. It never applies the
   valid half of a broken file, because a partly applied config is harder to
   reason about than either the file or the defaults.
4. **Reject unknown keys.** Otherwise `drawbar` would ignore a misspelled
   key such as `fsmonitor.min_tracked_file` without a word, and the user
   would be left wondering why the setting did nothing.

## Consequences

- Loading a typical config takes about 7.5 µs in a release build, and about
  1 µs when the file is absent, measured on one workstation.
- Every `git` call prints the warning until the file is fixed. That is noisy
  on purpose, since a config that was silently ignored would turn
  `fsmonitor` back on for repositories the user had excluded.
- A config written for a newer `drawbar`, with a key this version does not
  know, falls back to the defaults with a warning. That is acceptable before
  1.0, and the point to revisit it is when the config keys are declared
  stable.
