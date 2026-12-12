# Measuring repeat fetches

`drawbard.coalesce_ttl_secs` lets a successful fetch answer equivalent requests
that arrive within that many seconds after it finished. This page records how
far apart repeat fetches landed on one busy day, which is what the
recommendation in [Running drawbard](drawbard.md#choosing-coalesce_ttl_secs)
rests on.

## The day measured

The log comes from one Linux desktop where agent swarms worked in linked
worktrees of six repositories. The window runs from 2026-12-09T01:24:25Z, when
drawbard first wrote a `key`, to 2026-12-10T01:30:44Z, about 24 hours. It holds
1025 drawbard records: 898 `fetch`, 2 `joined` and 125 `refused`, with no
`reused` record because `coalesce_ttl_secs` was `0`. drawbard ran as 6
processes in the window, since each update restarted it, and no fetch had more
than 2 waiters. 896 fetches exited `0` and 2 exited `128`. git ran for a median
of 554 ms and a p95 of 1035 ms, 512 s in all.

| Repository | Fetches | Distinct keys |
| --- | --- | --- |
| A | 367 | 367 |
| B | 349 | 336 |
| C | 84 | 84 |
| D | 52 | 51 |
| E | 45 | 39 |
| F | 1 | 1 |

Keys are counted per drawbard process, since a `key` matches only within one
run.

## Method

A `fetch` record's `t` is when drawbard wrote the record, after it answered the
caller, so it marks the end of the fetch. The fetch started at
`t - (ms + lease_wait_ms) / 1000`. `t` is cut to whole seconds, which makes
each gap below uncertain by about one second. The log also leaves out the git
queries drawbard runs before the lease wait and around the fetch, and the time
it takes to write the answer, so each gap is off by that time as well. Those
are a few short git commands per fetch, which the log does not time.

For each fetch, the gap is its start minus the end of the most recent fetch in
the same group that had finished by then. A fetch that started while another
fetch of its group was still running is counted as in flight, since it could
have joined that fetch, and has no gap. Only a successful fetch can answer
later requests, so a gap counts only when that earlier fetch exited `0`. A
fetch is within N seconds when its gap is under N, the test drawbard applies
with `coalesce_ttl_secs = N`. Two groupings:

- **(a) Same drawbard process and `key`.** These are the fetches a TTL could
  have answered under today's key, at most: drawbard also reuses a result only
  while the repository is as the fetch left it, below, and the log does not
  record that check.
- **(b) Same repository.** These are the fetches any key that ignores
  everything but the repository could have answered. This is a broad upper
  bound, below.

Some fetches came in polling runs: six or more fetches in a row in one
repository, each starting 25 to 40 s after the one before. 321 fetches were in
such runs, 212 of them in repository A, and none of those runs repeated a key.
The tables count them on their own rows, since a poller's own repeats would
inflate the shares.

## Results

| Grouping | Fetches | In flight | Within 5 s | Within 15 s | Within 30 s | git time within 30 s |
| --- | --- | --- | --- | --- | --- | --- |
| (a) all | 898 | 0 | 1 (0.1%) | 4 (0.4%) | 8 (0.9%) | 4 s |
| (a) polling runs | 321 | 0 | 0 | 0 | 1 (0.3%) | 0 s |
| (a) the rest | 577 | 0 | 1 (0.2%) | 4 (0.7%) | 7 (1.2%) | 4 s |
| (b) all | 898 | 20 (2.2%) | 30 (3.3%) | 56 (6.2%) | 289 (32.2%) | 150 s |
| (b) polling runs | 321 | 0 | 2 (0.6%) | 3 (0.9%) | 114 (35.5%) | 62 s |
| (b) the rest | 577 | 20 (3.5%) | 28 (4.9%) | 53 (9.2%) | 175 (30.3%) | 88 s |

Under today's key, a 30 s TTL would have answered at most 8 of 898 fetches and
saved at most about 4 s of git in a day. Two of those 8 had another fetch of
the same repository in between, from the same drawbard process, which could
have ended the reuse. Each repository fetched with a new key almost every
time. The key holds the git binary, the arguments, the working directory and
its identity, the environment, the umask and the lease wait, so any of them
could differ between two requests of one repository. That day's log cannot say
which, because the `key` is a keyed hash. A later log can:
[Which key parts split equivalent fetches](#which-key-parts-split-equivalent-fetches),
below.

Grouped by repository, the share within 30 s is 32%, and it jumps between 15 s
and 30 s because so many repeats came 25 to 30 s apart, in the polling runs
and in shorter stretches of the same cadence outside them. A TTL near 30 s
would sit right on that cadence, so a small change in the polling interval
would move the result a lot.

The repository grouping overstates what a wider key could save. It puts
together requests that differ in any part of the key, including arguments a
fetch has to honour. drawbard also reuses a result only while the requester's
config, current branch and `FETCH_HEAD` are as the fetch left them, and
`FETCH_HEAD` is per worktree, so a fetch from one worktree never passes that
check for another.
[#143](https://github.com/OttoOps/drawbar/issues/143) tracks a key that shares
fetches across the worktrees of a clone.

## Refused requests

All 178 `refused` records in the log, 125 of them in the window, give
`cwd-not-private`: 14.6% of the 1221 requests in the whole log, 12.2% in the
window. Each of those callers fell back to the shim, which fetches as it would
with no daemon, normally under its own lease, so none of them could join or
reuse anything. On this desktop, agent shells run with umask
`0002`, so the worktrees they create are group-writable, and drawbard's
working-directory check refuses a directory its group can write to even when
the group holds no other user. The `cwd-not-private` reason carries no path, so
the log alone does not confirm that every refusal came from such a worktree.
Since
[ADR 0036](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0036-serve-working-directories-only-my-private-group-can-write.md),
drawbard serves a worktree that only your private group can write to.

## Which key parts split equivalent fetches

Since
[ADR 0035](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0035-record-key-part-ids-and-environment-names-in-drawbard-records.md),
each drawbard record also carries an id of each part of its key and of each
environment variable in it, as [Key fields](drawbard.md#key-fields)
describes. This section reads those ids from a
later log of the same desktop to find which parts of the key kept fetches of
one repository apart.

### The log read

The window runs from 2026-12-10T06:00:39Z, the first record with key fields,
to 2026-12-12T13:55:25Z, about 56 hours. It holds 985 drawbard records with
key fields: 956 `fetch`, 28 `refused` and 1 `joined`, with
`coalesce_ttl_secs` at `0`. 953 fetches exited `0` and 3 exited `128`. git ran
for a median of 520 ms, 542 s in all. drawbard ran as 3 processes: two short
ones on 2026-12-10, with 111 and 23 records, then one for the rest of the
window. The fetches came from 14 repositories.

### How the parts were compared

An id matches only within one drawbard process, so the fetches are grouped by
process and repository: 21 groups. Within each group the analysis counts the
distinct ids of each part of the key, and for each environment variable, the
groups in which its id differs or the variable is missing from some fetches.
It also compares each fetch with the one before it in its group, 935 pairs,
and notes which parts and which variables differ. The ids say only whether two
values were equal, never what they were, so nothing below names a value, a
path or a repository; letters name repositories within this section only.

### Results by part

| Part | Groups where it varies | Distinct ids, summed over the groups |
| --- | --- | --- |
| `git` | 0 | 21 |
| `cwd` | 8 | 90 |
| `cwd_id` | 8 | 90 |
| `args` | 15 | 80 |
| `env` | 17 | 876 |
| `umask` | 0 | 21 |
| `wait` | 0 | 21 |
| whole `key` | 18 | 888 |

The eight largest groups, which hold 915 of the 956 fetches:

| Repository | Process | Fetches | Keys | `cwd` | `args` | `env` |
| --- | --- | --- | --- | --- | --- | --- |
| A | 3 | 445 | 414 | 44 | 18 | 408 |
| B | 3 | 188 | 188 | 1 | 2 | 188 |
| C | 3 | 168 | 144 | 19 | 12 | 141 |
| A | 1 | 66 | 60 | 1 | 5 | 60 |
| A | 2 | 18 | 18 | 2 | 4 | 18 |
| D | 3 | 12 | 12 | 3 | 6 | 12 |
| B | 1 | 10 | 10 | 1 | 1 | 10 |
| E | 3 | 8 | 6 | 3 | 6 | 6 |

Dropping parts from the key, the fetches would have carried this many keys:

| Key without | Keys |
| --- | --- |
| nothing | 888 |
| `cwd` and `cwd_id` | 886 |
| `env` | 168 |
| `cwd`, `cwd_id` and `env` | 80 |
| `cwd`, `cwd_id`, `env` and `args` | 21 |

The parts that differ between each fetch and the one before it in its group:

| Parts that differ | Pairs |
| --- | --- |
| `env` | 462 |
| `args`, `env` | 182 |
| `cwd`, `cwd_id`, `args`, `env` | 176 |
| `cwd`, `cwd_id`, `env` | 88 |
| `args` | 5 |
| `cwd`, `cwd_id` | 2 |
| none | 20 |

The environment is what splits equivalent fetches. It differs in 908 of the
935 pairs, and alone in 462 of them. Dropping the working directory alone
would have merged 2 of 888 keys, since nearly every pair of fetches from two
worktrees also differed in the environment. The working directory differs in
266 pairs, all but 2 of them along with the environment, so it is the second
part to drop. The arguments differ in 15 groups and 363 pairs, and the key has
to keep them: they name the remote, the refspecs and the flags. The git
binary, the umask and the lease wait never differed within a group.

### Results by environment variable

The fetches carried 180 variable names, 66 to 106 per fetch, all of them plain
identifiers. Grouped by why they differ:

- **`GIT_OBJECT_DIRECTORY`.** 577 fetches, 60% of the log and 311 s of its git
  time, came from one caller that sets `GIT_OBJECT_DIRECTORY` and
  `GIT_ALTERNATE_OBJECT_DIRECTORIES`. `GIT_OBJECT_DIRECTORY` had a different
  value in every one of them: 577 ids for 577 fetches. It differs in 654 of
  the 935 pairs. It points git at the directory it writes new objects to, so
  no key can share those fetches.
- **Session and process ids.** `INVOCATION_ID` differs in 14 of the 21
  groups. One agent harness sets 17 `CLAUDE*` variables, among them its
  process id, session id, task list id and a messaging socket and token, which
  differ in up to 13 groups; others set `T3CODE_THREAD_ID`,
  `IMPECCABLE_SESSION_ID`, `HCOM`, `AI_AGENT`, `MCP_CONNECTION_NONBLOCKING`,
  `PLAYWRIGHT_MCP_HEADLESS` and `ENABLE_LSP_TOOL`, and a second harness sets
  `ANTIGRAVITY_*`, `AGY_*` and `T3_ACP_*` variables.
  `GIO_LAUNCHED_DESKTOP_FILE_PID` differs in 6 groups. No git reads any of
  them.
- **`PATH`.** `PATH` differs in 11 groups, along with
  `FNM_MULTISHELL_PATH`, a per-shell directory that a Node version manager
  puts on `PATH`.
- **Settings that differ by caller.** `GIT_CONFIG_COUNT` and its
  `GIT_CONFIG_KEY_*` and `GIT_CONFIG_VALUE_*` pairs, `GIT_ASKPASS`,
  `SSH_ASKPASS`, `SSH_ASKPASS_REQUIRE`, `GIT_TERMINAL_PROMPT`,
  `GIT_OPTIONAL_LOCKS` and `GCM_INTERACTIVE` vary in 8 groups each,
  `GIT_SSH_COMMAND` and `GIT_SSH_VARIANT` in 6, `LANGUAGE` in 7, and `TERM` and
  `SSL_CERT_FILE` in 2. Each is present in some fetches of a group and missing
  from others: one kind of caller sets it and another does not. They change
  what git does or prints, so they stay in any key.
- **Editors, pagers and shells.** `GIT_EDITOR`, `SHELL`, `PAGER`,
  `GIT_PAGER` and `BROWSER` differ between callers too. A fetch starts no
  editor, pager or browser, and runs commands with the shell git was built
  with, so `$SHELL` changes nothing.

### A key without the noise

[ADR 0037](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0037-share-fetches-across-worktrees-under-a-repository-key.md)
designs a key for the worktrees of one clone: the repository in place of the
working directory, and the environment without the variables that drawbard
also removes from the fetch.
Applied to this log, with the gaps measured as in [Method](#method) above,
and in-flight and within-N counts as defined there:

| Key | Keys | In flight | Within 5 s | Within 15 s | Within 30 s | git time within 30 s |
| --- | --- | --- | --- | --- | --- | --- |
| Today's | 888 | 2 | 3 | 13 | 17 | 9 s |
| ADR 0037, default ignore list | 886 | 3 | 3 | 13 | 17 | 9 s |
| ADR 0037, with this desktop's session variables ignored | 667 | 4 | 12 | 38 | 63 | 35 s |
| Repository only | 21 | 20 | 46 | 121 | 319 | 162 s |

The default ignore list alone changes almost nothing here, because the agent
harnesses' and the desktop's session variables still split nearly every key.
The third row also ignores them, as `drawbard.key_ignore_env` would:
`CLAUDE*`, `ANTIGRAVITY_*`, `AGY_*`, `T3CODE_*`, `T3_ACP_*`, `MCP_*`,
`PLAYWRIGHT_*`, `FNM_MULTISHELL_PATH`, `AI_AGENT`, `HCOM`,
`IMPECCABLE_SESSION_ID`, `ENABLE_LSP_TOOL`, `GEMINI_HOME` and
`COREPACK_ENABLE_AUTO_PIN`. Even then, 577 of the 667 keys belong to the
caller that sets a new `GIT_OBJECT_DIRECTORY` on each fetch. Among the other
379 fetches, keys drop from 311 to 90. Keeping `PATH` in the key costs little.
Dropping it as well would take the keys from 667 to 638 and leave the counts
within 30 s unchanged.

The table is an upper bound for ADR 0037, which is off until
`drawbard.share_worktrees` is turned on. That key also holds the effective
config and the upstream of the current branch, which the log does not record.
It leaves a request on today's key when its arguments, config, paths, hooks or
transports fall outside the cases it can share safely, and it shares a result
only while the repository's remote-tracking refs and tags are as the fetch
left them. The log cannot show any of that, since arguments, config and paths
appear in it only as ids. A fetch counted within 30 s shares only with a TTL
of at least 30 s; in flight, it joins whatever the TTL. Re-measuring under the
new key is the last step of
[#143](https://github.com/OttoOps/drawbar/issues/143).
