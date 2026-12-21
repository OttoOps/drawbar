# Contributing to drawbar

Bug reports, fixes, tests, documentation, and platform ports are welcome.
`drawbar` is pre-1.0, so CLI flags, config keys, and daemon protocols may still
evolve.

Participation follows the [Code of Conduct](CODE_OF_CONDUCT.md). Report
suspected vulnerabilities through the private route in the
[security policy](SECURITY.md).

## Contributor signoff

Every human author, the maintainer included, must certify their contributions
under the [Developer Certificate of Origin 1.1](https://developercertificate.org/).
Read it before adding a `Signed-off-by` trailer to each commit you author:

```sh
git commit -s -m "fix: describe the change" --trailer "Github-Issue:#123"
```

Leave out the issue trailer when no issue applies.

**Your identity.** `-s` records your name and email from Git configuration, so
check that they identify you before committing. The signoff is a public, lasting
record, and a GitHub noreply email is acceptable when it matches your commit
identity. A DCO signoff is a rights attestation. It is separate from a
cryptographic commit signature and from GitHub's Verified badge.

**What you certify.** By signing off, you certify that you may submit the work
under the project's [Apache 2.0 license](../LICENSE). The Code of Conduct keeps
its own license. Confirm any employer permission you need. Preserve third-party
licenses and attribution, and raise unclear rights with the maintainer before
you submit the material.

**AI-assisted contributions.** A human must review the result, its sources and
licenses, and their own authority to submit it, then authorize their own
signoff. A tool must not add someone else's certification without that
authorization.

**Co-authors.** Each human co-author must add their own signoff as well as any
`Co-authored-by` credit.

**Fixing a missing signoff.** If your latest commit lacks your signoff and you
can make the certification:

```sh
git commit --amend --no-edit --signoff
git push --force-with-lease
```

For several unsigned commits, use an interactive rebase to edit and sign only
the commits you can certify, then push with `--force-with-lease`. Coordinate
before rewriting a shared contribution branch. Keep the original authors and
their signoffs, and never sign for someone else. Published `main` history is
not rewritten.

**Before merge.** The `DCO` check must pass alongside `check`. It checks that
every human commit in the PR has a `Signed-off-by` matching its author's email;
bot commits are exempt. Commits made in GitHub's web editor require a signoff
too.

## How changes land

Pull requests merge with **Rebase and merge**: your commits are replayed onto
`main` one by one, with no merge commit, and history stays linear. So each
commit in your branch should stand on its own:

- a Conventional Commit subject (50-char limit, imperative mood),
- a signoff (`-s`),
- a passing build and test suite.

Squash fixup commits yourself before review ends.

## Releases

You do not bump the version or push tags. On every push to `main`,
[release-plz](https://release-plz.dev) opens or updates a
`chore: release vX.Y.Z` pull request that bumps `Cargo.toml` and `Cargo.lock`
and adds the release to `CHANGELOG.md`, from the Conventional Commit subjects
since the last tag. While the version is `0.x`, `feat` or a breaking change (`!`
or a `BREAKING CHANGE:` footer) bumps the minor version and anything else the
patch. From `1.0`, a breaking change bumps the major version. Merging that pull
request tags the release, and the tag starts the release workflow, which
builds, signs, attests and publishes it
([ADR 0010](../docs/adr/0010-adopt-the-t3-codemode-release-pipeline.md)).

## What this project will and will not take

`drawbar` stays a local, client-side contention layer for coding agents' Git
and cargo builds that keeps upstream Git, cargo, GitHub/GitLab, and git-lfs
unchanged. It runs as the user who installed it and does not need privileges.
Changes that replace or patch Git or cargo, require a custom Git server, run as root or install anything
system-wide, write `core.fsmonitor` into shared Git config files, or weaken the
install, uninstall and tarball checks will be closed. Semantic merge and rebase
conflicts between agents are out of scope; they belong to the orchestrator.
The [roadmap](../docs/src/roadmap.md) lists what is planned next.

Keep these out of code, fixtures, docs and issue text:

- secrets, tokens, and credentials,
- machine-specific absolute paths,
- personal data or private email addresses,
- private repository names.

Test fixtures use made-up names such as `acme/widgets`.

## Find or propose work

Search [existing issues](https://github.com/OttoOps/drawbar/issues) before
opening one. Describe the problem you want to solve and how someone can
reproduce it. Discuss the approach in an issue before implementing a
substantial feature or a change to:

- the CLI flags and exit codes,
- the config file format,
- the lease lock path or the install layout,
- the systemd units.

Small fixes and documentation changes can go straight to a pull request.

Look for work in issues labeled
[good first issue](https://github.com/OttoOps/drawbar/labels/good%20first%20issue)
or [help wanted](https://github.com/OttoOps/drawbar/labels/help%20wanted).
Comment on an issue you plan to take so others can coordinate with you. New bug
reports and feature requests start with `needs-triage`, and maintainers handle
the triage labels.

Issues use the `## Flow` metadata block (`Parent`, `Blocked by`, `Track`,
`Priority`, `Touches`) so automated workflow tools can read the dependency
graph.

## Development setup

**Requirements.** Use Linux or macOS, Git, and Rust 1.85 or newer (the
`rust-version` in `Cargo.toml`). Linux gets every command. On macOS,
`drawbar gc-daemons` and the systemd timers are not available, because they
read Linux `/proc` and need systemd. CI runs the checks on Linux (x86_64 and
arm64) only, so run them yourself when you change code that branches on the
operating system. To change the installer or a workflow, also install
[ShellCheck](https://www.shellcheck.net/) and
[actionlint](https://github.com/rhysd/actionlint). To change the CI helper
scripts in `.github/scripts/`, you need Python 3.

**Get the code.** Fork the repository, clone your fork, and create a branch:

```sh
git clone https://github.com/YOUR_USERNAME/drawbar.git
cd drawbar
git remote add upstream https://github.com/OttoOps/drawbar.git
git switch -c fix/describe-the-change
```

**What needs a real install.** The test suite builds its own repositories and
fake `make` and `systemctl` programs, so it never downloads or compiles Git,
touches your `~/.local`, or reaches your systemd user manager. Only trying the
installer needs an install.

**Installer changes.** The release workflow's `install` job installs this run's
own archives from a fake release host on Linux and macOS, checks that
`~/.local/bin/git` runs the shim, and uninstalls. It runs on pull requests that
touch `src/`, `deploy/`, the Cargo files, the workflow or its helper scripts.
To try `deploy/install.sh` locally without replacing your own install, run it in
a clean environment with a scratch `HOME`, so it touches neither your binary,
your links, your Git config nor your systemd units:

```sh
cargo build --locked
scratch=$(mktemp -d)
archive=~/Downloads/drawbar-<version>-x86_64-unknown-linux-musl.tar.gz  # the archive you downloaded
env -i HOME="$scratch" PATH=/usr/bin:/bin bash deploy/install.sh \
  --archive "$archive" --sums "$(dirname "$archive")/SHA256SUMS"
env -i HOME="$scratch" PATH=/usr/bin:/bin bash deploy/install.sh --uninstall
```

To try `drawbar install` from your build instead, run the built binary the same
way:

```sh
env -i HOME="$scratch" PATH=/usr/bin:/bin target/debug/drawbar install
env -i HOME="$scratch" PATH=/usr/bin:/bin target/debug/drawbar uninstall
```

Leave out `--timers` in a scratch `HOME`: the units land in the scratch
directory, but `systemctl --user` still talks to your real user manager.

## Make and check your change

Keep a pull request focused on one change and match the surrounding style. For
a behavior change, add a regression test that exercises what a caller can
observe: the exit status and output of `git` through the shim, a command's
report, or what `install` and `uninstall` leave on disk. The files in `tests/`
show the pattern. For a change to the shim's per-call path, include the
`drawbar bench` overhead before and after.

Run the checks CI runs, from the repository root:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo build --locked
shellcheck deploy/install.sh        # when you change the installer
actionlint                          # when you change a workflow
python3 -m unittest discover -s tests/ci   # when you change a helper script
```

`cargo fmt` applies the formatting rather than just reporting it.

For documentation-only changes, build the site with `docs/build.sh`, check the
examples and links, and say that no code tests were needed. A change that
touches only `docs/`, `.github/`, `LICENSE`, `.coderabbit.yaml` or `.gitignore`,
or only Markdown files in the repository root, skips the Rust checks in CI.

## Submit a pull request

1. Use a short, imperative Conventional Commit subject of 50 characters or
   less, such as `fix: reject an empty lease wait`. When a commit addresses an
   issue, add its trailer with `git commit -s --trailer "Github-Issue:#123"`.
2. Push your branch to your fork and open a PR against `OttoOps/drawbar`'s
   `main` branch. Draft PRs are useful for work that needs early feedback.
3. Explain the change, link the issue, and list the checks you ran. Use
   `Closes #123` only when the PR fully addresses that issue.
4. Keep your branch current with `main` and respond to review comments. Before
   merge, the `DCO` check and CI must pass and review conversations must be
   resolved.

Discuss the code and its behavior respectfully. Be specific when reporting a
problem or suggesting a change, and allow time for maintainer review.

## AI review

Merging into `main` needs the `ai-review` status to pass. The `ai-review gate`
workflow checks the current head for reviews from CodeRabbit, HeyDeer, Codex
and Copilot. Any active request for changes or failed review blocks that head,
even if another reviewer approved it. Otherwise one passing review suffices.
Dismissed reviews and reviews of earlier commits do not count. Without a
verdict the status stays pending unless a fallback or skip applies. Pull
requests opened by `ottoops-release-bot[bot]` or `dependabot[bot]` pass
automatically.

When the reviewer is unavailable, a maintainer passes the check by hand in one
of two ways:

- The `ai-review-skip` label passes every commit of the pull request while it
  is on. It counts only when the person who added it last has write, maintain
  or admin permission on the repository and added it themselves. A label added
  by a bot or GitHub App, through a GitHub App acting for a person, or by
  anyone without write permission is ignored: the gate then decides as if the
  label were absent, and the run log says why the label was ignored.
- A `/ai-review skip <SHA>` comment, where `<SHA>` is the full 40-character
  SHA of the pull request's head commit, passes that commit and no later push.
  The workflow records the skip on that commit's status, so a later review or
  event does not undo it. It counts only from someone with write, maintain or
  admin permission on the repository, whatever their organization membership
  shows. A comment that names no commit, a shortened SHA, or a commit that is
  no longer the head when the workflow runs is ignored: comment again with the
  new head. Only direct comments and edits by the human author count.
  Deleting the comment does not revoke a recorded skip.

A commit status belongs to the commit, not the pull request. When two open
pull requests share a head commit, the status fails on both until all but one
are closed, so one pull request's review or skip never passes another. A
commit that no open pull request has gets a failing status, so a pull request
opened on it later starts from a failure, not from another pull request's pass.
That failure also shows on the last commit of a closed or merged pull request,
and on the commit a push left. The gate checks a commit again when a pull
request on it closes or moves to a new commit, so a pass on a commit that a
pull request left turns to failure, and a pull request left alone on a shared
head is checked on its own. The event of a push from a fork does not name the
commit the push left, and GitHub runs no workflow for a push while the pull
request has a merge conflict. After a push from a fork, the `ai-review relay`
workflow checks again both the previous distinct head from earlier
`pull_request` runs of `ai-review gate` on that fork and branch, regardless of
its status, and every commit whose `ai-review` passed among the pull request's
last 100 commits and the commits its last 100 force pushes replaced. One case
stays outside both lookups: a fork head that passed through `/ai-review skip`
while the pull request had a merge conflict, then had more commits pushed on
top before a rebase replaced them all, has no `pull_request` run and is not the
force push's `beforeCommit`.
Runs that check the same commit go one at a time, and a newer one cancels an
older one, so the last check of a commit sees every pull request that moved to
or from it. Runs started by a comment do not wait for the others, so every run
checks the commit again after it sets the status, and sets it again when the
answer changed in between, such as when the `ai-review-skip` label was removed.

If the evaluator cannot read the reviews, comments, check runs or commit,
the workflow posts an error on that head and fails. Other API failures, such
as failure to list pull requests or post a status, can leave the previous
status in place. Re-run the workflow or trigger it by changing a label.

The job with status write access fetches `.github/scripts/ai_review.py` by
Git blob ID and verifies it before execution. When editing the evaluator,
set `SCRIPT_BLOB` in `.github/workflows/ai-review-gate.yml` to the output of
`git hash-object .github/scripts/ai_review.py` and run
`python3 -m unittest discover -s tests/ci`.

In a merge queue, the workflow sets `ai-review` on the queue's merge commit.
That commit holds the pull request it was built for and every pull request
queued ahead of it, and it passes only when each of them passed on the revision
the queue took: that commit's latest `ai-review` status is a success the
workflow set for that pull request. A merge commit that is no longer in the
queue fails. As on a pull request, the workflow checks the group again after it
sets the status, so a queue change or a revoked pass while it ran turns the
status back to failure. A pass revoked after that check, while the group waits
to merge, does not reach the group: remove the pull request from the queue.
With the merge method, each queued pull request's revision is the second parent
of its merge commit in the queue, so the check is exact. With the rebase and
squash methods, the queue's commits do not name the revision they were built
from, and GitHub does not document that a push takes a pull request out of the
queue, so the workflow checks each pull request's head as the queue reports it
and reads the queue again afterwards. This repository allows only rebase
merges and a linear history, so its queue, if it had one, would use the rebase
method. The merge method's exact check needs a repository that allows merge
commits, such as one that copies this workflow.

The repository variable `AI_REVIEWER` lists reviewers in wait and retry
order, for example `heydeer,coderabbit`. It defaults to `coderabbit`. The
gate consults this list only when no supported reviewer has settled the
decision. If the list names only HeyDeer and HeyDeer runs out of credits,
a CodeRabbit approval of the same head still passes.

When every listed reviewer reports a credit or rate limit, the gate accepts
a line of the form `Reviewed with review-loop: <N> rounds with ...` in the
pull request description (positive N, outside fenced code blocks). The
branch must be in this repository and the author must be either
`ottoops-agents[bot]` or a human with write, maintain or admin permission.
Forks never qualify.

- `heydeer`: [HeyDeer](https://heydeer.ai/) reviews pull requests that are
  ready for review, and again after each push, up to five automatic reviews per
  pull request; `@heydeer review` reviews the latest commit and
  `@heydeer full review` the whole pull request. It skips pull requests from
  forks unless a maintainer asks it to review. It posts findings as a review
  with inline comments and reports on its `HeyDeer Review` check run. The
  status passes when that check succeeds on the head commit and HeyDeer has
  posted its review of this pull request at that commit, which it does on a
  clean review too. A failed check blocks merge. A skipped or cancelled
  check supplies no pass. The check run belongs to the commit, so the review
  ties the pass to the pull request it reviewed. It reads `AGENTS.md`
  and `CLAUDE.md` from the pull request and `REVIEW.md` from `main`; its other
  settings are in the HeyDeer app.
- `coderabbit`: [CodeRabbit](https://www.coderabbit.ai/) reviews pull requests
  that are ready for review, and again after each push until it has reviewed
  two commits, when it pauses; `@coderabbitai review` reviews the latest
  commit. CodeRabbit must approve the head commit. A green `CodeRabbit`
  check alone cannot pass the gate and a failed check blocks merge. Only
  Major and Critical findings block: it requests changes for those and
  approves once its threads are resolved. Minor and Trivial findings are
  advisory. To have it review again from scratch, a member of the OttoOps
  organization comments `@coderabbitai full review`. Its settings are in
  `.coderabbit.yaml`.
- `codex`: [Codex code review](https://learn.chatgpt.com/docs/third-party/github)
  comments with P0 and P1 findings and keeps a summary comment that records
  which commit it reviewed. An approval or a completed review marker for
  the head passes. A failed marker blocks unless it reports throttling.
  Comment `@codex review` to ask again.
- `copilot`: [GitHub Copilot code review](https://docs.github.com/en/copilot/using-github-copilot/code-review/using-copilot-code-review)
  posts its review as `copilot-pull-request-reviewer[bot]`. An approval
  or a submitted comment on the head counts as a pass. The gate recognizes
  quota notices by their opening sentence, so a review can discuss rate
  limits. Any other notice that Copilot could not review the pull request
  leaves it pending. A throttled retry preserves a prior pass on the same head.
  A comment cannot clear a request for changes.

Switching reviewers also means turning automatic reviews on for the new one
(`reviews.auto_review.enabled` in `.coderabbit.yaml`, Codex code review in the
Codex settings, or the review schedule in HeyDeer) and off for the old one.
Every reviewer's inline comments
are review conversations, so resolve each one, with a fix or a reply, before
merge.

Changes to the CodeRabbit configuration, `.inspan.json`, `AGENTS.md`, and
`.github/`, which holds the CI workflows and `CODEOWNERS`, also need approval
from a code owner listed in `.github/CODEOWNERS`.

Repository admins are bypass actors on the `main` ruleset and can merge
without a passing `ai-review` status.

## Architecture decisions (ADRs)

Record settled, non-obvious architecture choices as ADRs under `docs/adr/` and
index them in `docs/adr/README.md`, which has the template. Accepted ADRs are
immutable - supersede, never edit.
