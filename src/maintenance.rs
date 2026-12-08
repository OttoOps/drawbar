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

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use crate::config::{self, Worktree};
use crate::registry;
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

fn maintain_all(repos: Vec<PathBuf>) -> ExitCode {
    let mut problems = 0;
    let repos = if repos.is_empty() {
        scheduled(|problem| {
            eprintln!("drawbar: {problem}");
            problems += 1;
        })
    } else {
        Ok(repos)
    };
    let repos = match repos.and_then(|repos| repos.iter().map(absolute).collect::<Result<Vec<_>, _>>()) {
        Ok(repos) => dedup(repos),
        Err(message) => {
            eprintln!("drawbar: {message}");
            return ExitCode::from(FAILED);
        }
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

/// Every repository the hourly run covers: git's `maintenance.repo` registry, the leased
/// repositories with linked worktrees in drawbar's [`registry`], then `worktree.roots`. Each
/// problem reading drawbar's registry goes to `problem`, and the others are still covered.
///
/// # Errors
///
/// When git's registry cannot be read.
fn scheduled(problem: impl FnMut(String)) -> Result<Vec<PathBuf>, String> {
    let mut repos = registered()?;
    let discovered = Roots::of(&Worktree { roots: None }, registry::dir().as_deref());
    repos.extend(discovered.paths());
    discovered.problems.into_iter().for_each(problem);
    repos.extend(config::load().worktree.roots.unwrap_or_default());
    Ok(repos)
}

/// The repositories in git's `maintenance.repo` registry, read by the real git outside any
/// repository, with `~` expanded.
///
/// # Errors
///
/// When the real git cannot be resolved or run, or fails for a reason other than an empty registry.
pub fn registered() -> Result<Vec<PathBuf>, String> {
    let git = Resolver::from_env().resolve().map_err(|err| format!("cannot read {REGISTRY_KEY}: {err}"))?.path;
    registered_with(&git)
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

fn absolute(path: &PathBuf) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|err| format!("cannot resolve {}: {err}", path.display()))
}

fn dedup(repos: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(repos.len());
    for repo in repos {
        if !out.contains(&repo) {
            out.push(repo);
        }
    }
    out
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

fn maintain(shim: &Path, repo: &Path) -> bool {
    if !repo.is_dir() {
        println!("drawbar: skipped {}: not a directory", repo.display());
        return true;
    }
    for args in [&PRUNE_ARGS[..], &MAINTENANCE_ARGS[..]] {
        match command(shim, repo, args).status() {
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
    println!("drawbar: maintained {}", repo.display());
    true
}
