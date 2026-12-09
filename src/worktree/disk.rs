//! A worktree's size on disk and its build-artifact directories.
//!
//! The walk counts allocated blocks, as `du` does, never follows a symbolic link, stays on the
//! worktree's filesystem, and counts a file with several hard links once. A directory named in
//! [`ARTIFACT_DIRS`] is measured whole and not searched for further artifact directories, so the
//! `node_modules` inside a `node_modules` is part of its parent's size. A walk given a deadline
//! opens no directory and reads no directory entry after it, and is then incomplete.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::Git;

/// Directory names measured as build artifacts.
pub const ARTIFACT_DIRS: [&str; 3] = ["target", "node_modules", ".venv"];

/// A build-artifact directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// Its path relative to the worktree.
    pub path: PathBuf,
    /// Its size on disk.
    pub bytes: u64,
}

/// A worktree's size on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    /// Bytes allocated to everything in the worktree on its filesystem.
    pub bytes: u64,
    /// Whether every directory and entry could be read; `false` makes `bytes` a lower bound.
    pub complete: bool,
    /// Its build-artifact directories, largest first.
    pub artifacts: Vec<Artifact>,
    /// Directories in it, relative to it, that hold another repository's `.git` or are another
    /// filesystem's mount point. Removing the worktree would delete what is in them.
    pub foreign: Vec<PathBuf>,
}

impl Disk {
    /// Walks the worktree at `root`.
    #[must_use]
    pub fn measure(root: &Path) -> Self {
        Self::measure_until(root, None)
    }

    /// Walks the worktree at `root`, stopping once `deadline` has passed.
    #[must_use]
    pub fn measure_until(root: &Path, deadline: Option<Instant>) -> Self {
        let Ok(meta) = fs::symlink_metadata(root) else {
            return Self { bytes: 0, complete: false, artifacts: Vec::new(), foreign: Vec::new() };
        };
        let mut walk = Walk { dev: meta.dev(), seen: HashSet::new(), complete: true, foreign: Vec::new(), deadline };
        let mut bytes = walk.allocated(&meta);
        let mut artifacts = Vec::new();
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            if walk.expired() {
                break;
            }
            for (name, meta) in walk.entries(&root.join(&rel)) {
                let child = rel.join(&name);
                if !walk.own(rel.as_os_str().is_empty(), &name, &meta, &root.join(&child)) {
                    continue;
                }
                if !meta.is_dir() {
                    bytes += walk.allocated(&meta);
                } else if ARTIFACT_DIRS.iter().any(|a| name == *a) {
                    let size = walk.tree(&root.join(&child), &meta);
                    bytes += size;
                    artifacts.push(Artifact { path: child, bytes: size });
                } else {
                    bytes += walk.allocated(&meta);
                    stack.push(child);
                }
            }
        }
        artifacts.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        let mut foreign: Vec<PathBuf> =
            walk.foreign.iter().map(|p| p.strip_prefix(root).unwrap_or(p).to_path_buf()).collect();
        foreign.sort();
        foreign.dedup();
        Self { bytes, complete: walk.complete, artifacts, foreign }
    }
}

fn bare(dir: &Path) -> bool {
    dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

struct Walk {
    dev: u64,
    seen: HashSet<(u64, u64)>,
    complete: bool,
    foreign: Vec<PathBuf>,
    deadline: Option<Instant>,
}

impl Walk {
    /// Whether the entry at `path` is walked. A `.git` other than the worktree's own, the one at
    /// its `top`, marks its directory as another repository, and so does a `HEAD` file beside
    /// `objects` and `refs` directories, a bare repository. A directory on another filesystem is
    /// not walked and is marked itself.
    fn own(&mut self, top: bool, name: &OsStr, meta: &Metadata, path: &Path) -> bool {
        let dir = path.parent().unwrap_or(path);
        if name == ".git" && !top {
            self.foreign.push(dir.to_path_buf());
        }
        if name == "HEAD" && !meta.is_dir() && dir.file_name() != Some(OsStr::new(".git")) && bare(dir) {
            self.foreign.push(dir.to_path_buf());
        }
        if meta.is_dir() && meta.dev() != self.dev {
            self.foreign.push(path.to_path_buf());
            return false;
        }
        true
    }

    /// Whether the deadline has passed, which leaves the walk incomplete.
    fn expired(&mut self) -> bool {
        let expired = self.deadline.is_some_and(|deadline| Instant::now() >= deadline);
        if expired {
            self.complete = false;
        }
        expired
    }

    fn entries(&mut self, dir: &Path) -> Vec<(OsString, Metadata)> {
        if self.expired() {
            return Vec::new();
        }
        let Ok(read) = fs::read_dir(dir) else {
            self.complete = false;
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in read {
            if self.expired() {
                return Vec::new();
            }
            match entry.and_then(|e| e.metadata().map(|meta| (e.file_name(), meta))) {
                Ok(found) => out.push(found),
                Err(_) => self.complete = false,
            }
        }
        out
    }

    fn allocated(&mut self, meta: &Metadata) -> u64 {
        if !meta.is_dir() && meta.nlink() > 1 && !self.seen.insert((meta.dev(), meta.ino())) {
            return 0;
        }
        meta.blocks().saturating_mul(512)
    }

    fn tree(&mut self, dir: &Path, meta: &Metadata) -> u64 {
        let mut bytes = self.allocated(meta);
        let mut stack = vec![dir.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if self.expired() {
                break;
            }
            for (name, meta) in self.entries(&dir) {
                if !self.own(false, &name, &meta, &dir.join(&name)) {
                    continue;
                }
                bytes += self.allocated(&meta);
                if meta.is_dir() {
                    stack.push(dir.join(name));
                }
            }
        }
        bytes
    }
}

/// The artifact directories, of `artifacts` in the worktree at `root`, that hold a tracked file.
///
/// # Errors
///
/// When `git ls-files` fails.
pub fn tracked_artifacts(git: &Git, root: &Path, artifacts: &[Artifact]) -> Result<HashSet<PathBuf>, String> {
    if artifacts.is_empty() {
        return Ok(HashSet::new());
    }
    let mut args: Vec<OsString> = ["ls-files", "-z", "--"].map(OsString::from).to_vec();
    for artifact in artifacts {
        let mut spec = OsString::from(":(literal)");
        spec.push(&artifact.path);
        args.push(spec);
    }
    let out = git.read(root, &args)?;
    let files: Vec<&Path> =
        out.split(|&b| b == 0).filter(|f| !f.is_empty()).map(|f| Path::new(OsStr::from_bytes(f))).collect();
    Ok(artifacts.iter().filter(|a| files.iter().any(|f| f.starts_with(&a.path))).map(|a| a.path.clone()).collect())
}
