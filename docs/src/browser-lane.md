# browser-lane

`browser-lane` runs a browser command, such as `npx playwright test` or a script
that takes screenshots, in a [boat](https://boat.dev) sandbox instead of on this
machine. It is for agents that work on a web interface and start headless Chrome
again and again. It is one of the [cargo lane](cargo-lane.md)'s scripts, so
`drawbar install` installs it on Linux, and its sandboxes come from
[the boat pool](boat-pool.md)
([ADR 0049](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0049-run-browser-commands-on-boat-from-the-agent-class.md)).

```sh
browser-lane -- npx playwright test e2e/queue.spec.ts
browser-lane --out shots -- env SHOTS=@out npx playwright test e2e/shots.spec.ts
browser-lane --with ~/kit --out shots -- node @with/shoot.cjs @out
browser-lane --shards 6 -- npx playwright test
```

## Setting it up

1. List the repositories whose browser runs may go to boat, in
   `~/.config/drawbar/config.toml`. The list is empty by default, and a run in
   any other repository exits `77`:

   ```toml
   [lane.browser]
   repos = ["acme/widgets"]
   ```

2. Build the snapshot that repository's sandboxes start from, in a checkout of
   it:

   ```sh
   browser-lane golden acme/widgets
   ```

   It sends the committed files of the default branch, without their history, to
   a one-shot sandbox from the pool. The sandbox needs no GitHub login, so a
   private repository works too
   ([ADR 0056](https://github.com/OttoOps/drawbar/blob/main/docs/adr/0056-build-browser-goldens-from-a-checkout.md)).
   Tracked `.env*`, `*.pem` and `credentials*` files stay here. The default
   branch is the one this checkout last fetched, so run `git fetch` first when
   you want the newest.

   Outside a checkout, it uses the checkout that a run or a golden of that
   repository last used, as long as its `origin` is still that repository.
   Without one, or when `repos` does not hold that `origin` with the same
   capitals, it clones from GitHub, which works only for a public repository.

   The snapshot runs `npm ci` for packages whose lockfile includes Playwright,
   Vite or Vitest. Other npm projects install dependencies on their first run.
   Only projects with Playwright install headless Chromium. The snapshot also
   copies this machine's `system-ui`, `sans-serif`, `serif` and `monospace`
   fonts so text in screenshots looks as it does here. It saves the sandbox as
   `web-golden-<owner>--<repo>`, in lowercase.

   With no repository named, `browser-lane golden` builds the snapshot of each
   one in `repos`. `cargo-lane golden` with no repository does that after the
   cargo snapshots, so `cargo-lane-golden.timer` refreshes both every day.

3. Use `browser-lane` for whole scripts and direct browser launches. With
   [agent routing](agents.md) enabled, the npm script shell also catches
   `npx playwright test`, npm scripts invoking Playwright, Vitest runs,
   `tsc --noEmit` and `vite build`. Check `drawbar agents status` from the
   package directory. A project npm shell can take precedence.

The project needs a `package-lock.json`: the lane installs with `npm ci`.

## What a run does

1. It gets a sandbox started from that snapshot from the pool's `agent` class,
   which prefers one that is still running from an earlier run.
2. It sends the worktree as it is now, with uncommitted and untracked files, as
   a git bundle of what the sandbox lacks. Files git ignores stay here, and so
   do `.env*`, `*.pem` and `credentials*`, and a `node_modules` that is a
   symlink. Nothing is written to your repository. When your repository lacks
   the commit the snapshot was built from, the bundle holds the whole tree until
   you run `git fetch` or build a new snapshot. The sandbox then holds exactly
   that tree and `node_modules`, so a build output such as `dist/` is built
   there.
3. It runs `npm ci` when `package-lock.json` differs from the last install's.
4. It runs the command in the same directory of the worktree, prints its output
   as it comes, and exits with its code.
5. It hands the sandbox back to the pool.

A `playwright test` that names no `--workers` or `-j` gets
`lane.browser.workers` (4).

The command runs with the sandbox's environment. Set the variables it needs in
the command, with `env NAME=value`. A service on this machine cannot be reached
from there.

When the command fails, `test-results/` and `playwright-report/` come back to
the same directory here. They replace files of the same name from an earlier run
and leave the others. A local Playwright run deletes all of `test-results/` when
it starts. A directory does not come back when git tracks or does not ignore a
file in it here, or when it is a link here. The lane says so, and the directory
stays in the sandbox until the next run there.

When a copy fails, which includes a directory that the command made a link, the
lane says so and deletes the sandbox. A command that passed then exits `75`. One
that failed keeps its own code. Links inside a directory are left out of every
copy, and the lane says how many.

## Files in and out

- `--out DIR` copies back what the command wrote below `@out`. An argument that
  is `@out` or starts with `@out/`, alone or after a `=`, becomes a directory in
  the sandbox.
- `--with DIR` sends a directory from outside the worktree, which `@with` names
  in the same way. `.env*`, `*.pem` and `credentials*` stay here. Its scripts can
  import from the project's `node_modules`.

## Shards

`--shards N` splits one `playwright test` over `N` sandboxes with Playwright's
`--shard`. Each shard's output is printed when that shard finishes, and a list
of the failed tests of all shards comes last. The exit code is that of the first
shard to fail, or `75` when none failed and one exited `75`.

The files of shard `I` come back to a `shard-I/` in each directory, such as
`shots/shard-2/` or `test-results/shard-2/`, so no shard overwrites another's
report.

All agent sandboxes on the machine share `pool.agent.max_running` (12), so more
shards than that wait for one another. Set `max_held` under
`[pool.agent.groups.browser]` to keep some for other agents
([the boat pool](boat-pool.md#limits-of-the-agent-class)).

## Exit codes

| Code | Meaning |
| --- | --- |
| the command's own | It ran, on boat or here. |
| `75` | boat cannot serve the run now: no snapshot yet, no sandbox within `pool.agent.wait_secs`, a sandbox that was lost, or files that did not come back. Check the reported cause and retry later. The lane retires a failed sandbox. |
| `77` | The upload, local request or sandbox shape is disallowed. See `drawbar agents status`. |
| `130` | It was interrupted. The lane deletes the sandbox. |
| `2` | A usage error. |

## Running it here

With [agent routing](agents.md) enabled, an agent needs the owner to open a
local exception first. Only `BROWSER_LANE=local` requests it. An inherited
nested-run marker or `off` cannot authorize a local run. A local browser
runs with the desktop session bus disconnected to keep its child processes
inside the slice.

In standard mode, `BROWSER_LANE=local` (or `off`) runs the command on this machine, for a test that
needs it. It takes one of the lane's `local_slots`, which it shares with cargo
runs, and runs in `cargo-lane.slice`, so its browsers count against the
slice's CPU and memory caps. `@out` and `@with` then name the directories
themselves, and `--shards` does nothing: the command runs once, with every test.

A `browser-lane` inside another run runs its command directly. The lane sets
`BROWSER_LANE_RUN` for every command it runs, which a Playwright config can test
to refuse an agent's run outside the lane.

## Configuration

| Key under `[lane.browser]` | Default | Meaning |
| --- | --- | --- |
| `repos` | `[]` | `"OWNER/REPO"` whose worktrees may go to boat, matched with the `origin` remote. An agent session's `CARGO_LANE_CONFIG` cannot change it. |
| `type` | `"default"` | boat machine type of a sandbox. |
| `ttl` | `3600` | Seconds a sandbox may run, which is also the longest run. |
| `workers` | `4` | `--workers` for a `playwright test` that names none, 1 to 99. |

Each run adds a line to the lane's `decisions.jsonl` with `cmd` `browser`, how it
got the sandbox, the milliseconds the sandbox, the sync and the run took, and the
exit code.

## What it costs

Measured with a web project of about 1,400 Playwright tests. A sandbox is ready
with the worktree in 5-9 s when it already runs, and in 12-45 s when it is new.

| Run with 4 workers a sandbox | `default` | `large` |
| --- | --- | --- |
| One sixth of the suite, 236 tests | 172 s and 246 s | 121 s |
| Whole suite, 6 shards | 336 s, about $0.013 | 235 s, about $0.02 |

`default` costs half as much an hour as `large`, also for the minutes a sandbox
stays up for the next run. Its 4 CPUs were 87% busy, and `large`'s 8 were 56%
busy. With 6 workers `large` was no faster, and with 8 some tests timed out.
`small` passed too, but took 401 s for the sixth.

Without this machine's fonts, 7-28% of a screenshot's pixels differed from one
taken here. With them, at most 0.05% did.

## Security

A run's sandbox holds the worktree, and none of your account's logins: the
snapshot is built with `--no-env`, which boat carries over to every sandbox
started from it. Before they send a file, `golden` and each run look for the
logins boat adds to a sandbox, such as a GitHub token or a Codex login. A run
that finds one exits `75`, and `golden` exits `1`. A sandbox goes back to the
pool with the worktree in it, and any agent on this machine that asks for the
same snapshot can get it.

A snapshot built from a checkout holds the committed files of the default
branch, also those of a private repository, until a new `golden` replaces it or
you [delete it](owner-commands.md).
