---
status: accepted
date: 2026-12-03
---

# Gate merges on a Codex review status instead of CodeRabbit's approval

## Context and problem statement

`main` required one approving review. The maintainer's agents open pull
requests under the maintainer's own account, so CodeRabbit's automatic
approval was the review that satisfied the rule. At this repository's pull
request volume, CodeRabbit's weekly review limit drops it to one review an
hour, so reviews were slow or skipped and merges waited on them.

Codex code review, included in the maintainer's ChatGPT plan, reviews pull
requests on GitHub but only comments; it never submits an approving review, so
it cannot satisfy a required-approval rule. On a benchmark of one pull request
(`docs/research/ai-reviewer-quality-2026-12/` in OttoOps/inspan), Codex
reviewing the whole project matched or beat CodeRabbit's first round.

## Decision drivers

- Every pull request to `main` gets an AI review of its head commit before
  merge.
- No bot approval stands in for a human one.
- Findings still block until resolved.
- A way past the gate when Codex is unavailable.

## Considered options

- A required `codex-review` commit status, set by a workflow from Codex's
  review summary comment, with required approvals set to 0.
- A GitHub App that approves once Codex's review of the head is clean.
- Required approvals set to 0, with Codex advisory only.

## Decision outcome

Chosen option: the required `codex-review` status. The `codex-review gate`
workflow runs on pull request events and on comments from Codex. It reads the
`codex-review-state:v1` marker in Codex's summary comment and sets the status
on the head commit: pending until Codex has finished reviewing that commit,
success once it has, failure if the review failed. The `main` ruleset requires
the status, keeps required review-thread resolution and code-owner review, and
requires 0 approvals. Release pull requests from `ottoops-release-bot` pass,
and the `codex-review-skip` label passes the check by hand. CodeRabbit stays
installed with automatic reviews off, for `@coderabbitai review` on request.

### Consequences

- Good: no rate-limited approval holds merges, and the gate proves a review of
  the exact head commit.
- Good: Codex's P0 and P1 findings still block through required thread
  resolution.
- Bad: the status depends on an undocumented marker in Codex's comment. If
  OpenAI changes it, the status stays pending until the workflow is updated or
  the skip label is used.
- Bad: release pull requests no longer need a maintainer's approval to merge.
