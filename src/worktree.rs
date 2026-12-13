//! `drawbar worktree audit`: list the linked worktrees of the repositories in `worktree.roots`, with
//! what a cleanup needs to know about each one. With `worktree.roots` unset, the repositories are
//! the ones the shim has leased in that have linked worktrees ([`Roots`]). `drawbar worktree prune`
//! acts on that audit: see [`prune`].
//!
//! Discovery runs `git worktree list --porcelain -z` with the resolved real git in each root, so a
//! root can be any worktree of its repository, and repositories reached from two roots count once.
//! Classification first checks that each linked worktree's path still holds it ([`Presence`]), and
//! reads nothing inside a path that holds something else. Then it reads:
//!
//! - its branch's merge status against the repository's default branch, the target of
//!   `refs/remotes/origin/HEAD`, else `origin/main`, `origin/master`, `main` or `master`;
//! - uncommitted changes, from `git status`;
//! - commits its upstream (from the worktree's own config) lacks, or with no upstream, commits on no
//!   remote-tracking ref;
//! - `git worktree lock` markers, and processes whose working directory lies inside it (Linux);
//! - its size on disk, and the largest untracked `target/`, `node_modules/` and `.venv/` in it.
//!
//! Audit only reads. Every git it runs takes `--no-optional-locks` and `core.fsmonitor=false`, so it
//! neither rewrites an index nor starts an fsmonitor daemon.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt::{self, Write as _};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::{self, Location};
use crate::lease;
use crate::maintenance::LOCATION_VARS;
use crate::output;
use crate::protocol::Status;
use crate::registry;
use crate::resolve::{self, CacheState, RealGit, ResolveError, Resolver};
use crate::shim;

pub mod disk;
pub mod interrupt;
pub mod prune;
pub mod reclaim;
pub mod sessions;
pub mod trust;

pub use disk::{ARTIFACT_DIRS, Artifact, Disk};
pub use sessions::Session;

/// Exit status when a root could not be read, no real git resolves, or the config file was ignored.
pub const FAILED: u8 = 1;
/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;
/// The remote whose `HEAD` names the default branch.
pub const DEFAULT_REMOTE: &str = "origin";
/// The refs tried in order when `refs/remotes/origin/HEAD` is not set.
pub const BASE_FALLBACKS: [&str; 4] =
    ["refs/remotes/origin/main", "refs/remotes/origin/master", "refs/heads/main", "refs/heads/master"];
/// Inherited variables that change how git reads the pathspecs audit passes.
pub const PATHSPEC_VARS: [&str; 4] =
    ["GIT_LITERAL_PATHSPECS", "GIT_GLOB_PATHSPECS", "GIT_NOGLOB_PATHSPECS", "GIT_ICASE_PATHSPECS"];
/// Largest `.git` or `gitdir` link file read.
pub const MAX_POINTER_BYTES: u64 = 64 * 1024;
/// How many build-artifact directories each table row names.
pub const TABLE_ARTIFACTS: usize = 3;

/// The subcommand's help text.
pub const USAGE: &str = "\
Usage: drawbar worktree audit [--json] [<repo>...]
       drawbar worktree prune [--dry-run | --apply] [--merged] [--branches] [--allow <skip>]...
                              [<repo>...]

audit lists the linked worktrees of each repository in worktree.roots, or of
the repositories named on the command line. With worktree.roots unset, it
covers the repositories the drawbar shim has taken a lease in that have
linked worktrees. For each worktree it shows the branch's merge status
against the default branch, uncommitted changes, unpushed commits, lock and
session markers, the size on disk, and the largest untracked target/,
node_modules/ and .venv/ directories. Audit changes nothing.

prune removes the linked worktrees audit finds clean: no uncommitted changes,
no unpushed commits, no lock, no session, and nothing it could not check. It
stops each one's fsmonitor daemon, then runs git worktree remove and git
worktree prune. With --branches it then deletes the local branches whose
upstream is gone, whose tip the default branch holds, that have no unpushed
commits, and that no worktree has checked out. Without --apply it only prints
what it would remove.

Options:
  --json          Print one JSON object instead of a table (audit)
  -n, --dry-run   Print what prune would remove and change nothing (the default)
  --apply         Remove the worktrees prune would remove
  --merged        Only remove worktrees whose branch the default branch holds
  --branches      Also delete merged local branches whose upstream is gone
  --allow <skip>  Remove worktrees prune would skip for this reason: dirty,
                  unpushed, locked or session; repeat for more than one
  -h, --help      Print this help message

Exit status: 0 when every repository was read and every removal worked; 1 when
one could not be read or removed, the list of leased repositories or one in it
could not be read, no real git resolves, or the config file was ignored; 2 for a bad
argument.";

/// What `drawbar worktree` does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Action {
    /// `audit`: report.
    #[default]
    Audit,
    /// `prune`: remove clean worktrees.
    Prune,
}

/// Warnings `prune --allow` overrides. `unchecked` has no override.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Allow {
    /// `--allow dirty`: remove a worktree with uncommitted changes, with `git worktree remove --force`.
    pub dirty: bool,
    /// `--allow unpushed`: remove a worktree with commits no remote holds.
    pub unpushed: bool,
    /// `--allow locked`: remove a locked worktree, with `git worktree remove --force --force`.
    pub locked: bool,
    /// `--allow session`: remove a worktree that processes are working in.
    pub session: bool,
}

impl Allow {
    fn set(&mut self, name: &str) -> Result<(), String> {
        match name {
            "dirty" => self.dirty = true,
            "unpushed" => self.unpushed = true,
            "locked" => self.locked = true,
            "session" => self.session = true,
            "unchecked" => return Err("unchecked worktrees cannot be allowed".to_owned()),
            other => return Err(format!("unknown --allow value '{other}' (dirty, unpushed, locked or session)")),
        }
        Ok(())
    }
}

/// Parsed `worktree` arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// `audit` or `prune`.
    pub action: Action,
    /// `--json`.
    pub json: bool,
    /// `-h` or `--help`.
    pub help: bool,
    /// `--apply`.
    pub apply: bool,
    /// `--merged`.
    pub merged: bool,
    /// `--branches`.
    pub branches: bool,
    /// `--allow`.
    pub allow: Allow,
    /// Repositories named on the command line, made absolute.
    pub repos: Vec<PathBuf>,
}

impl Options {
    /// Parses the arguments after `worktree`: the action, then its options and paths.
    ///
    /// # Errors
    ///
    /// A message naming the missing action or the bad argument.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut args = args.into_iter();
        let mut out = Self::default();
        match args.next().as_deref().map(OsStr::to_string_lossy).as_deref() {
            Some("audit") => {}
            Some("prune") => out.action = Action::Prune,
            Some("-h" | "--help") => {
                out.help = true;
                return Ok(out);
            }
            Some(other) => return Err(format!("unknown worktree action '{other}'")),
            None => return Err("missing worktree action".to_owned()),
        }
        let prune = out.action == Action::Prune;
        let mut paths_only = false;
        let mut dry_run = false;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--") if !paths_only => paths_only = true,
                Some("--json") if !paths_only && !prune => out.json = true,
                Some("-h" | "--help") if !paths_only => out.help = true,
                Some("-n" | "--dry-run") if !paths_only && prune => dry_run = true,
                Some("--apply") if !paths_only && prune => out.apply = true,
                Some("--merged") if !paths_only && prune => out.merged = true,
                Some("--branches") if !paths_only && prune => out.branches = true,
                Some("--allow") if !paths_only && prune => {
                    let value = args.next().ok_or_else(|| "--allow needs a value".to_owned())?;
                    out.allow.set(&value.to_string_lossy())?;
                }
                Some(flag) if !paths_only && prune && flag.starts_with("--allow=") => {
                    out.allow.set(&flag["--allow=".len()..])?;
                }
                Some(flag) if !paths_only && flag.starts_with('-') => {
                    return Err(format!("unknown argument '{flag}'"));
                }
                _ => {
                    let path = std::path::absolute(&arg)
                        .map_err(|err| format!("cannot resolve {}: {err}", Path::new(&arg).display()))?;
                    out.repos.push(path);
                }
            }
        }
        if dry_run && out.apply {
            return Err("--dry-run and --apply cannot be combined".to_owned());
        }
        Ok(out)
    }
}

/// Runs `drawbar worktree` with the arguments after the subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar worktree --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    if options.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let mut ignored = false;
    let settings = config::load_at(&Location::from_env(), |line| {
        eprintln!("{line}");
        ignored = true;
    });
    let found_roots = if options.repos.is_empty() {
        Roots::of(&settings.worktree, registry::dir().as_deref())
    } else {
        Roots {
            roots: options.repos.into_iter().map(Root::named).collect(),
            source: RootsSource::CommandLine,
            problems: Vec::new(),
        }
    };
    for problem in &found_roots.problems {
        eprintln!("drawbar: {problem}");
    }
    let unread = !found_roots.problems.is_empty();
    let roots = found_roots.roots;
    if roots.is_empty() {
        if options.json {
            output::print_json(&json!({ "roots": [], "repositories": [] }));
        } else {
            let verb = if options.action == Action::Prune { "prune" } else { "audit" };
            let why = match found_roots.source {
                RootsSource::Config => "worktree.roots is empty",
                _ => "no repository the shim has leased in has linked worktrees",
            };
            println!("drawbar: no repositories to {verb}: {why}; set worktree.roots in the config file or name them");
        }
        return ExitCode::from(if ignored || unread { FAILED } else { 0 });
    }
    let found = match real_git() {
        Ok(found) => found,
        Err(err) => {
            eprintln!("drawbar: {}", shim::diagnostic(&err));
            return ExitCode::from(FAILED);
        }
    };
    let git = Git::new(found.path.clone());
    if options.action == Action::Prune {
        if ignored && options.apply {
            eprintln!("drawbar: worktree prune removes nothing while the config file is ignored");
        }
        let wait =
            lease::wait(|name| std::env::var_os(name), || settings.lease.timeout_secs, |line| eprintln!("{line}"));
        let plan = prune::Prune {
            apply: options.apply && !ignored,
            merged: options.merged,
            allow: options.allow,
            wait,
            branches: options.branches,
        };
        return match prune::run(&git, &found, &roots, &plan) {
            prune::Finish::Done(failed) => ExitCode::from(if ignored || unread || failed { FAILED } else { 0 }),
            prune::Finish::Stopped(signo) => shim::exit_with(Status::Signaled(signo)),
        };
    }
    let report = audit(&git, &roots);
    if options.json {
        output::print_json(&report.to_json());
    } else {
        print!("{}", report.render());
    }
    ExitCode::from(if ignored || unread || report.failed() { FAILED } else { 0 })
}

/// Where `drawbar worktree` took its roots from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootsSource {
    /// The repositories named on the command line.
    CommandLine,
    /// `worktree.roots` in the config file.
    Config,
    /// The [`registry`] of repositories the shim has leased in, those with linked worktrees.
    Discovered,
}

impl RootsSource {
    /// The name `drawbar status` reports.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::CommandLine => "command line",
            Self::Config => "config",
            Self::Discovered => "discovered",
        }
    }
}

/// A root to audit: a path in a repository, and for a discovered one the identity its common
/// directory was recorded with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// A path in the repository.
    pub path: PathBuf,
    /// The [`registry::Identity`] its common directory must still have, for a discovered root.
    pub identity: Option<registry::Identity>,
}

impl Root {
    /// A root named on the command line or in the config file, with no recorded identity.
    #[must_use]
    pub fn named(path: PathBuf) -> Self {
        Self { path, identity: None }
    }
}

/// The repositories `drawbar worktree` covers when none are named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roots {
    /// The roots, in order.
    pub roots: Vec<Root>,
    /// Where they came from.
    pub source: RootsSource,
    /// Why the registry, or a repository recorded in it, could not be read.
    pub problems: Vec<String>,
}

impl Roots {
    /// The roots' paths, in order.
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.roots.iter().map(|root| root.path.clone()).collect()
    }

    /// `worktree.roots` when the config sets it, even to an empty list. Otherwise the repositories
    /// in the registry at `registry` that are [`registry::discoverable`], each as its main
    /// worktree when its common directory is that worktree's `.git`.
    #[must_use]
    pub fn of(settings: &config::Worktree, registry: Option<&Path>) -> Self {
        if let Some(paths) = &settings.roots {
            let roots = paths.iter().cloned().map(Root::named).collect();
            return Self { roots, source: RootsSource::Config, problems: Vec::new() };
        }
        let mut problems = Vec::new();
        let recorded = registry.map_or_else(|| Ok(Vec::new()), registry::recorded).unwrap_or_else(|problem| {
            problems.push(problem);
            Vec::new()
        });
        let roots = recorded
            .into_iter()
            .filter(|(dir, _)| {
                registry::discoverable(dir).unwrap_or_else(|err| {
                    problems.push(format!("cannot check {}: {err}", dir.display()));
                    false
                })
            })
            .map(|(dir, identity)| Root { path: worktree_of(dir), identity: Some(identity) })
            .collect();
        Self { roots, source: RootsSource::Discovered, problems }
    }
}

/// The main worktree whose `.git` directory is the common directory `dir`, or `dir` itself when it
/// has none, so git finds the repository from a worktree as it does for a configured root.
#[must_use]
pub fn worktree_of(dir: PathBuf) -> PathBuf {
    match dir.parent() {
        Some(parent)
            if dir.file_name() == Some(OsStr::new(".git"))
                && std::fs::symlink_metadata(parent.join(".git")).is_ok_and(|meta| meta.is_dir())
                && parent.join(".git").canonicalize().is_ok_and(|resolved| resolved == dir) =>
        {
            parent.to_path_buf()
        }
        _ => dir,
    }
}

/// The real git from a fresh resolve cache, else resolved without writing the cache, so audit
/// writes no file.
///
/// # Errors
///
/// See [`Resolver::resolve`].
pub fn real_git() -> Result<RealGit, ResolveError> {
    let resolver = Resolver::from_env();
    match resolver.cache_state() {
        CacheState::Fresh(hit) => resolve::check_depth(resolver.depth).map(|()| hit),
        _ => Resolver { cache_file: None, ..resolver }.resolve(),
    }
}

/// Why a git run with a deadline failed once the deadline passed.
pub const OUT_OF_TIME: &str = "stopped: out of time";
/// The longest pause between two checks on a git run with a deadline.
const MAX_POLL: Duration = Duration::from_millis(5);

/// Runs the real git with drawbar's read-only settings.
#[derive(Debug, Clone)]
pub struct Git {
    path: PathBuf,
    deadline: Option<Instant>,
}

impl Git {
    /// A runner for the git at `path`.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path, deadline: None }
    }

    /// This runner, made to start no git after `deadline` and to kill one still running then. Each
    /// git it starts leads a process group of its own, which the kill takes down whole.
    #[must_use]
    pub fn until(self, deadline: Instant) -> Self {
        Self { deadline: Some(deadline), ..self }
    }

    /// The deadline [`Git::until`] set.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Whether the deadline has passed.
    #[must_use]
    pub fn expired(&self) -> bool {
        self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// `git -C <dir>` with no optional locks, no fsmonitor, no lazy fetch of missing objects in a
    /// partial clone, and no inherited repository location or pathspec setting.
    #[must_use]
    pub fn command(&self, dir: &Path) -> Command {
        let mut cmd = Command::new(&self.path);
        for var in LOCATION_VARS.iter().chain(&PATHSPEC_VARS) {
            cmd.env_remove(var);
        }
        cmd.env("GIT_NO_LAZY_FETCH", "1");
        cmd.args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Runs git in `dir` and returns its stdout, or why it failed.
    ///
    /// # Errors
    ///
    /// When git cannot start or exits non-zero; the message carries git's first stderr line.
    pub fn read<S: AsRef<OsStr>>(&self, dir: &Path, args: &[S]) -> Result<Vec<u8>, String> {
        self.run(dir, args, &[0]).map(|(_, stdout)| stdout)
    }

    /// Runs git in `dir` for a yes-or-no answer: exit 0 is yes and 1 is no.
    ///
    /// # Errors
    ///
    /// When git cannot start or exits with any other status.
    pub fn test<S: AsRef<OsStr>>(&self, dir: &Path, args: &[S]) -> Result<bool, String> {
        self.run(dir, args, &[0, 1]).map(|(code, _)| code == 0)
    }

    /// Runs git in `dir` and returns its exit code and stdout when the code is one of `ok`.
    ///
    /// # Errors
    ///
    /// When git cannot start or exits with another status; the message carries git's first
    /// stderr line.
    pub fn run<S: AsRef<OsStr>>(&self, dir: &Path, args: &[S], ok: &[i32]) -> Result<(i32, Vec<u8>), String> {
        let name = args.first().map(|a| a.as_ref().to_string_lossy().into_owned()).unwrap_or_default();
        if self.expired() {
            return Err(format!("git {name}: {OUT_OF_TIME}"));
        }
        let mut command = self.command(dir);
        command.args(args);
        if self.deadline.is_some() {
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
        }
        let child = command.spawn().map_err(|err| format!("cannot run {}: {err}", self.path.display()))?;
        let out = {
            let _tracked = interrupt::track(&child);
            match self.deadline {
                None => child.wait_with_output().map(Some),
                Some(deadline) => wait_until(child, deadline),
            }
        }
        .map_err(|err| format!("cannot wait for {}: {err}", self.path.display()))?;
        let Some(out) = out else { return Err(format!("git {name}: {OUT_OF_TIME}")) };
        match out.status.code() {
            Some(code) if ok.contains(&code) => Ok((code, out.stdout)),
            _ => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let first = stderr.lines().next().unwrap_or("").trim().trim_start_matches("fatal: ");
                Err(if first.is_empty() {
                    format!("git {name} failed: {}", out.status)
                } else {
                    format!("git {name}: {first}")
                })
            }
        }
    }
}

/// Waits for `child`, the leader of its own process group, and collects its output, or kills the
/// whole group and returns `None` once `deadline` passes, so a git that a wrapper started goes too.
/// Output still held open after `child` exits, by a process it left behind, is not waited for past
/// the deadline either: that process is killed with the group.
fn wait_until(mut child: Child, deadline: Instant) -> io::Result<Option<Output>> {
    let group = rustix::process::Pid::from_child(&child);
    let kill_group = || {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    };
    let (tx, rx) = mpsc::channel();
    drain(child.stdout.take(), 0, tx.clone());
    drain(child.stderr.take(), 1, tx);
    let mut pause = Duration::from_micros(100);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let now = Instant::now();
        if now >= deadline {
            kill_group();
            let _ = child.kill();
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(pause.min(deadline - now));
        pause = (pause * 2).min(MAX_POLL);
    };
    let mut pipes = [Vec::new(), Vec::new()];
    for _ in 0..pipes.len() {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((at, bytes)) => pipes[at] = bytes,
            Err(_) => {
                kill_group();
                return Ok(None);
            }
        }
    }
    let [stdout, stderr] = pipes;
    Ok(Some(Output { status, stdout, stderr }))
}

/// Reads `pipe` to its end on a thread of its own and sends what it read, tagged `at`.
fn drain<R: Read + Send + 'static>(pipe: Option<R>, at: usize, tx: mpsc::Sender<(usize, Vec<u8>)>) {
    let Some(mut pipe) = pipe else {
        let _ = tx.send((at, Vec::new()));
        return;
    };
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        let _ = tx.send((at, bytes));
    });
}

/// One record of `git worktree list --porcelain`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// The worktree's path.
    pub path: PathBuf,
    /// The commit its `HEAD` names, when it has one.
    pub head: Option<String>,
    /// The full name of the branch it has checked out, such as `refs/heads/feat/x`.
    pub branch: Option<String>,
    /// Whether its `HEAD` is detached.
    pub detached: bool,
    /// Whether it is a bare repository's entry.
    pub bare: bool,
    /// The `git worktree lock` reason, empty when the lock gives none.
    pub locked: Option<String>,
    /// Why git would prune it, such as its directory being gone.
    pub prunable: Option<String>,
}

impl Entry {
    /// The branch without `refs/heads/`.
    #[must_use]
    pub fn branch_name(&self) -> Option<&str> {
        self.branch.as_deref().map(|b| b.strip_prefix("refs/heads/").unwrap_or(b))
    }
}

/// Splits `git worktree list --porcelain -z` output into its records, the main worktree first.
#[must_use]
pub fn parse_porcelain(stdout: &[u8]) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut current: Option<Entry> = None;
    for field in stdout.split(|&b| b == 0) {
        if field.is_empty() {
            out.extend(current.take());
            continue;
        }
        let (key, value) = match field.iter().position(|&b| b == b' ') {
            Some(at) => (&field[..at], Some(&field[at + 1..])),
            None => (field, None),
        };
        let text = || value.map(|v| String::from_utf8_lossy(v).into_owned()).unwrap_or_default();
        if key == b"worktree" {
            out.extend(current.take());
            let path = PathBuf::from(OsString::from_vec(value.unwrap_or_default().to_vec()));
            current = Some(Entry { path, ..Entry::default() });
            continue;
        }
        let Some(entry) = current.as_mut() else { continue };
        match key {
            b"HEAD" => entry.head = Some(text()).filter(|sha| sha.bytes().any(|b| b != b'0')),
            b"branch" => entry.branch = Some(text()),
            b"detached" => entry.detached = true,
            b"bare" => entry.bare = true,
            b"locked" => entry.locked = Some(text()),
            b"prunable" => entry.prunable = Some(text()),
            _ => {}
        }
    }
    out.extend(current);
    out
}

/// A repository reached from a root, and its linked worktrees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    /// The root it was reached from.
    pub root: PathBuf,
    /// Its main worktree, or its git directory when it is bare.
    pub main: PathBuf,
    /// Whether it is bare.
    pub bare: bool,
    /// The full name of its default branch's ref, when one is found.
    pub base: Option<String>,
    /// Its common git directory, canonical.
    pub common_dir: PathBuf,
    /// The identity of its common git directory, when it could be read.
    pub identity: Option<registry::Identity>,
    /// Its linked worktrees, in `git worktree list` order.
    pub worktrees: Vec<Entry>,
}

/// Why a root's repository was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unread {
    /// It could not be read, and why.
    Failed(String),
    /// Another user could change it, and why: [`trust::repository`].
    Untrusted(String),
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(why) => f.write_str(why),
            Self::Untrusted(why) => write!(f, "untrusted: {why}"),
        }
    }
}

impl From<String> for Unread {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

/// Lists the repository at `root` and its linked worktrees.
///
/// # Errors
///
/// When `root` is not a directory or git cannot list its worktrees.
pub fn discover(git: &Git, root: &Path) -> Result<Repository, String> {
    discover_with(git, root, false).map_err(|unread| unread.to_string())
}

/// [`discover`], and with `trusted`, [`trust::repository`] before any git runs in `root`: the
/// common directory git names must be the one it checked.
fn discover_with(git: &Git, root: &Path, trusted: bool) -> Result<Repository, Unread> {
    if !root.is_dir() {
        return Err(Unread::Failed("not a directory".to_owned()));
    }
    let checked = if trusted { Some(trust::repository(root, &|| git.expired())?) } else { None };
    let mut entries = parse_porcelain(&git.read(root, &["worktree", "list", "--porcelain", "-z"])?).into_iter();
    let main = entries.next().ok_or_else(|| "git worktree list printed no worktrees".to_owned())?;
    let base = default_base(git, root)?;
    let common_dir = common_dir(git, root)?;
    if checked.is_some_and(|checked| checked.as_ref() != Some(&common_dir)) {
        return Err(Unread::Untrusted(format!(
            "git names {} as its common directory, not the one drawbar checked",
            common_dir.display()
        )));
    }
    let identity = std::fs::metadata(&common_dir).ok().map(|meta| registry::Identity::of(&meta));
    Ok(Repository {
        root: root.to_path_buf(),
        main: main.path,
        bare: main.bare,
        base,
        common_dir,
        identity,
        worktrees: entries.collect(),
    })
}

/// The canonical common git directory of the repository at `dir`.
fn common_dir(git: &Git, dir: &Path) -> Result<PathBuf, String> {
    let common = git.read(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let common = Path::new(OsStr::from_bytes(common.strip_suffix(b"\n").unwrap_or(&common)));
    common.canonicalize().map_err(|err| format!("cannot resolve {}: {err}", common.display()))
}

/// The full name of the repository's default branch ref, or `None` when none of the candidates
/// exists.
///
/// # Errors
///
/// When git fails other than by not finding a ref.
pub fn default_base(git: &Git, dir: &Path) -> Result<Option<String>, String> {
    let remote_head = format!("refs/remotes/{DEFAULT_REMOTE}/HEAD");
    let (code, stdout) = git.run(dir, &["symbolic-ref", "-q", &remote_head], &[0, 1])?;
    let target = String::from_utf8_lossy(&stdout).trim().to_owned();
    let candidates = (code == 0 && !target.is_empty()).then_some(target).into_iter();
    for candidate in candidates.chain(BASE_FALLBACKS.iter().map(|&r| r.to_owned())) {
        let spec = format!("{candidate}^{{commit}}");
        if git.test(dir, &["rev-parse", "--verify", "-q", &spec])? {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// A worktree's branch against the default branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Merge {
    /// Its `HEAD` is reachable from the default branch.
    Merged,
    /// Each of its commits has a patch-identical commit on the default branch, as after a rebase
    /// merge.
    PatchMerged,
    /// This many of its commits have no counterpart on the default branch.
    Unmerged(u64),
    /// The repository has no default branch to compare with.
    NoBase,
    /// It could not be compared: no `HEAD`, or git failed.
    Unknown,
}

impl Merge {
    /// The state's name in the JSON report.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::PatchMerged => "patch-merged",
            Self::Unmerged(_) => "unmerged",
            Self::NoBase => "no-base",
            Self::Unknown => "unknown",
        }
    }

    /// Whether the default branch holds all of its work.
    #[must_use]
    pub fn is_merged(self) -> bool {
        matches!(self, Self::Merged | Self::PatchMerged)
    }
}

/// Uncommitted changes in a worktree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changes {
    /// Tracked paths that are staged, modified, deleted or conflicted.
    pub tracked: u64,
    /// Untracked paths that are not ignored.
    pub untracked: u64,
}

impl Changes {
    /// Whether anything is uncommitted.
    #[must_use]
    pub fn dirty(self) -> bool {
        self.tracked > 0 || self.untracked > 0
    }
}

/// Counts the records of `git status --porcelain=v1 -z`.
#[must_use]
pub fn parse_status(stdout: &[u8]) -> Changes {
    let mut out = Changes::default();
    let mut fields = stdout.split(|&b| b == 0).filter(|f| !f.is_empty());
    while let Some(field) = fields.next() {
        match field.get(..2) {
            Some(b"??") => out.untracked += 1,
            Some(b"!!") | None => {}
            Some(code) => {
                out.tracked += 1;
                if code.contains(&b'R') || code.contains(&b'C') {
                    fields.next();
                }
            }
        }
    }
    out
}

/// A branch's upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    /// Its full ref name, such as `refs/remotes/origin/feat/x`.
    pub refname: String,
    /// Whether the ref is gone, as after the remote branch was deleted and pruned.
    pub gone: bool,
}

/// Why a worktree needs a look before anyone removes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// Its directory is gone.
    Missing,
    /// It is locked with `git worktree lock`, for this reason (empty when none was given).
    Locked(String),
    /// It has uncommitted changes.
    Dirty(Changes),
    /// It has this many commits its upstream, or with no upstream any remote, lacks.
    Unpushed(u64),
    /// These processes have their working directory inside it.
    Session(Vec<u32>),
    /// A check could not run, so the audit cannot vouch for it.
    Unchecked,
}

impl Warning {
    /// The warning's name in the JSON report.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Locked(_) => "locked",
            Self::Dirty(_) => "dirty",
            Self::Unpushed(_) => "unpushed",
            Self::Session(_) => "session",
            Self::Unchecked => "unchecked",
        }
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("missing"),
            Self::Locked(reason) if reason.is_empty() => f.write_str("locked"),
            Self::Locked(reason) => write!(f, "locked ({reason})"),
            Self::Dirty(changes) => write!(f, "dirty ({} changed, {} untracked)", changes.tracked, changes.untracked),
            Self::Unpushed(count) => write!(f, "unpushed {count}"),
            Self::Session(pids) => {
                let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
                write!(f, "session (pid {})", pids.join(", "))
            }
            Self::Unchecked => f.write_str("unchecked"),
        }
    }
}

/// Whether a linked worktree's recorded path still holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presence {
    /// The path is a directory whose `.git` file names this repository's administrative directory
    /// for it, and that directory names the path back.
    Present,
    /// Nothing is at the path.
    Missing,
    /// Something else is there, for this reason: a symbolic link, a file, another repository, or
    /// another worktree. Audit reads nothing inside it.
    Replaced(String),
    /// The path cannot be read, for this reason. Audit reads nothing inside it.
    Unreadable(String),
}

impl Presence {
    /// Checks what is at `path` against the worktree `repo` records there.
    #[must_use]
    pub fn of(repo: &Repository, path: &Path) -> Self {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::Missing,
            Err(err) => return Self::Unreadable(err.to_string()),
        };
        if meta.file_type().is_symlink() {
            return Self::Replaced("it is a symbolic link".to_owned());
        }
        if !meta.is_dir() {
            return Self::Replaced("it is not a directory".to_owned());
        }
        let dot_git = path.join(".git");
        match dot_git.symlink_metadata() {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Self::Replaced("its .git is not a gitdir file".to_owned()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Self::Replaced("it has no .git file".to_owned());
            }
            Err(err) => return Self::Unreadable(err.to_string()),
        }
        match mismatch(repo, &dot_git) {
            Ok(None) => Self::Present,
            Ok(Some(why)) => Self::Replaced(why.to_owned()),
            Err(err) => Self::Unreadable(err.to_string()),
        }
    }

    /// The state's name in the JSON report.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Missing => "missing",
            Self::Replaced(_) => "replaced",
            Self::Unreadable(_) => "unreadable",
        }
    }
}

/// Why the `.git` file at `dot_git` does not link it to one of `repo`'s worktrees, or `None` when it
/// does: it names a directory under `<common dir>/worktrees`, whose `gitdir` file names `dot_git`
/// back. A file that cannot be read is an error, not a mismatch.
fn mismatch(repo: &Repository, dot_git: &Path) -> io::Result<Option<&'static str>> {
    let gone = |err: io::Error| match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Ok(None),
        _ => Err(err),
    };
    let target = read_pointer(dot_git)?;
    let Some(target) =
        target.as_deref().and_then(|t| t.strip_prefix(b"gitdir:")).map(<[u8]>::trim_ascii).filter(|t| !t.is_empty())
    else {
        return Ok(Some("its .git file is not a gitdir file"));
    };
    let parent = dot_git.parent().unwrap_or(dot_git);
    let Some(admin) = parent.join(OsStr::from_bytes(target)).canonicalize().map(Some).or_else(gone)? else {
        return Ok(Some("its .git file names a directory that is gone"));
    };
    let Some(worktrees) = repo.common_dir.join("worktrees").canonicalize().map(Some).or_else(gone)? else {
        return Ok(Some("its repository has no worktrees directory"));
    };
    if admin.parent() != Some(worktrees.as_path()) {
        return Ok(Some("its .git file names another repository"));
    }
    let back = match read_pointer(&admin.join("gitdir")) {
        Ok(Some(back)) => back,
        Ok(None) => return Ok(Some("its git directory has no valid gitdir file")),
        Err(err) => return gone(err).map(|_| Some("its git directory has no gitdir file")),
    };
    let back = back.strip_suffix(b"\n").unwrap_or(&back);
    let Some(back) = admin.join(OsStr::from_bytes(back)).canonicalize().map(Some).or_else(gone)? else {
        return Ok(Some("its git directory belongs to another worktree"));
    };
    if back != dot_git.canonicalize()? {
        return Ok(Some("its git directory belongs to another worktree"));
    }
    Ok(None)
}

/// Why a path that holds a worktree of the repository is not the entry audit is reading.
pub const CHECKOUT_CHANGED: &str = "it holds another worktree, or its checkout changed after git worktree list read it";

/// Whether the worktree at `entry.path` has the `HEAD` and branch `git worktree list` gave for it,
/// so a path that now holds another worktree of the same repository is not read as this one.
///
/// # Errors
///
/// When git fails.
pub fn same_checkout(git: &Git, entry: &Entry) -> Result<bool, String> {
    let line = |out: Vec<u8>| Some(String::from_utf8_lossy(&out).trim_end().to_owned()).filter(|l| !l.is_empty());
    let (code, out) = git.run(&entry.path, &["rev-parse", "-q", "--verify", "HEAD"], &[0, 1])?;
    let head = if code == 0 { line(out) } else { None };
    let (code, out) = git.run(&entry.path, &["symbolic-ref", "-q", "HEAD"], &[0, 1])?;
    let branch = if code == 0 { line(out) } else { None };
    Ok(head == entry.head && branch == entry.branch)
}

/// The device and inode at `path`, without following a symbolic link there.
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    path.symlink_metadata().ok().map(|meta| (meta.dev(), meta.ino()))
}

/// The bytes of a small link file such as `.git` or `gitdir`, or `None` when it is not a regular
/// file or is larger than [`MAX_POINTER_BYTES`]. Paths in it may be any bytes, as paths are.
///
/// # Errors
///
/// When it cannot be opened or read.
pub(crate) fn read_pointer(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match config::open_regular(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut bytes = Vec::new();
    file.take(MAX_POINTER_BYTES + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= MAX_POINTER_BYTES).then_some(bytes))
}

/// Everything the audit found about one linked worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Audit {
    /// Its `git worktree list` record.
    pub entry: Entry,
    /// Whether anything is at its path.
    pub exists: bool,
    /// Whether its path still holds it.
    pub presence: Presence,
    /// Its branch against the default branch.
    pub merge: Merge,
    /// Its uncommitted changes, when `git status` ran.
    pub changes: Option<Changes>,
    /// Its branch's upstream, when it has one.
    pub upstream: Option<Upstream>,
    /// Commits its upstream lacks, or with no live upstream, commits on no remote-tracking ref; either
    /// way, only those whose change the remote default branch does not hold. See [`unpushed`].
    pub unpushed: Option<u64>,
    /// Processes working inside it, or `None` where processes cannot be listed or its path no longer
    /// holds it.
    pub sessions: Option<Vec<Session>>,
    /// Its size on disk and build-artifact directories, when it exists.
    pub disk: Option<Disk>,
    /// Checks that failed, each with git's reason.
    pub errors: Vec<String>,
}

impl Audit {
    /// Reads one linked worktree of `repo`. `processes` is the process list from
    /// [`sessions::list`], read once for every worktree.
    #[must_use]
    pub fn of(git: &Git, repo: &Repository, entry: &Entry, processes: Option<&[Session]>) -> Self {
        let mut errors = Vec::new();
        let before = identity(&entry.path);
        let mut presence = Presence::of(repo, &entry.path);
        if presence == Presence::Present {
            presence = match same_checkout(git, entry) {
                Ok(true) => Presence::Present,
                Ok(false) => Presence::Replaced(CHECKOUT_CHANGED.to_owned()),
                Err(err) => Presence::Unreadable(err),
            };
        }
        match &presence {
            Presence::Replaced(why) => errors.push(format!("the path no longer holds this worktree: {why}")),
            Presence::Unreadable(why) => errors.push(format!("cannot read the path: {why}")),
            Presence::Present | Presence::Missing => {}
        }
        let present = presence == Presence::Present;
        let (merge, unmerged) = match (&entry.head, &repo.base) {
            (_, None) => (Merge::NoBase, None),
            (None, Some(_)) => (Merge::Unknown, None),
            (Some(head), Some(base)) => match keep(&mut errors, merge_state(git, &repo.root, head, base)) {
                Some((merge, unmerged)) => (merge, base.starts_with("refs/remotes/").then_some(unmerged)),
                None => (Merge::Unknown, None),
            },
        };
        let changes = if present {
            keep(
                &mut errors,
                git.read(
                    &entry.path,
                    &["status", "--porcelain=v1", "-z", "--untracked-files=normal", "--ignore-submodules=none"],
                ),
            )
            .map(|out| parse_status(&out))
        } else {
            None
        };
        let config_dir = if present { &entry.path } else { &repo.root };
        let upstream = match entry.branch.as_deref() {
            Some(branch) => keep(&mut errors, upstream_of(git, config_dir, branch)).flatten(),
            None => None,
        };
        let unpushed = entry
            .head
            .as_deref()
            .and_then(|head| keep(&mut errors, unpushed(git, &repo.root, head, upstream.as_ref(), unmerged.as_ref())));
        let sessions = match presence {
            Presence::Present => processes.map(|list| {
                let dir = entry.path.canonicalize().unwrap_or_else(|_| entry.path.clone());
                list.iter().filter(|p| p.cwd.starts_with(&dir)).cloned().collect()
            }),
            Presence::Missing => processes.map(|_| Vec::new()),
            Presence::Replaced(_) | Presence::Unreadable(_) => None,
        };
        let disk = if present {
            let mut disk = Disk::measure_until(&entry.path, git.deadline());
            if !disk.complete {
                errors.push("some of it could not be read, so its size is a lower bound".to_owned());
            }
            if let Some(tracked) = keep(&mut errors, disk::tracked_artifacts(git, &entry.path, &disk.artifacts)) {
                disk.artifacts.retain(|a| !tracked.contains(&a.path));
            }
            Some(disk)
        } else {
            None
        };
        let mut audit = Self {
            entry: entry.clone(),
            exists: true,
            presence,
            merge,
            changes,
            upstream,
            unpushed,
            sessions,
            disk,
            errors,
        };
        if present
            && (before.is_none()
                || identity(&entry.path) != before
                || Presence::of(repo, &entry.path) != Presence::Present
                || same_checkout(git, entry) != Ok(true))
        {
            let why = "it changed while the audit read it";
            audit.errors.push(format!("the path no longer holds this worktree: {why}"));
            audit.presence = Presence::Replaced(why.to_owned());
            audit.changes = None;
            audit.upstream = None;
            audit.unpushed = None;
            audit.sessions = None;
            audit.disk = None;
        }
        audit.exists = audit.presence != Presence::Missing;
        audit
    }

    /// What needs a look before anyone removes this worktree.
    #[must_use]
    pub fn warnings(&self) -> Vec<Warning> {
        let mut out = Vec::new();
        if !self.exists {
            out.push(Warning::Missing);
        }
        if let Some(reason) = &self.entry.locked {
            out.push(Warning::Locked(reason.clone()));
        }
        if let Some(changes) = self.changes.filter(|c| c.dirty()) {
            out.push(Warning::Dirty(changes));
        }
        if let Some(count) = self.unpushed.filter(|&n| n > 0) {
            out.push(Warning::Unpushed(count));
        }
        if let Some(sessions) = self.sessions.as_ref().filter(|s| !s.is_empty()) {
            out.push(Warning::Session(sessions.iter().map(|s| s.pid).collect()));
        }
        if !self.errors.is_empty() || self.sessions.is_none() {
            out.push(Warning::Unchecked);
        }
        out
    }

    fn to_json(&self) -> Value {
        let entry = &self.entry;
        json!({
            "path": output::path(&entry.path),
            "head": entry.head,
            "branch": entry.branch,
            "detached": entry.detached,
            "exists": self.exists,
            "presence": self.presence.name(),
            "locked": entry.locked.as_ref().map(|reason| json!({ "reason": Some(reason).filter(|r| !r.is_empty()) })),
            "prunable": entry.prunable,
            "merge": {
                "state": self.merge.name(),
                "commits": match self.merge { Merge::Unmerged(n) => Some(n), _ => None },
            },
            "changes": self.changes.map(|c| json!({ "tracked": c.tracked, "untracked": c.untracked })),
            "dirty": self.changes.map(Changes::dirty),
            "upstream": self.upstream.as_ref().map(|u| json!({ "ref": u.refname, "gone": u.gone })),
            "unpushed": self.unpushed,
            "sessions": self.sessions.as_ref().map(|list| {
                list.iter().map(|s| json!({ "pid": s.pid, "command": s.command })).collect::<Vec<_>>()
            }),
            "size_bytes": self.disk.as_ref().map(|d| d.bytes),
            "size_complete": self.disk.as_ref().map(|d| d.complete),
            "artifacts": self.disk.as_ref().map_or_else(Vec::new, |d| {
                d.artifacts.iter().map(|a| json!({ "path": output::path(&a.path), "bytes": a.bytes })).collect()
            }),
            "warnings": self.warnings().iter().map(Warning::name).collect::<Vec<_>>(),
            "errors": self.errors,
        })
    }
}

fn keep<T>(errors: &mut Vec<String>, result: Result<T, String>) -> Option<T> {
    result.map_err(|err| errors.push(err)).ok()
}

/// Compares `head` with `base` in the repository at `dir`, and returns with the verdict the
/// commits of `head` that have no patch-identical commit on `base`. `git cherry` skips merge
/// commits, so every merge commit `base` lacks counts as unmerged.
///
/// # Errors
///
/// When git fails.
pub fn merge_state(git: &Git, dir: &Path, head: &str, base: &str) -> Result<(Merge, HashSet<String>), String> {
    if git.test(dir, &["merge-base", "--is-ancestor", head, base])? {
        return Ok((Merge::Merged, HashSet::new()));
    }
    let cherry = git.read(dir, &["cherry", base, head])?;
    let merges = git.read(dir, &["rev-list", "--merges", &format!("{base}..{head}")])?;
    let mut unmerged: HashSet<String> = String::from_utf8_lossy(&cherry)
        .lines()
        .filter_map(|line| line.strip_prefix("+ "))
        .map(|sha| sha.trim().to_owned())
        .collect();
    unmerged.extend(String::from_utf8_lossy(&merges).lines().map(|sha| sha.trim().to_owned()));
    let merge = if unmerged.is_empty() { Merge::PatchMerged } else { Merge::Unmerged(unmerged.len() as u64) };
    Ok((merge, unmerged))
}

/// The upstream of `branch` (a full ref name), when it has one.
///
/// # Errors
///
/// When git fails.
pub fn upstream_of(git: &Git, dir: &Path, branch: &str) -> Result<Option<Upstream>, String> {
    let out = git.read(dir, &["for-each-ref", "--format=%(upstream)%00%(upstream:track)", branch])?;
    let line = out.split(|&b| b == b'\n').next().unwrap_or_default();
    let mut parts = line.splitn(2, |&b| b == 0);
    let refname = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
    let track = parts.next().unwrap_or_default();
    Ok((!refname.is_empty()).then(|| Upstream { refname, gone: track == b"[gone]" }))
}

/// Commits reachable from `head` that `upstream` lacks, or with no live upstream, that no
/// remote-tracking ref reaches. With `unmerged`, the commits of `head` whose change a remote default
/// branch does not already hold, only those count, so a branch rebase-merged on the remote and then
/// deleted there has nothing unpushed.
///
/// # Errors
///
/// When git fails.
pub fn unpushed(
    git: &Git,
    dir: &Path,
    head: &str,
    upstream: Option<&Upstream>,
    unmerged: Option<&HashSet<String>>,
) -> Result<u64, String> {
    let out = match upstream.filter(|u| !u.gone) {
        Some(u) => git.read(dir, &["rev-list", &format!("{}..{head}", u.refname)])?,
        None => git.read(dir, &["rev-list", head, "--not", "--remotes"])?,
    };
    let text = String::from_utf8_lossy(&out);
    let commits = text.lines().map(str::trim).filter(|sha| !sha.is_empty());
    Ok(commits.filter(|sha| unmerged.is_none_or(|set| set.contains(*sha))).count() as u64)
}

/// What one root yielded.
#[derive(Debug, Clone)]
pub struct RootReport {
    /// The root as configured or named.
    pub root: PathBuf,
    /// The repository and its audited worktrees, or why the root could not be read.
    pub result: Result<(Repository, Vec<Audit>), Unread>,
}

/// The whole audit.
#[derive(Debug, Clone)]
pub struct Report {
    /// The roots, in order.
    pub roots: Vec<PathBuf>,
    /// One entry per root that reached a repository no earlier root reached, and per root that
    /// could not be read.
    pub repositories: Vec<RootReport>,
}

/// Discovers and audits every root's repository, each repository once. A discovered root whose
/// common directory no longer has the identity it was recorded with could not be read. Once the
/// deadline of `git` passes, it audits nothing more and leaves the rest out of the report.
#[must_use]
pub fn audit(git: &Git, roots: &[Root]) -> Report {
    scan(git, roots, false)
}

/// [`audit`], except that a repository that fails [`trust::repository`] is
/// [`Unread::Untrusted`], and nothing more is read from it: the audit prune acts on.
#[must_use]
pub fn audit_trusted(git: &Git, roots: &[Root]) -> Report {
    scan(git, roots, true)
}

fn scan(git: &Git, roots: &[Root], trusted: bool) -> Report {
    let processes = sessions::list();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut repositories = Vec::new();
    for Root { path: root, identity } in roots {
        if git.expired() {
            break;
        }
        let result = discover_with(git, root, trusted).and_then(|repo| match identity {
            Some(recorded) if repo.identity != Some(*recorded) => Err(Unread::Failed(format!(
                "{} is no longer the repository drawbar leased in",
                repo.common_dir.display()
            ))),
            _ => Ok(repo),
        });
        if result.as_ref().is_ok_and(|repo| !seen.insert(repo.main.clone())) {
            continue;
        }
        let result = result.map(|repo| {
            let audits = repo
                .worktrees
                .iter()
                .take_while(|_| !git.expired())
                .map(|e| Audit::of(git, &repo, e, processes.as_deref()))
                .collect();
            (repo, audits)
        });
        repositories.push(RootReport { root: root.clone(), result });
    }
    Report { roots: roots.iter().map(|root| root.path.clone()).collect(), repositories }
}

impl Report {
    /// Whether a root could not be read.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.repositories.iter().any(|r| matches!(r.result, Err(Unread::Failed(_))))
    }

    /// The `--json` report.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let repositories: Vec<Value> = self
            .repositories
            .iter()
            .map(|r| match &r.result {
                Ok((repo, audits)) => json!({
                    "root": output::path(&r.root),
                    "path": output::path(&repo.main),
                    "bare": repo.bare,
                    "base": repo.base,
                    "error": null,
                    "worktrees": audits.iter().map(Audit::to_json).collect::<Vec<_>>(),
                }),
                Err(err) => json!({
                    "root": output::path(&r.root),
                    "path": null,
                    "bare": null,
                    "base": null,
                    "error": err.to_string(),
                    "worktrees": [],
                }),
            })
            .collect();
        json!({
            "roots": self.roots.iter().map(|p| output::path(p)).collect::<Vec<_>>(),
            "repositories": repositories,
        })
    }

    /// The text report: one table per repository.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (i, r) in self.repositories.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            let (repo, audits) = match &r.result {
                Ok(found) => found,
                Err(err) => {
                    let _ = writeln!(out, "{}", printable(&format!("{}: cannot read: {err}", r.root.display())));
                    continue;
                }
            };
            let base = repo
                .base
                .as_deref()
                .map_or_else(|| "no default branch".to_owned(), |b| format!("base {}", short_ref(b)));
            let _ = writeln!(out, "{}", printable(&format!("{} ({base})", repo.main.display())));
            if audits.is_empty() {
                out.push_str("  no linked worktrees\n");
                continue;
            }
            let mut rows = vec![["WORKTREE", "BRANCH", "MERGE", "SIZE", "WARNINGS", "ARTIFACTS"].map(str::to_owned)];
            rows.extend(audits.iter().map(row));
            table(&mut out, &rows);
            for audit in audits {
                for err in &audit.errors {
                    let _ = writeln!(out, "  {}", printable(&format!("{}: {err}", audit.entry.path.display())));
                }
            }
        }
        out
    }
}

fn row(audit: &Audit) -> [String; 6] {
    let entry = &audit.entry;
    let branch = match (entry.branch_name(), &entry.head) {
        (Some(name), _) => name.to_owned(),
        (None, Some(head)) => format!("(detached {})", &head[..head.len().min(7)]),
        (None, None) => "-".to_owned(),
    };
    let merge = match audit.merge {
        Merge::Unmerged(n) => format!("unmerged {n}"),
        other => other.name().to_owned(),
    };
    let size = audit
        .disk
        .as_ref()
        .map_or_else(|| "-".to_owned(), |d| format!("{}{}", human(d.bytes), if d.complete { "" } else { "+" }));
    let warnings: Vec<String> = audit.warnings().iter().map(ToString::to_string).collect();
    let artifacts: Vec<String> = audit
        .disk
        .as_ref()
        .map(|d| {
            d.artifacts
                .iter()
                .take(TABLE_ARTIFACTS)
                .map(|a| format!("{} {}", a.path.display(), human(a.bytes)))
                .collect()
        })
        .unwrap_or_default();
    let or_dash = |list: Vec<String>| if list.is_empty() { "-".to_owned() } else { list.join(", ") };
    [entry.path.display().to_string(), branch, merge, size, or_dash(warnings), or_dash(artifacts)]
        .map(|cell| printable(&cell))
}

fn table(out: &mut String, rows: &[[String; 6]]) {
    let mut widths = [0usize; 6];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    for row in rows {
        let cells: Vec<String> = row.iter().zip(widths).map(|(cell, width)| format!("{cell:width$}")).collect();
        let _ = writeln!(out, "  {}", cells.join("  ").trim_end());
    }
}

/// `text` with each control character escaped, so a path or reason cannot break a table line or
/// reach the terminal as a control sequence.
#[must_use]
pub fn printable(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { c.escape_default().to_string() } else { c.to_string() }).collect()
}

/// A ref name without `refs/heads/` or `refs/remotes/`.
#[must_use]
pub fn short_ref(refname: &str) -> &str {
    refname.strip_prefix("refs/heads/").or_else(|| refname.strip_prefix("refs/remotes/")).unwrap_or(refname)
}

/// A byte count in binary units, such as `1.5 GiB`.
#[must_use]
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests;
