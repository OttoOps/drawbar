---
status: accepted
date: 2026-12-03
---

# Carry the lease wait and the working directory's identity in drawbard requests

## Context and problem statement

ADR 0014 makes a drawbard request the fetch exactly as the caller would run
it: the real git, the working directory's path, the umask, the arguments and
the whole environment. Routing the shim's fetches through the daemon showed
two inputs that request leaves out.

- The lease wait. The daemon took it from the request's `DRAWBAR_LEASE_WAIT`,
  else its own `lease.timeout_secs`, read once at start. A caller whose config
  differs, or that was edited after the daemon started, waited as long as the
  daemon's config said, not its own. Writing the caller's wait into the
  request's environment would fix that but change what git sees, and a
  `--config-env` or helper that reads that variable would then act on another
  value.
- Which directory the path names. The daemon opens the working directory by
  its path for every git it runs. A checkout renamed after the shim sent its
  request, with another put at the old path, got the fetch, and the caller
  exited 0 with its own checkout unchanged.

## Decision drivers

- A delegated fetch waits for the lease exactly as the caller's own would.
- The environment git sees is the caller's, with only the four shell
  variables ADR 0014 leaves out.
- The daemon never fetches into a directory that is not the caller's.
- An older daemon or shim still fails open.

## Considered options

1. Protocol version 2: the request carries the caller's resolved lease wait
   and the device and inode of its working directory, and both join the key.
2. Put the wait in the request's environment, and have the shim check the
   directory only after the answer.
3. Pass the working directory as an open descriptor over the socket.

## Decision outcome

Chosen: option 1.

- `protocol::VERSION` is 2. A request ends with `wait_secs` and `cwd_id`,
  each a presence byte and then big-endian `u64`s. A daemon or shim at
  version 1 cannot decode the other's frames, and the shim falls back to the
  lease.
- The shim sends the wait it resolved, from `DRAWBAR_LEASE_WAIT`,
  `AGENT_GIT_LEASE_WAIT` or its own config, and prints any warning about an
  invalid value itself. The daemon uses `wait_secs` when present, and the
  environment and its config only when it is absent.
- The shim sends the device and inode of `.`. Before the daemon asks git for
  the common directory and again just before it starts the fetch, it checks
  that the path still names that directory, and refuses the request when it
  does not.
- Both fields are part of the equivalence key.
- After the answer, the shim checks the path itself. When it names another
  directory, the shim drops the answer. Whenever the daemon was asked and gave
  no answer the shim can use, the shim finds its lease again from where it
  runs before it fetches, because the repository it selects may have changed
  while it waited.

### Consequences

- A delegated fetch waits as long as the caller's own config or environment
  says, and its git sees the caller's environment with only ADR 0014's four
  shell variables left out.
- The daemon's check and the start of the fetch are separate steps, so a
  checkout replaced in that gap still gets the fetch. The shim then fetches its
  own directory as well. This is the gap ADR 0014 records for a gitfile
  repointed before the fetch.
- Callers that resolve different waits no longer share a fetch.

## Pros and cons of the other options

### The wait in the environment, and a check after the answer

- Good, because the protocol stays at version 1.
- Bad, because git, its helpers and anything they start see a different
  `DRAWBAR_LEASE_WAIT` than the caller set.
- Bad, because the daemon has already fetched into the other directory by the
  time the shim checks.

### An open descriptor for the working directory

- Good, because git would run in the caller's directory whatever its path
  names.
- Bad, because starting a child in a directory given by descriptor needs
  `fchdir` between fork and exec, which the standard library offers only
  through `unsafe` `pre_exec`, and the crate denies `unsafe_code`.
