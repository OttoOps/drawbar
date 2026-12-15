---
status: accepted
date: 2026-12-14
---

# Narrow the repository key's config digest and record config and upstream part ids

This supersedes the config-digest, upstream-key, and event-log `parts` rules of
[ADR 0037](0037-share-fetches-across-worktrees-under-a-repository-key.md). The
rest of ADR 0037 and [ADR 0038](0038-keep-the-fetch-lease-for-joining-worktrees.md)
stay as written.

## Context and problem statement

In [Under the wider key](../src/fetch-spacing.md#under-the-wider-key), 203
fetches seated under ADR 0037's repository key over 25 hours carried 187 keys
across 69 worktrees, and only 1 key spanned more than one worktree. No request
joined a running fetch. Of 192 pairs of consecutive repository-key fetches of
one repository in one drawbard run, 107 had every part the event log records
equal, namely `git`, `args`, `env` as the repository key holds it, `umask`, and
`wait`, yet their keys still differed because either the config digest or the
current branch's upstream differed. Nineteen of those 107 pairs came from the
same worktree.

Two gaps caused this. First, repository-key event-log records carried no part id
for the config digest or the upstream, so the log could not separate config
splits from upstream splits. Second, `config_digest` hashed every entry of
`git config --list`, including every branch's `branch.<name>.*` settings in the
common config, which agents rewrite whenever they create a branch, push one
with `-u`, or delete one. ADR 0037 also kept the current branch's upstream in
the repository key for every fetch, even when the command line names both a
remote and refspecs and `git fetch` ignores the current branch's tracking
config.

How should drawbard expose config and upstream splits in the event log and
narrow the repository key so unrelated branch settings and unused upstreams stop
splitting equivalent fetches?

## Decision drivers

- Keep ADR 0037's safety rule. No caller receives an answer or a `FETCH_HEAD`
  that its own `git fetch` could not have produced.
- Let the event log tell a config split from an upstream split while keeping
  config values, branch names, and remote names out of the log, as
  [ADR 0023](0023-record-lease-waits-and-drawbard-requests-in-a-private-event-log.md)
  and
  [ADR 0035](0035-record-key-part-ids-and-environment-names-in-drawbard-records.md)
  require.
- Keep equivalent fetches from two worktrees on branches with the same upstream
  sharing one repository key when another branch's config changes.
- Let worktrees on branches with different upstreams share a repository key
  when their command line makes `git fetch` ignore the current branch's
  upstream.
- Keep malformed branch config that makes `git fetch` fail from sharing with
  healthy worktrees.

## Considered options

1. Record keyed `config` and `upstream` ids in `parts` on repository-key
   records, leave well-formed other-branch and documented current-branch
   `branch.<name>.*` settings out of `config_digest`, and leave `upstream` out
   of the repository key when the command line names both a remote and at least
   one refspec.
2. Record the `config` and `upstream` part ids only, leaving the repository key
   unchanged until another measurement runs.
3. Drop `upstream` for every fetch that names a remote, even with no refspecs,
   or rewrite `FETCH_HEAD` per caller.
4. Drop every `branch.*` entry from `config_digest`, including malformed entries
   and unknown current-branch settings.

## Decision outcome

Chosen: option 1, because it gives the log visibility into both splits and
removes the branch-config and explicit-refspec splits while preserving exact
`FETCH_HEAD` and error behavior against Git 2.56.

### Event log part ids

- Every `scope: "repository"` record adds `config` and `upstream` to `parts`,
  beside ADR 0035's seven part ids, `git`, `cwd`, `cwd_id`, `args`, `env`,
  `umask`, and `wait`.
- Each id is 16 lowercase hex digits of HMAC-SHA-256 under drawbard's per-run
  secret in `src/daemon/key_id.rs`, prefixed with the length-delimited tag
  `config` or `upstream` so it never shares an encoding with any other id.
- `config` hashes the repository key's 32-byte narrowed `config_digest`.
- `upstream` hashes the repository key's `Option<Upstream>`, encoding `None`,
  when the command line names a remote and refspecs, with a `0` prefix, and
  `Some((remotes, merges))` with a `1` prefix followed by both length-delimited
  lists. A command that omits upstream from the key therefore carries a
  distinct `upstream` id from a command on a detached `HEAD` or an untracked
  branch, which encodes `Some(([], []))`.
- `scope: "worktree"` and `refused` records keep ADR 0035's seven `parts`
  unchanged. The record format stays `v` `1`.

### Narrowed config digest

Checked against Git 2.56's `handle_config` in `remote.c` and `builtin/fetch.c`,
and confirmed with real `git fetch` runs:

- `remote.c` parses every `branch.<name>.*` entry in config when loading
  remotes, rejecting an empty subsection such as `branch..remote` and any
  valueless `branch.<name>.remote`, `branch.<name>.merge`, or
  `branch.<name>.pushRemote` entry with exit code 128.
- Beyond those syntax checks, `git fetch` reads `branch.<name>.remote` and
  `branch.<name>.merge` only for the caller's current branch via
  `branch_get(NULL)`, and reads no `branch.<other>.*` setting for any other
  branch. It ignores `branch.<name>.pushRemote`, `branch.<name>.mergeOptions`,
  `branch.<name>.rebase`, `branch.<name>.description`, and
  `branch.<name>.deleteMerged` for every branch.

`config_digest` takes the caller's `HEAD` alongside `git config --list -z` in
`eligible()`, `confirm_config()`, and `snapshot()`:

- `branch.<name>.*` entries with a non-empty `<name>`, other than valueless
  `remote`, `merge`, or `pushremote`, are omitted for branches other than
  `HEAD`'s current branch. On a detached `HEAD`, all of those entries are
  omitted.
- Documented Git 2.56 `branch.<current>.*` entries, namely `remote`, `merge`,
  `pushremote`, `mergeoptions`, `rebase`, `description`, and `deletemerged`,
  are omitted, including valueless boolean entries such as `deletemerged` or
  `rebase`, except valueless `remote`, `merge`, or `pushremote`. `remote` and
  `merge` live in `RepoKey::upstream` whenever `git fetch` can read them, and
  `git fetch` ignores the rest.
- Any unknown `branch.<current>.<key>`, valued or valueless, stays in
  `config_digest`, hashed under a separate tag without the branch name in a
  separate ordered tail after the retained entries so two worktrees with the
  same setting match even when their branch sections sit at different positions
  in the config file, while a future Git fetch setting on one branch still
  splits the key.
- Top-level `branch.*` settings without a subsection, such as
  `branch.autoSetupMerge`, `branch.autoSetupRebase`, and `branch.sort`, and
  malformed `branch.<name>.*` entries, namely an empty `<name>` or a valueless
  `remote`, `merge`, or `pushremote`, stay in `config_digest` verbatim.
- When a negotiation option or config is active (`--negotiation-tip`,
  `--negotiation-restrict`, `--negotiation-include`,
  `remote.<name>.negotiationRestrict`, or `remote.<name>.negotiationInclude`),
  or when Git Trace2 config-parameter logging is active
  (`GIT_TRACE2_CONFIG_PARAMS` or `trace2.configParams`), `config_digest` keeps
  every `branch.<name>.*` entry verbatim because revision resolution such as
  `topic@{upstream}` and Trace2 stderr output can read other branches' config.

### Optional upstream for explicit remote and refspecs

Checked against Git 2.56's `get_ref_map` in `builtin/fetch.c` and confirmed
with real `git fetch` runs across worktrees tracking different remotes,
different branches, no upstream, and detached `HEAD`:

- When the command line omits refspecs, as in `git fetch`, `git fetch origin`,
  `git fetch --all`, and `git fetch --multiple`, including with
  `--no-write-fetch-head` or `--dry-run`, `git fetch` calls `branch_get(NULL)`
  to pick the default remote, add `branch.<current>.merge` refs when the fetched
  remote matches `branch.<current>.remote`, and mark matching lines for merge in
  `FETCH_HEAD`. Different upstreams produce different `FETCH_HEAD` merge markers
  and can fetch different refs when `remote.<name>.fetch` does not cover the
  tracked branch, so `upstream` stays in the repository key as `Some(upstream)`.
- When any negotiation-tip option or config is active (`--negotiation-tip`,
  `--negotiation-restrict`, `--negotiation-include`,
  `remote.<name>.negotiationRestrict`, or `remote.<name>.negotiationInclude`),
  Git resolves tip revisions such as `@{upstream}` independently of command-line
  refspecs, so `upstream` also stays in the repository key as `Some(upstream)`.
- Otherwise, when the command line names both a remote and at least one
  refspec, as in `git fetch origin main`, `git fetch --prune origin main`, or
  `git fetch --tags origin main`, `get_ref_map` takes the command-line refspecs
  path and never consults `branch_get(NULL)`. Passing `--multiple` leaves
  `refspecs` empty, so it keeps `Some(upstream)`. Positive command-line
  refspecs are marked for merge, tags are marked `not-for-merge`, and every
  worktree writes a byte-identical `FETCH_HEAD` regardless of its current branch
  or upstream. `RepoKey::upstream` is `None`, and `snapshot()` and
  `confirm_config()` skip upstream comparison for that key.

### Consequences

- Creating, pushing with `-u`, editing, or deleting another branch no longer
  changes `config_digest` for worktrees fetching under the repository key.
- Worktrees on different pushed branches running `git fetch origin main` now
  share one fetch and receive identical `FETCH_HEAD` files.
- Worktrees on different pushed branches running `git fetch` or
  `git fetch origin` without refspecs still fetch separately because their
  `FETCH_HEAD` merge markers differ, and the event log now shows equal
  `parts.config` and differing `parts.upstream`.
- A repository-key event-log record grows by two 16-hex-digit part ids, about
  60 bytes.
- If a future Git release makes `git fetch` read a `branch.<other>.*` setting
  for another branch, this decision needs to be updated to keep that key in
  `config_digest`. Unknown keys on the current branch and malformed entries are
  already kept.

## Pros and cons of the other options

### Record part ids only

- Good, because the repository key stays untouched until another day of logs is
  collected.
- Bad, because the 19 same-worktree splits in the measured log already show
  that unrelated `branch.<name>.*` churn splits `config_digest`, and waiting
  adds a full release-and-measure cycle before fixing a clear cause.

### Drop upstream for every fetch that names a remote, or rewrite FETCH_HEAD

- Good, because `git fetch origin` would share across worktrees on different
  pushed branches.
- Bad, because `git fetch origin` without refspecs writes different `FETCH_HEAD`
  merge markers per upstream and can fetch extra `branch.<current>.merge` refs
  outside `remote.origin.fetch`, so dropping `upstream` without rewriting
  `FETCH_HEAD` breaks `git merge FETCH_HEAD`.
- Bad, because rewriting `FETCH_HEAD` copies Git's merge-marker and ordering
  rules into drawbard, which ADR 0037 already rejected.

### Drop every branch.* entry unconditionally

- Good, because `config_digest` needs no `HEAD` argument and fewer branches.
- Bad, because `remote.c` fails `git fetch` with exit 128 on empty `branch..*`
  subsections and valueless `branch.<name>.{remote,merge,pushRemote}` keys, so
  dropping malformed entries would let a broken worktree adopt a healthy
  worktree's result.
- Bad, because an unknown `branch.<current>.<key>` added by a future Git
  release would be ignored silently.
