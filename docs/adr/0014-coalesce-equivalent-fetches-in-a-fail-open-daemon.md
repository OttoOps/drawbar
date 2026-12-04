---
status: accepted
date: 2026-12-03
---

# Coalesce equivalent fetches in a per-user daemon that fails open to the lease

## Context and problem statement

ADR 0005 serializes every `git fetch` in a clone behind the per-repo `flock`
lease. That ends the `cannot lock ref` failures, but callers that poll
`git fetch origin` at the same moment still make one network fetch each, one
after another, and a waiter can lose several rounds to short holders. ADR 0005
named fetch coalescing as the point to revisit that. Issue #9 asks for a daemon
that runs one real fetch for a set of equivalent requests and hands its result
to every caller.

Two fetches can share one network transfer only when they would have done the
same thing, and git gives a fetch many inputs beyond its remote and refspec.
The environment carries tokens, `SSH_AUTH_SOCK` and `GIT_SSH_COMMAND`. Config
can rewrite URLs with `insteadOf`, pick helpers and include files by worktree.
Git runs from the top of the worktree, so any relative path in an argument, an
environment value, a helper command or a rewritten URL names something
different in each worktree. Each worktree also has its own `FETCH_HEAD`, which
`git merge FETCH_HEAD` reads. A daemon that merges two fetches that would have
differed answers one caller with another caller's credentials or another
repository's refs. A daemon that fails must never fail a fetch.

## Decision drivers

- Never merge two fetches that could have differed, however rare the case.
- Each caller's credentials and environment serve only callers that carry the
  same ones.
- The real fetch runs under the per-repo lease, so it never races git run
  without the daemon.
- Any daemon failure leaves the caller where Phase 1 left it: its own fetch
  under the lease.
- Only the user who runs the daemon can reach it.
- No new dependency, no privilege, and no change to the install layout.

## Considered options

1. A per-user daemon on a private Unix socket, keyed on the request itself:
   the real git, the working directory, the arguments, the environment and the
   umask.
2. The same daemon keyed on the repository, remote, refspec and flags, so
   fetches from different worktrees of one clone share a fetch.
3. Coalescing inside the shim, with no daemon: the first shim to take the
   lease fetches and leaves its result in a file, and shims waiting on the
   lease read it instead of fetching.

## Decision outcome

Chosen: option 1, because it is the only option that cannot merge two fetches
that would have differed, and its failure mode is the Phase 1 lease.

### Entry point

- The daemon runs as a subcommand of the one drawbar binary,
  `drawbar daemon`. `drawbar install` already copies one binary, and the shim already
  dispatches on `argv[0]`, so a subcommand adds nothing to install, uninstall
  or the release archives. The process and the service are still called
  drawbard.
- At start the daemon calls `setsid` to leave any controlling terminal. When
  that fails and it still has one, it refuses to start, so no git or helper it
  runs can prompt on a terminal.
- It reads the config once at start. It stops on `SIGTERM`, `SIGINT` or
  `SIGHUP`: it removes its socket so new callers take the lease, waits for the
  connections it is answering, and exits 0.

### Socket

- The socket is `$XDG_RUNTIME_DIR/drawbar/drawbard.sock`. With
  `XDG_RUNTIME_DIR` unset or relative, the daemon does not start.
- The daemon does not start when another user could replace
  `XDG_RUNTIME_DIR`: walking from the root and following each symlink as the
  kernel would, every directory and symlink on the way must belong to root or
  the daemon's user, and any directory another user can write to must be
  sticky.
- The daemon creates `$XDG_RUNTIME_DIR/drawbar` as `0700`. It refuses a path
  there that is a symlink, not a directory, or owned by another user, and
  takes group and other access away from one it owns.
- The socket is bound under umask `0177` and then set to `0600`, before any
  thread starts. The directory's mode is the access control; the daemon does
  not check peer credentials, so another process of the same user, or root,
  can always connect.
- A client checks the same before it sends a request, which carries its whole
  environment: the runtime directory passes the check above, and the
  `drawbar` directory and the socket belong to the client's user, with the
  directory private.
- An exclusive `flock` on `drawbard.lock` beside the socket keeps a second
  daemon from starting. With the lock taken, a socket left by a daemon that
  was killed is stale, and the new daemon replaces it.

### Protocol

- One request and one response per connection, each a 4-byte big-endian
  length and a payload that starts with a version byte. Fields are
  length-prefixed byte strings, so paths and environment values that are not
  UTF-8 cross unchanged. Requests are capped at 1 MiB and responses at 64 MiB.
- A request is the fetch exactly as the caller would run it: the absolute path
  of the real git the caller resolved, its absolute working directory, its
  umask, every argument after `git` and its whole environment.
- A response is either the fetch's result (exit status or signal, stdout,
  stderr, and whether the caller joined another caller's fetch) or a refusal
  with a one-line reason.

### Equivalence key

The issue's `(<common-dir>, remote, refspec, flags)` is not enough to tell two
fetches apart, so the key is the request itself:

- the real git's path;
- the working directory, which fixes the worktree, the common directory and
  every relative path;
- every argument, verbatim and in order, global options included, which covers
  the remote, the refspecs and the flags;
- the environment git gets: the last value of each name, sorted, without
  `PWD`, `OLDPWD`, `SHLVL` and `_`, which the daemon also leaves out of every
  git it starts;
- the umask.

The daemon seats a request in the single-flight table as soon as it is read,
before it starts any git, so a request that arrives while an equivalent fetch
runs always joins it. Two requests with equal keys start the same git with the
same inputs in the same place, so they share one `FETCH_HEAD`, and the daemon
never writes one itself.

The daemon refuses a request that is not a fetch, has a relative git or
working directory, or reads refspecs from its standard input (`--stdin`), before
it seats it. The first caller with a key refuses, before any git runs, a git
that is a drawbar binary. A git that cannot start or cannot name a repository is
refused too. Every caller with the key gets the refusal.

### Credentials

- Each fetch runs with the environment, directory and umask of the first
  caller with its key. Equal keys mean equal environments, so a caller's
  tokens, SSH agent, askpass and credential-helper variables only ever serve a
  fetch for callers that carry the same ones.
- The fetch runs with stdin on `/dev/null` and no controlling terminal, so it
  never prompts on a terminal. An askpass program that the caller's
  environment or config names, through `GIT_ASKPASS`, `core.askPass` or
  `SSH_ASKPASS`, still runs, as it would for the caller's own fetch.
- The daemon runs as one user with that user's groups. It never changes user
  or reads a credential itself.

### Lease

For the first request with a key, the daemon asks git for the common
directory, takes the per-repo lease on `<common-dir>/drawbar-lease.lock`, asks
again under the lease, and refuses the request if the answer, with symlinks
resolved, names another directory, for example because a gitfile or a `.git`
symlink was repointed while it waited. It then runs the fetch
and holds the lease until it has read the state the fetch left. The wait comes
from the caller's `DRAWBAR_LEASE_WAIT`, else `lease.timeout_secs`.
The daemon tries the lock every 50 ms until the wait runs out, so a wait that
times out leaves nothing behind. A lease that stays held past the wait answers
exit `75` with the shim's diagnostic, as the shim would. The daemon is one
more lease holder, so it never races git run without it. The client never
holds the lease while it waits on the daemon.

### Single flight and the TTL

- The first request with a key runs the fetch. Under the lease, before the
  fetch, it reads where `FETCH_HEAD` lives, with every symlink resolved, a
  digest of `git config --list --show-origin -z`, run without `GIT_CONFIG`
  because `git fetch` ignores it, together with the identity, size and times of every
  config file it lists, and the current branch.
- Requests with the same key that arrive while it runs wait for it, then read
  the same three things. A caller that finds them as the fetch found them gets
  its exit status, stdout and stderr. A caller that finds them changed, because
  the config, the branch or the repository the directory selects changed after
  the fetch started, runs a new fetch instead. A fetch that writes the config
  itself, such as one with `--set-upstream`, is never shared.
- `drawbard.coalesce_ttl_secs`, which defaults to `0`, keeps a successful
  result for that many seconds. With a TTL, the daemon reads the three things
  again under the lease after the fetch, with the identity of the
  `FETCH_HEAD` it wrote. A result whose repository changed while it ran, or
  whose second read failed, is never reused. A later request with the same key
  reuses the result only when all of it still matches and the TTL has not run
  out by the end of that check, so a config change, a branch switch, a
  repointed gitfile or another fetch in that worktree that rewrote `FETCH_HEAD`
  runs a new fetch. A failed fetch, a lease timeout and a refusal are never
  reused.
- A runner that panics leaves its joiners a refusal.
- The daemon keeps at most a response's worth of each output stream, and a
  fetch whose output does not fit in a response is answered with a refusal.
  Once git exits, its output has one second to arrive, and then the daemon
  closes the pipes, so a process git left running with them open holds neither
  the lease nor a thread or descriptor of the daemon's.

### Fail open

A client, which is the shim from the next pull request on, treats a missing or
unset socket, a refused connection, a connection the daemon does not accept
within the timeout, a timeout, a response it cannot decode or
one that is cut short, and a refusal all the same way: it runs its own fetch
under the lease, as in Phase 1. A fetch that runs and fails is not a daemon
failure; the client reports its status and stderr as its own.

### Consequences

- Callers that run the same fetch in the same directory with the same
  environment at the same moment make one network fetch instead of one each,
  and the waiters get their answer when that fetch ends instead of queuing for
  the lease. Within the TTL, repeated polls from one agent share one fetch
  too.
- Agents in different worktrees of one clone never share a fetch, and neither
  do agents with different environments, such as a per-session token or
  thread id. They still take turns on the lease as in Phase 1. Sharing across
  worktrees would need git to report every path and helper a fetch will use
  before it runs, which it cannot. A daemon that resolved those itself is the
  point to revisit option 2.
- A caller that joins a fetch already in flight gets the refs as they stood
  when that fetch started, which can be older than its own request. With a
  TTL, the result can be up to that many seconds older again.
- Every fetch the daemon runs costs five more git processes around it, eight
  with a TTL. Each caller that joins a running fetch, and each TTL check, costs
  three.
- A gitfile repointed between the daemon's second question and the fetch
  itself still sends the fetch to the other repository. The shim, which takes
  its lease the same way under ADR 0005, has the same gap.
- A result reused within the TTL reports the refs and `FETCH_HEAD` of the
  fetch that made it, even when a fetch from another worktree, or one with
  `--no-write-fetch-head`, has moved the remote-tracking refs since.
- A refusal for oversized output comes after the fetch ran, so the caller's
  own fetch after it usually finds nothing new.
- A daemon killed with `SIGKILL` releases the lease while its git keeps
  running, as ADR 0005 notes for the shim. Its callers then fall back to the
  lease and may run while that git finishes.
- The daemon does not set the git children's parent-death signal, which needs
  `unsafe`, so stopping a service unit relies on the unit killing its process
  group.
- Started from an interactive shell, where it leads its process group,
  `setsid` fails and the daemon refuses to start. Run it under `setsid` or as
  a service.

## Pros and cons of the other options

### Keying on the repository, remote, refspec and flags

- Good, because fetches from every worktree of a clone, and from agents with
  different environments, share one fetch.
- Bad, because a caller's credentials would serve fetches for other callers.
- Bad, because a review of a first version of this daemon, which coalesced
  across worktrees with a narrower key, reproduced fetches merged wrongly
  through a relative `GIT_SSH_COMMAND`, a `url.*.insteadOf` that rewrote to a
  relative path, and `--exec-path`, and found that copying `FETCH_HEAD` into
  each worktree outside the lease could overwrite a newer one.

### Coalescing inside the shim

- Good, because there is no process to install, run or monitor.
- Bad, because a waiter learns only that the lease was released, with no way
  to tell whether an equivalent fetch just ran. It would need a key computed by every shim, a results file
  per key, and a rule for when a result is fresh enough.
- Bad, because waiters still queue on the lease one at a time.
