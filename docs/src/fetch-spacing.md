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
of at least 30 s; in flight, it joins whatever the TTL.
[Under the wider key](#under-the-wider-key), below, measures the key as it
ran.

## Under the wider key

With `drawbard.share_worktrees` on, the repository key of ADR 0037 ran on the
same desktop. This section measures it with the method of
[The day measured](#the-day-measured), so the windows compare, and reads which
fetches stayed on the per-worktree key and why.

### The window measured

The window runs from 2026-12-12T22:05:00Z, when sharing was turned on, to
2026-12-13T22:57:26Z, about 25 hours. drawbard ran with
`coalesce_ttl_secs = 15` and `share_worktrees = true` throughout, with
`key_ignore_env` set to `CLAUDE*`, `T3CODE_*`, `T3_ACP_*`, `MCP_*`,
`ANTIGRAVITY_*`, `AGY_*`, `IMPECCABLE_SESSION_ID`, `HCOM`, `AI_AGENT`,
`PLAYWRIGHT_MCP_HEADLESS` and `ENABLE_LSP_TOOL`. The window covers a Saturday
afternoon and evening and most of Sunday, and it reads lighter than the day
measured above: about half as many fetches, and none of that day's polling
runs.

The window holds 600 drawbard records: 594 `fetch` and 6 `reused`, with no
`joined`, `refused`, `lease` or `fallback` record. Every fetch had 1 waiter.
105 of the fetches came from a test suite's throwaway repositories: 21 of
them, each fetched about five times within a second, with git running a
median of 7 ms. They were all seated under the repository key, and each
carried a key of its own. They are not agent work, so the counts below leave
them out.

That leaves 495 requests: 489 fetches and 6 reused answers, in 8 repositories
and 80 working directories, counted per drawbard run since their ids change
at each restart. 487 fetches exited `0` and 2 exited `128`. One of the two
asked for a branch already deleted on the remote. The other has no known
cause: the same arguments succeeded 4 other times, and drawbard logs no
stderr, so [#184](https://github.com/OttoOps/drawbar/issues/184) tracks
logging a class of error. git ran for a median of 614 ms and a p95 of 980 ms,
329 s in all.

drawbard ran as 3 processes, each restarted by an update:

| Process | From | Fetches | Repository key | Per-worktree key |
| --- | --- | --- | --- | --- |
| 1 | 2026-12-12 22:05Z, version 0.24.1 | 292 | 157 | 135 |
| 2 | 2026-12-13 17:37Z | 169 | 35 | 134 |
| 3 | 2026-12-13 21:18Z, version 0.24.7 | 28 | 11 | 17 |

Releases 0.24.2 to 0.24.6 changed nothing under `src/`, so process 2 ran the
same drawbard as process 1. Release 0.24.7 changed when a shared result may be
reused and the order in which the path rules run, not which callers they
narrow: in every process, each fetch left on the per-worktree key failed one
of the same three rules, below. The share seated under the repository key
moves with the mix of callers, not with the version, so the window is counted
whole.

### What the wider key shared

| | Repository key | Per-worktree key | All |
| --- | --- | --- | --- |
| Fetches | 203 | 286 | 489 |
| Joined (fetches with more than 1 waiter) | 0 | 0 | 0 |
| Reused | 4 | 2 | 6 |

No request joined a running fetch. Six were answered by a finished one within
the TTL, all from the worktree of the fetch that answered them, so no
request in the window was answered by another worktree's fetch. The 4 on the
repository key differed from their fetch only in variables that key leaves
out, such as the agent harnesses' session ids, so the per-worktree key would
have kept them apart. drawbard wrote each of their `FETCH_HEAD`s. The 2 on the per-worktree key
carried the same key as their fetch. The fetches they
reused had run git for about 6 s in all, which is what the TTL saved in the
window.

### Why fetches stayed on the per-worktree key

| `narrow` | Fetches | Repositories |
| --- | --- | --- |
| `global-option` | 232 | 7 |
| `refspec-destination` | 51 | 5 |
| `relative-path` | 3 | 1 |

No fetch narrowed for `disabled`, `option`, `submodules`, `transport`,
`hook`, `unclassified`, `reseated` or `unread`.

- **`global-option`.** 222 of the 232 came from the caller that sets
  `GIT_OBJECT_DIRECTORY` and `GIT_ALTERNATE_OBJECT_DIRECTORIES`, along with
  three `GIT_CONFIG_KEY_*` and `GIT_CONFIG_VALUE_*` pairs, `GIT_ASKPASS` and
  `GIT_SSH_COMMAND`. It passes a global option other than `-c`.
  `GIT_OBJECT_DIRECTORY` had a new value on each of the 222 fetches, as it
  did in the earlier log, and no key may leave it out, so no rule change
  would let them share. They ran 153 s of git, 46% of the window's. The other
  10 came from agent shells in 3 repositories, and none of them came within
  30 s of an equivalent fetch even under the repository key.
- **`refspec-destination`.** All 51 came from the same caller, when it
  fetches without `GIT_OBJECT_DIRECTORY`. drawbard gives this reason both for
  a command-line refspec that names a destination and for a `remote.*.fetch`
  refspec that writes outside `refs/remotes/` and `refs/tags/`, and the log
  does not say which. Other callers' fetches of the same 5 repositories passed
  the rule, so the refspec most likely comes from this caller, on its command
  line or in one of the three settings it passes as `GIT_CONFIG_*` pairs.
  Grouped by repository alone, which no key can beat, none of the 51 was in
  flight with another and the same 5 came within 30 s of an equivalent fetch
  as under the key they ran with, so relaxing the rule would not share them
  either.
- **`relative-path`.** The 3 were every fetch of one repository, from two
  kinds of caller, so the value that could name a relative path most likely
  sits in that repository's config, not in a caller's environment. They came
  14 and 108 minutes apart, so no key would have shared them.

So the fetches that stayed on the per-worktree key would not have shared under
the repository key either. No narrowing rule, and no environment variable,
needs to change for them.

### Repeat fetches under the wider key

The gaps are measured as in [Method](#method), with one addition: a `reused`
record is a request that started at its `t` and ran no fetch, and it never
counts as the earlier fetch for a later request, since a reused answer does
not restart the TTL. drawbard writes a `reused` record after it has checked
the repository and answered, so its `t` can come later than the moment it
found the cached result, and its gap is an upper bound on that result's age.
Grouping (a) uses the `key` drawbard recorded, which is
the repository key for a fetch seated under it. No fetches came in polling
runs.

| Grouping | Requests | In flight | Within 5 s | Within 15 s | Within 30 s | git time within 30 s |
| --- | --- | --- | --- | --- | --- | --- |
| (a) same process and `key` | 495 | 0 | 7 (1.4%) | 8 (1.6%) | 9 (1.8%) | 1 s |
| (b) same repository | 495 | 10 (2.0%) | 37 (7.5%) | 62 (12.5%) | 112 (22.6%) | 64 s |

The 9 requests within 30 s are the 6 reused answers and 3 fetches. One reused
answer measures 15 s, inside the TTL once the 1 s cut in `t` is allowed for.
The 3 fetches came within 6 s of an equivalent fetch from their own worktree,
under the per-worktree key, and ran git anyway. drawbard reuses a result only
while the repository is as the fetch left it, and the log does not record that
check. Apart from that one reuse, no request came between 6 s and 30 s after
an equivalent fetch. The other 5 reused answers measure 2 s or less, under 3 s
once both cuts in `t` are allowed for, so a TTL of 5 s would have reused at
least those 5. In this window a TTL between 15 s and 30 s would have reused
nothing more, and the table does not show what one above 30 s would add.

Against the day measured, the key as it ran found twice the share of repeats
within 30 s, 1.8% against 0.9%, still about 1 request in 55. Grouped by
repository, the share within 30 s fell from 32% to 23%.

### What still splits fetches under the wider key

[Which key parts split equivalent fetches](#which-key-parts-split-equivalent-fetches),
re-run on the 203 fetches seated under the repository key. They came from 5
repositories and 69 working directories, counted per run, in 11 groups of one drawbard process and one
repository, and carried 187 keys. Only 1 of those keys spanned more than one
worktree, and none of its fetches answered another. The environment is compared as the repository key holds it, without
the variables drawbard leaves out. The repository key also holds a digest of
the effective config and the upstream of the current branch, which the log
records no id for. So when every part the log records is equal and the `key`
still differs, the config or the upstream differs.

| Part | Groups where it varies | Distinct ids, summed over the groups |
| --- | --- | --- |
| `git` | 0 | 11 |
| `args` | 5 | 42 |
| `env`, as the repository key holds it | 2 | 15 |
| `umask` | 0 | 11 |
| `wait` | 0 | 11 |
| worktree, which the key leaves out | 8 | 69 |
| whole `key` | 8 | 187 |

The parts that differ between each fetch and the one before it in its group,
192 pairs:

| Parts that differ | Pairs |
| --- | --- |
| config or upstream only | 107 |
| `args` | 69 |
| `args`, `env` | 7 |
| none | 9 |

Of the 107 pairs that differ only in config or upstream, 88 came from two
worktrees and 19 from the same one. Dropping parts from the key, the 203
fetches would have carried this many keys:

| Key without | Keys |
| --- | --- |
| nothing | 187 |
| config and upstream | 43 |
| config, upstream and `env` | 42 |
| config, upstream and `args` | 15 |
| everything but the repository | 11 |

The environment, which split 908 of 935 pairs in the earlier log, now splits
7 of 192, and each of those pairs differs in its arguments too: two kinds of
caller in 2 groups, one of which sets `PATH`, `SHELL`, `TERM`,
`SSL_CERT_FILE`, `FNM_MULTISHELL_PATH`, `BROWSER`, `COREPACK_ENABLE_AUTO_PIN`,
`ELECTRON_RUN_AS_NODE`, `GEMINI_HOME`, `PYTHONUNBUFFERED` and
`SSH_CONNECTION` differently from the other. Leaving the environment out
altogether would merge 1 more key. The arguments differ in 76 pairs, and the
key has to keep them.

What splits equivalent fetches now is the config or the upstream. The log
cannot say which, but the 19 pairs from one worktree point at the config: a
worktree usually keeps its branch, and its upstream with it, between two fetches a
short time apart. The config digest covers all of `git config --list`, which
includes every branch's `branch.<name>.*` settings in the shared config, and
agents rewrite those whenever they create a branch, push one with `-u` or
delete one. A worktree on its own pushed branch also has an upstream of its
own.

Applied to all 495 requests, with the gaps as above:

| Key | Keys | In flight | Within 5 s | Within 15 s | Within 30 s | git time within 30 s |
| --- | --- | --- | --- | --- | --- | --- |
| Per-worktree, from the part ids | 472 | 0 | 4 | 5 | 5 | 1 s |
| As it ran | 466 | 0 | 7 | 8 | 9 | 1 s |
| As it ran, without config and upstream | 322 | 0 | 9 | 10 | 24 | 10 s |
| Repository only | 17 | 10 | 37 | 62 | 112 | 64 s |

The third row is an upper bound: the key has to keep some of the config and,
for some fetches, the upstream. Even so, a key that left them out entirely
would have found 24 repeats within 30 s, against 9 as it ran, and no fetch in
flight. [#183](https://github.com/OttoOps/drawbar/issues/183) tracks
recording ids for the config and the upstream, and leaving other branches'
settings out of the config digest.
[Under the narrowed key](#under-the-narrowed-key), below, measures it.

## Under the narrowed key

Since
[ADR 0039](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0039-narrow-repository-key-config-and-record-part-ids.md),
the repository key's config digest leaves out other branches' `branch.*`
settings and the current branch's documented ones, unless negotiation options
or Trace2 config logging are active, as
[Sharing fetches across worktrees](drawbard.md#sharing-fetches-across-worktrees)
describes, and a `scope: "repository"` record carries a `config` and an `upstream` id in its `parts`. This section
measures a busy day under that key with the method of
[The day measured](#the-day-measured), and uses the two new ids to tell a
config split from an upstream split.

### The window measured

The window runs from 2026-12-15T14:51:49Z, when drawbard 0.26.2 started, to
2026-12-16T15:00:00Z, about 24 hours, a Tuesday of agent work and the night
after it. drawbard ran as one process throughout, with
`coalesce_ttl_secs = 15`, `share_worktrees = true` and the same
`key_ignore_env` as in [Under the wider key](#under-the-wider-key).

The window holds 795 drawbard records: 793 `fetch` and 2 `joined`, with no
`reused`, `refused`, `lease` or `fallback` record. They came from 6
repositories and 24 working directories. 790 fetches exited `0` and 3 exited
`128` with the error class `auth`, all 3 from the agent harness that sets
`CODEX_*` variables, below, with no `SSH_AUTH_SOCK` in its environment. 2 fetches had 2 waiters and the rest 1.
git ran for a median of 847 ms and a p95 of 1040 ms, 672 s in all. The shim
also wrote 5 `lease` records for fetches it ran itself without asking
drawbard. It writes one only after a slow lease wait, so the log cannot count
those fetches.

| Repository | Requests | Distinct keys | Working directories |
| --- | --- | --- | --- |
| A | 657 | 600 | 13 |
| B | 102 | 88 | 7 |
| C | 31 | 31 | 1 |
| D | 2 | 2 | 1 |
| E | 2 | 2 | 1 |
| F | 1 | 1 | 1 |

Letters name repositories within this section only.

### What the narrowed key shared

| | Repository key | Per-worktree key | All |
| --- | --- | --- | --- |
| Fetches | 75 | 718 | 793 |
| Joined | 0 | 2 | 2 |
| Reused | 0 | 0 | 0 |

2 requests joined a running fetch, each from the worktree of the fetch it
joined and on the per-worktree key. They saved about 1 s of git. No request
reused a finished one, and no request was answered by another worktree's
fetch.

Only 75 of the 793 fetches, 9%, were seated under the repository key, against
42% in [Under the wider key](#under-the-wider-key). The difference comes from
the mix of callers, since one caller, below, made 612 of the window's fetches
and can never use the repository key. Without it, 75 of 181 fetches were seated
under the repository key, 41%.

### Why fetches stayed on the per-worktree key

| `narrow` | Requests | Repositories | Working directories |
| --- | --- | --- | --- |
| `global-option` | 665 | 6 | 6 |
| `refspec-destination` | 55 | 2 | 2 |

- **`global-option`.** 612 of the 665 came from the caller that sets
  `GIT_OBJECT_DIRECTORY` and `GIT_ALTERNATE_OBJECT_DIRECTORIES`, with the same
  `GIT_CONFIG_*` pairs, `GIT_ASKPASS` and `GIT_SSH_COMMAND` as before, from one
  working directory in each of the 6 repositories. `GIT_OBJECT_DIRECTORY` had a
  new value on each of the 612 fetches, so no key can share them. They ran
  525 s of git, 78% of the window's. The other 53 came from other callers in
  2 of the same working directories.
- **`refspec-destination`.** All 55, the 2 joined requests among them, came
  from a caller that passes `GIT_CONFIG_*` pairs and `GIT_ASKPASS` without
  `GIT_OBJECT_DIRECTORY`, as in the wider-key window, from 2 working
  directories.

### Repeat fetches under the narrowed key

The gaps are measured as in [Method](#method), and a `joined` request counts as
in flight. 186 fetches came in 18 polling runs, which the wider-key window did
not have, 184 of them from the caller that sets `GIT_OBJECT_DIRECTORY`, and none
of the runs repeated a key.

| Grouping | Requests | In flight | Within 5 s | Within 15 s | Within 30 s | git time within 30 s |
| --- | --- | --- | --- | --- | --- | --- |
| (a) all | 795 | 2 (0.3%) | 9 (1.1%) | 13 (1.6%) | 17 (2.1%) | 13 s |
| (a) polling runs | 186 | 0 | 0 | 0 | 0 | 0 s |
| (a) the rest | 609 | 2 (0.3%) | 9 (1.5%) | 13 (2.1%) | 17 (2.8%) | 13 s |
| (b) all | 795 | 4 (0.5%) | 21 (2.6%) | 49 (6.2%) | 195 (24.5%) | 164 s |
| (b) polling runs | 186 | 0 | 1 (0.5%) | 2 (1.1%) | 28 (15.1%) | 26 s |
| (b) the rest | 609 | 4 (0.7%) | 20 (3.3%) | 47 (7.7%) | 167 (27.4%) | 138 s |

Under the key drawbard recorded, 17 requests came within 30 s of an equivalent
fetch, every one of them from the same worktree as that fetch. 16 came from the
`refspec-destination` caller on the per-worktree key, and 1 was seated under
the repository key.

13 came within 15 s, inside the TTL, and none was reused. 3 of them had another
fetch from the same worktree in between, which could have ended the reuse by
writing its `FETCH_HEAD`; one of those 3 was the fetch under the repository
key, which also came at the edge of the TTL. The other 10 came within 12 s of an equivalent
fetch with no other drawbard fetch of their repository in between, and ran git
anyway. drawbard reuses a result only when the fetch left the repository as it
found it and the config, the current branch and the `FETCH_HEAD` are still as
the fetch left them, and the log does not record which of those checks failed.

Grouped by repository, 24.5% of requests came within 30 s of a fetch of the
same repository, against 32% on the day measured and 23% under the wider key.
131 of those 195 came from the caller that sets a new `GIT_OBJECT_DIRECTORY` on
each fetch, which no key can share.

### What still splits fetches under the narrowed key

This re-runs
[Which key parts split equivalent fetches](#which-key-parts-split-equivalent-fetches)
on the 75 fetches seated under the repository key, now with the `config` and
`upstream` ids. They came from 2 repositories and 20 working
directories, in 2 groups of one drawbard process and one repository, and
carried 44 keys. 2 of those keys spanned more than one worktree. Their fetches
from different worktrees came 447 s and 4050 s apart, so none answered
another. The environment is compared as the repository key holds it, without
the variables drawbard leaves out, and recomputed from `env_vars`. With it,
the recorded `parts` give every fetch's `key` exactly.

| Part | Groups where it varies | Distinct ids, summed over the groups |
| --- | --- | --- |
| `git` | 0 | 2 |
| `args` | 2 | 13 |
| `env`, as the repository key holds it | 2 | 32 |
| `umask` | 0 | 2 |
| `wait` | 0 | 2 |
| `config` | 2 | 6 |
| `upstream` | 2 | 10 |
| worktree, which the key leaves out | 2 | 20 |
| whole `key` | 2 | 44 |

The parts that differ between each fetch and the one before it in its group,
73 pairs:

| Parts that differ | Pairs | From one worktree | From two |
| --- | --- | --- | --- |
| none | 22 | 20 | 2 |
| `env` | 9 | 6 | 3 |
| `args`, `upstream` | 9 | 5 | 4 |
| `args`, `env`, `config`, `upstream` | 9 | 1 | 8 |
| `args`, `env`, `upstream` | 8 | 6 | 2 |
| `args` | 6 | 6 | 0 |
| `upstream` | 3 | 0 | 3 |
| `args`, `config`, `upstream` | 2 | 0 | 2 |
| `args`, `env`, `config` | 2 | 1 | 1 |
| `env`, `config`, `upstream` | 1 | 0 | 1 |
| `args`, `config` | 1 | 0 | 1 |
| `env`, `upstream` | 1 | 0 | 1 |

Dropping parts from the key, the 75 fetches would have carried this many keys:

| Key without | Keys |
| --- | --- |
| nothing | 44 |
| `config` | 44 |
| `upstream` | 42 |
| `config` and `upstream` | 42 |
| `config`, `upstream` and `args` | 32 |
| `config`, `upstream` and `env` | 13 |
| everything but the repository | 2 |

The config no longer splits keys on its own. It differs in 15 of the 73 pairs,
13 of them from two worktrees, and each time the arguments or the environment
differ too, which can carry config of their own, such as `-c` on the command
line. Dropping it from the key would merge no key. In the wider-key window, 107
of 192 pairs differed only in config or upstream, 19 of them from one
worktree. Here 3 of 73 do, all in the upstream and all from two worktrees whose current
branches have different upstreams. The upstream differs in 33 pairs in all, and
dropping it would merge 2 of the 44 keys.

The environment and the arguments split the rest. In 7 of the 9 pairs that
differ only in the environment, the only variables that differ are `PATH` and
`FNM_MULTISHELL_PATH`, a per-shell directory that a Node version manager puts
on `PATH`. Of the other 2, one differs in an agent harness's tool-call id,
`CODEX_TOOL_CALL_ID`, and in `SSH_AUTH_SOCK`, and one is between two kinds of
caller. That harness sets `CODEX_SESSION_ID`, `CODEX_THREAD_ID`,
`CODEX_TOOL_CALL_ID` and other `CODEX_*` variables, which this desktop's
`key_ignore_env` did not list. Listing `CODEX_*` and `FNM_MULTISHELL_PATH`
there would merge no key, since `PATH` still differs, and `PATH` is one of the
variables no ignore list may remove. Leaving `PATH` out as well would take the
44 keys to 29.

None of that would have shared more fetches in this window. Grouped by
repository alone, which no key can beat, 4 of the 75 came within 30 s of an
earlier fetch, none in flight, each from the same worktree with other
arguments, which the key has to keep. Applied to all 795 requests:

| Key | Keys | In flight | Within 5 s | Within 15 s | Within 30 s | git time within 30 s |
| --- | --- | --- | --- | --- | --- | --- |
| Per-worktree, from the part ids | 755 | 2 | 9 | 12 | 16 | 12 s |
| As it ran | 724 | 2 | 9 | 13 | 17 | 13 s |
| As it ran, without config and upstream | 722 | 2 | 9 | 13 | 17 | 13 s |
| As it ran, without config, upstream and `env` | 693 | 2 | 9 | 13 | 17 | 13 s |
| Repository only | 6 | 4 | 21 | 49 | 195 | 164 s |
