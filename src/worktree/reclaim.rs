//! What `drawbar worktree prune --merged --branches` would reclaim, counted for `drawbar status`.
//!
//! The count is the prune's dry run without its output: the audit, which leaves out the
//! repositories prune skips as untrusted, then [`prune::keeps`] for each worktree and
//! [`branches::reasons`] for each branch whose upstream is gone. Like that dry run, it takes no
//! lease, writes nothing and stops no daemon. Its cost is bounded by the deadline of the
//! [`Git`] it is given: no git starts after the deadline, one still running then is killed, the
//! size walk reads no directory entry after it, and no further worktree or branch is checked. A
//! count the deadline cut short is `None`.

use std::time::Duration;

use super::prune::{self, Prune, branches};
use super::{Git, Root, Unread, audit_trusted};

/// How long `drawbar status` lets the count run.
pub const LIMIT: Duration = Duration::from_secs(3);

/// What the prune would reclaim across the roots' repositories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reclaim {
    /// Repositories read.
    pub repositories: usize,
    /// Their linked worktrees.
    pub worktrees: usize,
    /// The worktrees `prune --merged` would remove.
    pub removable: usize,
    /// Their size on disk.
    pub bytes: u64,
    /// Local branches whose upstream is gone.
    pub gone: usize,
    /// Those `prune --merged --branches` would delete.
    pub deletable: usize,
    /// Why a repository, or its branches, could not be read.
    pub problems: Vec<String>,
}

/// Counts what `drawbar worktree prune --merged --branches` would remove from the repositories of
/// `roots`, or `None` when the deadline of `git` passed before the count finished.
#[must_use]
pub fn count(git: &Git, roots: &[Root]) -> Option<Reclaim> {
    let plan = Prune { merged: true, branches: true, ..Prune::default() };
    let report = audit_trusted(git, roots);
    let mut out = Reclaim::default();
    for root in &report.repositories {
        if git.expired() {
            return None;
        }
        let (repo, audits) = match &root.result {
            Ok(found) => found,
            Err(Unread::Untrusted(_)) => continue,
            Err(Unread::Failed(err)) => {
                out.problems.push(format!("{}: cannot read: {err}", root.root.display()));
                continue;
            }
        };
        out.repositories += 1;
        let mut removing = Vec::new();
        for planned in audits {
            if git.expired() {
                return None;
            }
            out.worktrees += 1;
            if prune::keeps(planned, &plan).is_empty() {
                out.removable += 1;
                out.bytes += planned.disk.as_ref().map_or(0, |disk| disk.bytes);
                removing.push(planned.entry.path.clone());
            }
        }
        match branches::gone(git, repo).and_then(|gone| branches::in_use(git, repo).map(|used| (gone, used))) {
            Ok((gone, used)) => {
                out.gone += gone.len();
                for branch in &gone {
                    if git.expired() {
                        return None;
                    }
                    if branches::reasons(git, repo, branch, &used, &removing).1.is_empty() {
                        out.deletable += 1;
                    }
                }
            }
            Err(err) => out.problems.push(format!("{}: branches not checked: {err}", repo.main.display())),
        }
    }
    (!git.expired()).then_some(out)
}
