---
status: accepted
date: 2026-12-22
---

# Run browser commands on boat, in sandboxes of the agent class

## Context and problem statement

Agents that work on a web interface run Playwright over and over, for tests and
for screenshots they compare. On one 16-CPU desktop, headless Chrome used about
6 CPUs and the load average passed 40, from about 1,700 `playwright test` calls
in a week. The cargo lane (ADR 0012) and the pool (ADR 0041) take Rust builds
off the desktop. Nothing did the same for browsers.

How does a browser run reach boat, and which sandbox does it use?

## Decision drivers

- An agent changes one command and gets the same output, exit code and files.
- Screenshots match the ones taken on the desktop.
- One pool, one reaper and one count of starts (ADR 0041).
- No login of the account is in a sandbox that runs project code.
- Files leave the machine only for repositories the owner named.

## Considered options

1. A lane script, `browser-lane`, that runs the whole command in a sandbox of
   the pool's `agent` class.
2. The same with a pool class of its own.
3. Test runners here that drive browsers on boat.
4. A shim for `npx`.

## Decision outcome

Chosen: option 1.

- **The command.** `browser-lane -- COMMAND` is the fifth lane script. It sends
  the worktree, runs the command, streams its output and exits with its code.
  Exit 75 and 77 mean what they mean in ADR 0041.
- **The sandbox.** It comes from
  `drawbar pool acquire agent -- --from web-golden-OWNER--REPO --type TYPE`. The
  agent class pools by shape, so runs of one repository reuse one warm sandbox.
  A run that ends hands it back. One that was interrupted, lost, or failed before the
  command started retires it.
- **The snapshot.** `browser-lane golden` builds `web-golden-OWNER--REPO` in a
  one-shot sandbox (ADR 0045) with the packages, the browser and the desktop's
  fonts. One-shot sandboxes are made with `--no-env`, and boat keeps that for every
  sandbox started from their snapshot. So the lane does not pass `--no-env`
  itself, which would make the pool delete the sandbox after each run (ADR
  0044). Each run checks for logins before it sends a file.
- **The tree.** The worktree goes as a git bundle against the newest commit the
  sandbox has. The bundle comes from a temporary index and object directory, so
  the repository gains no object and no ref. The sandbox checks it out and
  removes every other file but `node_modules`.
- **The list.** `lane.browser.repos` is empty by default, and an agent session's
  override cannot change it.
- **Updates add the link.** `drawbar install --refresh-units` links a lane script
  that is missing while another one is drawbar's, so an update brings a script
  that the earlier release did not have.

### Consequences

- Good: a one-file run takes 5-9 s more than its tests, and leaves the desktop's
  CPUs alone.
- Good: the pool needs no new class, key or reaper rule.
- Bad: browser runs share `pool.agent.max_running` with every other agent
  sandbox, so a sharded run can hold all of them.
- Bad: `npx playwright test` still runs on the desktop unless the agent uses the
  lane. A project can refuse it in its Playwright config with
  `BROWSER_LANE_RUN`.
- Bad: the snapshot is cloned without a login, so only public repositories work,
  and only npm projects.
- Bad: a release without `browser-lane` leaves the link after a downgrade, and
  its uninstall does not remove it.

## Pros and cons of the other options

### A pool class of its own

- Good: its own reserve and limit, so browser runs and other agents cannot block
  each other.
- Bad: a second class with the agent class's rules and new config keys. It can
  follow if the shared limit proves too small.

### Test runners here that drive browsers on boat

- Good: the tests keep access to local services.
- Bad: each browser call takes about 147 ms, and a screenshot spec took 70 s
  instead of 27 s. The project's build and test runner also stay on the desktop.

### A shim for npx

- Good: agents change nothing.
- Bad: it sits in front of every `npx` call, and Playwright also starts through
  `node_modules/.bin`, npm scripts and its own API.
