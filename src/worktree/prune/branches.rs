//! `drawbar worktree prune --branches`: delete the local branches whose upstream is gone and whose
//! work the default branch and the remotes already hold.
//!
//! A branch is a candidate when its upstream is a remote-tracking ref that is gone, as after the
//! remote branch was deleted and pruned. It is deleted only when its tip is `merged` or
//! `patch-merged` into the default branch, no commit of it is unpushed as the audit counts them, it
//! is not the default branch, and no worktree has it checked out, is rebasing it or is bisecting
//! it. No `--allow` lifts any of these.
//!
//! With `--apply`, the pass runs after the repository's worktrees are removed, holding its lease
//! throughout. It lists the worktrees and branches again under the lease, and deletes each branch
//! with `git update-ref -d <ref> <tip>`, so git refuses a branch that moved after the check. It
//! leaves the branch's `branch.<name>` config section, which another process could be writing for
//! a branch of the same name created meanwhile.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::super::interrupt::Interrupt;
use super::super::{
    DEFAULT_REMOTE, Git, Merge, Repository, discover, merge_state, printable, read_pointer, short_ref, unpushed,
};
use super::take_lease;
use crate::config::open_regular;

/// The reflog message of a deletion.
pub const REFLOG_MESSAGE: &str = "drawbar worktree prune: upstream gone";
/// The reflog message of a branch created again because a worktree took it up during its deletion.
pub const RESTORE_MESSAGE: &str = "drawbar worktree prune: restored for a worktree";

/// A local branch whose upstream is a remote-tracking ref that is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    /// Its full ref name, such as `refs/heads/feat/x`.
    pub refname: String,
    /// The commit it points at.
    pub tip: String,
    /// Its upstream's full ref name, such as `refs/remotes/origin/feat/x`.
    pub upstream: String,
}

impl Branch {
    /// The branch without `refs/heads/`.
    #[must_use]
    pub fn name(&self) -> &str {
        self.refname.strip_prefix("refs/heads/").unwrap_or(&self.refname)
    }
}

/// Splits `git for-each-ref` output in the format [`gone`] asks for into the branches whose
/// upstream is a remote-tracking ref that is gone. A symbolic ref, or a ref name that is not
/// UTF-8, is left out.
#[must_use]
pub fn parse_gone(stdout: &[u8]) -> Vec<Branch> {
    stdout
        .split(|&b| b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|&b| b == 0);
            let (refname, tip, upstream, track) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
            let symref = fields.next()?;
            let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).ok();
            (track == b"[gone]"
                && symref.is_empty()
                && upstream.starts_with(b"refs/remotes/")
                && refname.starts_with(b"refs/heads/"))
            .then(|| Some(Branch { refname: text(refname)?, tip: text(tip)?, upstream: text(upstream)? }))
            .flatten()
        })
        .collect()
}

/// The local branches of `repo` whose upstream is a remote-tracking ref that is gone, set in the
/// repository's shared config: a branch whose `remote` or `merge` setting comes from anywhere else,
/// such as a worktree's own `config.worktree`, is left out.
///
/// # Errors
///
/// When git fails.
pub fn gone(git: &Git, repo: &Repository) -> Result<Vec<Branch>, String> {
    let format = "--format=%(refname)%00%(objectname)%00%(upstream)%00%(upstream:track)%00%(symref)";
    let branches = parse_gone(&git.read(&repo.root, &["for-each-ref", format, "refs/heads/"])?);
    let pattern = OsStr::new(r"^branch\..*\.(remote|merge)$");
    let shared = repo.common_dir.join("config");
    let get = [OsStr::new("config"), "--null".as_ref(), "--get-regexp".as_ref(), pattern];
    let effective = tracking(&git.run(&repo.root, &get, &[0, 1])?.1);
    let from_file = [
        OsStr::new("config"),
        "--file".as_ref(),
        shared.as_os_str(),
        "--null".as_ref(),
        "--get-regexp".as_ref(),
        pattern,
    ];
    let shared = tracking(&git.run(&repo.root, &from_file, &[0, 1])?.1);
    Ok(branches
        .into_iter()
        .filter(|b| effective.get(b.name()).is_some_and(|e| shared.get(b.name()) == Some(e)))
        .collect())
}

/// The `branch.<name>.remote` and `branch.<name>.merge` settings in `git config --null
/// --get-regexp` output, by branch name, in order.
#[must_use]
pub fn tracking(stdout: &[u8]) -> HashMap<String, Vec<(String, Vec<u8>)>> {
    let mut out: HashMap<String, Vec<(String, Vec<u8>)>> = HashMap::new();
    for record in stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let (key, value) = match record.iter().position(|&b| b == b'\n') {
            Some(at) => (&record[..at], record[at + 1..].to_vec()),
            None => (record, Vec::new()),
        };
        let key = String::from_utf8_lossy(key);
        let Some((name, var)) = key.strip_prefix("branch.").and_then(|rest| rest.rsplit_once('.')) else { continue };
        out.entry(name.to_owned()).or_default().push((var.to_owned(), value));
    }
    out
}

/// Why a worktree holds a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Use {
    /// The worktree at this path has it checked out.
    CheckedOut(PathBuf),
    /// A worktree is rebasing it.
    Rebasing,
    /// A worktree is bisecting from it.
    Bisecting,
}

impl Use {
    fn reason(&self) -> String {
        match self {
            Self::CheckedOut(path) => format!("checked out in {}", path.display()),
            Self::Rebasing => "being rebased in a worktree".to_owned(),
            Self::Bisecting => "being bisected in a worktree".to_owned(),
        }
    }
}

/// The branches the worktrees of `repo` hold: the one each has checked out, from the main
/// worktree's `HEAD`, `git worktree list` and the `HEAD` of each linked worktree's administrative
/// directory, and the ones a rebase or bisect in any of them started from. A `HEAD` file that
/// names the reftable placeholder `refs/heads/.invalid` is resolved through git, and a symbolic
/// branch any of them names holds the branch it points at too.
///
/// # Errors
///
/// When git fails, or an administrative directory or a linked worktree's `HEAD` cannot be read.
pub fn in_use(git: &Git, repo: &Repository) -> Result<HashMap<String, Use>, String> {
    let mut out = HashMap::new();
    if let Some(head) = symbolic_head(git, &repo.common_dir)? {
        out.insert(head, Use::CheckedOut(repo.main.clone()));
    }
    for entry in &repo.worktrees {
        if let Some(branch) = &entry.branch {
            out.entry(branch.clone()).or_insert_with(|| Use::CheckedOut(entry.path.clone()));
        }
    }
    let unreadable = |path: &Path, err: io::Error| format!("cannot read {}: {err}", path.display());
    let mut admin = vec![repo.common_dir.clone()];
    let worktrees = repo.common_dir.join("worktrees");
    match std::fs::read_dir(&worktrees) {
        Ok(dirs) => {
            for dir in dirs {
                admin.push(dir.map_err(|err| unreadable(&worktrees, err))?.path());
            }
        }
        Err(err) if absent(&err) => {}
        Err(err) => return Err(unreadable(&worktrees, err)),
    }
    for dir in admin.iter().skip(1) {
        let path = dir.join("HEAD");
        let bytes = match read_pointer(&path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err(format!("cannot read {}: not a small regular file", path.display())),
            Err(err) => return Err(unreadable(&path, err)),
        };
        let Some(refname) = bytes.trim_ascii().strip_prefix(b"ref:").map(<[u8]>::trim_ascii) else { continue };
        let refname = match String::from_utf8_lossy(refname).into_owned() {
            placeholder if placeholder == REFTABLE_PLACEHOLDER => symbolic_head(git, dir)?,
            refname => Some(refname),
        };
        if let Some(refname) = refname {
            out.entry(refname).or_insert_with(|| Use::CheckedOut(linked_path(dir)));
        }
    }
    for dir in admin {
        for (file, using, prefix) in [
            ("rebase-merge/head-name", Use::Rebasing, ""),
            ("rebase-apply/head-name", Use::Rebasing, ""),
            ("BISECT_START", Use::Bisecting, "refs/heads/"),
        ] {
            let path = dir.join(file);
            let bytes = match read_pointer(&path) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Err(format!("cannot read {}: not a small regular file", path.display())),
                Err(err) if absent(&err) => continue,
                Err(err) => return Err(unreadable(&path, err)),
            };
            let name = String::from_utf8_lossy(bytes.trim_ascii()).into_owned();
            if !name.is_empty() {
                out.entry(format!("{prefix}{name}")).or_insert(using);
            }
        }
        let path = dir.join("rebase-merge/update-refs");
        let bytes = match read_update_refs(&path) {
            Ok(bytes) => bytes,
            Err(err) if absent(&err) => continue,
            Err(err) => return Err(unreadable(&path, err)),
        };
        for refname in bytes.split(|&b| b == b'\n').step_by(3).map(<[u8]>::trim_ascii) {
            if !refname.is_empty() {
                out.entry(String::from_utf8_lossy(refname).into_owned()).or_insert(Use::Rebasing);
            }
        }
    }
    for (refname, using) in out.clone() {
        let mut seen = HashSet::from([refname.clone()]);
        let mut at = refname;
        while at.starts_with("refs/heads/") {
            let Some(target) = alias_target(git, &repo.root, &at)? else { break };
            if !seen.insert(target.clone()) {
                break;
            }
            out.entry(target.clone()).or_insert_with(|| using.clone());
            at = target;
        }
    }
    Ok(out)
}

/// The ref the branch `refname` points at when it is a symbolic branch, dangling or not.
///
/// # Errors
///
/// When git fails.
fn alias_target(git: &Git, dir: &Path, refname: &str) -> Result<Option<String>, String> {
    let (code, out) = git.run(dir, &["symbolic-ref", "-q", refname], &[0, 1])?;
    let target = String::from_utf8_lossy(&out).trim_end().to_owned();
    Ok((code == 0 && !target.is_empty()).then_some(target))
}

/// The most `rebase-merge/update-refs` may hold: a ref name and two object names per branch.
const MAX_UPDATE_REFS_BYTES: u64 = 1 << 20;

/// The `rebase-merge/update-refs` file at `path`, where `rebase --update-refs` lists, as a ref name
/// and two object names on three lines each, the branches it moves when it finishes.
fn read_update_refs(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path)?.take(MAX_UPDATE_REFS_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_UPDATE_REFS_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "larger than 1 MiB"));
    }
    Ok(bytes)
}

/// What a reftable repository writes in a `HEAD` file, whose real target lives in its reftable.
const REFTABLE_PLACEHOLDER: &str = "refs/heads/.invalid";

/// The ref the `HEAD` of the git directory `git_dir` names, through git and whatever ref backend
/// it uses, or `None` when it is detached.
fn symbolic_head(git: &Git, git_dir: &Path) -> Result<Option<String>, String> {
    let mut flag = OsString::from("--git-dir=");
    flag.push(git_dir);
    let args = [flag.as_os_str(), "symbolic-ref".as_ref(), "-q".as_ref(), "HEAD".as_ref()];
    let (code, out) = git.run(git_dir, &args, &[0, 1])?;
    let head = String::from_utf8_lossy(&out).trim_end().to_owned();
    Ok((code == 0 && !head.is_empty()).then_some(head))
}

/// The worktree whose administrative directory is `admin`, from its `gitdir` file, or `admin`
/// itself when that cannot be read.
fn linked_path(admin: &Path) -> PathBuf {
    let Ok(Some(bytes)) = read_pointer(&admin.join("gitdir")) else { return admin.to_path_buf() };
    let target = admin.join(OsStr::from_bytes(bytes.trim_ascii_end()));
    target.parent().map_or_else(|| admin.to_path_buf(), Path::to_path_buf)
}

fn absent(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// Whether `refname` is the default branch `base`, or the local branch of the remote one.
fn is_default(base: Option<&str>, refname: &str) -> bool {
    let Some(base) = base else { return false };
    let remote = format!("refs/remotes/{DEFAULT_REMOTE}/");
    let local = base.strip_prefix(&remote).map(|name| format!("refs/heads/{name}"));
    refname == base || local.as_deref() == Some(refname)
}

/// The branch's merge state and why the pass keeps it, or no reasons when it may be deleted.
/// `removing` holds the worktrees a dry run would remove, whose checkouts do not keep a branch.
pub fn reasons(
    git: &Git,
    repo: &Repository,
    branch: &Branch,
    used: &HashMap<String, Use>,
    removing: &[PathBuf],
) -> (Merge, Vec<String>) {
    let mut out = Vec::new();
    if is_default(repo.base.as_deref(), &branch.refname) {
        out.push("it is the default branch".to_owned());
    }
    match used.get(&branch.refname) {
        Some(Use::CheckedOut(path)) if removing.contains(path) => {}
        Some(using) => out.push(using.reason()),
        None => {}
    }
    let Some(base) = repo.base.as_deref() else {
        out.push("not merged (no-base)".to_owned());
        return (Merge::NoBase, out);
    };
    let (merge, unmerged) = match merge_state(git, &repo.root, &branch.tip, base) {
        Ok(found) => found,
        Err(err) => {
            out.push(format!("unchecked ({err})"));
            return (Merge::Unknown, out);
        }
    };
    let (merge, unmerged) = match merge {
        Merge::PatchMerged => match differing(git, &repo.root, &branch.tip, base) {
            Ok(differ) if differ.is_empty() => (merge, unmerged),
            Ok(differ) => (Merge::Unmerged(differ.len() as u64), differ),
            Err(err) => {
                out.push(format!("unchecked ({err})"));
                return (Merge::Unknown, out);
            }
        },
        _ => (merge, unmerged),
    };
    let unmerged = base.starts_with("refs/remotes/").then_some(&unmerged);
    match unpushed(git, &repo.root, &branch.tip, None, unmerged) {
        Ok(0) => {}
        Ok(count) => out.push(format!("unpushed {count}")),
        Err(err) => out.push(format!("unchecked ({err})")),
    }
    match merge {
        Merge::Unmerged(n) => out.push(format!("not merged (unmerged {n})")),
        other if !other.is_merged() => out.push(format!("not merged ({})", other.name())),
        _ => {}
    }
    (merge, out)
}

/// The commits of `tip` that `base` lacks whose change `base` holds only up to whitespace. `git
/// cherry` ignores whitespace when it matches a commit with its copy on `base`, so a branch it
/// calls patch-merged may hold changes `base` does not. Each patch is compared byte for byte, less
/// its `index` lines and hunk line numbers, which a rebase changes.
///
/// # Errors
///
/// When git fails.
fn differing(git: &Git, dir: &Path, tip: &str, base: &str) -> Result<HashSet<String>, String> {
    let patches = |range: String| -> Result<Vec<(String, Vec<u8>)>, String> {
        let args = [
            "log",
            "--no-merges",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
            "-p",
            "--format=%x00%H",
            &range,
        ];
        let out = git.read(dir, &args)?;
        Ok(out
            .split(|&b| b == 0)
            .filter(|chunk| !chunk.is_empty())
            .map(|chunk| {
                let mut lines = chunk.split(|&b| b == b'\n');
                let sha = String::from_utf8_lossy(lines.next().unwrap_or_default()).trim().to_owned();
                let patch = lines
                    .filter(|line| !line.starts_with(b"index "))
                    .map(|line| if line.starts_with(b"@@ ") { &b"@@"[..] } else { line })
                    .collect::<Vec<_>>()
                    .join(&b'\n');
                (sha, patch)
            })
            .collect())
    };
    let held: HashSet<Vec<u8>> = patches(format!("{tip}..{base}"))?.into_iter().map(|(_, patch)| patch).collect();
    let branch = patches(format!("{base}..{tip}"))?;
    Ok(branch.into_iter().filter(|(_, patch)| !held.contains(patch)).map(|(sha, _)| sha).collect())
}

/// What happened to one branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Dry run: it would be deleted.
    WouldDelete,
    /// It was deleted.
    Deleted,
    /// It was kept, and why.
    Skipped(Vec<String>),
    /// Its deletion failed, and why.
    Failed(String),
}

/// The output line for one branch.
#[must_use]
pub fn line(branch: &Branch, merge: Merge, outcome: &Outcome) -> String {
    let name = branch.name();
    let label = format!("{}, upstream {} gone", merge.name(), short_ref(&branch.upstream));
    let tip = &branch.tip[..branch.tip.len().min(7)];
    match outcome {
        Outcome::WouldDelete => format!("would delete branch {name} ({label})"),
        Outcome::Deleted => format!("deleted branch {name} (was {tip}, {label})"),
        Outcome::Skipped(why) => format!("skipped branch {name}: {}", why.join(", ")),
        Outcome::Failed(why) => format!("failed branch {name}: {why}"),
    }
}

/// The branches one repository's pass went through.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    /// Branches whose upstream is gone.
    pub total: usize,
    /// Branches deleted, or with a dry run, that would be.
    pub deleted: usize,
    /// Deletions that failed, and failures of the pass itself.
    pub failed: usize,
    /// The signal that stopped the pass.
    pub stopped: Option<i32>,
}

/// Plans and, with `apply`, carries out the branch pass of `repo`. Prints one line per branch whose
/// upstream is gone. `removing` holds the worktrees a dry run would remove.
pub fn run(git: &Git, repo: &Repository, removing: &[PathBuf], apply: Option<(&Interrupt, Duration)>) -> Tally {
    let mut tally = Tally::default();
    let fail = |tally: &mut Tally, why: String| {
        tally.failed += 1;
        println!("  {}", printable(&format!("branches not checked: {why}")));
    };
    let _lease = match apply.map(|(_, wait)| take_lease(&repo.common_dir, wait)) {
        Some(Err(err)) => {
            fail(&mut tally, err);
            return tally;
        }
        held => held,
    };
    let fresh;
    let repo = if apply.is_some() {
        let at = if repo.main.is_dir() { &repo.main } else { &repo.root };
        fresh = match discover(git, at) {
            Ok(found) if found.common_dir == repo.common_dir && found.identity == repo.identity => found,
            Ok(_) => {
                println!("  branches not checked: its repository changed since the plan");
                return tally;
            }
            Err(err) => {
                fail(&mut tally, format!("cannot list its repository's worktrees again: {err}"));
                return tally;
            }
        };
        &fresh
    } else {
        repo
    };
    let (branches, used) = match gone(git, repo).and_then(|b| in_use(git, repo).map(|u| (b, u))) {
        Ok(found) => found,
        Err(err) => {
            fail(&mut tally, err);
            return tally;
        }
    };
    for branch in &branches {
        tally.total += 1;
        let (merge, why) = reasons(git, repo, branch, &used, removing);
        let outcome = if !why.is_empty() {
            Outcome::Skipped(why)
        } else if let Some((stop, _)) = apply {
            if let Some(signo) = stop.pending() {
                tally.stopped = Some(signo);
                return tally;
            }
            delete(git, repo, branch)
        } else {
            Outcome::WouldDelete
        };
        match &outcome {
            Outcome::WouldDelete | Outcome::Deleted => tally.deleted += 1,
            Outcome::Failed(_) => tally.failed += 1,
            Outcome::Skipped(_) => {}
        }
        println!("  {}", printable(&line(branch, merge, &outcome)));
    }
    tally
}

/// Deletes the branch if it still points at the tip the pass checked, and creates it again at that
/// tip when a worktree took it up meanwhile.
fn delete(git: &Git, repo: &Repository, branch: &Branch) -> Outcome {
    let args = ["update-ref", "--no-deref", "-m", REFLOG_MESSAGE, "-d", &branch.refname, &branch.tip];
    if let Err(err) = git.run(&repo.root, &args, &[0]) {
        return Outcome::Failed(err);
    }
    let why = match in_use(git, repo) {
        Ok(used) => used.get(&branch.refname).map(|using| format!("{} while prune deleted it", using.reason())),
        Err(err) => Some(format!("its worktrees cannot be read again: {err}")),
    };
    if let Some(why) = why {
        let args = ["update-ref", "-m", RESTORE_MESSAGE, &branch.refname, &branch.tip, ""];
        return match git.run(&repo.root, &args, &[0]) {
            Ok(_) => Outcome::Skipped(vec![format!("{why}, so prune created it again")]),
            Err(err) => Outcome::Failed(format!("{why}, and creating it again failed: {err}")),
        };
    }
    Outcome::Deleted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_branches_whose_remote_upstream_is_gone_are_candidates() {
        let out = b"refs/heads/feat/gone\0aaa\0refs/remotes/origin/feat/gone\0[gone]\0\n\
                    refs/heads/feat/live\0bbb\0refs/remotes/origin/feat/live\0[ahead 1]\0\n\
                    refs/heads/feat/none\0ccc\0\0\0\n\
                    refs/heads/feat/local\0ddd\0refs/heads/main\0[gone]\0\n\
                    refs/heads/alias\0fff\0refs/remotes/origin/alias\0[gone]\0refs/heads/main\n\
                    refs/heads/caf\xff\0eee\0refs/remotes/origin/caf\0[gone]\0\n";
        let branches = parse_gone(out);
        assert_eq!(
            branches,
            [Branch {
                refname: "refs/heads/feat/gone".to_owned(),
                tip: "aaa".to_owned(),
                upstream: "refs/remotes/origin/feat/gone".to_owned(),
            }]
        );
        assert_eq!(branches[0].name(), "feat/gone");
    }

    #[test]
    fn the_default_branch_is_never_a_candidate() {
        assert!(is_default(Some("refs/remotes/origin/main"), "refs/heads/main"));
        assert!(is_default(Some("refs/heads/master"), "refs/heads/master"));
        assert!(!is_default(Some("refs/remotes/origin/main"), "refs/heads/feat/main"));
        assert!(!is_default(None, "refs/heads/main"));
    }

    #[test]
    fn reads_tracking_settings_by_branch() {
        let out =
            b"branch.feat/x.y.remote\norigin\0branch.feat/x.y.merge\nrefs/heads/feat/x.y\0branch.main.remote\norigin\0";
        let found = tracking(out);
        let x = [("remote".to_owned(), b"origin".to_vec()), ("merge".to_owned(), b"refs/heads/feat/x.y".to_vec())];
        assert_eq!(found["feat/x.y"], x);
        assert_eq!(found["main"], [("remote".to_owned(), b"origin".to_vec())]);
    }
}
