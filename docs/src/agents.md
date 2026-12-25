# Keep agent builds and tests on Boat

Use this mode on a Linux workstation that runs several coding agents. Drawbar
sends heavy agent jobs to Boat even when the desktop is idle. When the pool is
full, jobs wait for capacity or exit with a reason. Neither a queue timeout nor a
failed remote job starts a local copy.

## Set up once

Install [Drawbar](installing.md) and sign in to the Boat account the
[pool](boat-pool.md) uses. Put `~/.local/bin` first on `PATH`. Keep the Cargo
lane and pool enabled. Use the normal home, config and state directories.
The npm integration needs npm on `PATH`.

```sh
drawbar doctor
drawbar pool status
drawbar agents enable
```

`enable` registers an npm script shell and writes the policy beside the
installed binary. Running it again checks the same setup. It preserves
repository permissions and spending settings. If you use a different npm script
shell, the command reports the conflict and leaves it intact.
Run setup with npm's default user config (`~/.npmrc`). Drawbar refuses a
redirected `npm_config_userconfig` and checks the directory containing
`npm-shell` and its parents before registration. If it reports a writable
directory, review the permissions on the path it names before trying again.

While this mode is enabled, `drawbar update` and the current installer refuse
a release that cannot keep it. Run an uninstall or disable the shims only
from an owner's terminal outside an agent.

## Check a project

Run `drawbar agents status` from the directory you plan to work in. It shows
whether Drawbar recognizes the session as an agent, whether local exceptions are
open, which uploads are approved, whether npm uses the launcher here and which
shims are missing from `PATH`. Use `--json` in a setup check.

An owner can approve the current GitHub origin from an interactive terminal
outside the agent. Choose the command that matches the work.

| Owner command | Working copies Boat may receive |
| --- | --- |
| `drawbar agents allow cargo` | This origin's Cargo projects |
| `drawbar agents allow browser` | This origin's browser and frontend projects |
| `drawbar agents allow both` | Both kinds of work from this origin |

Approval covers other worktrees of that origin. A copy without Git has no origin
to check, so its Cargo runs stop with exit 77 whatever `Cargo.toml` names.
Approval permits sending the current
files, **including uncommitted changes and untracked files**. The lanes leave
out Git-ignored untracked files and filter names such as `.env*`, `*.pem`
and `credentials*`. Review the working copy before approving it. Filename
filters cannot identify all sensitive data. Cargo uploads include the
submodules that are checked out, through the same filters. Each submodule's own
origin needs approval too: run `drawbar agents allow cargo` inside it, or
deinitialize it when the build does not need it. The two lists live in
`~/.config/drawbar/config.toml` under `lane.cargo.offload_repos` and
`lane.browser.repos`. For an unlisted project Drawbar stops before an upload.

For browser work, run `browser-lane golden OWNER/REPO` once in a checkout of the
approved repository to prepare a [snapshot](browser-lane.md#setting-it-up). It
sends the default branch's committed files from there, so the repository can be
private. The project needs an npm lockfile. For Cargo, check the
[base snapshot and toolchain](cargo-lane.md#installing) before the first run.

## Work normally

```sh
cargo test --workspace
cargo clippy --all-targets -- -D warnings
cargo build --release
browser-lane -- npx playwright test e2e/queue.spec.ts
browser-lane --shards 6 -- npx playwright test
browser-lane --out shots -- env SHOTS=@out node capture.js
```

- Cargo builds, checks, links, tests, Clippy and Nextest use Boat. Build and
  `rustc` runs return top-level executables and libraries under the requested
  target directory. Without `--target-dir`, Drawbar asks local `cargo metadata`
  for the path, including Cargo's environment and config settings. This runs
  offline without resolving dependencies. If it fails, specify `--target-dir`.
  Drawbar uses Python 3 to copy artifacts back, then prints Cargo JSON with
  local paths for the returned files in `executable` and `filenames`.
  Dependencies and incremental build caches stay in the sandbox. Out-of-tree
  manifests, local installs and automatic source fixes need a local exception.
  Set `mutants_remote = "auto"` for mutant grading within the cost limit.
- Prefer `browser-lane -- COMMAND...` for whole npm scripts, Node helpers and
  screenshots. Only the sandbox's environment travels with the run. Pass
  required values explicitly with `env`. Use `--with` for a helper directory and
  `--out` for files to bring back.
- With the npm shell active, ordinary `npx playwright test`, `npm exec` and npm
  scripts that call `playwright test`, `vitest run`, `tsc --noEmit` or
  `vite build` also use Boat. Vite builds replace a Git-ignored `dist/` once the
  transfer succeeds and the new files pass validation. If Vite keeps existing
  files on Boat (`emptyOutDir: false`), Drawbar also keeps them here.
  A failed transfer leaves the last build in place. Replacing an existing
  directory requires atomic exchange on the destination filesystem. Drawbar
  uses `mv --exchange` or calls Linux `renameat2` through Python 3.
  Automatic output requires
  the current project root and refuses links, special files and nested
  repositories. For a different root or output directory, name both paths
  explicitly with `browser-lane --out app/dist -- npx vite build app --outDir @out`.
  Use the explicit lane for an entire multi-step script.
  Custom browser commands such as an `e2e` script that starts a Node helper
  can stop with exit 77. Use `browser-lane -- npm run e2e` for the entire
  script. For screenshots, use `--out` and `@out`. Check `drawbar doctor` in
  each package because project npm settings can override the user setting.
- Formatting, metadata and interactive previews stay local. `npm run dev`
  with Vite serves the site here. An agent's `cargo run` can compile and link,
  so it uses Boat. To run a Rust server on localhost, use a local exception
  for that command. Spell out Cargo aliases so Drawbar can route them.

## When a job stops

| Result | What to do |
| --- | --- |
| `75` | Check `drawbar pool status`. Wait for a free slot, a refreshed allowance or the named setup issue to clear. Retry once when it makes sense. |
| `77` | Check `drawbar agents status`. Remove an inherited override or ask the owner about the stated restriction. |
| Test or compiler failure | Fix the reported cause. The original command's failure comes back from Boat. |

`drawbar pool status` reports remaining included hours and estimated hours
already committed through sandbox auto-stop. The pool counts starts in flight,
machine sizes and browser leases. A positive `pool.min_plan_hours` keeps a
reserve after projected use and refuses paid starts. If Boat does not confirm
whether it created a sandbox, Drawbar holds the slot and its projected hours
for the start timeout plus the sandbox lifetime. Older Cargo slots without
a recorded size count at the largest rate. Leave paid overages off at
the provider as well. Drawbar cannot account in advance for work submitted
through other machines or accounts.

## Make one local exception

For a test that needs a device, a service on localhost or a file that cannot
travel, the owner runs `drawbar agents local on` in a foreground interactive
terminal outside the agent. Then the agent can request just the command it needs.

```sh
CARGO_LANE=local cargo test needs_local_service
BROWSER_LANE=local browser-lane -- npx playwright test e2e/device.spec.ts
```

The switch is shared by all agent sessions for that user. Keep it open only
for the exception. The owner closes it with `drawbar agents local off` and
checks `drawbar agents local status`. Removing the login runtime directory
also closes it, and so does `drawbar uninstall`. The exception belongs to the
installation that opened it. Another installation or a fresh enable after
uninstall starts closed. Ordinary commands still use Boat while exceptions
are open.
An environment variable alone cannot open the switch.

## Scope

Drawbar recognizes common agent environments, the T3 agent slice and Linux
process ancestry. With routing enabled, jobs without a controlling terminal
also use Boat, including user services launched without agent environment
variables. An unreadable or ambiguous ancestry takes the agent path.
This protects against accidental local execution through the installed shims
and npm integration. A program calling an absolute compiler path, a custom
Node script starting a browser directly, or a process able to replace
same-user files is outside that guarantee. Use the explicit lane for custom
runners. For isolation from untrusted programs, use a separate OS identity
with its own permissions.
