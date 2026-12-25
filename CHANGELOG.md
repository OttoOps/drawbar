# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.39.2](https://github.com/OttoOps/drawbar/compare/v0.39.1...v0.39.2) - 2026-12-25

### Fixed

- hold goldens to the approval of runs
- look up browser run bases without a fetch
- build browser goldens from a checkout
- keep hidden secrets out of browser runs

## [0.39.1](https://github.com/OttoOps/drawbar/compare/v0.39.0...v0.39.1) - 2026-12-23

### Other

- wait for drawbard's event records

## [0.39.0](https://github.com/OttoOps/drawbar/compare/v0.38.0...v0.39.0) - 2026-12-23

### Added

- end stalled fetches (ADR 0055)

## [0.38.0](https://github.com/OttoOps/drawbar/compare/v0.37.1...v0.38.0) - 2026-12-23

### Added

- name each managed refusal and cover routing
- bind managed installs to a plan (ADR 0054)

### Fixed

- close managed install gaps from PR review
- create private managed install directories

### Other

- explain the managed protocol (ADR 0054)

## [0.37.1](https://github.com/OttoOps/drawbar/compare/v0.37.0...v0.37.1) - 2026-12-23

### Fixed

- reserve Cargo replacement cost before delete

## [0.37.0](https://github.com/OttoOps/drawbar/compare/v0.36.3...v0.37.0) - 2026-12-23

### Added

- check npm routing in doctor (ADR 0053)
- route npm tests and builds (ADR 0053)
- show and enable agent routing (ADR 0053)
- return Boat build outputs (ADR 0053)

### Fixed

- split Cargo streams without a second reader
- refuse managed uploads without an origin
- resolve artifact paths with Cargo metadata
- scope local exceptions to one installation
- finish Vite transfers before publishing
- guard Cargo uploads and outputs (ADR 0053)
- replace dist after Vite builds (ADR 0053)
- close local access on uninstall (ADR 0053)
- refuse direct pool extensions (ADR 0053)
- verify local limits before Cargo probes
- report failed pool setup before uploads
- route detached user jobs to Boat (ADR 0053)
- stop unrouted browser jobs (ADR 0053)
- route agent cargo run through Boat (ADR 0053)
- honor agent budget ceilings (ADR 0053)
- preserve agent routing on update (ADR 0053)
- keep agent session checks Linux-only
- check helper uploads and manifest paths
- reserve Boat runtime per lease (ADR 0053)
- gate local agent workloads (ADR 0053)

### Other

- specify fixture sources and exit handling
- keep Git fixtures stable during forks
- reuse a read-only Boat fixture in pool tests
- check routing fixture types and exit codes
- explain Boat-only agent routing (ADR 0053)
- wait for complete daemon log records
- exercise agent setup and shared caps

## [0.36.3](https://github.com/OttoOps/drawbar/compare/v0.36.2...v0.36.3) - 2026-12-22

### Fixed

- *(ci)* set DIST_DIR via GITHUB_ENV in sign-macos

### Other

- speed up release builds (ADR 0052)

## [0.36.2](https://github.com/OttoOps/drawbar/compare/v0.36.1...v0.36.2) - 2026-12-22

### Other

- check snapshots with the pool's own account
- say what no match in the pool's state means
- check the pool's state before deleting
- name every snapshot the lanes start from
- show owners how to run a refused command

## [0.36.1](https://github.com/OttoOps/drawbar/compare/v0.36.0...v0.36.1) - 2026-12-22

### Fixed

- refuse bad repository names in golden

## [0.36.0](https://github.com/OttoOps/drawbar/compare/v0.35.0...v0.36.0) - 2026-12-22

### Added

- fit agent sandbox limits to size and usage
- use default size boat sandboxes for browsers

### Fixed

- clear read-only leftovers from a warm sandbox
- keep read-only output out of the next run
- remove read-only copies browser-lane made
- keep links out of what browser-lane unpacks
- keep browser snapshots apart from cargo's
- keep every file a browser run sends back

### Other

- say when browser-lane keeps the sandbox

## [0.35.0](https://github.com/OttoOps/drawbar/compare/v0.34.3...v0.35.0) - 2026-12-22

### Added

- run browser commands on boat

### Other

- build macOS releases on Linux
- sign both macOS archives in one job
- retry toolchain and package downloads
- describe browser-lane and record ADR 0049

## [0.34.3](https://github.com/OttoOps/drawbar/compare/v0.34.2...v0.34.3) - 2026-12-22

### Other

- save build caches from main only
- exempt Dependabot PRs from AI review
- run the script tests on every CPU
- run the script tests in their own job

## [0.34.2](https://github.com/OttoOps/drawbar/compare/v0.34.1...v0.34.2) - 2026-12-22

### Fixed

- *(ci)* match real Copilot failure notices
- *(ci)* distinguish Copilot quota notices
- *(ci)* count all head reviews (ADR 0046)

## [0.34.1](https://github.com/OttoOps/drawbar/compare/v0.34.0...v0.34.1) - 2026-12-18

### Other

- *(release)* filter review-loop commits

## [0.34.0](https://github.com/OttoOps/drawbar/compare/v0.33.0...v0.34.0) - 2026-12-18

### Added

- *(pool)* drop the shim's cargo-lane bypass
- *(cargo-lane)* draw lane slots from the pool
- *(install)* retire the lane's pool reaper units
- *(pool)* add one-shot sandboxes for the lane

### Fixed

- *(cargo-lane)* let a signal stop any pool call
- *(install)* restart a restored lane pool timer
- *(pool)* keep one-shots out of old readers' view
- *(pool)* delete a one-shot on any release
- *(pool)* stop a cargo wait once its holder exits
- *(pool)* forget a slot renamed outside the pool
- *(pool)* list snapshots with the pool's config
- *(cargo-lane)* ask the pool before a start
- *(pool)* retry one-shot creates, drop orphans
- *(pool)* count only busy waits as waited
- *(pool)* retry a cargo slot boat cannot extend
- *(ci)* recheck missed fork heads

### Other

- note cancel and one-shot rules in ADR 0045
- split long sentences in the lane's pool docs
- draw the lane's sandboxes from the pool

## [0.33.0](https://github.com/OttoOps/drawbar/compare/v0.32.0...v0.33.0) - 2026-12-18

### Added

- *(doctor)* check the cargo lane

### Other

- describe the cargo lane's doctor checks

## [0.32.0](https://github.com/OttoOps/drawbar/compare/v0.31.0...v0.32.0) - 2026-12-18

### Added

- *(install)* carry and take over the cargo lane

### Other

- describe carrying the cargo lane

## [0.31.0](https://github.com/OttoOps/drawbar/compare/v0.30.0...v0.31.0) - 2026-12-17

### Added

- *(config)* read cargo-lane settings from drawbar

### Fixed

- detect off-PATH Boat and shim conflicts

### Other

- move cargo-lane settings into config.toml

## [0.30.0](https://github.com/OttoOps/drawbar/compare/v0.29.0...v0.30.0) - 2026-12-17

### Added

- *(doctor)* check the boat pool
- *(install)* link the boat shim and its reaper
- *(pool)* run drawbar as the boat shim

### Fixed

- *(pool)* keep a run's sandbox from other agents
- *(pool)* never take the boat shim for the real boat
- *(pool)* retire a sandbox a command still uses
- *(pool)* run one real boat and hold every lease
- *(install)* record the real boat for services
- *(pool)* hold a lease while its command runs
- *(pool)* record shim leases under the state lock
- *(doctor)* fail on a missing boat shim
- *(pool)* close boat shim review gaps

### Other

- *(pool)* document the boat shim's new limits
- *(pool)* tighten the boat shim wording
- *(pool)* document the boat shim review fixes
- *(pool)* document the boat shim and ADR 0044

## [0.29.0](https://github.com/OttoOps/drawbar/compare/v0.28.0...v0.29.0) - 2026-12-17

### Added

- *(install)* install cargo-lane from the binary

### Other

- *(release)* check the cargo lane in install job
- cover the cargo lane under drawbar install

## [0.28.0](https://github.com/OttoOps/drawbar/compare/v0.27.1...v0.28.0) - 2026-12-17

### Added

- *(pool)* add the machine-wide boat pool core

### Fixed

- *(pool)* close lease, claim and slot races
- drop the retiring Daybreak reviewer alias

### Other

- patch every embedded version in releases
- *(pool)* document the pool and ADR 0043

## [0.27.1](https://github.com/OttoOps/drawbar/compare/v0.27.0...v0.27.1) - 2026-12-17

### Fixed

- *(cargo-lane)* drop stale run records on sync

### Other

- *(cargo-lane)* state the limits of stray cleanup

## [0.27.0](https://github.com/OttoOps/drawbar/compare/v0.26.3...v0.27.0) - 2026-12-17

### Added

- *(cargo-lane)* keep CARGO_LANE=off in slice

### Fixed

- *(cargo-lane)* keep one attempt's slot facts
- *(cargo-lane)* avoid a failed slot by name too
- *(cargo-lane)* don't fall back to a busy desktop

### Other

- *(cargo-lane)* note busy-run exit in config
- describe drawbar as the contention layer
- *(adr)* add ADR-0041 for the contention layer

## [0.26.3](https://github.com/OttoOps/drawbar/compare/v0.26.2...v0.26.3) - 2026-12-17

### Fixed

- *(ci)* find left heads from PR commit statuses
- *(ci)* page through runs to find the left head
- *(ci)* close smaller ai-review gate gaps

### Other

- qualify narrowed config digest exceptions
- hedge FETCH_HEAD reuse claim
- re-measure fetches under narrowed key

## [0.26.2](https://github.com/OttoOps/drawbar/compare/v0.26.1...v0.26.2) - 2026-12-15

### Other

- update Cargo.lock dependencies

## [0.26.1](https://github.com/OttoOps/drawbar/compare/v0.26.0...v0.26.1) - 2026-12-15

### Other

- move avatar to assets/icon.svg

## [0.26.0](https://github.com/OttoOps/drawbar/compare/v0.25.0...v0.26.0) - 2026-12-15

### Added

- *(drawbard)* narrow config digest and log ids
- *(drawbard)* log error class for failed fetches

### Fixed

- *(drawbard)* guard negotiation tips and trace2

## [0.25.0](https://github.com/OttoOps/drawbar/compare/v0.24.8...v0.25.0) - 2026-12-15

### Added

- *(cargo-lane)* run repo golden-setup hook

### Fixed

- *(cargo-lane)* release sandboxes on early exits
- *(cargo-lane)* parse boat new past pool notes

### Other

- *(cargo-lane)* cover pool note before ready

## [0.24.8](https://github.com/OttoOps/drawbar/compare/v0.24.7...v0.24.8) - 2026-12-13

### Other

- bound reuse gaps and narrow inferences
- drop FETCH_HEAD overstatement
- correct reuse scope and key counts
- re-measure fetches under the wider key

## [0.24.7](https://github.com/OttoOps/drawbar/compare/v0.24.6...v0.24.7) - 2026-12-13

### Fixed

- verify worktree targets after the ref scan
- reject failed HEAD reads in fetch snapshots
- support fetch sharing on older Git
- scan refs after resolving fetch paths
- track Git config and symbolic branch chains
- reject upstream changes during ref checks
- recheck refs after reading the upstream
- check mutable refs after the index scan
- recheck each worktree in its write turn

### Other

- race plain Git against fetch confirmation
- move refs during the last index scan
- cover retargeted and replaced fetch locks
- wait for a full fetch before timing
- force changes during shared fetch adoption
- keep fetch leases for joiners (ADR-0038)
- measure shared fetch bursts under load

## [0.24.6](https://github.com/OttoOps/drawbar/compare/v0.24.5...v0.24.6) - 2026-12-13

### Other

- support multi-reviewer and review-loop fallback

## [0.24.5](https://github.com/OttoOps/drawbar/compare/v0.24.4...v0.24.5) - 2026-12-13

### Other

- protect .inspan.json with CODEOWNERS
- enable autonomous merge via inspan-merger

## [0.24.4](https://github.com/OttoOps/drawbar/compare/v0.24.3...v0.24.4) - 2026-12-13

### Fixed

- *(ci)* recheck merge group passes after posting
- *(ci)* bind ai-review passes to exact revisions

## [0.24.3](https://github.com/OttoOps/drawbar/compare/v0.24.2...v0.24.3) - 2026-12-13

### Fixed

- *(ci)* reject any App-made skip label event
- *(ci)* honor ai-review-skip from maintainers

## [0.24.2](https://github.com/OttoOps/drawbar/compare/v0.24.1...v0.24.2) - 2026-12-13

### Other

- gate the commit the event names
- serialize ai-review runs per head commit
- fail the gate when a reviewer read fails
- recheck a vacated head in its own job
- require HeyDeer's review on the PR at head
- fail the ai-review gate on API errors
- recheck shared heads after each status post
- pin skips to pushes, fail on API errors
- harden ai-review gate skips and statuses

## [0.24.1](https://github.com/OttoOps/drawbar/compare/v0.24.0...v0.24.1) - 2026-12-12

### Fixed

- *(drawbard)* fail closed on unlistable legacy dirs

## [0.24.0](https://github.com/OttoOps/drawbar/compare/v0.23.4...v0.24.0) - 2026-12-12

### Added

- *(drawbard)* share fetches across worktrees

### Fixed

- *(drawbard)* keep legacy remote files unshared
- *(drawbard)* recheck sharing rules under lease

### Other

- note rule recheck and path variables
- describe sharing fetches across worktrees

## [0.23.4](https://github.com/OttoOps/drawbar/compare/v0.23.3...v0.23.4) - 2026-12-12

### Other

- *(adr)* keep shallow fetches unshared in 0037
- *(adr)* require absolute env paths in 0037
- *(adr)* close review gaps in ADR 0037
- *(adr)* design a worktree-wide drawbard key
- name the key parts that split fetches

## [0.23.3](https://github.com/OttoOps/drawbar/compare/v0.23.2...v0.23.3) - 2026-12-10

### Other

- *(cargo-lane)* expand like systemd in fake

## [0.23.2](https://github.com/OttoOps/drawbar/compare/v0.23.1...v0.23.2) - 2026-12-10

### Fixed

- *(cargo-lane)* stop systemd-run expanding marker

## [0.23.1](https://github.com/OttoOps/drawbar/compare/v0.23.0...v0.23.1) - 2026-12-10

### Fixed

- *(drawbard)* pin the working directory
- *(drawbard)* serve private-group worktrees

## [0.23.0](https://github.com/OttoOps/drawbar/compare/v0.22.1...v0.23.0) - 2026-12-10

### Added

- *(drawbard)* log key component ids

### Other

- *(adr)* log key part ids and env var names

## [0.22.1](https://github.com/OttoOps/drawbar/compare/v0.22.0...v0.22.1) - 2026-12-10

### Other

- keep copyright notice in README
- relicense from MIT to Apache 2.0

## [0.22.0](https://github.com/OttoOps/drawbar/compare/v0.21.3...v0.22.0) - 2026-12-10

### Added

- *(cargo-lane)* record run outcomes and drift

### Fixed

- *(cargo-lane)* recheck one-shots before delete
- *(cargo-lane)* reap orphaned one-shot sandboxes

### Other

- recommend coalesce_ttl_secs from telemetry
- *(cargo-lane)* document outcomes and ADR 0034

## [0.21.3](https://github.com/OttoOps/drawbar/compare/v0.21.2...v0.21.3) - 2026-12-10

### Fixed

- *(cargo-lane)* retire slots after resume window

### Other

- add ADR 0033 for window-based retirement

## [0.21.2](https://github.com/OttoOps/drawbar/compare/v0.21.1...v0.21.2) - 2026-12-09

### Fixed

- *(worktree)* skip prune in untrusted repos

### Other

- gate merges on a configurable ai-review
- describe the prune trust rule in ADR 0031

## [0.21.1](https://github.com/OttoOps/drawbar/compare/v0.21.0...v0.21.1) - 2026-12-09

### Fixed

- *(cargo-lane)* record runs whose only decision is the seed

## [0.21.0](https://github.com/OttoOps/drawbar/compare/v0.20.0...v0.21.0) - 2026-12-09

### Added

- ship an optional worktree prune timer
- report reclaimable worktrees in status

### Fixed

- *(cargo-lane)* seed every optional path package
- *(cargo-lane)* reject seed sources others can write

### Other

- document the worktree prune timer

## [0.20.0](https://github.com/OttoOps/drawbar/compare/v0.19.0...v0.20.0) - 2026-12-09

### Added

- fail doctor on unmaintained leased repos
- list maintained repositories in status
- stamp each finished maintenance run

### Fixed

- hold the branch a symbolic HEAD points at
- run maintenance at the repository root
- stop discovery at a broken gitfile
- read gitfiles as bytes
- resolve links and skip missing dirs
- resolve maintained repos the way git does

### Other

- skip non-UTF-8 gitfile test on macOS
- add ADR 0029 for maintenance coverage

## [0.19.0](https://github.com/OttoOps/drawbar/compare/v0.18.0...v0.19.0) - 2026-12-09

### Added

- tag drawbard fetch records with a key id

### Other

- *(cargo-lane)* prefer golden create over resume
- add ADR 0028 for golden over slow resume

## [0.18.0](https://github.com/OttoOps/drawbar/compare/v0.17.0...v0.18.0) - 2026-12-08

### Added

- prune local branches whose upstream is gone
- *(cargo-lane)* seed new worktree target by reflink

### Other

- match the version before a dot in releases
- *(cargo-lane)* document target seeding

## [0.17.0](https://github.com/OttoOps/drawbar/compare/v0.16.0...v0.17.0) - 2026-12-08

### Added

- uninstall removes leased-repo record
- *(cargo-lane)* log run outcomes and timings
- count coalesce and lease waits in status
- maintain leased repos with worktrees

### Fixed

- recheck identity and read sources apart

### Other

- add ADR 0026 for uninstall and rechecks
- add ADR 0025 for leased-repo maintenance

## [0.16.0](https://github.com/OttoOps/drawbar/compare/v0.15.0...v0.16.0) - 2026-12-08

### Added

- discover worktree roots when unset
- record lease waits and drawbard fetches
- *(doctor)* warn earlier on inotify use
- *(cargo-lane)* show sccache stats in status

### Fixed

- make registry dirs 0700 under any umask
- check each link hop above the registry
- address Codex review on discovery
- check event log ancestors before changes
- *(cargo-lane)* say empty UDS stats are ambiguous
- *(cargo-lane)* read stats over abstract sockets
- *(cargo-lane)* detect a stopped sccache socket

### Other

- document the event log and add ADR 0023
- *(cargo-lane)* skip dangling tool links

## [0.15.0](https://github.com/OttoOps/drawbar/compare/v0.14.2...v0.15.0) - 2026-12-08

### Added

- *(gc-daemons)* stop idle fsmonitor daemons

## [0.14.2](https://github.com/OttoOps/drawbar/compare/v0.14.1...v0.14.2) - 2026-12-08

### Fixed

- *(cargo-lane)* keep sccache unit in lane slice
- *(cargo-lane)* harden the sccache server unit
- *(cargo-lane)* run sccache server in own unit

## [0.14.1](https://github.com/OttoOps/drawbar/compare/v0.14.0...v0.14.1) - 2026-12-08

### Fixed

- signal drawbard readiness to systemd

## [0.14.0](https://github.com/OttoOps/drawbar/compare/v0.13.0...v0.14.0) - 2026-12-08

### Added

- *(cargo-lane)* configurable stopped retirement

## [0.13.0](https://github.com/OttoOps/drawbar/compare/v0.12.0...v0.13.0) - 2026-12-08

### Added

- add drawbar worktree prune

### Fixed

- *(daemon)* set core.fsmonitor empty, not false
- *(daemon)* start no git that outlives a fetch

### Other

- skip the daemon check on git without fsmonitor
- tighten ADR 0020 and the lease page wording
- record why drawbard fetches start no daemon

## [0.12.0](https://github.com/OttoOps/drawbar/compare/v0.11.2...v0.12.0) - 2026-12-08

### Added

- add drawbar worktree audit
- *(config)* add worktree.roots

### Fixed

- *(worktree)* count ignored submodule changes

## [0.11.2](https://github.com/OttoOps/drawbar/compare/v0.11.1...v0.11.2) - 2026-12-05

### Fixed

- *(contrib)* rank lane modes for overrides
- *(contrib)* let agent configs only tighten lane

## [0.11.1](https://github.com/OttoOps/drawbar/compare/v0.11.0...v0.11.1) - 2026-12-05

### Fixed

- *(contrib)* free the start lock only after creates
- *(contrib)* harden the cargo-lane installer
- *(contrib)* default blank or bad pool numbers

## [0.11.0](https://github.com/OttoOps/drawbar/compare/v0.10.0...v0.11.0) - 2026-12-05

### Added

- *(contrib)* offload every Inspan agent run
- *(contrib)* keep a batch start reserve for mutants

### Fixed

- *(contrib)* recheck limits and free the lock
- *(contrib)* keep the start lock until creates end
- *(contrib)* hold the start lock for mutant shards

### Other

- *(contrib)* finish the cargo-lane pool docs

## [0.10.0](https://github.com/OttoOps/drawbar/compare/v0.9.0...v0.10.0) - 2026-12-05

### Added

- *(contrib)* run the pool reaper from a timer
- *(contrib)* reap idle cargo-lane pool slots

### Fixed

- *(contrib)* abort uninstall on a bad path
- *(contrib)* recheck auto-stop before reaping
- *(contrib)* confirm slot state with boat info
- *(contrib)* close reaper races with acquire
- *(contrib)* recheck pool slots before reaping

### Other

- *(contrib)* document reaper safeguards
- *(contrib)* document the pool reaper and status

## [0.9.0](https://github.com/OttoOps/drawbar/compare/v0.8.1...v0.9.0) - 2026-12-05

### Added

- show available updates in status

### Fixed

- drop stale release cache records

### Other

- describe the status update hint

## [0.8.1](https://github.com/OttoOps/drawbar/compare/v0.8.0...v0.8.1) - 2026-12-05

### Fixed

- *(contrib)* retire slots above pool_max

### Other

- *(contrib)* state what a pool slot trusts

## [0.8.0](https://github.com/OttoOps/drawbar/compare/v0.7.0...v0.8.0) - 2026-12-05

### Added

- *(contrib)* reuse warm boat sandboxes in pool

### Fixed

- refuse a cache under a shared directory
- remove read-only trees from scratch
- skip future times in the cache claim
- check the update lock install inherits
- *(contrib)* wait while a slot hydrates
- *(contrib)* read cargo's result from the slot
- *(contrib)* anchor pool manifest on desktop
- *(contrib)* verify every group member's token
- *(contrib)* keep gitless trees out of the pool
- *(contrib)* bound pool sync, check cargo first
- *(contrib)* bind pool slots to owner on desktop
- *(contrib)* close pool sync review gaps

## [0.7.0](https://github.com/OttoOps/drawbar/compare/v0.6.0...v0.7.0) - 2026-12-05

### Added

- install releases with drawbar update
- add drawbar install --refresh-units

### Other

- describe updating with drawbar update
- *(adr)* reuse warm boat sandboxes for cargo

## [0.6.0](https://github.com/OttoOps/drawbar/compare/v0.5.1...v0.6.0) - 2026-12-04

### Added

- add drawbar update --check

### Fixed

- *(contrib)* forward cancellation to queued cargo
- *(contrib)* queue local runs when boat is full

### Other

- reap coalesce and daemon test processes
- add ADR 0018 for drawbar update

## [0.5.1](https://github.com/OttoOps/drawbar/compare/v0.5.0...v0.5.1) - 2026-12-04

### Fixed

- *(contrib)* offload review copies and target-dir
- ask for a reload before a drawbard restart
- aim doctor's drawbard fixes at the right file

## [0.5.0](https://github.com/OttoOps/drawbar/compare/v0.4.0...v0.5.0) - 2026-12-04

### Added

- report drawbard in status and doctor
- install drawbard as a user service
- route shim fetches through drawbard
- send lease wait and cwd identity to drawbard

### Fixed

- *(contrib)* pack git-less copies from their root
- *(contrib)* honor .gitignore in git-less copies
- *(contrib)* cap slice CPU, offload drawbar sooner
- *(contrib)* scope and offload Codex cargo runs
- refuse a cwd another user can replace
- bound the whole drawbard exchange

### Other

- ship and test drawbard.service in releases
- describe running drawbard
- describe fetches through drawbard
- review PRs with Daybreak Blue

## [0.4.0](https://github.com/OttoOps/drawbar/compare/v0.3.1...v0.4.0) - 2026-12-04

### Added

- add drawbard single-flight fetch daemon

### Other

- add ADR 0014 for the drawbard coalescer

## [0.3.1](https://github.com/OttoOps/drawbar/compare/v0.3.0...v0.3.1) - 2026-12-03

### Other

- add Codex review guidelines

## [0.3.0](https://github.com/OttoOps/drawbar/compare/v0.2.0...v0.3.0) - 2026-12-03

### Added

- *(contrib)* tune offload per repository
- *(contrib)* cap agent builds in one slice
- *(contrib)* add cargo-lane routing shim

### Fixed

- *(contrib)* harden cache, status and installer
- *(contrib)* probe systemd before using scopes
- *(contrib)* delete stopped sandboxes on cleanup
- *(contrib)* round boat cost in mutants summary

### Other

- let maintainers skip the Codex gate
- run the Codex gate on pull_request
- gate merges on a Codex review status
- cap mutants shards at 10G
- skip mutants report on cancelled runs
- add cargo-lane page and ADR 0012
- grade mutants nightly in 8 shards

## [0.2.0](https://github.com/OttoOps/drawbar/compare/v0.1.0...v0.2.0) - 2026-12-03

### Added

- add drawbar bench command
- add doctor systemd and daemon checks

### Other

- slim README to point at the site
- fix install.sh flag passthrough text
- describe MADR 4 for new ADRs
- add security model page
- add logs field and field descriptions
- restore triage and scope in SECURITY
- port reference sections to CONTRIBUTING
- add ADR 0011 for macOS tests in ci
- run the suite on macOS
- drop the scripts job from release
- match the reference pipeline in ci.yml
- add bench page to the site
- render social preview in sans
- add drawbar brand assets
- deploy docs to GitHub Pages
- add mdBook site
- document drawbar bench
- document doctor systemd and daemon checks

## [0.1.0](https://github.com/OttoOps/drawbar/releases/tag/v0.1.0) - 2026-12-02

### Added

- add drawbar doctor install checks
- add drawbar status command
- add release installer script
- install and remove timers with --timers
- add drawbar maintenance and unit templates
- add drawbar install and uninstall
- add drawbar build-git subcommand
- add drawbar gc-daemons subcommand
- serialize shared-state commands with flock
- scope fsmonitor injection to large repos
- inject -c gc.auto=0 in shim mode
- parse git global flags and lease class
- load drawbar config file
- run git shim mode with exec passthrough
- fail fast on override naming drawbar
- resolve real git with loop guards and cache

### Fixed

- refuse a non-regular config file
- bound real-git probe time and output

### Other

- document drawbar doctor
- record release pipeline ADR 0010
- open release PRs with release-plz
- build and publish tagged releases
- add release helper scripts
- add dist profile for release builds
- document drawbar status
- document the release installer
- document timers and ADR 0009
- document install and ADR 0008
- document build-git and ADR 0007
- document gc-daemons and ADR 0006
- share the fsmonitor repo judgment
- record the lease and signal-forwarding ADR
- record fsmonitor qualification rules
- document the auto-gc guard
- record TOML config and fail-open ADR
- record exec shim passthrough and exit codes
- build drawbar binary before mold check
- bootstrap drawbar repository and CI
