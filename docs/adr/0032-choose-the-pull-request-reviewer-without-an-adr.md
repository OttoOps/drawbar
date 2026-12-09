---
status: accepted
date: 2026-12-09
---

# Choose the pull request reviewer without an ADR

This supersedes ADR 0013.

## Context and problem statement

ADR 0013 made Codex code review the gate on merges to `main`, through a
`codex-review` status. Naming the reviewer in an ADR tied a tool choice to an
architecture decision: when Codex credits ran low and review moved back to
CodeRabbit, the gate workflow, the ruleset and an accepted ADR all had to
change. The architecture decision is that every pull request gets an automated
AI review whose findings block merge. Which tool gives that review is an
implementation detail that changes with price, quota and quality.

## Decision drivers

- Every pull request to `main` gets an automated AI review of its head commit
  before merge, and passes on its own once the reviewer accepts it.
- The reviewer's findings block merge until resolved.
- No bot approval stands in for a human one.
- The reviewer can change without a new ADR, a new workflow or a ruleset
  change.
- A way past the gate when the reviewer is unavailable.

## Considered options

- One reviewer-neutral `ai-review` status, with the reviewer chosen by a
  repository variable.
- A status named after each reviewer, with an ADR per switch, as in ADR 0013.

## Decision outcome

Chosen option: the reviewer-neutral `ai-review` status. The `ai-review gate`
workflow sets it on the head commit from the reviewer that the `AI_REVIEWER`
repository variable selects, and has one adapter per supported reviewer. The
`main` ruleset requires `ai-review`, 0 approvals, review-thread resolution and
code-owner review. The `ai-review-skip` label and a maintainer's
`/ai-review skip` comment pass the check by hand, and release pull requests
from `ottoops-release-bot` pass. `.github/CONTRIBUTING.md` names the current
reviewer and says how to switch; switching is a variable change plus the
reviewer's own auto-review setting, with no ADR.

### Consequences

- Good: changing reviewer is a configuration change, recorded in the
  repository variable and CONTRIBUTING rather than an ADR.
- Good: findings still block through required thread resolution, and each
  adapter's own blocking signal (an approval, a finished review).
- Bad: a reviewer can join only once the workflow has an adapter for its
  signal.
- Bad: what "accepted" means differs by reviewer, as each adapter reads a
  different signal.
