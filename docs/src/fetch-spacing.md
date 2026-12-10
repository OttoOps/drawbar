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
could differ between two requests of one repository. The log cannot say
which, because the `key` is a keyed hash.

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
