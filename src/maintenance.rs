//! `drawbar maintenance`: prune stale worktree entries and run `git maintenance run --auto` in each
//! registered repository, through the shim so each run holds that repository's lease.
//!
//! The repositories are the paths given on the command line, else every `maintenance.repo` value
//! that git reads outside any repository, the registry `git maintenance register` writes to, then
//! the repositories with linked worktrees in drawbar's [`registry`] of leased repositories, then
//! `worktree.roots`. The shim holds back automatic GC in every leased repository, so those runs do
//! the housekeeping it skips. Each run starts this executable with argv\[0\] `git`, which is shim mode, so it takes the per-repo
//! lease exactly as an agent's `git maintenance` does. `git for-each-repo` would start git from its
//! exec path and skip the shim.
//!
//! [`scheduled`] is the one list of those repositories: `drawbar status` shows it, and `drawbar
//! doctor` checks every leased repository against it. A run that finishes in a repository stamps
//! [`STAMP_FILE`] in its common directory, which `drawbar status` reads as the last maintenance.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::SystemTime;

use rustix::fs::{OFlags, Timespec, Timestamps, UTIME_NOW, UTIME_OMIT, futimens};

use crate::config::{self, Location, Worktree};
use crate::doctor::repos::{enclosing_common_dir, enclosing_repo};
use crate::registry::{self, Identity};
use crate::resolve::Resolver;
use crate::worktree::Roots;

/// Exit status when a repository's maintenance failed or the registry could not be read.
pub const FAILED: u8 = 1;
/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;
/// The git config key `git maintenance register` adds repositories to.
pub const REGISTRY_KEY: &str = "maintenance.repo";
/// Inherited variables that would point git at another repository than `-C` names.
pub const LOCATION_VARS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];
/// What each repository runs first, after `git -C <repo>`: drop the entries of linked worktrees
/// whose directories are gone.
pub const PRUNE_ARGS: [&str; 2] = ["worktree", "prune"];
/// What each repository runs next, after `git -C <repo>`.
pub const MAINTENANCE_ARGS: [&str; 3] = ["maintenance", "run", "--auto"];
/// The file in a repository's common directory whose modification time is when `drawbar
/// maintenance` last finished there.
pub const STAMP_FILE: &str = "drawbar-maintenance.stamp";

/// The subcommand's help text.
pub const USAGE: &str = "\
Usage: drawbar maintenance [--check-updates] [<repo>...]

Runs git worktree prune, then git maintenance run --auto, in each repository,
through the drawbar shim, so each run holds that repository's lease. With no
paths, the repositories are the maintenance.repo values in git's global and
system config, the list git maintenance register adds to, then the
repositories with linked worktrees that the shim has taken a lease in, then
worktree.roots from the config file.

Options:
  --check-updates  Also look up the latest drawbar release, at most once a
                   day, and cache it for drawbar status; a failed lookup is
                   reported and does not change the exit status
  -h, --help       Print this help message

Exit status: 0 when every repository's maintenance succeeded or was skipped;
1 when one failed or the registry could not be read; 2 for a bad argument.";

/// Parsed `maintenance` arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// Repositories named on the command line.
    pub repos: Vec<PathBuf>,
    /// `--check-updates`.
    pub check_updates: bool,
    /// `--help`.
    pub help: bool,
}

impl Options {
    /// Parses the arguments after `maintenance`.
    ///
    /// # Errors
    ///
    /// A message naming the bad argument.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut out = Self::default();
        let mut paths_only = false;
        for arg in args {
            match arg.to_str() {
                Some("--") if !paths_only => paths_only = true,
                Some("-h" | "--help") if !paths_only => out.help = true,
                Some("--check-updates") if !paths_only => out.check_updates = true,
                Some(flag) if !paths_only && flag.starts_with('-') => {
                    return Err(format!("unknown argument '{flag}'"));
                }
                _ => out.repos.push(PathBuf::from(arg)),
            }
        }
        Ok(out)
    }
}

/// Runs `drawbar maintenance` with the arguments after the subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar maintenance --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    if options.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let code = maintain_all(options.repos);
    if options.check_updates {
        match crate::update::refresh_cache(|name| std::env::var_os(name).filter(|v| !v.is_empty())) {
            Ok(Some(version)) => println!("drawbar: the latest drawbar release is {version}"),
            Ok(None) => {}
            Err(message) => println!("drawbar: skipped the release lookup: {message}"),
        }
    }
    code
}

/// A repository to maintain, and for one found in the [`registry`] the identity its common
/// directory was recorded with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// Its absolute path: a working tree, or a bare repository's directory.
    pub path: PathBuf,
    /// The identity its common directory must still have, for a repository found in the registry.
    pub identity: Option<Identity>,
}

impl Repo {
    /// When `drawbar maintenance` last finished in it: [`STAMP_FILE`]'s modification time, or
    /// `None` when it has none.
    #[must_use]
    pub fn last_maintained(&self) -> Option<SystemTime> {
        let stamp = enclosing_common_dir(&self.path)?.join(STAMP_FILE);
        fs::symlink_metadata(stamp).ok().filter(fs::Metadata::is_file)?.modified().ok()
    }
}

fn maintain_all(paths: Vec<PathBuf>) -> ExitCode {
    let mut problems = 0;
    let mut problem = |line: String| {
        eprintln!("{line}");
        problems += 1;
    };
    let repos = if paths.is_empty() {
        let git = Resolver::from_env().resolve().map(|git| git.path).map_err(|err| err.to_string());
        scheduled(git.as_deref().map_err(String::as_str), &|name| std::env::var_os(name), &mut problem)
    } else {
        absolute_unique(paths.into_iter().map(|path| Repo { path, identity: None }), &mut problem)
    };
    if repos.is_empty() {
        println!("drawbar: no repositories are registered for maintenance");
        return if problems == 0 { ExitCode::SUCCESS } else { ExitCode::from(FAILED) };
    }
    let shim = match std::env::current_exe() {
        Ok(shim) => shim,
        Err(err) => {
            eprintln!("drawbar: cannot find the running drawbar: {err}");
            return ExitCode::from(FAILED);
        }
    };
    let failures = problems + repos.iter().filter(|repo| !maintain(&shim, repo)).count();
    if failures == 0 { ExitCode::SUCCESS } else { ExitCode::from(FAILED) }
}

/// Every repository the hourly run covers, in order and each once: git's `maintenance.repo`
/// registry read by the real git at `git`, the leased repositories with linked worktrees in
/// drawbar's [`registry`], then `worktree.roots`, with the locations `var` gives, `maintenance.repo`
/// read as [`registered_from_home`] reads it. A source that cannot be read, or an ignored config
/// file, goes to `problem` as a line, and the other sources are still covered.
pub fn scheduled(
    git: Result<&Path, &str>,
    var: &dyn Fn(&str) -> Option<OsString>,
    problem: &mut dyn FnMut(String),
) -> Vec<Repo> {
    let registered = git
        .map_err(|err| format!("cannot read {REGISTRY_KEY}: {err}"))
        .and_then(|git| registered_from_home(git, var))
        .unwrap_or_else(|message| {
            problem(format!("drawbar: {message}"));
            Vec::new()
        });
    let mut repos: Vec<Repo> = registered.into_iter().map(|path| Repo { path, identity: None }).collect();
    let discovered = Roots::of(&Worktree { roots: None }, registry::dir_from_lookup(var).as_deref());
    repos.extend(discovered.roots.into_iter().map(|root| Repo { path: root.path, identity: root.identity }));
    for line in discovered.problems {
        problem(format!("drawbar: {line}"));
    }
    let settings = config::load_at(&Location::from_lookup(var), |line| problem(line.to_owned()));
    repos.extend(settings.worktree.roots.unwrap_or_default().into_iter().map(|path| Repo { path, identity: None }));
    absolute_unique(repos, problem)
}

/// `repos` made absolute, keeping the first of those that name the same directory once links are
/// resolved. A path that cannot be made absolute goes to `problem`.
fn absolute_unique(repos: impl IntoIterator<Item = Repo>, problem: &mut dyn FnMut(String)) -> Vec<Repo> {
    dedup(repos.into_iter().filter_map(|repo| match std::path::absolute(&repo.path) {
        Ok(path) => Some(Repo { path, ..repo }),
        Err(err) => {
            problem(format!("drawbar: cannot resolve {}: {err}", repo.path.display()));
            None
        }
    }))
}

/// The repositories in git's `maintenance.repo` registry, read by `git` outside any repository, with
/// a relative value taken from `HOME` as `var` gives it, where the maintenance timer runs, so every
/// command resolves it alike.
///
/// # Errors
///
/// As [`registered_with`].
pub fn registered_from_home(git: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> Result<Vec<PathBuf>, String> {
    let home = var("HOME").map(PathBuf::from).filter(|home| home.is_absolute());
    let paths = registered_with(git)?;
    Ok(paths
        .into_iter()
        .map(|path| match &home {
            Some(home) if path.is_relative() => home.join(path),
            _ => path,
        })
        .collect())
}

/// The repositories in git's `maintenance.repo` registry, read by `git` outside any repository.
///
/// # Errors
///
/// When `git` cannot be run, or fails for a reason other than an empty registry.
pub fn registered_with(git: &Path) -> Result<Vec<PathBuf>, String> {
    let mut cmd = Command::new(git);
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    let output = cmd
        .args(["config", "--null", "--get-all", "--type=path", REGISTRY_KEY])
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("cannot run {}: {err}", git.display()))?;
    match output.status.code() {
        Some(0) => Ok(parse_registry(output.stdout)),
        Some(1) => Ok(Vec::new()),
        _ => Err(format!(
            "cannot read {REGISTRY_KEY}: {}",
            String::from_utf8_lossy(&output.stderr).trim_end().trim_start_matches("fatal: ")
        )),
    }
}

/// Splits `git config --null --get-all` output into paths, dropping empty values.
#[must_use]
pub fn parse_registry(stdout: Vec<u8>) -> Vec<PathBuf> {
    stdout
        .split(|&b| b == 0)
        .filter(|line| !line.is_empty())
        .map(|line| PathBuf::from(OsString::from_vec(line.to_vec())))
        .collect()
}

/// `repos` in order, keeping the first of those that name the same directory once links are
/// resolved.
fn dedup(repos: impl IntoIterator<Item = Repo>) -> Vec<Repo> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for repo in repos {
        let key = repo.path.canonicalize().unwrap_or_else(|_| repo.path.clone());
        if !seen.contains(&key) {
            seen.push(key);
            out.push(repo);
        }
    }
    out
}

/// The common directory of the repository at `path`: its `.git` directory when it has one, else
/// `path` itself, as for a bare repository.
fn common_dir(path: &Path) -> PathBuf {
    let dot_git = path.join(".git");
    if dot_git.is_dir() { dot_git } else { path.to_path_buf() }
}

/// The command that runs `git -C <repo> <args>` through the shim at `shim`.
#[must_use]
pub fn command(shim: &Path, repo: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(shim);
    cmd.arg0("git").arg("-C").arg(repo).args(args).stdin(Stdio::null());
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd
}

fn maintain(shim: &Path, Repo { path: repo, identity }: &Repo) -> bool {
    if !repo.is_dir() {
        println!("drawbar: skipped {}: not a directory", repo.display());
        return true;
    }
    if identity
        .is_some_and(|recorded| fs::metadata(common_dir(repo)).map_or(true, |meta| Identity::of(&meta) != recorded))
    {
        println!("drawbar: skipped {}: replaced since the shim leased in it", repo.display());
        return true;
    }
    let top = enclosing_repo(repo).map_or_else(|| repo.clone(), |(top, _)| top);
    for args in [&PRUNE_ARGS[..], &MAINTENANCE_ARGS[..]] {
        match command(shim, &top, args).status() {
            Ok(status) if status.success() => {}
            Ok(status) => {
                eprintln!("drawbar: maintenance failed in {}: git {}: {status}", repo.display(), args.join(" "));
                return false;
            }
            Err(err) => {
                eprintln!("drawbar: cannot run the shim for {}: {err}", repo.display());
                return false;
            }
        }
    }
    match stamp(repo) {
        Ok(()) => println!("drawbar: maintained {}", repo.display()),
        Err(err) => println!("drawbar: maintained {}, but cannot record it in {STAMP_FILE}: {err}", repo.display()),
    }
    true
}

/// Sets the modification time of [`STAMP_FILE`] in the common directory of the repository at
/// `repo` to now, creating it when missing. It never follows a link at that name, so the stamp
/// cannot touch a file outside the repository, and never waits on a FIFO there.
fn stamp(repo: &Path) -> io::Result<()> {
    let dir =
        enclosing_common_dir(repo).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no git directory found"))?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(dir.join(STAMP_FILE))?;
    let times = Timestamps {
        last_access: Timespec { tv_sec: 0, tv_nsec: UTIME_OMIT },
        last_modification: Timespec { tv_sec: 0, tv_nsec: UTIME_NOW },
    };
    futimens(&file, &times).map_err(io::Error::from)
}
