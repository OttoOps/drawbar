---
status: accepted
date: 2026-12-12
---

# Share fetches across the worktrees of a clone under a repository key

This supersedes, for the requests it covers, ADR 0014's equivalence key and its
rule that drawbard never writes a `FETCH_HEAD` itself, and ADR 0014's check
that a reused result's `FETCH_HEAD` is the one the fetch wrote. Requests it
does not cover keep ADR 0014's key and checks unchanged.

## Context and problem statement

ADR 0014 keys a fetch on the request itself: the git binary, the working
directory and its identity, the arguments, the environment less `PWD`,
`OLDPWD`, `SHLVL` and `_`, the umask and the lease wait. It turned down a key
on the repository because a worktree has its own `FETCH_HEAD`, can have its
own config, and resolves relative paths from its own top. Agents fetch from
their own worktrees, and almost no two requests share that key: 898 fetches
carried 878 keys in the first day measured.

The key-part ids of ADR 0035 now say why, as [Which key parts split equivalent
fetches](../src/fetch-spacing.md#which-key-parts-split-equivalent-fetches)
shows. In 56 hours of records, 956 fetches of 14 repositories carried 888
keys. The environment differs between 908 of the 935 pairs of consecutive
fetches of one repository, and alone in 462. It differs through session and
process ids that agent harnesses and the desktop set, and that no git reads.
The working directory differs in 266 pairs, all but 2 of them along with the
environment. Without the working directory and the environment, the 956
fetches would carry 80 keys, and without the arguments as well, 21. 577 of the
fetches came from a caller that sets a new `GIT_OBJECT_DIRECTORY` on each one.

Git also shows what a joined answer from another worktree has to fix. With
git 2.55, worktrees of one clone on different branches that track the same
upstream wrote byte-identical `FETCH_HEAD` files after `git fetch`, while one
whose branch tracks another upstream, or none, or that has a detached `HEAD`,
marked other lines for merge, or none. A failed fetch left `FETCH_HEAD` empty.

How can drawbard share one fetch among requests from different worktrees of
one clone, and leave every caller the `FETCH_HEAD`, config, remotes and
credentials its own fetch would have used?

## Decision drivers

- No caller gets an answer, or a `FETCH_HEAD`, that its own fetch could not
  have given it, as in ADR 0014. When drawbard cannot tell, it keeps ADR
  0014's key.
- A fetch starts programs drawbard cannot read: hooks, credential helpers,
  askpass, SSH and its config, proxy commands and remote helpers. Each sees
  the working directory and the whole environment it runs with. drawbard
  shares across worktrees only when it can rule such a program out, or take
  away what it could read, and leaves the rest to the user's word.
- A variable leaves the key only if it also leaves the environment the fetch
  runs with, so no program can read a value that the key ignored.
- The checks drawbard adds are git queries in the caller's own directory, of
  the kind it already runs, plus one file write under the lease.
- The event log says which key each request was seated under, and why a
  request was left on ADR 0014's key, so the re-measurement of #143 can count
  what each rule costs.
- ADR 0016 and ADR 0036 still decide which working directories drawbard
  serves; every caller's directory passes them before it is seated.

## Considered options

1. An opt-in repository key for the requests drawbard can check: the
   repository in place of the working directory, the environment less the
   variables drawbard also removes from the fetch, and the effective config
   and the current branch's upstream; drawbard writes each caller's
   `FETCH_HEAD`.
2. ADR 0014's key without the working directory and its identity.
3. Option 1 with ignored variables left in the environment the fetch runs
   with.
4. Option 1 with an allowlist-only environment: the key holds only the
   variables known to change a fetch.
5. Option 1 without the upstream in the key, where drawbard rewrites the first
   caller's `FETCH_HEAD` for each caller's branch.

## Decision outcome

Chosen: option 1, because it is the only option that shares across worktrees
on the measured desktop while every value a program could read is either in
the key or absent from every caller's fetch.

### Which requests the repository key covers

A request is seated under the repository key only when all of these hold.
Otherwise it keeps ADR 0014's key, whose scope is its worktree.

- `drawbard.share_worktrees`, a new boolean that defaults to `false`, is on.
  Turning it on is the user's statement that no program their fetches start
  chooses a file, a credential or a remote by the directory it runs in. That
  covers a bare name on a helper's command line that the helper opens as a
  file, as `cat creds` would: the rules below fail every word that looks like
  a path, and only the program knows which other names are files. drawbard
  cannot check that, and the rules below check everything else it can.
- Its only global options before `fetch` are `-c`. `-C`, `--git-dir`,
  `--work-tree` and the rest name paths, or change what the working directory
  selects.
- Every option after `fetch` is one of these, as git 2.56 spells them, with
  any value, and each long one also in its `--no-` form: `--all`,
  `--multiple`, `-m`, `-q`, `--quiet`, `-v`, `--verbose`, `--progress`, `-f`,
  `--force`, `-p`, `--prune`, `-P`, `--prune-tags`, `-t`, `--tags`, `-n`,
  `--update-shallow`, `--refetch`, `--filter`, `--atomic`, `-j`, `--jobs`,
  `--dry-run`, `--write-fetch-head`, `--auto-gc`, `--auto-maintenance`,
  `--write-commit-graph`, `--show-forced-updates`, `--negotiation-tip`,
  `--negotiation-restrict`, `--negotiation-include`, `--porcelain`, `-o`,
  `--server-option`, `-4`, `--ipv4`, `-6`, `--ipv6`, the submodule options the
  rule below reads, and `--`. Bundled short options fail, and so do an
  abbreviated option and an option a newer git adds. The shim already keeps
  `--depth`, `--deepen`, `--shallow-since`, `--shallow-exclude` and
  `--unshallow` from drawbard, since each moves the shallow boundary from
  where the caller found it, and `--append` and `--stdin` too, as [the
  per-repository lease](../src/per-repo-lease.md) explains; the list does not
  add them back. It also leaves out `--prefetch`, which moves every
  destination under `refs/prefetch/`, `--refmap`, which replaces the
  destinations, `--upload-pack`, which names a program to start, possibly
  relative to the working directory, `--set-upstream`, which writes the
  caller's branch config, `-u` or `--update-head-ok`, which lets the fetch
  move the caller's own branch, and `-k` or `--keep`.
- No command-line refspec names a destination, as `<src>:<dst>` does, and no
  `remote.*.fetch` refspec in its config writes outside `refs/remotes/` and
  `refs/tags/`. The fetch then writes only remote-tracking refs, tags and
  `FETCH_HEAD`, and `--prune` deletes only remote-tracking refs and tags.
- The fetch cannot recurse into a submodule. That holds when recursion is off
  by git's own order: `--recurse-submodules` or `--no-recurse-submodules` on
  the command line, else `fetch.recurseSubmodules`, else `submodule.recurse`,
  else git's default of `on-demand`. It also holds when the caller has no
  submodule for git to recurse into: its index has no gitlink entry, its
  config has no `submodule.*` setting, and neither its git directory nor the
  common directory has a `modules/` directory. A missing `.gitmodules` proves
  nothing, since git also recurses from the index and the config. A
  recursing fetch fetches the submodules of the worktree it runs in, and
  those live in each worktree's own git directory.
- Every remote the request fetches uses one of git's own transports: its URL,
  after `insteadOf`, as `git ls-remote --get-url` prints it, starts with
  `https://`, `http://`, `ssh://`, `git://` or `file://`, is in scp form such
  as `host:path`, or is an absolute path. A `<transport>::<address>` URL, any
  other scheme, and `remote.<name>.vcs` start a remote helper, which can read
  the working directory, so they keep a request on ADR 0014's key. So do
  `remote.<name>.uploadpack`, `core.gitProxy` and `GIT_PROXY_COMMAND`.
- The repository has no hook a fetch can start: no `reference-transaction` or
  `pre-auto-gc` hook in the hooks directory, `core.hooksPath` or the common
  directory's `hooks/`, and no `hook.<name>.event` config for either event.
  A hook runs in the first caller's worktree, and can tell worktrees apart.
- drawbard knows what every value a fetch can read names, and none names a
  file relative to the worktree. It keeps a table, built from git's own
  documentation of its config and environment, that sorts each setting into
  one of four classes. A request fails this rule when it carries a `GIT_*`
  variable the table lacks, or a config setting the table lacks in a section
  a fetch reads: `core`, `credential`, `http`, `remote`, `url`, `fetch`,
  `transfer`, `protocol`, `ssh`, `submodule`, `fsck`, `gc`, `maintenance`
  and `hook`. Config from `-c`, `GIT_CONFIG_PARAMETERS` or
  `GIT_CONFIG_COUNT` counts as config, since `git config --list` prints it. A
  setting a newer git adds fails the rule until the table has it.
  - **Paths.** The value is one path and must start with `/`. Git does not
    expand `~` in an environment variable, or in a program it starts without a
    shell, so a `~` there names a directory under the working directory. Among
    them: `http.sslCert`, `http.sslKey`, `http.sslCAInfo`, `http.sslCAPath`,
    `http.cookieFile`, `http.proxySSLCert`, `http.proxySSLKey` and
    `http.proxySSLCAInfo`, with or without a `<url>`; `http.pinnedPubkey`,
    unless it holds only `sha256//` hashes; `fsck.skipList`,
    `fetch.fsck.skipList` and `core.hooksPath`; and `GIT_SSL_CAINFO`,
    `GIT_SSL_CAPATH`, `GIT_SSL_CERT`, `GIT_SSL_KEY`, `GIT_SHALLOW_FILE`,
    `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`,
    `GIT_INDEX_FILE`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`,
    `GIT_EXEC_PATH`, `CURL_CA_BUNDLE`, `SSL_CERT_FILE` and `SSL_CERT_DIR`; and
    the programs git starts without a shell, `core.askPass`, `GIT_SSH`,
    `GIT_ASKPASS` and `SSH_ASKPASS`. The `GIT_TRACE*` variables also pass with
    a number or a boolean.
  - **Path lists.** `PATH` and `GIT_ALTERNATE_OBJECT_DIRECTORIES`, split at
    `:`: every element starts with `/`, and none is empty.
  - **Commands.** `credential.helper`, `credential.<url>.helper`,
    `core.sshCommand` and `GIT_SSH_COMMAND`, which git runs through the shell
    when they hold a `~`, so the shell expands a `~` that starts a word. The
    value is split into words at whitespace, and passes only when its first
    word starts with `/` or `~`, or is a name with no `/` that does not start
    with `.`, or is `!` followed by a path that starts with `/`; every later
    word before the first one that starts with `-` is such a name, as in `gh
    auth git-credential`; and every word from the first one that starts with
    `-` on is a long option `--name`, a long option `--name=value` whose value
    starts with `/` or is all digits, since the shell leaves a `~` after `=`
    as it is, a single-letter option `-x` with nothing after the letter, or a
    word that starts with `/` or `~` or is all digits. So `store
    --file=creds`, `store --file creds`, `ssh -Fconfig` and `ssh -o
    BatchMode=yes` fail, and `cache --timeout 3600` and `ssh -i ~/.ssh/key`
    pass.
  - **Values.** Every other setting in the table names no file, and passes
    at any value.

### The repository key

The repository key holds:

- the git binary's path, the arguments, the umask and the lease wait, as ADR
  0014's key does;
- the repository, as the device and inode of the common directory that
  `git rev-parse --git-common-dir` names from the caller's pinned directory,
  in place of the working directory and its identity;
- the environment git gets, less the variables the next section removes;
- a digest of the effective config as `git config --list -z` prints it, run
  without `GIT_CONFIG` as `git fetch` reads it: every name and value in order,
  without the files they came from, so the config of two worktrees is equal
  exactly when git would fetch with the same settings, including per-worktree
  config under `extensions.worktreeConfig`, `includeIf "gitdir:"` and
  `includeIf "onbranch:"`;
- the upstream of the current branch: the values of `branch.<name>.remote`
  and every `branch.<name>.merge` for the branch `HEAD` names, or none for a
  detached `HEAD` or a branch with neither. Git picks the remote a bare
  `git fetch` uses, and the `FETCH_HEAD` lines it marks for merge, from these
  values, so two worktrees with equal values and equal config write the same
  `FETCH_HEAD`. The branch's name is not in the key.

drawbard reads these with git queries in the caller's pinned directory before
it seats the request, where ADR 0014 seated a request before any git ran. A
request still joins a fetch with its key that is running when it is seated.

### Environment allowlist and denylist

- **Denylist.** A repository-key request leaves these variables out of its key
  and out of the environment its fetch runs with, as drawbard already does
  with `PWD`, `OLDPWD`, `SHLVL` and `_`. No program the fetch starts sees
  them, whichever caller's request started it. The default list adds
  `INVOCATION_ID`, `JOURNAL_STREAM` and `GIO_LAUNCHED_DESKTOP_FILE_PID`, which
  name the caller's service, log stream or launch and set nothing git uses.
  `JOURNAL_STREAM` also describes a standard error that git, writing to
  drawbard's pipe, does not have. It also adds `EDITOR`, `VISUAL`, `PAGER`,
  `GIT_EDITOR`, `GIT_SEQUENCE_EDITOR` and `GIT_PAGER`, since a fetch with no
  terminal starts no editor or pager.
- **`drawbard.key_ignore_env`.** A new list setting adds to the denylist. Each
  entry is a variable name, or a prefix that ends in `*`. An entry is the
  user's statement that no program their fetches start needs the variable. A
  program that does need one fails the same way for every caller, and never
  runs with one caller's value.
- **Allowlist.** No denylist entry, the default list or a user's, removes
  these variables: every `GIT_*` but `GIT_EDITOR`, `GIT_SEQUENCE_EDITOR` and
  `GIT_PAGER`; `PATH`, `HOME`, `XDG_CONFIG_HOME`, `TMPDIR` and `SHELL`, which
  SSH runs a `ProxyCommand` with; `SSH_AUTH_SOCK`, `SSH_ASKPASS`,
  `SSH_ASKPASS_REQUIRE`, `DISPLAY` and `WAYLAND_DISPLAY`; `http_proxy`,
  `https_proxy`, `all_proxy` and `no_proxy` in either case; `CURL_CA_BUNDLE`,
  `SSL_CERT_FILE` and `SSL_CERT_DIR`; `LANG`, `LANGUAGE`, `LC_ALL`,
  `LC_MESSAGES` and `LC_CTYPE`, which choose the language of the output
  callers get; `TERM`, which changes how git writes progress; `TZ`;
  `KRB5CCNAME`; and `GCM_*`, `GH_*` and `GITHUB_TOKEN`, which credential
  helpers read. A `key_ignore_env` entry that matches one of them removes
  nothing for that name.
- Every other variable stays in the key, at its value, and in the
  environment the fetch runs with, as before.

### FETCH_HEAD

- Under the lease, just before git runs, the first caller's fetch reads the
  repository as drawbard does today: where `FETCH_HEAD` lives, the config with
  the identity, size and times of every file it came from, and the current
  branch, with the upstream. It also notes the identity, size and times of
  `FETCH_HEAD`. After git exits, still under the lease, it reads them again,
  and when `FETCH_HEAD` changed, keeps its bytes with the result, up to 1 MiB.
- The result answers other callers only when the config values and upstream
  read before git ran match the key, and the read after git exited matches the
  read before. Otherwise the first caller gets its answer and every other
  caller is seated again.
- A caller that joins the running fetch from the first caller's worktree,
  whose `FETCH_HEAD` is the same file, is served as before, with no write.
- Any other caller that joins the fetch, and every caller that reuses its
  result, takes the lease with its own wait, checks that the result is still
  current as the next section says, makes its own `FETCH_HEAD` what the fetch
  left in the first caller's, and releases the lease. drawbard writes the file
  as git does: it opens the path that `git rev-parse --git-path FETCH_HEAD`
  names from the caller's pinned directory, following it as git would,
  truncates an existing file in place, which keeps its inode, mode, links and
  any symlink to it, creates a missing one with mode `0666` less the request's
  umask, and writes the kept bytes. A fetch that left the first caller's
  `FETCH_HEAD` as it was, as one with `--dry-run` or `--no-write-fetch-head`
  does, gets no write, since the caller's own fetch would not have written
  one.
- A fetch that failed answers only callers that join it from the first
  caller's worktree, as today, and no result but a successful one is reused,
  as today. A failure can come from the first caller's worktree alone, as
  when git cannot write its `FETCH_HEAD`, so every other caller of a failed
  fetch is seated again under ADR 0014's key. So is a caller whose own
  `FETCH_HEAD` write fails.
- A result whose `FETCH_HEAD` was too large to keep is never reused, and
  answers only callers that join it from the first caller's worktree.
- A caller that cannot take the lease within its wait, or finds the result no
  longer current, is seated again, as a joiner that finds the repository
  changed is today: it joins a newer fetch or runs its own.

### Freshness

- After the fetch, under the lease, drawbard reads the repository's state:
  every ref under `refs/remotes/` and `refs/tags/` with the object it names
  and, for a symbolic ref such as `refs/remotes/origin/HEAD`, its target, from
  `git for-each-ref` with `%(symref)`, and the identity, size and times of
  the `shallow` file git uses, the common directory's or the one
  `GIT_SHALLOW_FILE` names. Besides objects and reflogs, which no answer
  reads, and the config, which the reads above cover, these are all a covered
  request's fetch can change in the common directory.
- A caller from another worktree adopts a result, joined or reused, only when
  its config digest and upstream, read again under the lease, are as the key
  had them, and the repository's state is as the fetch left it. A fetch run
  without drawbard, from any worktree, that moved a remote-tracking ref or a
  tag, or another key's fetch that did, ends the result's reuse.
- A reuse within `drawbard.coalesce_ttl_secs` from any worktree, the first
  caller's included, uses this check in place of ADR 0014's check of the
  caller's own `FETCH_HEAD` identity, which a caller in another worktree could
  never pass, and then gets the `FETCH_HEAD` write above.
- A result whose state could not be read after the fetch is never reused, as
  before.

### Config, remotes and credentials

- The key holds every effective config value, and the first caller's fetch
  must find the same values, from unchanged files, before and after git runs.
  Two worktrees whose config differs in any value, a remote's URL, refspec,
  `insteadOf`, helper or proxy among them, never share a key.
- A bare `git fetch` fetches the remote that the upstream in the key names,
  and every remote uses one of git's own transports at a URL that does not
  depend on the working directory, so equal keys fetch the same remotes.
- Every variable the fetch's programs can read is either in the key at its
  value or removed from every caller's fetch, and the config's helpers are in
  the config digest. No hook runs, no remote helper or proxy command runs, and
  no helper, askpass or SSH command names a file relative to the worktree. So
  equal keys run the same programs with the same inputs, except for the
  directory they run in, which `drawbard.share_worktrees` leaves to the user.
  drawbard runs as one user and serves only directories no other user can
  change, under ADR 0016 and ADR 0036, so a shared fetch always runs with a
  credential of the user every caller runs as.

### Event log

- Every `fetch`, `joined`, `reused`, `lease` and `fallback` record adds
  `scope`: `repository` for the repository key, or `worktree` for ADR 0014's
  key. A `worktree` record adds `narrow`, the first rule above that the
  request failed: `disabled`, `global-option`, `option`,
  `refspec-destination`, `submodules`, `transport`, `hook`, `unclassified`,
  `relative-path`, `reseated` for a caller seated again by the rules under
  `FETCH_HEAD` below, or `unread` when drawbard could not read what a rule
  needs.
- `key` names the key the request was seated under. `parts` and `env_vars`
  still describe the request as ADR 0035 says, so the analysis can be run
  again.
- A `joined` or `reused` record of a caller whose `FETCH_HEAD` drawbard wrote
  adds `fetch_head: "written"`.
- The record format stays `v` `1`: fields are added, and none changes.

### Consequences

- Nothing changes until a user turns `drawbard.share_worktrees` on. The last
  pull request of #143 turns it on for the measured desktop and re-measures.
- On the measured log, the repository key with the default denylist alone
  would have carried 886 keys, against 888, with no more fetches within 30 s
  of an equal one, because the agent harnesses' and the desktop's session
  variables still split them. With `drawbard.key_ignore_env` set to those
  variables, it would have carried 667 keys, with 63 fetches within 30 s
  against 17, and 4 in flight against 2. The variables are `CLAUDE*`,
  `ANTIGRAVITY_*`, `AGY_*`, `T3CODE_*`, `T3_ACP_*`, `MCP_*`, `PLAYWRIGHT_*`,
  `FNM_MULTISHELL_PATH`, `AI_AGENT`, `HCOM`, `IMPECCABLE_SESSION_ID`,
  `ENABLE_LSP_TOOL`, `GEMINI_HOME` and `COREPACK_ENABLE_AUTO_PIN`. The 667 is
  an upper bound, since the log cannot show the config, the upstream or the
  rules above.
- The 577 fetches whose caller sets a new `GIT_OBJECT_DIRECTORY` each time,
  60% of the measured log, never share. Each writes its objects to its own
  directory, so none could answer another.
- A `key_ignore_env` entry also removes the variable from the fetches of
  callers that need it. An askpass program that finds its session through a
  variable the user listed stops answering, and the fetch fails for every
  caller of that key.
- drawbard now writes a file in the repository: each other caller's
  `FETCH_HEAD`, under the lease, in place, as git writes it. Like git's own
  write, it is not atomic.
- A caller from another worktree that joins a running fetch now waits for the
  lease once more after it, to check the repository and write its
  `FETCH_HEAD`.
- The first caller's fetch reads the repository after git exits whatever the
  TTL, where ADR 0014 read it only with a TTL above `0`.
- Seating a request runs a few more git queries first, so a request that
  arrives as a fetch finishes may now miss it.
- A repository with a `reference-transaction` or `pre-auto-gc` hook, a remote
  helper, a relative path, a helper or SSH command with an option value the
  word rules fail, or a setting the table lacks never shares across
  worktrees. The table has to follow git's documentation as git adds
  settings.

## Pros and cons of the other options

### ADR 0014's key without the working directory

- Good, because it is a small change to the key.
- Bad, because the measured log would have carried 886 keys in place of 888:
  every pair of fetches from two worktrees also differed in the environment.
- Bad, because it still breaks `FETCH_HEAD` for every caller in another
  worktree.

### Ignored variables left in the fetch's environment

- Good, because a program that reads a session variable keeps working.
- Bad, because a hook, helper or SSH command that reads an ignored variable
  would run with the first caller's value for every caller of the key, and
  could pick another caller's credential.

### An allowlist-only environment

- Good, because it shares across worktrees with no per-desktop setting.
- Bad, because a variable a helper reads that the list misses, such as a
  Kerberos cache, a cloud profile or a site's own token variable, would let
  callers with different credentials share a fetch. It fails toward sharing.

### Rewriting the first caller's FETCH_HEAD for each caller's branch

- Good, because worktrees whose branches track different upstreams could
  share a fetch.
- Bad, because drawbard would have to copy git's rules for which lines a fetch
  marks for merge, and their order, and follow them as git changes.
- Bad, because a wrong copy gives `git merge FETCH_HEAD` the wrong branch, and
  nothing would show it.
