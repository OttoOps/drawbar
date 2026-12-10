---
status: accepted
date: 2026-12-09
---

# Record an id for each key part, and the environment's names, in drawbard's records

## Context and problem statement

drawbard shares a fetch only between requests with the same key: the git
binary, the arguments, the working directory and its identity, the umask, the
lease wait and the environment less `PWD`, `OLDPWD`, `SHLVL` and `_`. On a busy
day, 898 fetches carried 878 distinct keys
([Measuring repeat fetches](../src/fetch-spacing.md)), and the event log of
[ADR 0023](0023-record-lease-waits-and-drawbard-requests-in-a-private-event-log.md)
cannot say why. Its `key` is one keyed hash over the whole key, so two requests
of one repository show only that something differs. A wider key (issue #143)
can only drop a part, or an environment variable, once the log shows which ones
differ between equivalent fetches.

How can the log say which part of the key, and which environment variable,
differs between two requests, while still holding no argument, path or
environment value?

## Decision drivers

- From the log alone, an analysis can count per repository the distinct values
  of each key part, and name the environment variables whose values differ.
- ADR 0023's rules hold: no credential, environment value, argument or file
  contents in any record, and the log stays private and bounded.
- No guess at a value can be checked against the log without drawbard's secret.
- No new process, dependency or state kept between requests.

## Considered options

1. Beside `key`, a keyed id of each key part, and a map from each
   environment variable's name to a keyed id of its name and value.
2. Keyed ids of each part only, with no per-variable detail.
3. Counters of distinct working directories and environments per repository,
   kept in drawbard's memory and written out from time to time.

## Decision outcome

Chosen: option 1, because it is the only one that names the variables that
differ, which is what a key that drops some of them needs, and it keeps the
log the one source of the analysis.

- Every record of a request drawbard read (`fetch`, `joined`, `reused`,
  `lease`, `fallback`, and `refused` for any reason but `bad-request`) carries
  `key` as before, plus `parts` and `env_vars`. Before this, a `refused`
  record carried no `key`.
- `parts` maps each key part, `git`, `cwd`, `cwd_id`, `args`, `env`, `umask`
  and `wait`, to its own id, and `env_vars` maps each variable's name to an id
  of its name and value.
- Every id is the same 16 hex digits of HMAC-SHA-256 under the per-run secret
  of `src/daemon/key_id.rs`, over an encoding that starts with what the id
  names (`key`, a part's name, `env_var` or `env_name`), so equal values get
  one id within a run and the ids of different things never stand for each
  other.
- Environment variable names are logged as they are. This extends ADR 0023,
  which barred environment values but said nothing of names: a name is a
  program's setting, not its data. A name that is not 1 to 64 ASCII letters,
  digits and `_` is logged as `#` and a keyed id of the name, so an odd name
  that could carry data is not shown.
- `env_vars` names every variable in the key, so any variable that differs
  shows. A record then grows with the request's environment: a request can
  hold 1 MiB, and short names that are logged as ids can make its record
  about 3.5 times that.
- To keep ADR 0023's bound with records that large, the log is now rotated
  before a record that would take it past 4 MiB, not once it has passed 4 MiB,
  and a record larger than 4 MiB is dropped. Every writer now holds an
  exclusive `flock` on the file while it checks the size, rotates and appends,
  and checks that the path still names the file it locked, so concurrent
  writers cannot all find room and append past the limit. This replaces ADR
  0023's non-blocking `flock` taken only to rotate. A writer that cannot get
  the lock within 100 ms drops its record, so a stalled writer never holds up
  git. The log and its rotated copy stay under 8 MiB, and `drawbar status`,
  which reads at most 5 MiB of each, still reads them whole. A file the
  earlier writer left a few records past 4 MiB is rotated as it is, so it
  keeps those extra bytes until the next rotation replaces it.
- The record format stays `v` `1`: the fields are added, and none changes.

### Consequences

- PR 2 of #143 can group the `fetch` records of one drawbard run by `repo` and
  count the distinct ids of each part and of each variable, from the log alone.
- `refused` records have no `repo`, since drawbard does not ask git about a
  working directory it refuses.
- A record grows by the names of its environment and about 20 bytes per
  variable: about 3 KiB for a typical agent shell of 80 variables. At 900
  fetches a day, the 4 MiB log and its rotated copy hold about three days, not
  weeks. `drawbar status` reads one day, so it still has its window.
- The names of the variables drawbard's callers set, such as a tool's
  `*_TOKEN` variable, are now in the user's private log, though never their
  values. A secret used by mistake as a variable's name, not its value, would
  be logged; only a name that is not a plain identifier is hidden. An
  allowlist of names would hide the variables nobody expected to differ, which
  are the ones these records are for.
- One request with a huge environment makes one huge record, which rotates
  the log early, or is dropped when it is larger than the log.

## Pros and cons of the other options

### Keyed ids of each part only

- Good, because records grow by about 200 bytes and no name is logged.
- Bad, because an `env` that differs does not say which variable, so the
  question that decides a wider key stays open.

### Counters in drawbard's memory

- Good, because nothing per request is added to the log.
- Bad, because a restart, such as each `drawbar update`, loses them, and they
  answer only the questions chosen in advance.
- Bad, because they need state kept across requests, and a schedule to write it
  out.
