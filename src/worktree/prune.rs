//! `drawbar worktree prune`: remove the linked worktrees the audit finds clean.
//!
//! A worktree is removed only when the audit gives it no warning other than `missing`: no
//! uncommitted changes, no unpushed commits, no lock, no session, and nothing it could not check.
//! `--allow` lifts one named warning; `unchecked` has no override. `--merged` also skips a worktree
//! whose branch the default branch does not hold. A worktree with another repository or another
//! filesystem inside it is always skipped, since removing it would delete what is in there.
//!
//! Without `--apply`, prune only prints its plan. With it, prune takes each repository's lease, so
//! no shared-state command through the shim, such as a fetch that prunes remote branches, runs
//! while it checks and removes. Holding it, prune lists the worktrees again, requires the same
//! record, audits the worktree again, stops the fsmonitor daemons watching it the way
//! `drawbar gc-daemons` stops them, checks the path once more, has the real git run
//! `git worktree remove`, and stops any daemon that started in the meantime. A locked worktree is unlocked first rather than forced, so git still
//! refuses one that turned dirty, and is locked again if the removal fails. After the removals in a
//! repository, `git worktree prune` clears stale administrative files, unless it would drop a
//! worktree prune kept. A termination signal goes on to the git child, and prune stops once that
//! child exits, still holding the lease until then.
//!
//! `--branches` adds a pass over each repository's local branches after its worktrees: see
//! [`branches`].

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::File;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::interrupt::Interrupt;
use super::{
    Audit, Changes, Entry, Git, Merge, Presence, Repository, Root, Unread, Warning, audit_trusted, discover, human,
    identity, printable, same_checkout, sessions, short_ref,
};
use crate::lease::{self, AcquireError};
use crate::resolve::RealGit;

pub use super::Allow;

pub mod branches;

/// What `drawbar worktree prune` was asked to do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Prune {
    /// Remove, rather than print what would be removed.
    pub apply: bool,
    /// Only remove worktrees whose branch the default branch holds.
    pub merged: bool,
    /// Warnings that do not keep a worktree.
    pub allow: Allow,
    /// How long to wait for a repository's lease.
    pub wait: Duration,
    /// Also delete the local branches whose upstream is gone and whose work is merged.
    pub branches: bool,
}

/// Why prune keeps the audited worktree, or nothing when it may remove it.
#[must_use]
pub fn reasons(audit: &Audit, prune: &Prune) -> Vec<String> {
    let allow = prune.allow;
    let mut out: Vec<String> = audit
        .warnings()
        .into_iter()
        .filter(|warning| match warning {
            Warning::Missing => false,
            Warning::Locked(_) => !allow.locked,
            Warning::Dirty(_) => !allow.dirty,
            Warning::Unpushed(_) => !allow.unpushed,
            Warning::Session(_) => !allow.session,
            Warning::Unchecked => true,
        })
        .map(|warning| warning.to_string())
        .collect();
    if prune.merged && !audit.merge.is_merged() {
        let state = match audit.merge {
            Merge::Unmerged(n) => format!("unmerged {n}"),
            other => other.name().to_owned(),
        };
        out.push(format!("not merged ({state})"));
    }
    for inner in audit.disk.iter().flat_map(|disk| &disk.foreign) {
        out.push(format!("another repository or filesystem is inside it at {}", inner.display()));
    }
    out
}

/// Why prune keeps the audited worktree, the mount points inside it included, or nothing when it
/// would remove it: the check a dry run makes.
#[must_use]
pub fn keeps(audit: &Audit, prune: &Prune) -> Vec<String> {
    let mut why = reasons(audit, prune);
    if why.is_empty() {
        why.extend(mounts(&audit.entry.path));
    }
    why
}

/// What happened to one worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Dry run: it would be removed.
    WouldRemove,
    /// It was removed, with notes such as the daemons stopped.
    Removed(Vec<String>),
    /// It was kept, and why.
    Skipped(Vec<String>),
    /// Its removal failed, and why.
    Failed(String),
    /// It was removed, but a daemon that started meanwhile could not be stopped, and why.
    RemovedButDaemon(String),
}

/// How a prune ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// It went through every worktree; `true` when anything failed.
    Done(bool),
    /// A signal stopped it, after the git child it waited on exited.
    Stopped(i32),
}

/// Plans and, with `apply`, carries out the prune of every root's repository. Prints one line per
/// worktree.
pub fn run(git: &Git, real: &RealGit, roots: &[Root], prune: &Prune) -> Finish {
    let stop = if prune.apply {
        match Interrupt::start() {
            Ok(stop) => Some(stop),
            Err(err) => {
                eprintln!("drawbar: worktree prune removes nothing: cannot catch signals: {err}");
                return Finish::Done(true);
            }
        }
    } else {
        None
    };
    let report = audit_trusted(git, roots);
    let mut failed = false;
    let (mut total, mut removed, mut broken) = (0usize, 0usize, 0usize);
    let mut branched = branches::Tally::default();
    let mut stopped = None;
    'repos: for (i, root) in report.repositories.iter().enumerate() {
        if i > 0 {
            println!();
        }
        let (repo, audits) = match &root.result {
            Ok(found) => found,
            Err(Unread::Untrusted(why)) => {
                println!("{}", printable(&format!("{}: skipped, untrusted: {why}", root.root.display())));
                continue;
            }
            Err(Unread::Failed(err)) => {
                failed = true;
                println!("{}", printable(&format!("{}: cannot read: {err}", root.root.display())));
                continue;
            }
        };
        let base =
            repo.base.as_deref().map_or_else(|| "no default branch".to_owned(), |b| format!("base {}", short_ref(b)));
        println!("{}", printable(&format!("{} ({base})", repo.main.display())));
        if audits.is_empty() {
            println!("  no linked worktrees");
        }
        let mut removed_here = false;
        let mut removing = Vec::new();
        for planned in audits {
            if let Some(signo) = stop.as_ref().and_then(Interrupt::pending) {
                stopped = Some(signo);
                break 'repos;
            }
            total += 1;
            let why = keeps(planned, prune);
            let outcome = if !why.is_empty() {
                Outcome::Skipped(why)
            } else if let Some(stop) = &stop {
                remove(git, real, repo, planned, prune, stop)
            } else {
                Outcome::WouldRemove
            };
            match &outcome {
                Outcome::WouldRemove => {
                    removed += 1;
                    removing.push(planned.entry.path.clone());
                }
                Outcome::Removed(_) => {
                    removed += 1;
                    removed_here = true;
                }
                Outcome::Failed(_) => {
                    broken += 1;
                    failed = true;
                }
                Outcome::RemovedButDaemon(_) => {
                    removed += 1;
                    removed_here = true;
                    broken += 1;
                    failed = true;
                }
                Outcome::Skipped(_) => {}
            }
            println!("  {}", printable(&line(planned, &outcome)));
        }
        if removed_here && stop.as_ref().and_then(Interrupt::pending).is_none() {
            match tidy(git, repo, prune.wait) {
                Ok(None) => {}
                Ok(Some(note)) => println!("  {}", printable(&note)),
                Err(err) => {
                    failed = true;
                    println!("  {}", printable(&format!("git worktree prune failed: {err}")));
                }
            }
        }
        if prune.branches {
            if let Some(signo) = stop.as_ref().and_then(Interrupt::pending) {
                stopped = Some(signo);
                break 'repos;
            }
            let pass = branches::run(git, repo, &removing, stop.as_ref().map(|stop| (stop, prune.wait)));
            branched.total += pass.total;
            branched.deleted += pass.deleted;
            branched.failed += pass.failed;
            if pass.failed > 0 {
                failed = true;
            }
            if pass.stopped.is_some() {
                stopped = pass.stopped;
                break 'repos;
            }
        }
    }
    if !report.repositories.is_empty() {
        println!();
    }
    let deleted = (branched.deleted, branched.total);
    match (prune.apply, prune.branches) {
        (true, branches) => {
            let mut done = format!("removed {removed} of {total} worktrees");
            if branches {
                let _ = write!(done, ", deleted {} of {} branches", deleted.0, deleted.1);
            }
            let broken = broken + branched.failed;
            if broken > 0 {
                let _ = write!(done, ", {broken} failed");
            }
            println!("{done}");
        }
        (false, false) => {
            println!("dry run: would remove {removed} of {total} worktrees; pass --apply to remove them");
        }
        (false, true) => println!(
            "dry run: would remove {removed} of {total} worktrees and delete {} of {} branches; pass --apply to do it",
            deleted.0, deleted.1
        ),
    }
    if let Some(signo) = stopped.or_else(|| stop.as_ref().and_then(Interrupt::pending)) {
        eprintln!("drawbar: worktree prune stopped by signal {signo}");
        return Finish::Stopped(signo);
    }
    Finish::Done(failed)
}

/// The output line for one worktree.
#[must_use]
pub fn line(audit: &Audit, outcome: &Outcome) -> String {
    let entry = &audit.entry;
    let path = entry.path.display();
    let mut label = match (entry.branch_name(), &entry.head) {
        (Some(name), _) => name.to_owned(),
        (None, Some(head)) => format!("detached {}", &head[..head.len().min(7)]),
        (None, None) => "no commit".to_owned(),
    };
    let _ = write!(label, ", {}", audit.merge.name());
    match &audit.disk {
        Some(disk) => {
            let _ = write!(label, ", {}", human(disk.bytes));
        }
        None if audit.presence == Presence::Missing => label.push_str(", missing"),
        None => {}
    }
    match outcome {
        Outcome::WouldRemove => format!("would remove {path} ({label})"),
        Outcome::Removed(notes) if notes.is_empty() => format!("removed {path} ({label})"),
        Outcome::Removed(notes) => format!("removed {path} ({label}); {}", notes.join(", ")),
        Outcome::Skipped(why) => format!("skipped {path}: {}", why.join(", ")),
        Outcome::Failed(why) => format!("failed {path}: {why}"),
        Outcome::RemovedButDaemon(why) => format!("removed {path} ({label}), but {why}"),
    }
}

fn same_entry(a: &Entry, b: &Entry) -> bool {
    a.path == b.path && a.head == b.head && a.branch == b.branch && a.detached == b.detached && a.locked == b.locked
}

/// Takes the lease of the repository whose common directory is `common_dir`.
fn take_lease(common_dir: &Path, wait: Duration) -> Result<File, String> {
    let path = common_dir.join(lease::LOCK_FILE);
    lease::acquire(&path, wait).map_err(|err| match err {
        AcquireError::TimedOut => lease::timeout_diagnostic(&path, wait),
        AcquireError::Io(err) => lease::io_diagnostic(&path, &err),
    })
}

/// Under the repository's lease, reads the worktree again, stops its daemons, checks the path once
/// more, and removes it.
fn remove(git: &Git, real: &RealGit, repo: &Repository, planned: &Audit, prune: &Prune, stop: &Interrupt) -> Outcome {
    let path = &planned.entry.path;
    let _lease = match take_lease(&repo.common_dir, prune.wait) {
        Ok(file) => file,
        Err(err) => return Outcome::Failed(err),
    };
    let fresh = match discover(git, &repo.main) {
        Ok(fresh) if fresh.common_dir == repo.common_dir && fresh.identity == repo.identity => fresh,
        Ok(_) => return Outcome::Skipped(vec!["its repository changed since the plan".to_owned()]),
        Err(err) => return Outcome::Failed(format!("cannot list its repository's worktrees again: {err}")),
    };
    let Some(entry) = fresh.worktrees.iter().find(|e| e.path == *path) else {
        return Outcome::Skipped(vec!["git worktree list no longer lists it".to_owned()]);
    };
    if !same_entry(entry, &planned.entry) {
        return Outcome::Skipped(vec!["its checkout or lock changed since the plan".to_owned()]);
    }
    let before = identity(path);
    let processes = sessions::list();
    let audit = Audit::of(git, &fresh, entry, processes.as_deref());
    let mut why = reasons(&audit, prune);
    why.extend(mounts(path));
    if !why.is_empty() {
        return Outcome::Skipped(why);
    }
    let git_dir = match before.map(|_| admin_dir(git, &fresh, path)) {
        Some(Ok(Some(dir))) => Some(dir),
        Some(Ok(None)) => return Outcome::Skipped(vec!["its path changed while prune checked it".to_owned()]),
        Some(Err(err)) => return Outcome::Failed(err),
        None => None,
    };
    let gone: Vec<&Path> = std::iter::once(path.as_path()).chain(git_dir.as_deref()).collect();
    let live = git_dir.as_deref().zip(before);
    let mut notes = match stop_daemons(real, path, &gone, live) {
        Ok(notes) => notes,
        Err(err) => return Outcome::Failed(err),
    };
    if let Some(why) = changed(git, &fresh, entry, before, prune) {
        return Outcome::Skipped(std::iter::once(why.to_owned()).chain(notes).collect());
    }
    if stop.pending().is_some() {
        return Outcome::Failed(STOPPED.to_owned());
    }
    if entry.locked.is_some() {
        if let Err(err) = git.run(&fresh.main, &[OsStr::new("worktree"), "unlock".as_ref(), path.as_os_str()], &[0]) {
            return Outcome::Failed(err);
        }
    }
    let err = match &entry.locked {
        Some(_) if stop.pending().is_some() => Err(STOPPED.to_owned()),
        _ => Ok(()),
    };
    let mut args: Vec<&OsStr> = vec!["worktree".as_ref(), "remove".as_ref()];
    if audit.changes.is_some_and(Changes::dirty) {
        args.push("--force".as_ref());
    }
    args.push(path.as_os_str());
    match err.and_then(|()| git.run(&fresh.main, &args, &[0])) {
        Ok(_) => match stop_daemons(real, path, &gone, None) {
            Ok(late) => {
                notes.extend(late);
                Outcome::Removed(notes)
            }
            Err(err) => Outcome::RemovedButDaemon(err),
        },
        Err(err) => Outcome::Failed(match &entry.locked {
            Some(reason) => match relock(git, &fresh.main, path, reason) {
                Ok(()) => format!("{err}; locked it again"),
                Err(again) => format!("{err}; it stays unlocked: {again}"),
            },
            None => err,
        }),
    }
}

const STOPPED: &str = "stopped by a signal before removal";

/// The worktree's administrative git directory, canonical, or `None` when the `.git` at `path`
/// names a directory outside `repo`'s `worktrees` directory.
fn admin_dir(git: &Git, repo: &Repository, path: &Path) -> Result<Option<PathBuf>, String> {
    let out = git.read(path, &["rev-parse", "--absolute-git-dir"])?;
    let dir = Path::new(OsStr::from_bytes(out.strip_suffix(b"\n").unwrap_or(&out)));
    let canonical = |p: &Path| p.canonicalize().map_err(|err| format!("cannot resolve {}: {err}", p.display()));
    let (dir, worktrees) = (canonical(dir)?, canonical(&repo.common_dir.join("worktrees"))?);
    Ok((dir.parent() == Some(worktrees.as_path())).then_some(dir))
}

/// Locks the worktree at `path` again with `reason`.
fn relock(git: &Git, main: &Path, path: &Path, reason: &str) -> Result<(), String> {
    let mut args: Vec<&OsStr> = vec!["worktree".as_ref(), "lock".as_ref()];
    if !reason.is_empty() {
        args.extend::<[&OsStr; 2]>(["--reason".as_ref(), reason.as_ref()]);
    }
    args.push(path.as_os_str());
    git.run(main, &args, &[0]).map(|_| ())
}

/// Why the path no longer looks as the fresh audit left it.
fn changed(
    git: &Git,
    repo: &Repository,
    entry: &Entry,
    before: Option<(u64, u64)>,
    prune: &Prune,
) -> Option<&'static str> {
    if identity(&entry.path) != before {
        return Some("its path changed while prune checked it");
    }
    if before.is_some()
        && (Presence::of(repo, &entry.path) != Presence::Present || same_checkout(git, entry) != Ok(true))
    {
        return Some("its path changed while prune checked it");
    }
    if !mounts(&entry.path).is_empty() {
        return Some("a filesystem was mounted inside it while prune checked it");
    }
    if before.is_some() && !prune.allow.session {
        let dir = entry.path.canonicalize().unwrap_or_else(|_| entry.path.clone());
        match sessions::list() {
            Some(list) if list.iter().any(|p| p.cwd.starts_with(&dir)) => {
                return Some("a process started working in it");
            }
            Some(_) => {}
            None => return Some("processes cannot be listed"),
        }
    }
    None
}

/// Runs `git worktree prune` in `repo` under its lease, unless a worktree it would drop is one
/// prune kept.
fn tidy(git: &Git, repo: &Repository, wait: Duration) -> Result<Option<String>, String> {
    let _lease = take_lease(&repo.common_dir, wait)?;
    let fresh = discover(git, &repo.main)?;
    if fresh.common_dir != repo.common_dir || fresh.identity != repo.identity {
        return Ok(Some("git worktree prune not run: its repository changed since the plan".to_owned()));
    }
    if let Some(kept) = fresh.worktrees.iter().find(|e| e.prunable.is_some() && e.locked.is_none()) {
        return Ok(Some(format!("git worktree prune not run: it would also drop {}", kept.path.display())));
    }
    git.read(&repo.main, &["worktree", "prune"]).map(|_| None)
}

/// Why the mount points inside `path` keep it: removing it would delete what is mounted there.
#[cfg(target_os = "linux")]
fn mounts(path: &Path) -> Vec<String> {
    let Ok(root) = path.canonicalize() else { return Vec::new() };
    match std::fs::read("/proc/self/mountinfo") {
        Ok(table) => mount_points(&table)
            .into_iter()
            .filter(|point| point != &root && point.starts_with(&root))
            .map(|point| {
                let inner = point.strip_prefix(&root).unwrap_or(&point).display().to_string();
                format!("another repository or filesystem is inside it at {inner}")
            })
            .collect(),
        Err(err) => vec![format!("mount points cannot be listed: {err}")],
    }
}

#[cfg(not(target_os = "linux"))]
fn mounts(_path: &Path) -> Vec<String> {
    Vec::new()
}

/// The mount points in the text of `/proc/<pid>/mountinfo`, whose fifth field escapes a space,
/// tab, newline or backslash as a backslash and three octal digits.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn mount_points(table: &[u8]) -> Vec<PathBuf> {
    table
        .split(|&b| b == b'\n')
        .filter_map(|line| line.split(|&b| b == b' ').nth(4))
        .map(|field| {
            let mut out = Vec::with_capacity(field.len());
            let mut i = 0;
            while i < field.len() {
                let octal = field.get(i + 1..i + 4).filter(|d| d.iter().all(|b| (b'0'..=b'7').contains(b)));
                match (field[i], octal) {
                    (b'\\', Some(d)) => {
                        out.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
                        i += 4;
                    }
                    (byte, _) => {
                        out.push(byte);
                        i += 1;
                    }
                }
            }
            PathBuf::from(OsStr::from_bytes(&out))
        })
        .collect()
}

/// Stops the fsmonitor daemons, as `gc-daemons` locates them, whose working tree or git directory
/// is gone and lay in one of `gone`, and, with `live`, the worktree's administrative git directory
/// and the device and inode it had when it was audited, those that serve that git directory and
/// watch that very directory. Returns a note for each one stopped.
#[cfg(target_os = "linux")]
fn stop_daemons(
    real: &RealGit,
    path: &Path,
    gone: &[&Path],
    live: Option<(&Path, (u64, u64))>,
) -> Result<Vec<String>, String> {
    use crate::gc_daemons::{self, Outcome, Place, Proc};
    let proc = Proc::system().map_err(|err| format!("cannot read /proc: {err}"))?;
    let daemons = proc.daemons().map_err(|err| format!("cannot read /proc: {err}"))?;
    let mut notes = Vec::new();
    for daemon in daemons {
        let place = gc_daemons::locate(&daemon);
        let serves = match &place {
            Place::Repo(repo) => live.is_some_and(|(git_dir, (dev, ino))| {
                let watched = daemon.root.and_then(|w| gc_daemons::FileId { dev, ino }.matches(w)) == Some(true);
                watched && within(&repo.work_tree, path) && repo.git_dir.canonicalize().is_ok_and(|d| d == git_dir)
            }),
            Place::Gone { path: lost, .. } => gone.iter().any(|dir| within(lost, dir)),
            Place::Unknown => false,
        };
        if !serves {
            continue;
        }
        match gc_daemons::stop(&proc, Some(real), &daemon, &place) {
            Outcome::Stopped | Outcome::Signaled => notes.push(format!("stopped fsmonitor daemon {}", daemon.pid)),
            Outcome::Failed(why) => return Err(format!("cannot stop fsmonitor daemon {}: {why}", daemon.pid)),
            Outcome::AlreadyGone | Outcome::LeftRunning | Outcome::WouldStop => {}
        }
    }
    Ok(notes)
}

#[cfg(not(target_os = "linux"))]
fn stop_daemons(
    _real: &RealGit,
    _path: &Path,
    _gone: &[&Path],
    _live: Option<(&Path, (u64, u64))>,
) -> Result<Vec<String>, String> {
    Err("fsmonitor daemons cannot be listed on this platform".to_owned())
}

/// Whether `path` lies at or below `root`, compared as written and, where both resolve, canonical.
#[cfg(target_os = "linux")]
fn within(path: &Path, root: &Path) -> bool {
    use crate::fsmonitor::normalize;
    if normalize(path).starts_with(normalize(root)) {
        return true;
    }
    matches!((path.canonicalize(), root.canonicalize()), (Ok(p), Ok(r)) if p.starts_with(&r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::{Disk, Session};

    fn audit(merge: Merge) -> Audit {
        Audit {
            entry: Entry { path: PathBuf::from("/srv/acme/wt"), ..Entry::default() },
            exists: true,
            presence: Presence::Present,
            merge,
            changes: Some(Changes::default()),
            upstream: None,
            unpushed: Some(0),
            sessions: Some(Vec::new()),
            disk: None,
            errors: Vec::new(),
        }
    }

    #[test]
    fn a_clean_worktree_has_no_reason_to_stay() {
        assert!(reasons(&audit(Merge::Merged), &Prune::default()).is_empty());
        assert!(reasons(&audit(Merge::Unmerged(2)), &Prune::default()).is_empty());
        let merged = Prune { merged: true, ..Prune::default() };
        assert!(reasons(&audit(Merge::PatchMerged), &merged).is_empty());
        assert_eq!(reasons(&audit(Merge::Unmerged(2)), &merged), ["not merged (unmerged 2)"]);
        assert_eq!(reasons(&audit(Merge::NoBase), &merged), ["not merged (no-base)"]);
    }

    #[test]
    fn each_warning_keeps_it_unless_allowed() {
        let mut busy = audit(Merge::Merged);
        busy.entry.locked = Some(String::new());
        busy.changes = Some(Changes { tracked: 1, untracked: 0 });
        busy.unpushed = Some(3);
        busy.sessions = Some(vec![Session { pid: 7, command: "sh".to_owned(), cwd: PathBuf::from("/srv/acme/wt") }]);
        assert_eq!(
            reasons(&busy, &Prune::default()),
            ["locked", "dirty (1 changed, 0 untracked)", "unpushed 3", "session (pid 7)"]
        );
        let all = Allow { dirty: true, unpushed: true, locked: true, session: true };
        assert!(reasons(&busy, &Prune { allow: all, ..Prune::default() }).is_empty());
        let some = Allow { dirty: true, session: true, ..Allow::default() };
        assert_eq!(reasons(&busy, &Prune { allow: some, ..Prune::default() }), ["locked", "unpushed 3"]);
    }

    #[test]
    fn unchecked_always_keeps_it() {
        let all =
            Prune { allow: Allow { dirty: true, unpushed: true, locked: true, session: true }, ..Prune::default() };
        let mut errored = audit(Merge::Merged);
        errored.errors.push("git status: boom".to_owned());
        assert_eq!(reasons(&errored, &all), ["unchecked"]);
        let mut blind = audit(Merge::Merged);
        blind.sessions = None;
        assert_eq!(reasons(&blind, &all), ["unchecked"]);
    }

    #[test]
    fn a_missing_worktree_can_go() {
        let mut gone = audit(Merge::Merged);
        gone.exists = false;
        gone.presence = Presence::Missing;
        gone.changes = None;
        assert!(reasons(&gone, &Prune::default()).is_empty());
    }

    #[test]
    fn reads_mount_points_with_escapes() {
        let table = b"36 35 98:0 /mnt1 /srv/acme/wt/target\\040dir rw - ext4 /dev/root rw\n\
                      37 35 98:0 / / rw - ext4 /dev/root rw\n";
        assert_eq!(mount_points(table), [PathBuf::from("/srv/acme/wt/target dir"), PathBuf::from("/")]);
    }

    #[test]
    fn another_repository_inside_always_keeps_it() {
        let all =
            Prune { allow: Allow { dirty: true, unpushed: true, locked: true, session: true }, ..Prune::default() };
        let mut outer = audit(Merge::Merged);
        outer.disk = Some(Disk {
            bytes: 0,
            complete: true,
            artifacts: Vec::new(),
            foreign: vec![PathBuf::from("target/inner")],
        });
        assert_eq!(reasons(&outer, &all), ["another repository or filesystem is inside it at target/inner"]);
    }
}
