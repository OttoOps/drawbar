---
status: proposed
date: 2026-12-22
---

# Bind managed installs to the reviewed plan

## Context and problem statement

A board can offer an optional Drawbar installation. Installing it can change
which Git, Cargo, browser and Boat programs a user runs. The host owner needs
to see those changes before authorizing them. The updater in ADR 0018 can
also succeed without a signed-in GitHub client. An unattended caller needs
proof that verification ran and must know whether the swap happened.

## Considered options

1. Have the board reproduce the installer and inspect its output.
2. Share the native installer, with a read-only preview and a strict update mode.
3. Make every standalone install require a graphical confirmation.

## Decision outcome

Choose option 2. The installer uses the same preparation code for preview and
apply. Bind the reviewed plan to both executable digests, the user's paths,
configuration, link identities, affected unit files and planned operations.
Repeat preparation under the installer lock. Refuse changes, adoption, lane
migration and policy changes. A plan identifier lets a caller compare the
state it reviewed. The caller must still authenticate the host owner's
approval and verify the first binary before executing it.

For managed updates require an explicit version and verify that the archive
came from the release workflow on its matching tag. Compare the installed
digest if supplied by the caller. Preserve existing routing and require the
target's refresh plan. Report one machine-readable outcome with a separate
state for an installed binary whose doctor failed. An interrupted swap
retains the existing recovery marker. Standalone update remains available
by absolute path.

## Consequences

Older releases stay visible to callers that can read the version. They
need a standalone upgrade to gain managed update support. A failed doctor
can require human action. Changes outside the installer lock can still
happen during apply, so callers should recheck effective routing afterward.
