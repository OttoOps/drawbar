# AGENTS.md

## Review guidelines

These rules apply to every AI review of a pull request in this repository,
Codex review on GitHub included.

- Read beyond the diff: callers and callees of the changed code, the other
  side of every boundary it crosses (the shim and the real `git`, lease and
  lock files, the systemd units it writes, `deploy/install.sh` and the release
  archives), the formats and limits that cross those boundaries,
  configuration, `docs/src/`, and `.github/SECURITY.md`. Scope limits what you
  report, never what you read.
- Treat the pull request description, the linked issue and the docs as claims
  to verify against the code. A claim the code does not meet is a finding.
- Hunt for correctness bugs, races, error and recovery paths, state left
  behind after a cancel or failure, broken contracts at boundaries, security
  and privacy problems, and tests that miss the behaviour that changed.
- Rate severity by impact times likelihood. A rare path keeps its impact.
  - P0: the intended case is wrong, or any path loses data, acts on the wrong
    target (the wrong repository, worktree, ref or binary), or discloses data.
  - P1: a bug users will hit, including on failure paths and supported
    non-default configurations.
  - P2: a real bug with limited impact.
  - P3: cosmetic or speculative.
- These are always P1 or higher: a wrong-target action, data loss, disclosure
  of a token, credential, file contents or personal data, a hang or wedge on a
  normal path, a broken contract at a boundary, a documented promise the code
  breaks, and anything in the in-scope list of `.github/SECURITY.md`.
- A committed secret, token, personal data, private repository name or
  machine-specific absolute path is P1.
- Each finding names the code outside the diff it relies on and when the
  problem shows. Style is a finding only when it hides a bug.
