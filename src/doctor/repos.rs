//! The configured repositories: `extensions.relativeWorktrees` where an older git could open them,
//! and the state of each one's `drawbar-lease.lock`. And every repository the shim leased in while
//! it holds back automatic GC: each needs `drawbar maintenance` to cover it, by the list
//! [`maintenance::scheduled`] gives `drawbar status`.
//!
//! The configured repositories are the `maintenance.repo` registry that `drawbar maintenance` runs
//! on, each `fsmonitor.include` entry that is itself a repository, and the repository in the working
//! directory. Each is found without running git, so a repository an old git cannot open is still
//! read, and repositories that share a common directory count once.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;

use super::gitconfig::shell_quote;
use super::{Check, Context, git_config_reader, is_executable_file};
use crate::fsmonitor::{Globals, Repo, common_dir_from_file, follow_gitfile};
use crate::lease::{self, LOCK_FILE};
use crate::maintenance::{self, REGISTRY_KEY};
use crate::registry;
use crate::resolve::{self, GitVersion, SYSTEM_GIT};
use crate::shim::{GC_AUTO_GUARD_ENV, gc_auto_guard};
use crate::worktree::worktree_of;

/// The first git that reads `extensions.relativeWorktrees`.
pub const RELATIVE_WORKTREES_GIT: GitVersion = GitVersion::new(2, 48, 0);

/// A repository doctor looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Configured {
    /// The path it was configured as.
    pub path: PathBuf,
    /// Where it was configured: `maintenance.repo`, `fsmonitor.include` or the working directory.
    pub source: &'static str,
    /// Its common git directory, which holds its config and its lease lock file.
    pub common_dir: PathBuf,
}

/// The configured repositories, and a line for each source that could not be read.
#[must_use]
pub fn configured(ctx: &Context<'_>) -> (Vec<Configured>, Vec<String>) {
    let mut out: Vec<Configured> = Vec::new();
    let mut problems = Vec::new();
    let mut add = |path: PathBuf, source: &'static str, common_dir: Option<PathBuf>| {
        if let Some(common_dir) = common_dir.filter(|dir| !out.iter().any(|seen| &seen.common_dir == dir)) {
            out.push(Configured { path, source, common_dir });
        }
    };
    match ctx.real_git().map(|git| maintenance::registered_from_home(&git.path, ctx.var)) {
        Some(Ok(paths)) => {
            for path in paths.into_iter().filter_map(|p| std::path::absolute(p).ok()) {
                let common = common_dir_at(&path);
                add(path, REGISTRY_KEY, common);
            }
        }
        Some(Err(err)) => problems.push(err),
        None => problems.push(format!("no real git resolves to read {REGISTRY_KEY}")),
    }
    for path in &ctx.settings().fsmonitor.include {
        add(path.clone(), "fsmonitor.include", common_dir_at(path));
    }
    if let Some(repo) = ctx.cwd.and_then(|cwd| Repo::find(&Globals::default(), cwd, ctx.var)) {
        let common = common_dir_of(&repo.git_dir);
        add(repo.work_tree, "the working directory", Some(common));
    } else if let Some(cwd) = ctx.cwd {
        add(cwd.to_path_buf(), "the working directory", common_dir_at(cwd));
    }
    (out, problems)
}

/// The common directory of the repository whose working tree, or bare git directory, is `path`.
#[must_use]
pub fn common_dir_at(path: &Path) -> Option<PathBuf> {
    let dot_git = path.join(".git");
    let git_dir = if dot_git.symlink_metadata().is_ok() {
        follow_gitfile(dot_git)?
    } else if path.join("HEAD").is_file() && path.join("objects").is_dir() {
        path.to_path_buf()
    } else {
        return None;
    };
    git_dir.is_dir().then(|| common_dir_of(&git_dir))
}

/// The common directory of the repository that holds the directory `path`. See [`enclosing_repo`].
#[must_use]
pub fn enclosing_common_dir(path: &Path) -> Option<PathBuf> {
    enclosing_repo(path).map(|(_, common)| common)
}

/// The directory that holds the repository the directory `path` is in, and that repository's
/// common directory, found as git finds the repository it runs in: from `path` with its links
/// resolved, the first directory at or above it that has a `.git` entry or is a bare repository.
/// `None` when `path` is not an existing directory, which maintenance skips, or when the first
/// `.git` found leads nowhere, where git stops with an error. Maintenance runs git in that
/// directory, so git's own search for a repository never goes above it.
#[must_use]
pub fn enclosing_repo(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let dir = path.canonicalize().ok().filter(|dir| dir.is_dir())?;
    for at in dir.ancestors() {
        let found = common_dir_at(at).map(|common| (at.to_path_buf(), common));
        if found.is_some() || at.join(".git").symlink_metadata().is_ok() {
            return found;
        }
    }
    None
}

/// The common directory of `git_dir`: where its `commondir` file points, else itself.
#[must_use]
pub fn common_dir_of(git_dir: &Path) -> PathBuf {
    common_dir_from_file(git_dir).unwrap_or_else(|| git_dir.to_path_buf())
}

/// `extensions.relativeWorktrees` and the lease lock file in each configured repository.
#[must_use]
pub fn checks(ctx: &Context<'_>) -> Vec<Check> {
    let (repos, problems) = configured(ctx);
    let mut out: Vec<Check> = problems.into_iter().map(|err| Check::skip("repos.registry", err)).collect();
    out.extend(relative_worktrees(ctx, &repos));
    out.extend(leases(ctx, &repos));
    out.extend(maintained(ctx));
    out
}

/// Each repository the shim leased in, and so holds back automatic GC in, that `drawbar
/// maintenance` does not cover.
fn maintained(ctx: &Context<'_>) -> Vec<Check> {
    const ID: &str = "repos.maintenance";
    if !gc_auto_guard((ctx.var)(GC_AUTO_GUARD_ENV).as_deref(), || ctx.settings().lease.suppress_auto_gc) {
        return vec![Check::ok(ID, "the shim does not hold back automatic GC, so git runs its own")];
    }
    let Some(dir) = registry::dir_from_lookup(ctx.var) else {
        return vec![Check::skip(
            ID,
            "neither XDG_STATE_HOME nor HOME is an absolute path, so no leased repository is recorded",
        )];
    };
    let leased = match registry::recorded(&dir) {
        Ok(leased) => leased,
        Err(err) => return vec![Check::skip(ID, err)],
    };
    let covered: Vec<PathBuf> = ctx
        .status
        .maintenance
        .repos
        .iter()
        .filter_map(|entry| enclosing_common_dir(&entry.repo.path)?.canonicalize().ok())
        .collect();
    let uncovered: Vec<PathBuf> =
        leased.into_iter().map(|(common_dir, _)| common_dir).filter(|dir| !covered.contains(dir)).collect();
    if uncovered.is_empty() {
        return vec![Check::ok(ID, "drawbar maintenance covers every repository the shim holds back automatic GC in")];
    }
    uncovered
        .into_iter()
        .map(|common_dir| {
            let repo = worktree_of(common_dir);
            Check::fail(
                ID,
                format!(
                    "the shim holds back automatic GC in {}, and drawbar maintenance does not cover it, so nothing \
                     repacks it",
                    repo.display()
                ),
                repo.to_str().map_or_else(
                    || "run `git maintenance register` from inside that repository".to_owned(),
                    |_| format!("run `git -C {} maintenance register`", shell_quote(&repo)),
                ),
            )
        })
        .collect()
}

fn relative_worktrees(ctx: &Context<'_>, repos: &[Configured]) -> Vec<Check> {
    const ID: &str = "repos.relative-worktrees";
    let Some(git) = ctx.real_git() else {
        return vec![Check::skip(ID, "no real git resolves to read repository config")];
    };
    let enabled: Vec<&Configured> = repos.iter().filter(|repo| relative_set(&git.path, &repo.common_dir)).collect();
    if enabled.is_empty() {
        return vec![Check::ok(ID, format!("none of {} configured repositories sets it", repos.len()))];
    }
    let old = older_gits(ctx);
    if old.is_empty() {
        return vec![Check::ok(
            ID,
            format!(
                "{} repositories enable it, and every git found is {RELATIVE_WORKTREES_GIT} or newer",
                enabled.len()
            ),
        )];
    }
    let shown: Vec<String> = old.iter().map(|(path, version)| format!("{} (git {version})", path.display())).collect();
    enabled
        .iter()
        .map(|repo| {
            let path = shell_quote(&repo.path);
            Check::warn(
                ID,
                format!(
                    "{} sets extensions.relativeWorktrees, and {} refuses a repository that sets it, whatever the value",
                    repo.path.display(),
                    shown.join(" and ")
                ),
                format!(
                    "run `git -C {path} worktree repair --no-relative-paths` and \
                     `git -C {path} config --unset extensions.relativeWorktrees`, or upgrade those gits to \
                     {RELATIVE_WORKTREES_GIT} or newer"
                ),
            )
        })
        .collect()
}

fn relative_set(git: &Path, common_dir: &Path) -> bool {
    git_config_reader(git)
        .arg("config")
        .arg("--file")
        .arg(common_dir.join("config"))
        .args(["--get", "extensions.relativeWorktrees"])
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Each git on this machine older than [`RELATIVE_WORKTREES_GIT`]: the `git` in each `PATH`
/// directory, the system git, and the real git, leaving out drawbar binaries.
#[must_use]
pub fn older_gits(ctx: &Context<'_>) -> Vec<(PathBuf, GitVersion)> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let candidates = ctx
        .path_dirs()
        .into_iter()
        .map(|dir| dir.join("git"))
        .chain([PathBuf::from(SYSTEM_GIT)])
        .chain(ctx.real_git().map(|git| git.path.clone()));
    let mut out = Vec::new();
    for path in candidates {
        if !is_executable_file(&path) || resolve::is_drawbar_binary(&path) {
            continue;
        }
        let id = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        match resolve::probe(&path) {
            Ok(version) if version < RELATIVE_WORKTREES_GIT => out.push((path, version)),
            _ => {}
        }
    }
    out
}

/// How far the stamp may precede the holder's start time, which `/proc` gives in clock ticks.
pub const STAMP_SLACK: Duration = Duration::from_secs(1);

fn stamped(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

/// What a lease lock file's state is.
#[derive(Debug)]
pub enum LockState {
    /// No lock file yet.
    Absent,
    /// It exists and nobody holds it.
    Free,
    /// Someone holds it: the holder, when it can be found.
    Held(Option<Holder>),
    /// This user cannot open or lock it, so every leased git there exits 75.
    Unusable(io::Error),
}

/// The process holding a lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// Its PID.
    pub pid: u32,
    /// Its command line, spaces between the arguments.
    pub command: String,
    /// How long ago it started, which bounds how long it has held the lease.
    pub age: Option<Duration>,
}

/// Reads the state of the lock file at `path` by trying a shared lock without waiting, which a
/// held exclusive lease refuses, and releasing it at once.
#[must_use]
pub fn inspect(path: &Path) -> LockState {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return LockState::Absent,
        Err(err) => return LockState::Unusable(err),
    };
    match flock(&file, FlockOperation::NonBlockingLockShared) {
        Ok(()) => {
            let _ = flock(&file, FlockOperation::Unlock);
            LockState::Free
        }
        Err(Errno::WOULDBLOCK) => LockState::Held(holder(&file)),
        Err(err) => LockState::Unusable(err.into()),
    }
}

#[cfg(target_os = "linux")]
fn holder(file: &File) -> Option<Holder> {
    use std::os::unix::fs::MetadataExt;
    let inode = file.metadata().ok()?.ino();
    let locks = std::fs::read_to_string("/proc/locks").ok()?;
    let pid = flock_holder(&locks, inode)?;
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let command = std::fs::read(proc.join("cmdline"))
        .map(|raw| {
            let words: Vec<String> = raw
                .split(|&b| b == 0)
                .filter(|w| !w.is_empty())
                .map(|w| String::from_utf8_lossy(w).into_owned())
                .collect();
            words.join(" ")
        })
        .unwrap_or_default();
    let age = std::fs::read(proc.join("stat")).ok().and_then(|stat| process_age(&stat));
    Some(Holder { pid, command, age })
}

#[cfg(not(target_os = "linux"))]
fn holder(_file: &File) -> Option<Holder> {
    None
}

/// The PID holding a `FLOCK` on `inode`, from the text of `/proc/locks`. Waiting entries, marked
/// `->`, are skipped. The device is not compared, because some filesystems report a different one
/// there than `stat` does, and a held lock was already seen on this file.
#[must_use]
pub fn flock_holder(locks: &str, inode: u64) -> Option<u32> {
    locks.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.get(1) != Some(&"FLOCK") {
            return None;
        }
        let file_inode = fields.get(5)?.rsplit(':').next()?.parse::<u64>().ok()?;
        (file_inode == inode).then(|| fields.get(4)?.parse().ok()).flatten()
    })
}

#[cfg(target_os = "linux")]
fn process_age(stat: &[u8]) -> Option<Duration> {
    let start_ticks = crate::gc_daemons::start_time(stat)?;
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let uptime = Duration::try_from_secs_f64(uptime.split_whitespace().next()?.parse().ok()?).ok()?;
    let hz = rustix::param::clock_ticks_per_second().max(1);
    uptime.checked_sub(Duration::from_millis(start_ticks.saturating_mul(1000) / hz))
}

/// How long `holder` has held the lease: the time since the shim stamped the lock file's
/// modification time on taking it. `None` when the stamp predates the holder, which means it could
/// not stamp the file, so the hold cannot be timed.
#[must_use]
pub fn held_for(holder: &Holder, stamped: Option<SystemTime>) -> Option<Duration> {
    let held = SystemTime::now().duration_since(stamped?).ok()?;
    (held <= holder.age? + STAMP_SLACK).then_some(held)
}

fn leases(ctx: &Context<'_>, repos: &[Configured]) -> Vec<Check> {
    const ID: &str = "repos.lease-lock";
    let wait = lease::wait(ctx.var, || ctx.settings().lease.timeout_secs, |_| {});
    let mut out = Vec::new();
    let mut quiet = 0;
    for repo in repos {
        let path = repo.common_dir.join(LOCK_FILE);
        let quoted = shell_quote(&path);
        match inspect(&path) {
            LockState::Absent | LockState::Free => quiet += 1,
            LockState::Unusable(err) => out.push(Check::fail(
                ID,
                format!(
                    "cannot lock {}: {err}, so every leased git in {} exits 75",
                    path.display(),
                    repo.path.display()
                ),
                format!("run `chmod a+r {quoted}`, or remove it while no git runs in that repository"),
            )),
            LockState::Held(Some(holder)) => match held_for(&holder, stamped(&path)) {
                Some(held) if held >= wait => out.push(Check::warn(
                    ID,
                    format!(
                        "{} has been held by pid {} ({}) for {}s, at least the {}s lease wait, so leased git \
                         commands in {} give up with exit 75",
                        path.display(),
                        holder.pid,
                        holder.command,
                        held.as_secs(),
                        wait.as_secs(),
                        repo.path.display()
                    ),
                    format!("see who holds it with `fuser -v {quoted}`, and stop pid {} if it is stuck", holder.pid),
                )),
                Some(held) => out.push(Check::ok(
                    ID,
                    format!(
                        "{} has been held by pid {} ({}) for {}s, within the lease wait",
                        path.display(),
                        holder.pid,
                        holder.command,
                        held.as_secs()
                    ),
                )),
                None => out.push(Check::ok(
                    ID,
                    format!(
                        "{} is held by pid {} ({}), which did not stamp it, so the hold is not timed",
                        path.display(),
                        holder.pid,
                        holder.command
                    ),
                )),
            },
            LockState::Held(None) => out.push(Check::ok(ID, format!("{} is held", path.display()))),
        }
    }
    if out.is_empty() || quiet > 0 {
        out.insert(
            0,
            Check::ok(ID, format!("the lease is free in {quiet} of {} configured repositories", repos.len())),
        );
    }
    out
}
