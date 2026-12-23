---
status: accepted
date: 2026-12-23
---

# End a fetch that stalls while it holds the lease

## Context and problem statement

A leased command holds `drawbar-lease.lock` until git exits (ADR 0001, ADR
0005), and drawbard's fetches do the same (ADR 0014). Nothing bounds how long
that takes. On one workstation a background fetch over SSH got no answer for
365 seconds. `ssh` sets neither a connect limit nor `ServerAliveInterval` by
default, so it waited. The program that started the fetch waited 300 seconds
for it. Two fetches by agents in the same repository gave up after their 120
seconds and exited 75.

How can one hung fetch stop costing every other command its turn?

## Decision drivers

- A command that starts while another is hung should get the lease within the
  default wait of 120 seconds.
- A fetch that is slow but still working must never be ended.
- Fetches must stay exclusive with `gc`, `prune` and each other.
- The rule has to cover SSH, HTTPS and credential helpers, in every phase of a
  fetch.

## Considered options

1. Watch the fetch's processes, and end it when none of them makes progress.
2. Fetch without the lease, and retry under it after a failure.
3. Set each transport's own limits: `http.lowSpeedLimit`, and SSH's
   `ConnectTimeout` and `ServerAliveInterval`.
4. Cap how long a fetch may take.
5. End only a fetch whose caller has gone.

## Decision outcome

Chosen: option 1, because it is the only one that covers every transport and
phase without ending slow fetches or giving up the lease.

- Every twelfth of the limit, at most 5 seconds, `drawbar` compares git and all
  processes below it with the sample before. Bytes read or written, page faults,
  more than a fiftieth of a core, waiting on a disk, being stopped, a start and
  an exit are progress, and start the limit again. What `/proc` cannot show is
  progress too.
- Page faults count because `/proc` leaves out what libcurl receives from a
  socket, while a growing list of refs touches new memory. Counts of system
  calls do not count, because libcurl's polls raise them about 20 times a second
  while it waits.
- A process seen running without any of these signs neither adds idle time nor
  clears it. libcurl is seen so in about 1% of the samples of a hung fetch.
  Counting that as progress started the limit again, and ended 1 of 25 hung
  fetches more than 15 seconds late.
- Idle time is added one sample at a time, so a suspended or frozen machine does
  not make a fetch look stalled.
- `drawbar` sends `SIGTERM`, so that git removes its lock files, then `SIGKILL`
  after 5 seconds, and releases the lease once every process has exited. The
  caller gets 75, `EX_TEMPFAIL`, since running it again is the right answer.
- Nothing is watched where `/proc` belongs to another PID namespace, as in some
  sandboxes, because its process IDs would name other processes to signal.
- `lease.fetch_stall_secs` is 60 by default. That leaves a command that waits
  120 seconds half of its wait. `0` turns the rule off.
- It applies to `fetch`, in drawbard and in the shim. In the shim it leaves a
  fetch with a controlling terminal alone, where someone may be typing.

### Consequences

- With the defaults, a fetch that starts behind a hung one now runs after about
  65 seconds. Before, it exited 75 after 120.
- Hangs of SSH before and after it connects, and of HTTPS while it connects,
  negotiates TLS and waits for an answer, all end the fetch.
- A stress load of 1,920 fetches saw no lock race. Three clones that fetched
  43,217 times beside 5,400 runs of `git prune` and `git gc --prune=now` stayed
  intact. A normal fetch takes as long as before.
- Exit 75 no longer means that git never ran.
- A list of refs over HTTP that arrives slower than about one memory page per
  limit looks like a stall.
- A fetch without a terminal that waits for a person, as at an askpass window,
  is ended after the limit.
- `pull` and `remote update` can still hang, because ending them could stop a
  merge or a rebase, or only one of several remotes. So can every fetch on macOS,
  which has no `/proc`.

## Pros and cons of the other options

### Fetch without the lease

- Good, because a hung fetch blocks nobody.
- Bad, because git does not protect a fetch from a concurrent prune. In a
  prototype, 20 of 17,280 fetches failed, and 3 of 3 clones that ran `git prune`
  and `git gc --prune=now` beside their fetches were corrupted. None were with
  the lease.

### Limits of each transport

- Good, because the transport knows best what it waits for.
- Bad, because `http.lowSpeedLimit` missed hangs while connecting and during the
  TLS handshake, and ended a server that sent 5 bytes every 5 seconds.
- Bad, because setting SSH's options means rewriting the user's
  `core.sshCommand` or `GIT_SSH_COMMAND`, which may not run OpenSSH.

### A cap on the time a fetch takes

- Good, because it is simple.
- Bad, because a first fetch of a large repository can take longer than any cap
  that would help the commands waiting.

### End only abandoned fetches

- Good, because nobody misses the fetch.
- Bad, because the caller of the fetch that hung was still waiting when the
  others gave up.
