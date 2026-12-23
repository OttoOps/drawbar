---
status: accepted
date: 2026-12-22
---

# Bind managed installs to the reviewed plan

## Context and problem statement

A program such as a settings panel can offer to install or update Drawbar.
Doing so changes which Git, Cargo, browser and Boat programs the user runs, so
the owner of the host has to see those changes before they approve them. The
state they reviewed can change before the install runs.

The installer of ADR 0008 prints prose and its preparation cannot be run on its
own. The updater of ADR 0018 skips the attestation check when `gh` is signed
out, and its exit code 1 covers a refusal, an unfinished swap and a failed
doctor alike.

How can a program show the exact changes, apply only those, and learn from one
result what happened?

## Decision drivers

- What the owner reviews and what the installer does must come from the same
  code.
- An unattended update needs proof that the attestation was checked.
- A caller has to tell "nothing changed" from "the new version already runs".
- Git, Cargo, browser and Boat routing, upload permissions and pool limits must
  survive a managed update.
- `drawbar update` and `drawbar uninstall` must still work by absolute path when
  the caller is gone or broken.

## Considered options

1. Share the installer: add a read-only preview, an apply bound to it, and a
   strict update mode, each with one JSON result.
2. Have the calling program reproduce the installer's checks and read its
   output.
3. Make every install, standalone ones included, ask for confirmation.

## Decision outcome

Chosen: option 1, because the preview and the apply run the same preparation,
so they cannot disagree about what an install does.

- `drawbar components --json` gives the protocol's schema, the version and the
  capabilities `install-plan`, `strict-update`, `bound-source` and `doctor`. A
  release without the command has no managed protocol.
- `install --plan --json` lists the changes and an ID, and writes nothing. The
  ID is a SHA-256 over the digests of both binaries, the paths, the links and
  what they replaced, the unit files on disk and the ones to write, the older
  lane copies it may remove, Git's global config, Drawbar's config, the
  Boat-only marker, npm's script shell and the setting that selects it, the real
  Boat CLI and the listed changes.
- `install --apply-plan ID --json` prepares again under the update lock and
  goes on only when the ID is the same. It replaces no file Drawbar did not
  make, adopts no older wrapper or lane, and takes no flag that would.
- The ID authorizes nothing. The caller authenticates the owner's approval and
  verifies the first binary before it runs it.
- `update --version vX.Y.Z --require-attestation --json` refuses a downgrade and
  requires `gh` to verify that `release.yml` built the archive from that
  release's tag. `--from-sha256` stops it when the installed copy is not the one
  the owner approved. It then plans and applies the refresh with the verified
  binary, which adds no link and changes neither the config nor the routing.
- Each run prints one JSON object. `status` says what state the install is in:
  `planned`, `installed`, `unchanged`, `blocked`, `incomplete`, `pending` or
  `unhealthy`. `reason` names the cause, so a stale plan, a foreign link, a
  wrong digest and a rejected attestation differ although all are `blocked`.
- A managed run refuses to write through a link or a directory that another user
  can change, and checks before it opens the update lock. As in ADR 0036, a
  directory that only the user's private group can write to passes, because a
  `002` umask makes such directories.
- An interrupted swap keeps the recovery marker of ADR 0018. A managed update
  reports it as `pending`, whatever `--from-sha256` says, and leaves it to a
  standalone `drawbar update`.

### Consequences

- A caller can show the changes and trust the result without knowing how the
  installer works.
- An install from before the protocol, such as 0.36.3 or 0.37.0, needs one
  standalone `drawbar update` before a program can manage it.
- Taking over a link, an older lane or a missing shim still needs a person to
  run `drawbar install`.
- The lock keeps out other Drawbar installs. Another program can still change a
  file between the last check and the write, so a caller should check the
  routing again afterwards.
- Anything the installer reads later has to be added to the plan's ID, or a
  change to it will not make the plan stale.

## Pros and cons of the other options

### Reproduce the installer in the calling program

- Good, because Drawbar stays as it is.
- Bad, because the copy goes wrong as soon as the installer changes, and the
  owner then approves changes other than the ones made.

### Confirm every install

- Good, because no install goes ahead unseen.
- Bad, because it breaks scripts and `drawbar update`, and a confirmation in
  Drawbar cannot tell who approved a change in another program.
