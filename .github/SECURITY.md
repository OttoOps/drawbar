# Security policy

## Supported code

`drawbar` is under active pre-1.0 development. Security fixes go to the latest
release, v0.1.0, and to the current `main` branch. We investigate suspected
vulnerabilities in those two. Include the commit or version you tested so we can
identify the affected code.

There is no maintained older release series or backport commitment. When
`drawbar` reaches 1.0, this section will name the series that receive fixes.

## Report a vulnerability privately

Use [GitHub private vulnerability reporting](https://github.com/OttoOps/drawbar/security/advisories/new).
Do not open a public issue or pull request with exploit details or live
credentials. The maintainer, `potto007`, reviews reports through the private
advisory and may invite the people needed to investigate or fix the problem.

Include what you know:

- The affected component and commit or release version.
- Your OS, Git version, and relevant `drawbar` config (with private repo names
  and machine-specific paths redacted). `drawbar doctor` and
  `drawbar status --json` print most of it.
- The security impact and the steps to reproduce.
- A minimal proof of concept that uses made-up repositories and a small script
  or command sequence.
- Any mitigation you have found.

Remove tokens, credentials, machine-specific absolute paths, and personal data
from attachments and from any script or log you paste. Test only on systems you
control or have permission to assess.

If details have already been posted publicly, link that post in the private
report and avoid adding further exploit detail there.

## Scope

Reports about these components belong here:

- The `drawbar` / `git` shim binary: real-git resolution, loop prevention,
  argument parsing, config injection, and lease file locking.
- `drawbar build-git` source verification and install/uninstall symlink safety.
- `drawbar maintenance` and `drawbar gc-daemons`, and the systemd user units
  that `drawbar install --timers` writes.
- The `drawbard` user daemon (`drawbar daemon`), its Unix socket and protocol,
  and the `drawbard.service` unit that `drawbar install --drawbard` writes.
- `drawbar worktree audit` and `drawbar worktree prune`, and the systemd user
  units that `drawbar install --prune-worktrees` writes.
- `drawbar pool`: how it finds the real boat CLI, its state directory and
  locks, and which boat sandboxes it stops or deletes.
- The `cargo` shim and the cargo lane that `drawbar install` installs: real-cargo
  resolution, loop prevention, the lane directory under
  `~/.local/opt/drawbar/lane` and its locks, the lane's scripts in
  `contrib/cargo-lane`, and the systemd user units install writes for them.
- drawbar's `boat` shim, `~/.local/bin/boat`: the commands it refuses, which
  sandbox a `boat stop` or `boat delete` hands back, the boat config each call
  uses, and the `drawbar-pool-reap` units `drawbar install` writes with it.
- `browser-lane`: which repositories' files it sends to boat, which files it
  leaves out, and where it unpacks what comes back.
- `deploy/install.sh` and `drawbar update`: their checksum and attestation
  checks and what they unpack and install.

In scope, for example:

- Path traversal, symlink attacks, or `PATH` hijacking that lets an untrusted
  binary execute in place of the real `git` or the real `cargo`.
- A lane directory, script or unit that another user can change, or that
  install or uninstall removes while a cargo run still uses it.
- Option injection through untrusted arguments or repository paths.
- Unverified tarball extraction or arbitrary file overwrite during `install`,
  `uninstall`, or `build-git`.
- Lock-file permission flaws on multi-user systems.
- A drawbard request, which carries the caller's environment, or its answer
  reaching another user, or drawbard running a fetch in a directory or with a
  git another user chose.
- A release archive that `deploy/install.sh` or `drawbar update` installs after
  its checksum or attestation check should have failed.
- `drawbar worktree prune`, by hand or on its timer, removing a worktree or
  deleting a branch its skip rules should have kept, or acting in a repository
  another user could change.
- `drawbar pool` running a `boat` other than the real CLI, stopping or deleting
  a sandbox it neither holds nor names as a pool sandbox, using a state
  directory another user can change, or writing an agent's environment values
  anywhere but to `boat new`.
- The `boat` shim running a `boat` other than the real CLI, letting a command it
  refuses reach boat, handing back, stopping or deleting a sandbox another
  agent's lease holds, or running any caller's command, cargo-lane's
  included, with the pool's boat config.
- `browser-lane` sending a file of a repository that `lane.browser.repos` does
  not list, a file it says it leaves out, or any file to a sandbox that holds
  the account's logins.

Out of scope here:

- Vulnerabilities in upstream Git itself (report to the Git security list).
- Other local processes running as the same user, which share the user's trust
  boundary. That includes one that gets around the `boat` shim's refusals or
  lease owners on purpose, since it can call the real boat or set any variable.

Ordinary bugs, usage questions, and feature requests belong in
[GitHub Issues](https://github.com/OttoOps/drawbar/issues).
Conduct concerns follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Triage and disclosure

The maintainer reviews reports, asks for missing details, and coordinates fixes
and disclosure with the reporter through the private advisory. Timing depends
on severity and maintainer availability. There is no guaranteed acknowledgement
or fix deadline, and no bug bounty.

For a confirmed issue, we aim to publish an advisory alongside a fix or a
useful mitigation, naming the affected commits or versions and the fix.
Reporters are credited when they want to be. Keep exploit details and proposed
fixes in the private advisory while we coordinate publication.
