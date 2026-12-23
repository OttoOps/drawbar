//! `drawbar status`: what is installed, which real git the shim runs, what the resolve cache holds,
//! which settings are in force, and whether the current repository gets `core.fsmonitor`.
//!
//! Status only reads. It takes the real git from a fresh resolve cache, as the shim does, and
//! otherwise probes the candidates with `--version` without writing the cache or any other file. It
//! lists the repositories `drawbar maintenance` covers, from [`maintenance::scheduled`], which has
//! the real git read `maintenance.repo`, and when each was last maintained. A config file the shim would ignore
//! is reported with its reason instead of the shim's stderr warning. It asks a listening
//! `drawbard` which protocol it speaks with a request every daemon refuses without running anything.
//! It names a newer release only from the release cache that `drawbar update` and the maintenance
//! timer write, and never looks one up. It counts the last day's fetches, requests and lease waits
//! from the event log, read as [`summary::read`] says. It counts the linked worktrees and branches
//! `drawbar worktree prune --merged --branches` would remove, as [`reclaim::count`] does, within
//! [`reclaim::LIMIT`], and reports the count as unknown when it does not finish in time.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::config::{self, Config, FsmonitorMode, Location};
use crate::events::{self, summary};
use crate::fsmonitor::{self, Decision, Globals, Judgment, MIN_GIT, Repo};
use crate::install::{self, DRAWBARD, Layout, Slot};
use crate::lease::{LEGACY_WAIT_ENV, WAIT_ENV};
use crate::maintenance;
use crate::output;
use crate::protocol::{self, VERSION};
use crate::registry;
use crate::resolve::{self, CacheState, LEGACY_REAL_GIT_ENV, REAL_GIT_ENV, RealGit, ResolveError, Resolver};
use crate::shim::GC_AUTO_GUARD_ENV;
use crate::update::{self, Version, cache as releases};
use crate::worktree::reclaim::{self, Reclaim};
use crate::worktree::{self as worktrees, Roots, RootsSource};

/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;
/// Environment variables that change what the shim does, reported when set.
pub const ENV_OVERRIDES: [&str; 5] = [REAL_GIT_ENV, LEGACY_REAL_GIT_ENV, WAIT_ENV, LEGACY_WAIT_ENV, GC_AUTO_GUARD_ENV];

/// The subcommand's help text.
pub const USAGE: &str = "\
Usage: drawbar status [--json]

Reports the ~/.local/bin/git and ~/.local/bin/drawbar entries and whether each
is drawbar, the real git the shim runs and its version, the real-git resolve
cache, the config file and the settings in force, whether drawbard listens
and which protocol it speaks, whether the repository in the current
directory gets core.fsmonitor, and the repositories drawbar maintenance covers
with when each was last maintained. When the release cache that drawbar update and
the maintenance timer keep names a newer release, it says so. From the event
log it counts the last day's drawbard fetches run, requests served, and failed
fetches by error class, and the lease waits logged with their p50 and p95. It counts the linked worktrees, and
their size on disk, and the local branches that drawbar worktree prune --merged
--branches would remove, or says the count is unknown when it takes longer
than 3 seconds. Status changes nothing and never reaches the network.

Options:
  --json      Print one JSON object instead of text
  -h, --help  Print this help message

Exit status: 0 when the report was printed; 2 for a bad argument.";

/// Runs `drawbar status` with the arguments after the subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match output::Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar status --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    if options.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let cwd = std::env::current_dir().ok();
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let mut status = Status::gather(var, cwd.as_deref());
    status.update =
        Version::parse(status.version).and_then(|running| update::cached_update(var, running, releases::now()));
    status.events = Some(summary::read(events::path(var).as_deref(), releases::now()));
    status.reclaimable = Some(Reclaimable::count(&status, Instant::now() + reclaim::LIMIT));
    if options.json {
        output::print_json(&status.to_json());
    } else {
        print!("{}", status.render());
    }
    ExitCode::SUCCESS
}

/// Everything `drawbar status` reports.
#[derive(Debug, Clone)]
pub struct Status {
    /// This drawbar's version.
    pub version: &'static str,
    /// A newer release the release cache names, from [`update::cached_update`]. Only `drawbar
    /// status` looks it up; [`Status::gather`] leaves it `None`, so doctor never reads the cache.
    pub update: Option<Version>,
    /// The last day's counters from the event log. Only `drawbar status` reads them; [`Status::gather`]
    /// leaves them `None`, so doctor never reads the log.
    pub events: Option<summary::Report>,
    /// What `drawbar worktree prune --merged --branches` would remove. Only `drawbar status` counts
    /// it; [`Status::gather`] leaves it `None`, so doctor never runs the audit.
    pub reclaimable: Option<Reclaimable>,
    /// The install layout, or why it could not be worked out.
    pub install: Result<Install, String>,
    /// The resolved real git, or why none resolves.
    pub real_git: Result<RealGit, ResolveError>,
    /// The resolve cache file, when caching is possible.
    pub cache_file: Option<PathBuf>,
    /// What the resolve cache holds.
    pub cache: CacheState,
    /// The config file and the settings in force.
    pub config: ConfigReport,
    /// Each variable in [`ENV_OVERRIDES`] that is set, with its value.
    pub env: Vec<(&'static str, OsString)>,
    /// The repository in the working directory and its fsmonitor verdict.
    pub repo: RepoReport,
    /// drawbard's socket and unit, and whether it answers.
    pub drawbard: DrawbardReport,
    /// The repositories `drawbar maintenance` covers, and when each was last maintained.
    pub maintenance: MaintenanceReport,
}

/// The repositories `drawbar maintenance` covers when none are named, from
/// [`maintenance::scheduled`].
#[derive(Debug, Clone)]
pub struct MaintenanceReport {
    /// Each repository, in the order maintenance runs them.
    pub repos: Vec<Maintained>,
    /// Why a source of the list could not be read.
    pub problems: Vec<String>,
}

/// One repository `drawbar maintenance` covers.
#[derive(Debug, Clone)]
pub struct Maintained {
    /// The repository.
    pub repo: maintenance::Repo,
    /// When maintenance last finished in it, or `None` when it has not.
    pub last: Option<SystemTime>,
}

impl MaintenanceReport {
    /// The list for the real git `git` and the locations `var` gives.
    pub fn gather(git: Result<&Path, &str>, var: &dyn Fn(&str) -> Option<OsString>) -> Self {
        let mut problems = Vec::new();
        let repos = maintenance::scheduled(git, var, &mut |line| {
            problems.push(line.strip_prefix("drawbar: ").unwrap_or(&line).to_owned());
        });
        let repos = repos.into_iter().map(|repo| Maintained { last: repo.last_maintained(), repo }).collect();
        Self { repos, problems }
    }

    fn to_json(&self) -> Value {
        let repos: Vec<Value> = self
            .repos
            .iter()
            .map(|entry| {
                json!({
                    "path": output::path(&entry.repo.path),
                    "last_maintained": entry.last.and_then(|time| time.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()),
                })
            })
            .collect();
        json!({ "repos": repos, "problems": self.problems })
    }

    fn render(&self, now: SystemTime, out: &mut String) {
        if self.repos.is_empty() {
            line(out, "no repositories are registered for maintenance");
        }
        for entry in &self.repos {
            let when = entry
                .last
                .map_or_else(|| "not maintained yet".to_owned(), |last| format!("maintained {}", ago(now, last)));
            line(out, &format!("{}: {when}", entry.repo.path.display()));
        }
        for problem in &self.problems {
            line(out, problem);
        }
    }
}

/// What `drawbar worktree prune --merged --branches` would remove, or why that is unknown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reclaimable {
    /// The count finished.
    Counted(Reclaim),
    /// The count did not finish within [`reclaim::LIMIT`].
    OutOfTime,
    /// No real git resolves, for this reason.
    NoGit(String),
}

impl Reclaimable {
    /// Counts across the roots `status` reports, stopping at `deadline`.
    #[must_use]
    pub fn count(status: &Status, deadline: Instant) -> Self {
        match &status.real_git {
            Ok(real) => {
                let git = worktrees::Git::new(real.path.clone()).until(deadline);
                let roots = &status.config.roots;
                reclaim::count(&git, &roots.roots).map_or(Self::OutOfTime, |mut found| {
                    let discovery = roots.problems.iter().map(|problem| format!("worktree.roots discovery: {problem}"));
                    found.problems.splice(0..0, discovery);
                    Self::Counted(found)
                })
            }
            Err(err) => Self::NoGit(crate::shim::diagnostic(err)),
        }
    }

    fn to_json(&self) -> Value {
        let (state, counted, error) = match self {
            Self::Counted(found) => ("counted", Some(found), None),
            Self::OutOfTime => ("out-of-time", None, None),
            Self::NoGit(why) => ("no-git", None, Some(why)),
        };
        json!({
            "state": state,
            "limit_secs": reclaim::LIMIT.as_secs(),
            "error": error,
            "repositories": counted.map(|c| c.repositories),
            "linked_worktrees": counted.map(|c| c.worktrees),
            "worktrees": counted.map(|c| c.removable),
            "bytes": counted.map(|c| c.bytes),
            "gone_branches": counted.map(|c| c.gone),
            "branches": counted.map(|c| c.deletable),
            "problems": counted.map_or(&[][..], |c| &c.problems[..]),
        })
    }

    fn render(&self, out: &mut String) {
        let found = match self {
            Self::Counted(found) => found,
            Self::OutOfTime => {
                let limit = reclaim::LIMIT.as_secs();
                line(
                    out,
                    &format!(
                        "unknown: counting took longer than {limit}s; `drawbar worktree prune --merged` lists them"
                    ),
                );
                return;
            }
            Self::NoGit(why) => {
                line(out, &format!("unknown: {why}"));
                return;
            }
        };
        if found.repositories > 0 {
            let repos = plural(found.repositories, "repository", "repositories");
            let size = worktrees::human(found.bytes);
            let (removable, linked) = (found.removable, found.worktrees);
            let prune = "drawbar worktree prune --merged";
            line(
                out,
                &format!("{removable} of {linked} linked worktrees in {repos}, {size}: `{prune}` would remove them"),
            );
            let (deletable, gone) = (found.deletable, found.gone);
            line(
                out,
                &format!(
                    "{deletable} of {gone} branches whose upstream is gone: `{prune} --branches` would delete them"
                ),
            );
        } else if found.problems.is_empty() {
            line(out, "no repositories with linked worktrees to check");
        }
        for problem in &found.problems {
            line(out, &worktrees::printable(problem));
        }
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// How long before `now` `then` was, in its largest whole unit.
fn ago(now: SystemTime, then: SystemTime) -> String {
    let secs = now.duration_since(then).map_or(0, |d| d.as_secs());
    match secs {
        0..60 => format!("{secs}s ago"),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

/// How long status and doctor wait for drawbard to answer a probe.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// drawbard's socket, its unit, and whether it answers.
#[derive(Debug, Clone)]
pub struct DrawbardReport {
    /// The socket, when `XDG_RUNTIME_DIR` is an absolute path.
    pub socket: Option<PathBuf>,
    /// The unit file `install --drawbard` writes, when `HOME` is absolute.
    pub unit: Option<PathBuf>,
    /// What is at that path.
    pub unit_state: UnitState,
    /// What the socket answered.
    pub state: DaemonState,
}

/// What is at the path of drawbard's unit file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitState {
    /// Nothing, or no path to look at.
    Absent,
    /// The unit `install --drawbard` wrote.
    Installed,
    /// A file drawbar did not write, which `install --drawbard` refuses to replace.
    Foreign,
    /// A file that cannot be read, for this reason.
    Unreadable(String),
}

impl UnitState {
    /// Whether a unit file is there, drawbar's or not.
    #[must_use]
    pub fn present(&self) -> bool {
        *self != Self::Absent
    }
}

/// What drawbard's socket answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonState {
    /// `XDG_RUNTIME_DIR` is unset or relative, so the shim never looks for drawbard.
    NoRuntimeDir,
    /// Nothing is at the socket path.
    NotRunning,
    /// Something that is not a socket is at the socket path, which drawbard refuses to replace.
    NotSocket,
    /// The shim will not use the socket, for this reason.
    Untrusted(String),
    /// The socket is there, but no daemon answered, for this reason.
    NoAnswer(String),
    /// A daemon answered in this protocol version.
    Running(u8),
}

/// Whether `entry`, at `socket`, belongs to this user, in a directory only this user can reach,
/// below a directory no other user can replace: the checks [`protocol::probe`] makes before it
/// looks at the socket itself.
fn private_entry(socket: &Path, entry: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let me = rustix::process::geteuid().as_raw();
    socket.parent().is_some_and(|dir| {
        protocol::trusted_dir(dir).is_ok()
            && std::fs::symlink_metadata(dir)
                .is_ok_and(|meta| meta.is_dir() && meta.uid() == me && meta.mode() & 0o077 == 0)
    }) && entry.uid() == me
}

impl DrawbardReport {
    fn gather(var: impl Fn(&str) -> Option<OsString>, layout: Option<&Layout>) -> Self {
        let socket = protocol::socket_path(var);
        let unit = layout.map(|layout| layout.units.join(DRAWBARD));
        let unit_state = match unit.as_deref().map(install::unit_is_ours) {
            None | Some(Ok(None)) => UnitState::Absent,
            Some(Ok(Some(true))) => UnitState::Installed,
            Some(Ok(Some(false))) => UnitState::Foreign,
            Some(Err(err)) => UnitState::Unreadable(err.to_string()),
        };
        let state = match &socket {
            None => DaemonState::NoRuntimeDir,
            Some(socket) => match socket.symlink_metadata() {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => DaemonState::NotRunning,
                Ok(meta)
                    if !std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type())
                        && private_entry(socket, &meta) =>
                {
                    DaemonState::NotSocket
                }
                _ => match protocol::probe(socket, PROBE_TIMEOUT) {
                    Ok(version) => DaemonState::Running(version),
                    Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                        DaemonState::Untrusted(err.to_string())
                    }
                    Err(err) => DaemonState::NoAnswer(err.to_string()),
                },
            },
        };
        Self { socket, unit, unit_state, state }
    }

    /// The state's name in the JSON report.
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match self.state {
            DaemonState::NoRuntimeDir => "no-runtime-dir",
            DaemonState::NotRunning => "not-running",
            DaemonState::NotSocket => "not-a-socket",
            DaemonState::Untrusted(_) => "untrusted",
            DaemonState::NoAnswer(_) => "no-answer",
            DaemonState::Running(version) if version == VERSION => "running",
            DaemonState::Running(_) => "other-protocol",
        }
    }

    fn to_json(&self) -> Value {
        let (protocol, error) = match &self.state {
            DaemonState::Running(version) => (Some(*version), None),
            DaemonState::Untrusted(why) | DaemonState::NoAnswer(why) => (None, Some(why)),
            DaemonState::NoRuntimeDir | DaemonState::NotRunning | DaemonState::NotSocket => (None, None),
        };
        json!({
            "socket": self.socket.as_deref().map(output::path),
            "state": self.state_name(),
            "protocol": protocol,
            "expected_protocol": VERSION,
            "error": error,
            "unit": {
                "path": self.unit.as_deref().map(output::path),
                "installed": self.unit_state == UnitState::Installed,
                "state": match self.unit_state {
                    UnitState::Absent => "absent",
                    UnitState::Installed => "installed",
                    UnitState::Foreign => "foreign",
                    UnitState::Unreadable(_) => "unreadable",
                },
                "error": match &self.unit_state {
                    UnitState::Unreadable(err) => Some(err),
                    _ => None,
                },
            },
        })
    }

    fn render(&self, out: &mut String) {
        let state = match &self.state {
            DaemonState::NoRuntimeDir => "XDG_RUNTIME_DIR is not set, so git does not look for drawbard".to_owned(),
            DaemonState::NotRunning => "not running, so each fetch takes the lease".to_owned(),
            DaemonState::NotSocket => {
                "not a socket, so drawbard cannot start and each fetch takes the lease".to_owned()
            }
            DaemonState::Untrusted(why) => format!("not used, so each fetch takes the lease: {why}"),
            DaemonState::NoAnswer(why) => format!("not answering, so each fetch takes the lease: {why}"),
            DaemonState::Running(version) if *version == VERSION => format!("running, protocol {version}"),
            DaemonState::Running(version) => format!(
                "running protocol {version}, not this drawbar's {VERSION}, so it refuses every fetch and each takes the lease"
            ),
        };
        match &self.socket {
            Some(socket) => line(out, &format!("{}: {state}", socket.display())),
            None => line(out, &state),
        }
        if let Some(unit) = &self.unit {
            let state = match &self.unit_state {
                UnitState::Absent => "not installed".to_owned(),
                UnitState::Installed => "installed".to_owned(),
                UnitState::Foreign => "not drawbar's, so install --drawbard refuses to replace it".to_owned(),
                UnitState::Unreadable(err) => format!("cannot read it: {err}"),
            };
            line(out, &format!("{}: {state}", unit.display()));
        }
    }
}

/// The installed copy and the `~/.local/bin` entries.
#[derive(Debug, Clone)]
pub struct Install {
    /// `~/.local/bin/git` and `~/.local/bin/drawbar`.
    pub links: Vec<Link>,
    /// `~/.local/opt/drawbar/drawbar`.
    pub binary: PathBuf,
    /// Whether the installed copy is a drawbar binary.
    pub binary_present: bool,
}

/// One `~/.local/bin` entry.
#[derive(Debug, Clone)]
pub struct Link {
    /// `git` or `drawbar`.
    pub name: &'static str,
    /// The entry's path.
    pub path: PathBuf,
    /// What sits there, or the error reading it.
    pub slot: Result<Slot, String>,
    /// The symlink's target, when the entry is a symlink.
    pub target: Option<PathBuf>,
    /// Whether running the entry runs drawbar.
    pub drawbar: bool,
}

/// Where the config came from and what it set.
#[derive(Debug, Clone)]
pub struct ConfigReport {
    /// The config file path, or `None` when neither `XDG_CONFIG_HOME` nor `HOME` is absolute.
    pub path: Option<PathBuf>,
    /// Whether the file was read.
    pub state: ConfigState,
    /// The settings in force: the file's, or the defaults.
    pub settings: Config,
    /// The repositories `drawbar worktree` covers when none are named, and where they came from.
    pub roots: Roots,
}

/// What became of the config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigState {
    /// No path to look at.
    Unset,
    /// No file at the path, so the defaults apply.
    Absent,
    /// The file was read.
    Loaded,
    /// The file was ignored for this reason, so the defaults apply.
    Ignored(String),
}

/// The repository found from the working directory and whether it gets fsmonitor.
#[derive(Debug, Clone)]
pub struct RepoReport {
    /// The repository's working tree, when one was found.
    pub work_tree: Option<PathBuf>,
    /// The index entry count, when the index header reads.
    pub tracked_files: Option<u32>,
    /// The fsmonitor verdict, or `None` when no real git resolved to judge its version.
    pub decision: Option<Decision>,
    /// Why the repository qualified, when it did.
    pub qualified_by: Option<&'static str>,
}

impl Status {
    /// Gathers the report from an environment lookup that treats empty values as unset, and the
    /// working directory.
    pub fn gather(var: impl Fn(&str) -> Option<OsString>, cwd: Option<&Path>) -> Self {
        let resolver = Resolver::from_lookup(&var);
        let cache = resolver.cache_state();
        let real_git = match &cache {
            CacheState::Fresh(hit) => resolve::check_depth(resolver.depth).map(|()| hit.clone()),
            _ => Resolver { cache_file: None, ..resolver.clone() }.resolve(),
        };
        let config = ConfigReport::gather(&Location::from_lookup(&var), registry::dir_from_lookup(&var).as_deref());
        let repo = RepoReport::gather(&config.settings, real_git.as_ref().ok(), cwd, &var);
        let layout = Layout::from_lookup(&var);
        let git = real_git.as_ref().map(|git| git.path.as_path()).map_err(crate::shim::diagnostic);
        let maintenance = MaintenanceReport::gather(git.as_ref().map(|path| *path).map_err(String::as_str), &var);
        Self {
            version: crate::version(),
            update: None,
            events: None,
            reclaimable: None,
            drawbard: DrawbardReport::gather(&var, layout.as_ref().ok()),
            install: layout.map(|layout| Install::gather(&layout)),
            real_git,
            cache_file: resolver.cache_file,
            cache,
            env: ENV_OVERRIDES.iter().filter_map(|&name| Some((name, var(name)?))).collect(),
            config,
            repo,
            maintenance,
        }
    }

    /// The report as one JSON object.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "version": self.version,
            "update_available": self.update.map(|v| v.to_string()),
            "install": match &self.install {
                Ok(install) => install.to_json(),
                Err(err) => json!({ "error": err }),
            },
            "real_git": match &self.real_git {
                Ok(git) => json!({ "path": output::path(&git.path), "version": git.version.to_string() }),
                Err(err) => json!({ "error": crate::shim::diagnostic(err) }),
            },
            "cache": self.cache_json(),
            "config": self.config.to_json(),
            "env": self.env.iter().map(|(name, value)| (name.to_string(), json!(value.to_string_lossy()))).collect::<serde_json::Map<_, _>>(),
            "fsmonitor": self.repo.to_json(&self.config.settings),
            "drawbard": self.drawbard.to_json(),
            "maintenance": self.maintenance.to_json(),
            "events": self.events.as_ref().map(events_json),
            "reclaimable": self.reclaimable.as_ref().map(Reclaimable::to_json),
        })
    }

    fn cache_json(&self) -> Value {
        let mut out = json!({
            "path": self.cache_file.as_deref().map(output::path),
            "state": cache_state_name(&self.cache),
        });
        if let CacheState::Fresh(git) = &self.cache {
            out["real_git"] = json!({ "path": output::path(&git.path), "version": git.version.to_string() });
        }
        out
    }

    /// The report as text, one section per item.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = format!("drawbar {}\n", self.version);
        if let Some(newer) = self.update {
            line(&mut out, &format!("drawbar {newer} is available: run `drawbar update`"));
        }
        out.push_str("\ninstall\n");
        match &self.install {
            Ok(install) => install.render(&mut out),
            Err(err) => line(&mut out, err),
        }
        out.push_str("\nreal git\n");
        match &self.real_git {
            Ok(git) => line(&mut out, &format!("{}: git {}", git.path.display(), git.version)),
            Err(err) => line(&mut out, &crate::shim::diagnostic(err)),
        }
        out.push_str("\nresolve cache\n");
        let cache = match &self.cache {
            CacheState::Disabled => "disabled: neither XDG_CACHE_HOME nor HOME is an absolute path".to_owned(),
            CacheState::Missing => "missing: the next git call writes it".to_owned(),
            CacheState::Stale => "stale: the next git call probes again and rewrites it".to_owned(),
            CacheState::Fresh(git) => format!("fresh: {} (git {})", git.path.display(), git.version),
        };
        match &self.cache_file {
            Some(file) => line(&mut out, &format!("{}: {cache}", file.display())),
            None => line(&mut out, &cache),
        }
        out.push_str("\nconfig\n");
        self.config.render(&mut out);
        if !self.env.is_empty() {
            out.push_str("\nenvironment\n");
            for (name, value) in &self.env {
                line(&mut out, &format!("{name}={}", value.to_string_lossy()));
            }
        }
        out.push_str("\nfsmonitor\n");
        self.repo.render(&self.config.settings, &mut out);
        out.push_str("\ndrawbard\n");
        self.drawbard.render(&mut out);
        out.push_str("\nmaintenance\n");
        self.maintenance.render(SystemTime::now(), &mut out);
        if let Some(report) = &self.events {
            out.push_str("\nevents, last 24 hours\n");
            render_events(report, &mut out);
        }
        if let Some(reclaimable) = &self.reclaimable {
            out.push_str("\nreclaimable\n");
            reclaimable.render(&mut out);
        }
        out
    }
}

fn events_json(report: &summary::Report) -> Value {
    let counts = &report.counts;
    let percentiles = counts.lease_wait_percentile(50).zip(counts.lease_wait_percentile(95));
    let fetch_failures: serde_json::Map<String, Value> =
        counts.fetch_failures.iter().map(|(class, count)| (class.as_str().to_owned(), json!(count))).collect();
    json!({
        "path": report.path.as_deref().map(output::path),
        "state": report.state_name(),
        "error": report.error,
        "window_secs": summary::WINDOW_SECS,
        "fetches_run": counts.fetches_run,
        "requests_served": counts.requests_served,
        "fetch_failures": fetch_failures,
        "lease_waits": counts.lease_waits.len(),
        "lease_wait_ms": percentiles.map(|(p50, p95)| json!({ "p50": p50, "p95": p95 })),
    })
}

fn render_events(report: &summary::Report, out: &mut String) {
    let state = match (report.state_name(), &report.error) {
        ("disabled", _) => "no data: neither XDG_STATE_HOME nor HOME is an absolute path".to_owned(),
        ("missing", _) => "no data: nothing has been logged yet".to_owned(),
        ("unreadable", Some(err)) => format!("no data: cannot read it: {err}"),
        (_, Some(err)) => format!("partly read: cannot read {err}"),
        _ => "read".to_owned(),
    };
    match &report.path {
        Some(path) => line(out, &format!("{}: {state}", path.display())),
        None => line(out, &state),
    }
    if report.files_read == 0 {
        return;
    }
    let counts = &report.counts;
    line(out, &format!("drawbard: {} fetches run for {} requests served", counts.fetches_run, counts.requests_served));
    let total_failures = counts.fetch_failure_total();
    if total_failures == 0 {
        line(out, "fetch failures: none");
    } else {
        let by_class: Vec<String> =
            counts.fetch_failures.iter().map(|(class, count)| format!("{}: {count}", class.as_str())).collect();
        line(out, &format!("fetch failures: {total_failures} ({})", by_class.join(", ")));
    }
    match counts.lease_wait_percentile(50).zip(counts.lease_wait_percentile(95)) {
        Some((p50, p95)) => {
            line(out, &format!("lease waits: {} logged, p50 {p50} ms, p95 {p95} ms", counts.lease_waits.len()))
        }
        None => line(out, "lease waits: none logged"),
    }
}

impl Install {
    fn gather(layout: &Layout) -> Self {
        let links = install::LINKS
            .iter()
            .map(|&name| {
                let path = layout.bin.join(name);
                let slot = install::classify(layout, name).map_err(|err| err.to_string());
                let target = std::fs::read_link(&path).ok();
                let drawbar = resolve::is_drawbar_binary(&path);
                Link { name, path, slot, target, drawbar }
            })
            .collect();
        Self { links, binary_present: resolve::is_drawbar_binary(&layout.binary), binary: layout.binary.clone() }
    }

    fn to_json(&self) -> Value {
        let links: Vec<Value> = self
            .links
            .iter()
            .map(|link| {
                let mut out = json!({
                    "name": link.name,
                    "path": output::path(&link.path),
                    "state": link.slot.as_ref().map_or("unreadable", |slot| slot_name(*slot)),
                    "target": link.target.as_deref().map(output::path),
                    "drawbar": link.drawbar,
                });
                if let Err(err) = &link.slot {
                    out["error"] = json!(err);
                }
                out
            })
            .collect();
        json!({
            "links": links,
            "binary": { "path": output::path(&self.binary), "present": self.binary_present },
        })
    }

    fn render(&self, out: &mut String) {
        for link in &self.links {
            let target = || link.target.as_ref().map_or_else(String::new, |t| format!(", links to {}", t.display()));
            let what = match &link.slot {
                Err(err) => format!("cannot read it: {err}"),
                Ok(Slot::Missing) => "missing".to_owned(),
                Ok(Slot::Ours) if link.drawbar => format!("drawbar{}", target()),
                Ok(Slot::Ours) => format!("not drawbar: the installed copy is missing or not executable{}", target()),
                Ok(Slot::Legacy) => format!("the agent-git wrapper, not drawbar{}", target()),
                Ok(Slot::Directory) => "a directory, not drawbar".to_owned(),
                Ok(Slot::Foreign) if link.drawbar => {
                    format!("a drawbar binary drawbar install did not place{}", target())
                }
                Ok(Slot::Foreign) => format!("not drawbar{}", target()),
            };
            line(out, &format!("{}: {what}", link.path.display()));
        }
        let binary = if self.binary_present { "present" } else { "missing" };
        line(out, &format!("{}: {binary}", self.binary.display()));
    }
}

impl ConfigReport {
    fn gather(location: &Location, registry: Option<&Path>) -> Self {
        let (path, state, settings) = match location.file.clone() {
            None => (None, ConfigState::Unset, Config::default()),
            Some(path) => {
                let (state, settings) = match path.try_exists() {
                    Ok(false) => (ConfigState::Absent, Config::default()),
                    _ => match config::load_file(&path, location.home.as_deref()) {
                        Ok(settings) => (ConfigState::Loaded, settings),
                        Err(err) => (ConfigState::Ignored(err.to_string()), Config::default()),
                    },
                };
                (Some(path), state, settings)
            }
        };
        let roots = Roots::of(&settings.worktree, registry);
        Self { path, state, settings, roots }
    }

    fn to_json(&self) -> Value {
        let (state, reason) = match &self.state {
            ConfigState::Unset => ("unset", None),
            ConfigState::Absent => ("absent", None),
            ConfigState::Loaded => ("loaded", None),
            ConfigState::Ignored(reason) => ("ignored", Some(reason)),
        };
        let fsm = &self.settings.fsmonitor;
        let paths = |list: &[PathBuf]| list.iter().map(|p| output::path(p)).collect::<Vec<_>>();
        json!({
            "path": self.path.as_deref().map(output::path),
            "state": state,
            "ignored_reason": reason,
            "settings": {
                "fsmonitor": {
                    "mode": mode_name(fsm.mode),
                    "min_tracked_files": fsm.min_tracked_files,
                    "include": paths(&fsm.include),
                    "exclude": paths(&fsm.exclude),
                    "idle_hours": fsm.idle_hours,
                },
                "lease": {
                    "timeout_secs": self.settings.lease.timeout_secs,
                    "suppress_auto_gc": self.settings.lease.suppress_auto_gc,
                    "fetch_stall_secs": self.settings.lease.fetch_stall_secs,
                },
                "drawbard": {
                    "coalesce_ttl_secs": self.settings.drawbard.coalesce_ttl_secs,
                    "share_worktrees": self.settings.drawbard.share_worktrees,
                    "key_ignore_env": self.settings.drawbard.key_ignore_env,
                },
                "worktree": {
                    "roots": paths(&self.roots.paths()),
                    "roots_from": self.roots.source.name(),
                    "roots_problems": self.roots.problems,
                },
            },
        })
    }

    fn render(&self, out: &mut String) {
        let state = match &self.state {
            ConfigState::Unset => "no config path: neither XDG_CONFIG_HOME nor HOME is an absolute path".to_owned(),
            ConfigState::Absent => "absent, using the defaults".to_owned(),
            ConfigState::Loaded => "loaded".to_owned(),
            ConfigState::Ignored(reason) => format!("ignored, using the defaults: {reason}"),
        };
        match &self.path {
            Some(path) => line(out, &format!("{}: {state}", path.display())),
            None => line(out, &state),
        }
        let fsm = &self.settings.fsmonitor;
        let paths = |list: &[PathBuf]| {
            let shown: Vec<String> = list.iter().map(|p| format!("{:?}", p.display().to_string())).collect();
            format!("[{}]", shown.join(", "))
        };
        line(out, &format!("fsmonitor.mode = \"{}\"", mode_name(fsm.mode)));
        line(out, &format!("fsmonitor.min_tracked_files = {}", fsm.min_tracked_files));
        line(out, &format!("fsmonitor.include = {}", paths(&fsm.include)));
        line(out, &format!("fsmonitor.exclude = {}", paths(&fsm.exclude)));
        line(out, &format!("fsmonitor.idle_hours = {}", fsm.idle_hours));
        line(out, &format!("lease.timeout_secs = {}", self.settings.lease.timeout_secs));
        line(out, &format!("lease.suppress_auto_gc = {}", self.settings.lease.suppress_auto_gc));
        line(out, &format!("lease.fetch_stall_secs = {}", self.settings.lease.fetch_stall_secs));
        let drawbard = &self.settings.drawbard;
        line(out, &format!("drawbard.coalesce_ttl_secs = {}", drawbard.coalesce_ttl_secs));
        line(out, &format!("drawbard.share_worktrees = {}", drawbard.share_worktrees));
        let ignored: Vec<String> = drawbard.key_ignore_env.iter().map(|name| format!("{name:?}")).collect();
        line(out, &format!("drawbard.key_ignore_env = [{}]", ignored.join(", ")));
        let roots = &self.roots;
        let from = match roots.source {
            RootsSource::Discovered => "unset; discovered from the repositories the shim leased in",
            _ => "from the config file",
        };
        line(out, &format!("worktree.roots = {} ({from})", paths(&roots.paths())));
        for problem in &roots.problems {
            line(out, &format!("worktree.roots discovery: {problem}"));
        }
    }
}

impl RepoReport {
    fn gather(
        settings: &Config,
        git: Option<&RealGit>,
        cwd: Option<&Path>,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> Self {
        let repo = cwd.and_then(|cwd| Repo::find(&Globals::default(), cwd, &var));
        let tracked_files = repo.as_ref().and_then(|repo| fsmonitor::entry_count(&repo.index));
        let fsm = &settings.fsmonitor;
        let decision = git.map(|git| fsmonitor::decide(fsm, git.version, &[], cwd, &var));
        let qualified_by = match (decision, &repo) {
            (Some(Decision::Judged(Judgment::Qualifies)), Some(repo)) => Some(if fsm.mode == FsmonitorMode::Always {
                "fsmonitor.mode is \"always\""
            } else if repo.covered_by(&fsm.include) {
                "an fsmonitor.include entry covers it"
            } else {
                "its tracked files reach fsmonitor.min_tracked_files"
            }),
            _ => None,
        };
        Self { work_tree: repo.map(|repo| repo.work_tree), tracked_files, decision, qualified_by }
    }

    fn qualifies(&self) -> bool {
        self.decision == Some(Decision::Judged(Judgment::Qualifies))
    }

    fn reason(&self, settings: &Config) -> String {
        let min = settings.fsmonitor.min_tracked_files;
        match self.decision {
            None => "unknown: no real git resolved, and fsmonitor needs git 2.55 or newer".to_owned(),
            Some(Decision::Never) => "fsmonitor.mode is \"never\"".to_owned(),
            Some(Decision::OldGit) => format!("the real git is older than {MIN_GIT}"),
            Some(Decision::Bare) => "--bare was given".to_owned(),
            Some(Decision::CallerSets) => {
                "core.fsmonitor is set in GIT_CONFIG_PARAMETERS or GIT_CONFIG_KEY_<n>".to_owned()
            }
            Some(Decision::NoRepo) => "not inside a git repository".to_owned(),
            Some(Decision::Judged(Judgment::Never)) => "fsmonitor.mode is \"never\"".to_owned(),
            Some(Decision::Judged(Judgment::Excluded)) => "an fsmonitor.exclude entry covers it".to_owned(),
            Some(Decision::Judged(Judgment::NoIndex)) => "its index is missing or unreadable".to_owned(),
            Some(Decision::Judged(Judgment::BelowThreshold { count })) => {
                format!("{count} tracked files, below fsmonitor.min_tracked_files ({min})")
            }
            Some(Decision::Judged(Judgment::Qualifies)) => self.qualified_by.unwrap_or("it qualifies").to_owned(),
        }
    }

    fn to_json(&self, settings: &Config) -> Value {
        json!({
            "repo": self.work_tree.as_deref().map(output::path),
            "tracked_files": self.tracked_files,
            "qualifies": self.qualifies(),
            "verdict": self.decision.map_or("unknown", decision_name),
            "reason": self.reason(settings),
        })
    }

    fn render(&self, settings: &Config, out: &mut String) {
        let verdict = if self.qualifies() { "gets core.fsmonitor" } else { "no core.fsmonitor" };
        let reason = self.reason(settings);
        match &self.work_tree {
            Some(tree) => {
                let count = self.tracked_files.map_or_else(String::new, |n| format!(", {n} tracked files"));
                line(out, &format!("{}{count}", tree.display()));
                line(out, &format!("{verdict}: {reason}"));
            }
            None => line(out, &format!("{verdict}: {reason}")),
        }
    }
}

fn line(out: &mut String, text: &str) {
    let _ = writeln!(out, "  {}", text.replace('\n', "\n  "));
}

fn slot_name(slot: Slot) -> &'static str {
    match slot {
        Slot::Missing => "missing",
        Slot::Ours => "installed",
        Slot::Legacy => "legacy",
        Slot::Directory => "directory",
        Slot::Foreign => "other",
    }
}

fn cache_state_name(state: &CacheState) -> &'static str {
    match state {
        CacheState::Disabled => "disabled",
        CacheState::Missing => "missing",
        CacheState::Fresh(_) => "fresh",
        CacheState::Stale => "stale",
    }
}

fn mode_name(mode: FsmonitorMode) -> &'static str {
    match mode {
        FsmonitorMode::Auto => "auto",
        FsmonitorMode::Always => "always",
        FsmonitorMode::Never => "never",
    }
}

fn decision_name(decision: Decision) -> &'static str {
    match decision {
        Decision::Never | Decision::Judged(Judgment::Never) => "never",
        Decision::OldGit => "old-git",
        Decision::Bare => "bare",
        Decision::CallerSets => "caller-sets",
        Decision::NoRepo => "no-repo",
        Decision::Judged(Judgment::Excluded) => "excluded",
        Decision::Judged(Judgment::NoIndex) => "no-index",
        Decision::Judged(Judgment::BelowThreshold { .. }) => "below-threshold",
        Decision::Judged(Judgment::Qualifies) => "qualifies",
    }
}
