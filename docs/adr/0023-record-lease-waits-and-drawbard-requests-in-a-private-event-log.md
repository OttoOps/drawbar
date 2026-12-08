---
status: accepted
date: 2026-12-08
---

# Record lease waits and drawbard requests in a private, bounded event log

## Context and problem statement

drawbar cannot show what it saves. drawbard's journal holds only its start and
stop lines, and the shim records nothing about lease waits, so the share of
fetches drawbard coalesces, the lease wait at the 95th percentile, and whether
`drawbard.coalesce_ttl_secs = 0` is the right default are unknown (issue #96).
`drawbar status` is to report those numbers, so something has to record them
first.

Where do the shim and drawbard record what they do, in what format, without
slowing git or exposing anything a git call carries?

## Decision drivers

- A git call through the shim is never slower or less reliable for the record:
  `drawbar bench` stays within noise, and a write that fails changes nothing.
- No record carries a credential, an environment value or file contents. A
  `git fetch` argument can be a URL with a token in it.
- The log is private to the user and bounded in size.
- `drawbar status` can compute fetches run against requests served, and lease
  wait percentiles over the last day, from the log alone.
- No new dependency and no new process.

## Considered options

1. An append-only JSONL file in the user's XDG state directory, written by the
   shim only after a slow lease wait and by drawbard once per answered request,
   rotated at a fixed size.
2. Counters kept in drawbard's memory and served over its socket.
3. Lines in drawbard's systemd journal.

## Decision outcome

Chosen: option 1, because it is the only one that records the shim's own lease
waits, survives a drawbard restart, and works without systemd, in the format
cargo-lane already uses for `decisions.jsonl`.

- The log is `$XDG_STATE_HOME/drawbar/events.jsonl`, else
  `~/.local/state/drawbar/events.jsonl`. With neither an absolute path, nothing
  is written.
- Each record is one JSON object on one line, with `t` (Unix seconds when it is written), `v`
  (format `1`), `src` (`shim` or `drawbard`), `pid` and `event`. `src/events.rs`
  writes it with one `write` to a file opened `O_APPEND`, so concurrent writers
  do not interleave lines.
- The shim writes a `lease` record only when its lease wait lasts
  `lease::SLOW_WAIT` (100 ms) or more, or ends without the lease (exit 75). A
  fast wait costs one clock read and writes nothing. The record names the
  repository's common directory and the subcommand name, and the name is
  logged as `other` unless it is a short run of letters, digits, `-` and `_`.
  The shim writes it after git exits and the lease is released, or before it
  exits 75, never while it holds the lease.
- drawbard writes one record per request after it has written the answer:
  `fetch`, `joined`, `reused` or `lease` for a request it served, `refused` or
  `fallback` for one it did not. A served request whose answer could not be
  written is a `fallback`, and a `fallback` for which drawbard ran git carries
  that fetch's timing, so fetches run are `fetch` records plus `fallback`
  records with `ms`. Its `status` and `doctor` probe, and a connection that
  closes before a whole request arrives, are not recorded.
- A `reason` is a fixed name, such as `cwd-not-private`, never drawbard's
  message to the caller, which can name the caller's directories.
- The directory, each missing directory above it, and the file are set to
  exactly `0700` and `0600` as they are made and whenever they are found
  otherwise, a file before it is opened, so no umask leaves one the user
  cannot use. The writer never changes the process umask, which drawbard holds
  a lock around for every git it starts. A link, a file with more than one hard
  link, or one owned by another user, is not written to. Before it makes or
  changes anything, the writer checks every directory above the log with the
  same rule as drawbard's socket directory: none may belong to another user, or
  be writable by others without the sticky bit, so no one else can replace a
  path between the check and the change.
- At 4 MiB the file is renamed to `events.jsonl.1`, replacing the previous one,
  under a non-blocking `flock` so only one writer rotates it. A record that
  finds the file full and cannot rotate it is dropped.
- Each record is one `write`. One cut short is ended with a newline when that
  still fits, so readers skip lines that are not JSON.
- Every error is ignored.

### Consequences

- PR 2 of #96 can read both files and count `fetch` against all served
  records, and take percentiles of `lease_wait_ms` and `wait_ms`.
- The shim's `lease` records cover only waits of 100 ms or more and failed
  waits, so lease wait percentiles from the shim describe contended waits, not
  all leased commands. drawbard records its lease wait on every fetch.
- A busy swarm fills 4 MiB in days, not weeks, so the log holds roughly the
  recent past. Revisit the size if `drawbar status` needs a longer window.
- Record fields are a contract once `drawbar status` reads them: a change that
  breaks a reader bumps `v`.

## Pros and cons of the other options

### Counters in drawbard's memory

- Good, because nothing touches the disk.
- Bad, because the shim's lease waits outside drawbard, the larger share of
  leased commands, would go unrecorded.
- Bad, because a restart, such as `drawbar update`, would reset the counts, and
  percentiles would need a histogram kept in the daemon.

### drawbard's systemd journal

- Good, because journald already bounds and rotates it.
- Bad, because the shim is not a service and has no journal of its own.
- Bad, because it does not exist without systemd, as on macOS, and `drawbar
  status` would have to parse `journalctl` output.
