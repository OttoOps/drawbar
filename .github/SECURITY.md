# Security policy

## Supported code

`drawbar` is under active pre-1.0 development. We investigate suspected
vulnerabilities on the current `main` branch. Include the commit or version you
tested so we can identify the affected code.

## Report a vulnerability privately

Use [GitHub private vulnerability reporting](https://github.com/OttoOps/drawbar/security/advisories/new).
Do not open a public issue or pull request with exploit details or live
credentials. The maintainer, `potto007`, reviews reports through the private
advisory and may invite people needed to investigate or fix the problem.

Include what you know:

- The affected component and commit or release version.
- Your OS, Git version, and relevant `drawbar` config (with private repo names
  and machine-specific paths redacted).
- The security impact and minimal reproduction steps.
- Any mitigation you have found.

## Scope

Reports about these components belong here:

- The `drawbar` / `git` shim binary: real-git resolution, loop prevention,
  argument parsing, config injection, and lease file locking.
- `drawbar build-git` source verification and install/uninstall symlink safety.
- `drawbard` Unix-socket permissions and single-flight request handling
  (Phase 2).
- `drawbar` maintenance and worktree cleanup commands.

In scope, for example:

- Path traversal, symlink attacks, or `PATH` hijacking that lets an untrusted
  binary execute in place of the real `git`.
- Option injection through untrusted arguments or repository paths.
- Unverified tarball extraction or arbitrary file overwrite during `install`,
  `uninstall`, or `build-git`.
- Socket or lock-file permission flaws on multi-user systems.

Out of scope here:

- Vulnerabilities in upstream Git itself (report to the Git security list).
- Other local processes running as the same user, which share the user's trust
  boundary.

Ordinary bugs, usage questions, and feature requests belong in
[GitHub Issues](https://github.com/OttoOps/drawbar/issues).
Conduct concerns follow the [Code of Conduct](CODE_OF_CONDUCT.md).
