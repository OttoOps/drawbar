---
status: accepted
date: 2026-12-21
---

# Count all supported reviews of the head commit

## Context and problem statement

[ADR 0032](0032-choose-the-pull-request-reviewer-without-an-adr.md) let
maintainers select reviewers with `AI_REVIEWER`. The gate ignored a valid
approval when the selected reviewer ran out of credits. It could also miss
a request for changes from a reviewer outside the list.

## Decision drivers

- Accept a review of this pull request at its current head.
- Keep findings blocking even when automatic review settings change.
- Keep an explicit retry order and a limited fallback for throttled reviews.

## Considered options

1. Evaluate all supported reviewers on every head.
2. Require maintainers to list every reviewer that can give a verdict.

## Decision outcome

Choose the first option. This supersedes the reviewer selection rule of
ADR 0032. A request for changes or failed review blocks the head. Otherwise
one passing review suffices. Only in the absence of either verdict does
`AI_REVIEWER` determine whom to wait for and which reviewers must report
throttling before a first-party pull request can use review-loop provenance.

A HeyDeer check belongs to a commit. Its success needs a matching review by
HeyDeer on the pull request. Keep the shared-head and merge queue checks,
human skips, release exemption, code owner review and thread resolution.
[Contributing](../../.github/CONTRIBUTING.md#ai-review) defines each signal.

The workflow fetches the evaluator by Git blob ID and verifies the content
before running it with status write access. The fork relay continues to use
the trusted workflow. Neither job checks out the pull request.

### Consequences

- A manual review can pass or block a head regardless of the retry list.
- Missing review data can block a merge. The gate must read all providers
  before accepting an approval.
- Evaluator edits require a matching workflow pin. The workflow tests run
  the pinned content through the same verification step.

## Pros and cons of the other options

### List every reviewer

A shorter list could reduce API reads. Keeping the list complete would
also require every supported reviewer to report throttling before the
fallback could apply, including reviewers with automatic reviews turned off.
