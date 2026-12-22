---
status: accepted
date: 2026-12-22
---

# Require Boat for agent builds and tests on an opted-in workstation

## Context and problem statement

Many agents can decide to start a job while the machine still looks idle.
A set of local compilers can fill the build slice just as several Playwright
suites start headless Chrome outside it. A shell variable or an infrastructure
error can also send work back to the same desktop. Multiple acquisitions can
each see enough included hours for one sandbox and spend that allowance
several times.

How can the operator protect the workstation, keep a local development server
usable and share a single allowance across independent sessions?

## Decision drivers

- Ordinary commands should work from a fresh agent session and a new worktree.
- Uploads include uncommitted work. Each repository needs an owner's decision.
- Local capacity and included plan hours are independent limits. A shortage of
  one must never be permission to use the other.
- A remote build must return usable build products.

## Considered options

- Rely on agent instructions and load thresholds.
- Route every command remotely, including interactive work.
- Make the installed shims enforce an operator-selected agent policy. Keep
  lightweight and explicitly interactive entry points local.

## Decision outcome

Choose the third option on Linux. `drawbar agents enable` stores the policy
beside the installed binary and registers a user npm script shell. It leaves
the upload lists and pool limits unchanged. `drawbar agents status` reports
the result for the current origin and npm project. Only a foreground operator
terminal outside an agent may approve that origin or open local exceptions.

With the policy enabled, agent Cargo builds, checks, links, tests and grading
use Boat even while idle. Build runs use Cargo's artifact messages to return
executables and libraries without copying dependency caches. npm puts the
lane's command wrappers ahead of project binaries for supported frontend
commands. Whole scripts and custom launchers use `browser-lane`. A local
development server remains usable. A variable can request a local job only
while the owner has allowed one. Closing the switch affects subsequent runs.

Under this policy the routing and fallback decisions supersede those parts of
ADRs 0012, 0040, 0042 and 0049. Standard mode keeps the prior behavior.
An unavailable pool gives a bounded wait or exit 75. An unsupported local
request or an unapproved upload exits 77. The policy recognizes common
agent markers, process ancestors and the T3 agent slice. It cannot isolate
programs with permission to change the installation or launch arbitrary
executables as the same user.

Extend ADRs 0043, 0045 and 0051. Use the installed user's config and state
for the managed queue even with project-specific XDG settings. Account for
starts in flight in each time window. With a positive included-hours
reserve, account for sandbox size and time through auto-stop under the shared
lock before granting a start, resume or extension. Refuse a paid start, a
missing hours balance or a projection below the reserve. Existing size,
group, growth, easing and start limits still apply.

## Consequences

- Agents queue behind one another even on an idle workstation.
- Setup is explicit and can be inspected without starting a sandbox. A new
  worktree of an approved origin needs no new entry.
- The estimate can refuse work that would have finished early. A provider
  spending cap still matters for external clients and delayed usage reports.
- File-local dependencies need deliberate exceptions. Browser launches outside
  the npm shell and the installed lane require an explicit wrapper.
- A shared switch is easy to inspect but applies to every session of the same
  user while open. Close it promptly.

## Confirmation

Exercise the installed shims against disposable Git projects, fake Cargo,
offline npm and a simulated Boat account. Check concurrent quotas, lost
sandboxes, returned build outputs, owner-only operations and an interactive
preview. For a live check, match a known job's remote exit and decision record
against local process observations.
