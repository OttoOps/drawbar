//! Size-scoped `core.fsmonitor` injection.
//!
//! The shim prepends [`FLAGS`] to the real git's arguments only when the real git is at least
//! [`MIN_GIT`] and the repository qualifies under the `[fsmonitor]` settings. Nothing is written to
//! any git config file.
//!
//! Qualifying a repository spawns no process. It walks up from the working directory to a `.git`
//! directory or a `.git` file naming a linked worktree's git dir, then reads the 12-byte index
//! header for the tracked-file count. Anything it cannot read, parse or find means no injection, so
//! git always runs as the caller asked.
//!
//! The rules, in order:
//!
//! 1. Mode `never`, a real git older than [`MIN_GIT`], `--bare`, or a caller that sets
//!    `core.fsmonitor` itself (`-c`, `--config-env`, `GIT_CONFIG_PARAMETERS` or
//!    `GIT_CONFIG_KEY_<n>`): no injection.
//! 2. No repository found, or an index that is missing, unreadable or has a bad header: none.
//! 3. A repository covered by an `exclude` entry: none, whatever `include` says.
//! 4. A repository covered by an `include` entry, or mode `always`: injection.
//! 5. Mode `auto`: injection when the index holds at least `min_tracked_files` entries.
//!
//! An entry covers the repository whose working tree is that path or lies below it, compared
//! component by component without resolving symlinks. A linked worktree is also covered by an
//! entry that covers its main working tree.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use crate::config::{Fsmonitor, FsmonitorMode, open_regular};
use crate::resolve::GitVersion;

/// The oldest real git that gets the flags.
pub const MIN_GIT: GitVersion = GitVersion::new(2, 55, 0);
/// The arguments prepended to the caller's when a repository qualifies.
pub const FLAGS: [&str; 4] = ["-c", "core.fsmonitor=true", "-c", "core.untrackedCache=true"];
/// Size of the index header: signature, version and entry count.
pub const INDEX_HEADER_LEN: usize = 12;

const FSMONITOR_KEY: &str = "core.fsmonitor";
const MAX_LINK_FILE_BYTES: u64 = 4096;

/// Returns `args` with [`FLAGS`] prepended when this invocation qualifies, judged from the process
/// working directory and environment.
#[must_use]
pub fn inject(settings: &Fsmonitor, git: GitVersion, args: Vec<OsString>) -> Vec<OsString> {
    let cwd = std::env::current_dir().ok();
    inject_with(settings, git, args, cwd.as_deref(), |name| std::env::var_os(name))
}

/// [`inject`] with the working directory and environment supplied.
#[must_use]
pub fn inject_with(
    settings: &Fsmonitor,
    git: GitVersion,
    args: Vec<OsString>,
    cwd: Option<&Path>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Vec<OsString> {
    if !qualifies(settings, git, &args, cwd, var) {
        return args;
    }
    FLAGS.iter().map(OsString::from).chain(args).collect()
}

/// Whether [`FLAGS`] go in front of `args`.
#[must_use]
pub fn qualifies(
    settings: &Fsmonitor,
    git: GitVersion,
    args: &[OsString],
    cwd: Option<&Path>,
    var: impl Fn(&str) -> Option<OsString>,
) -> bool {
    decide(settings, git, args, cwd, var) == Decision::Judged(Judgment::Qualifies)
}

/// Why an invocation does or does not get [`FLAGS`]: the first rule that settles it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Mode `never`.
    Never,
    /// The real git is older than [`MIN_GIT`].
    OldGit,
    /// The caller passed `--bare`.
    Bare,
    /// The caller sets `core.fsmonitor` through `-c`, `--config-env` or the environment.
    CallerSets,
    /// No repository found from the working directory.
    NoRepo,
    /// A repository was found and judged.
    Judged(Judgment),
}

/// Applies rules 1 to 5 in order: see the module docs.
#[must_use]
pub fn decide(
    settings: &Fsmonitor,
    git: GitVersion,
    args: &[OsString],
    cwd: Option<&Path>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Decision {
    if settings.mode == FsmonitorMode::Never {
        return Decision::Never;
    }
    if git < MIN_GIT {
        return Decision::OldGit;
    }
    let globals = Globals::parse(args);
    if globals.bare {
        return Decision::Bare;
    }
    if globals.sets_fsmonitor || env_sets_fsmonitor(&var) {
        return Decision::CallerSets;
    }
    match cwd.and_then(|cwd| Repo::find(&globals, cwd, &var)) {
        Some(repo) => Decision::Judged(judge(settings, &repo)),
        None => Decision::NoRepo,
    }
}

/// How rules 1 to 5 judge a repository once it is found, leaving out the checks on the git version
/// and the caller's arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judgment {
    /// Mode `never`.
    Never,
    /// An `exclude` entry covers the repository.
    Excluded,
    /// The index is missing, unreadable or has a bad header.
    NoIndex,
    /// Mode `auto`, no `include` entry, and fewer than `min_tracked_files` index entries.
    BelowThreshold {
        /// The index entry count.
        count: u32,
    },
    /// The repository gets the flags.
    Qualifies,
}

/// Judges `repo` under `settings`: see the module docs.
#[must_use]
pub fn judge(settings: &Fsmonitor, repo: &Repo) -> Judgment {
    if settings.mode == FsmonitorMode::Never {
        return Judgment::Never;
    }
    if repo.covered_by(&settings.exclude) {
        return Judgment::Excluded;
    }
    let Some(count) = entry_count(&repo.index) else {
        return Judgment::NoIndex;
    };
    if settings.mode == FsmonitorMode::Always
        || repo.covered_by(&settings.include)
        || u64::from(count) >= settings.min_tracked_files
    {
        Judgment::Qualifies
    } else {
        Judgment::BelowThreshold { count }
    }
}

/// The git options before the subcommand that bear on where the repository is.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Globals {
    /// Each `-C <path>` in order.
    pub chdirs: Vec<PathBuf>,
    /// The last `--git-dir`.
    pub git_dir: Option<PathBuf>,
    /// The last `--work-tree`.
    pub work_tree: Option<PathBuf>,
    /// `--bare` was given.
    pub bare: bool,
    /// A `-c` or `--config-env` sets `core.fsmonitor`.
    pub sets_fsmonitor: bool,
}

impl Globals {
    /// Reads the options before the first argument that is not an option.
    #[must_use]
    pub fn parse(args: &[OsString]) -> Self {
        let mut out = Self::default();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let bytes = arg.as_bytes();
            if !bytes.starts_with(b"-") {
                break;
            }
            let (name, inline) = match bytes.iter().position(|&b| b == b'=') {
                Some(at) if bytes.starts_with(b"--") => (&bytes[..at], Some(&bytes[at + 1..])),
                _ => (bytes, None),
            };
            let takes_value = matches!(
                name,
                b"-C"
                    | b"-c"
                    | b"--git-dir"
                    | b"--work-tree"
                    | b"--config-env"
                    | b"--namespace"
                    | b"--super-prefix"
                    | b"--attr-source"
            );
            let value = match inline {
                Some(value) => Some(value),
                None if takes_value => iter.next().map(|v| v.as_bytes()),
                None => None,
            };
            let path = || value.map(|v| PathBuf::from(OsStr::from_bytes(v)));
            match name {
                b"-C" => out.chdirs.extend(path().filter(|p| !p.as_os_str().is_empty())),
                b"--git-dir" => out.git_dir = path(),
                b"--work-tree" => out.work_tree = path(),
                b"--bare" => out.bare = true,
                b"-c" | b"--config-env" => out.sets_fsmonitor |= value.is_some_and(names_fsmonitor),
                _ => {}
            }
        }
        out
    }
}

fn names_fsmonitor(assignment: &[u8]) -> bool {
    let key = assignment.split(|&b| b == b'=').next().unwrap_or_default();
    key.eq_ignore_ascii_case(FSMONITOR_KEY.as_bytes())
}

fn env_sets_fsmonitor(var: &impl Fn(&str) -> Option<OsString>) -> bool {
    let quoted = |text: &[u8]| {
        let lower = text.to_ascii_lowercase();
        lower.windows(16).any(|w| w == b"'core.fsmonitor'" || w == b"'core.fsmonitor=")
    };
    if var("GIT_CONFIG_PARAMETERS").is_some_and(|p| quoted(p.as_bytes())) {
        return true;
    }
    let count = var("GIT_CONFIG_COUNT").and_then(|c| c.to_str()?.trim().parse::<u32>().ok()).unwrap_or(0);
    (0..count).map_while(|n| var(&format!("GIT_CONFIG_KEY_{n}"))).any(|key| names_fsmonitor(key.as_bytes()))
}

/// Where a repository's working tree, git dir and index are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The working tree's top level.
    pub work_tree: PathBuf,
    /// The git dir: `.git`, a linked worktree's admin dir, or `GIT_DIR`.
    pub git_dir: PathBuf,
    /// The index file: `GIT_INDEX_FILE` relative to the working tree, else `index` in the git dir.
    pub index: PathBuf,
}

impl Repo {
    /// Finds the repository git would use from `cwd`, honoring `-C`, `--git-dir`, `--work-tree`,
    /// `GIT_DIR`, `GIT_WORK_TREE` and `GIT_INDEX_FILE`.
    #[must_use]
    pub fn find(globals: &Globals, cwd: &Path, var: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let start = globals.chdirs.iter().fold(cwd.to_path_buf(), |dir, step| dir.join(step));
        let start = if globals.chdirs.is_empty() { start } else { std::fs::canonicalize(start).ok()? };
        let env_path = |name: &str, base: &Path| var(name).filter(|v| !v.is_empty()).map(|v| normalize(&base.join(v)));
        let explicit =
            globals.git_dir.as_ref().map(|d| normalize(&start.join(d))).or_else(|| env_path("GIT_DIR", &start));
        let (work_tree, git_dir) = match explicit {
            Some(git_dir) => (start.clone(), follow_gitfile(git_dir)?),
            None => discover(&start)?,
        };
        let work_tree = globals
            .work_tree
            .as_ref()
            .map(|w| normalize(&start.join(w)))
            .or_else(|| env_path("GIT_WORK_TREE", &start))
            .unwrap_or(work_tree);
        let index = env_path("GIT_INDEX_FILE", &work_tree).unwrap_or_else(|| git_dir.join("index"));
        Some(Self { work_tree, git_dir, index })
    }

    /// The main working tree of a linked worktree, from the git dir's `commondir` file.
    #[must_use]
    pub fn main_work_tree(&self) -> Option<PathBuf> {
        let common = common_dir_from_file(&self.git_dir)?;
        (common.file_name()? == ".git").then(|| common.parent().map(Path::to_path_buf)).flatten()
    }

    /// Whether any entry covers this repository: see the module docs.
    #[must_use]
    pub fn covered_by(&self, entries: &[PathBuf]) -> bool {
        if entries.is_empty() {
            return false;
        }
        let covers = |tree: &Path| entries.iter().any(|entry| tree.starts_with(normalize(entry)));
        covers(&self.work_tree) || self.main_work_tree().is_some_and(|main| covers(&main))
    }
}

fn discover(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let dir = start.ancestors().find(|dir| dir.join(".git").exists())?;
    Some((dir.to_path_buf(), follow_gitfile(dir.join(".git"))?))
}

pub(crate) fn follow_gitfile(path: PathBuf) -> Option<PathBuf> {
    if std::fs::metadata(&path).map_or(true, |meta| meta.is_dir()) {
        return Some(path);
    }
    let bytes = read_small_bytes(&path)?;
    let target = bytes.strip_prefix(b"gitdir:")?.trim_ascii();
    let parent = path.parent()?;
    (!target.is_empty()).then(|| normalize(&parent.join(OsStr::from_bytes(target))))
}

/// The common directory that the `commondir` file in `git_dir` names, read as bytes so a path
/// that is not UTF-8 still resolves, or `None` when there is no such file.
pub(crate) fn common_dir_from_file(git_dir: &Path) -> Option<PathBuf> {
    let bytes = read_small_bytes(&git_dir.join("commondir"))?;
    let end = bytes.iter().rposition(|b| !matches!(b, b'\n' | b'\r')).map_or(0, |last| last + 1);
    Some(normalize(&git_dir.join(OsStr::from_bytes(&bytes[..end]))))
}

#[cfg(target_os = "linux")]
pub(crate) fn read_small(path: &Path) -> Option<String> {
    String::from_utf8(read_small_bytes(path)?).ok()
}

fn read_small_bytes(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path).ok()?.take(MAX_LINK_FILE_BYTES).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The index's entry count, or `None` when it is missing, unreadable or has a bad header.
#[must_use]
pub fn entry_count(index: &Path) -> Option<u32> {
    let mut header = [0; INDEX_HEADER_LEN];
    open_regular(index).ok()?.read_exact(&mut header).ok()?;
    parse_header(&header)
}

/// The entry count from an index header: `DIRC`, a version from 2 to 4, then the count, all
/// big-endian.
#[must_use]
pub fn parse_header(header: &[u8; INDEX_HEADER_LEN]) -> Option<u32> {
    let word = |at: usize| u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    (&header[..4] == b"DIRC" && (2..=4).contains(&word(4))).then(|| word(8))
}

/// Resolves `.` and `..` lexically, as git does for paths it is handed.
#[must_use]
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push(part);
                }
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests;
