//! `drawbar gc-daemons`: list the user's `git fsmonitor--daemon` processes and stop the ones that
//! are orphaned or that the `[fsmonitor]` settings no longer qualify.
//!
//! A daemon runs with `$HOME` as its working directory, so `/proc/<pid>/cwd` does not name its
//! repository. Its listening socket does: git binds `<git dir>/fsmonitor--daemon.ipc`, and
//! `/proc/<pid>/net/unix` keeps that path even after the directory is gone. When the path is too
//! long for a socket address, git binds the bare name from inside the git dir instead, and the
//! repository is found from `GIT_DIR`, or from `PWD` the way git discovers it, in the daemon's
//! environment. The inotify watch with descriptor 1 in `/proc/<pid>/fdinfo` is the working tree
//! root, so its device and inode confirm a working tree found that way or named by `GIT_WORK_TREE`,
//! and tell a
//! working tree that was moved or replaced from the one the daemon watches.
//!
//! Each daemon gets one verdict:
//!
//! - `orphaned`: its git dir or working tree is gone, or the working tree path now holds another
//!   directory.
//! - `excluded`: an `exclude` entry covers its repository, or `mode` is `never`.
//! - `below-threshold`: `auto` mode, no `include` entry, and fewer index entries than
//!   `min_tracked_files`.
//! - `idle`: the shim's rules still qualify the repository, but its git dir has seen no git
//!   activity for `idle_hours`. The next git command there that wants `fsmonitor` starts a new
//!   daemon.
//! - `kept`: the shim's rules still qualify the repository, or its index cannot be read, and it
//!   saw git activity within `idle_hours`, `idle_hours` is `0`, or its git dir cannot be read.
//! - `unknown`: its repository cannot be told; it is never stopped.
//!
//! Git activity is the newest modification time of the daemon's own git dir, its `index`, its
//! `HEAD`, and its [`COOKIE_DIR`]. Every query a daemon answers creates and removes a cookie file in
//! the cookie dir, read-only `--no-optional-locks` queries included, and every command that writes
//! the index or moves `HEAD` renames a lock file into the git dir, so each one moves one of those
//! modification times.
//!
//! The verdicts come from [`fsmonitor::judge`], the rules the shim applies. A daemon in a repository
//! that still exists is stopped with `git fsmonitor--daemon stop` run by the resolved real git. An
//! orphaned daemon, or one still running after that, gets `SIGTERM` through a pidfd, sent only after
//! the PID is checked again for the same owner, command line and start time.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant, SystemTime};

use crate::args;
use crate::config::{self, Fsmonitor, Location};
use crate::fsmonitor::{self, Globals, Judgment, MIN_GIT, Repo};
use crate::resolve::{self, RealGit};
use crate::shim;

/// The socket name a daemon binds in the git dir it serves.
pub const IPC_NAME: &str = "fsmonitor--daemon.ipc";
/// The directory below the git dir where a daemon creates and removes a cookie file for each query.
pub const COOKIE_DIR: &str = "fsmonitor--daemon/cookies";
/// Exit status when a daemon could not be stopped, `/proc` could not be read, or the config file
/// was ignored.
pub const FAILED: u8 = 1;
/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;
/// How long `git fsmonitor--daemon stop` may run.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a stopped daemon has to exit.
pub const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// The subcommand's help text.
pub const USAGE: &str = "\
Usage: drawbar gc-daemons [--dry-run] [<path>...]

Lists your running `git fsmonitor--daemon` processes, one line each, and stops
the ones that are orphaned, excluded, below the tracked-file threshold, or idle
for fsmonitor.idle_hours.

Options:
  -n, --dry-run   List the daemons and stop nothing
  -h, --help      Print this help message
  <path>...       Only daemons whose repository lies at or below one of these paths

Exit status: 0 when nothing failed; 1 when a daemon could not be stopped,
/proc could not be read, or the config file was ignored; 2 for a bad argument.";

const ENV_KEYS: [&str; 3] = ["GIT_DIR", "GIT_WORK_TREE", "PWD"];
const POLL: Duration = Duration::from_millis(20);

/// Runs `drawbar gc-daemons` with the arguments after the subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar gc-daemons --help`)");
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
    })
    .fsmonitor;
    if ignored && !options.dry_run {
        eprintln!("drawbar: gc-daemons stops nothing while the config file is ignored");
    }
    let (proc, daemons) = match Proc::system().and_then(|proc| proc.daemons().map(|daemons| (proc, daemons))) {
        Ok(found) => found,
        Err(err) => {
            eprintln!("drawbar: cannot read /proc: {err}");
            return ExitCode::from(FAILED);
        }
    };
    let mut git = Lazy::default();
    let mut failed = ignored;
    let now = SystemTime::now();
    for daemon in daemons {
        let place = locate(&daemon);
        if !options.covers(&place) {
            continue;
        }
        let verdict = classify(&settings, &place, now);
        let outcome = if !verdict.stops() {
            Outcome::LeftRunning
        } else if options.dry_run || ignored {
            Outcome::WouldStop
        } else {
            stop(&proc, git.get(), &daemon, &place)
        };
        failed |= matches!(outcome, Outcome::Failed(_));
        println!("{}", line(daemon.pid, &place, verdict, &outcome));
    }
    ExitCode::from(if failed { FAILED } else { 0 })
}

#[derive(Default)]
struct Lazy(Option<Option<RealGit>>);

impl Lazy {
    fn get(&mut self) -> Option<&RealGit> {
        self.0
            .get_or_insert_with(|| {
                resolve::resolve()
                    .inspect_err(|err| {
                        eprintln!("drawbar: {}; stopping daemons with SIGTERM", shim::diagnostic(err));
                    })
                    .ok()
            })
            .as_ref()
    }
}

/// Parsed `gc-daemons` arguments.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--help`.
    pub help: bool,
    /// The paths that scope the run, made absolute and normalized.
    pub paths: Vec<PathBuf>,
}

impl Options {
    /// Parses the arguments after the subcommand.
    ///
    /// # Errors
    ///
    /// A message naming an unknown option or an empty path.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let cwd = std::env::current_dir().unwrap_or_default();
        let mut out = Self::default();
        let mut options = true;
        for arg in args {
            match arg.to_str() {
                Some("--") if options => options = false,
                Some("-n" | "--dry-run") if options => out.dry_run = true,
                Some("-h" | "--help") if options => out.help = true,
                Some(flag) if options && flag.starts_with('-') => return Err(format!("unknown option '{flag}'")),
                _ if arg.is_empty() => return Err("empty path".to_owned()),
                _ => out.paths.push(fsmonitor::normalize(&cwd.join(arg))),
            }
        }
        Ok(out)
    }

    /// Whether the run covers a daemon at `place`: every daemon when no path was given, otherwise
    /// one whose repository lies at or below a given path.
    #[must_use]
    pub fn covers(&self, place: &Place) -> bool {
        if self.paths.is_empty() {
            return true;
        }
        place.path().is_some_and(|path| self.paths.iter().any(|p| path.starts_with(p)))
    }
}

/// A directory's device and inode, as `stat` reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    /// `st_dev`.
    pub dev: u64,
    /// `st_ino`.
    pub ino: u64,
}

/// The inode of every btrfs subvolume root.
pub const BTRFS_SUBVOLUME_ROOT_INO: u64 = 256;

impl FileId {
    /// The id of the directory at `path`.
    ///
    /// # Errors
    ///
    /// The `stat` error, or [`io::ErrorKind::NotADirectory`] when `path` is not a directory.
    pub fn of_dir(path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(path)?;
        if !meta.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self { dev: meta.dev(), ino: meta.ino() })
    }

    /// Whether this directory is the one `watch` names: `Some(true)` or `Some(false)` when that can
    /// be told, `None` when it cannot. On a btrfs subvolume `stat` reports another device than
    /// fdinfo does, so the same inode on another device still matches, except the inode every
    /// subvolume root shares.
    #[must_use]
    pub fn matches(self, watch: Self) -> Option<bool> {
        match (self.ino == watch.ino, self.dev == watch.dev) {
            (false, _) => Some(false),
            (true, true) => Some(true),
            (true, false) => (self.ino != BTRFS_SUBVOLUME_ROOT_INO).then_some(true),
        }
    }
}

/// One running daemon, as read from `/proc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    /// Its PID.
    pub pid: u32,
    /// Its start time in clock ticks after boot, which tells a reused PID apart.
    pub start: u64,
    /// The path its listening socket was bound to: absolute, or the bare [`IPC_NAME`] when git bound
    /// it from inside the git dir.
    pub socket: Option<PathBuf>,
    /// The working tree root it watches: its inotify watch with descriptor 1, when that watch still
    /// exists.
    pub root: Option<FileId>,
    /// `GIT_DIR`, `GIT_WORK_TREE` and `PWD` from its environment, when set and not empty.
    pub env: Vec<(String, OsString)>,
}

impl Daemon {
    fn var(&self, name: &str) -> Option<OsString> {
        self.env.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    }
}

/// A `/proc` tree and the user whose processes count.
#[derive(Debug, Clone)]
pub struct Proc {
    root: PathBuf,
    uid: u32,
}

impl Proc {
    /// A `/proc` tree at `root`, keeping processes whose real and effective uid are `uid`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, uid: u32) -> Self {
        Self { root: root.into(), uid }
    }

    /// The system `/proc` and the current user.
    ///
    /// # Errors
    ///
    /// The error from reading `/proc/self`.
    pub fn system() -> io::Result<Self> {
        Self::at("/proc")
    }

    /// The `/proc` tree at `root` and the user who owns its `self` entry.
    ///
    /// # Errors
    ///
    /// The error from reading `<root>/self`.
    pub fn at(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        let uid = fs::metadata(root.join("self"))?.uid();
        Ok(Self::new(root, uid))
    }

    /// The PIDs of the user's processes, ordered.
    ///
    /// # Errors
    ///
    /// The error from listing the `/proc` root.
    pub fn pids(&self) -> io::Result<Vec<u32>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let Some(pid) = entry?.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else { continue };
            let status = fs::read(self.root.join(pid.to_string()).join("status")).unwrap_or_default();
            if owner_matches(&status, self.uid) {
                out.push(pid);
            }
        }
        out.sort_unstable();
        Ok(out)
    }

    /// The resident set size of `pid` in KiB, from `VmRSS` in its `status`.
    #[must_use]
    pub fn rss_kib(&self, pid: u32) -> Option<u64> {
        let status = fs::read(self.root.join(pid.to_string()).join("status")).ok()?;
        let line = status.split(|&b| b == b'\n').find_map(|line| line.strip_prefix(b"VmRSS:"))?;
        line.split(u8::is_ascii_whitespace).find(|f| !f.is_empty()).and_then(parse_ascii)
    }

    /// The inotify watches `pid` holds, counted from the fdinfo of its inotify descriptors.
    #[must_use]
    pub fn inotify_watches(&self, pid: u32) -> u64 {
        let dir = self.root.join(pid.to_string());
        let (_, inotify) = descriptors(&dir.join("fd"));
        let count = |fd: &OsString| {
            let info = fs::read(dir.join("fdinfo").join(fd)).unwrap_or_default();
            info.split(|&b| b == b'\n').filter(|line| line.starts_with(b"inotify wd:")).count() as u64
        };
        inotify.iter().map(count).sum()
    }

    /// The user's daemons, ordered by PID.
    ///
    /// # Errors
    ///
    /// The error from listing the `/proc` root.
    pub fn daemons(&self) -> io::Result<Vec<Daemon>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let pid = entry?.file_name().to_str().and_then(|name| name.parse::<u32>().ok());
            out.extend(pid.and_then(|pid| self.daemon(pid)));
        }
        out.sort_by_key(|daemon| daemon.pid);
        Ok(out)
    }

    /// The daemon at `pid`, when it is one of the user's.
    #[must_use]
    pub fn daemon(&self, pid: u32) -> Option<Daemon> {
        let start = self.identity(pid)?;
        let dir = self.root.join(pid.to_string());
        let (sockets, inotify) = descriptors(&dir.join("fd"));
        let socket = listening_socket(&fs::read(dir.join("net/unix")).unwrap_or_default(), &sockets);
        let root = inotify.iter().find_map(|fd| root_watch(&fs::read(dir.join("fdinfo").join(fd)).ok()?));
        let env = environ(&fs::read(dir.join("environ")).unwrap_or_default());
        Some(Daemon { pid, start, socket, root, env })
    }

    /// Whether `daemon.pid` still names the same daemon: same owner, a daemon command line, and the
    /// same start time.
    #[must_use]
    pub fn is_same(&self, daemon: &Daemon) -> bool {
        self.identity(daemon.pid) == Some(daemon.start)
    }

    fn identity(&self, pid: u32) -> Option<u64> {
        let dir = self.root.join(pid.to_string());
        let owned = owner_matches(&fs::read(dir.join("status")).ok()?, self.uid);
        (owned && is_daemon(&fs::read(dir.join("cmdline")).ok()?)).then_some(())?;
        start_time(&fs::read(dir.join("stat")).ok()?)
    }
}

fn descriptors(fd_dir: &Path) -> (Vec<u64>, Vec<OsString>) {
    let (mut sockets, mut inotify) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(fd_dir).into_iter().flatten().flatten() {
        let Ok(target) = fs::read_link(entry.path()) else { continue };
        let target = target.as_os_str().as_bytes();
        if target == b"anon_inode:inotify" {
            inotify.push(entry.file_name());
        } else if let Some(inode) = target.strip_prefix(b"socket:[").and_then(|t| t.strip_suffix(b"]")) {
            sockets.extend(parse_ascii::<u64>(inode));
        }
    }
    (sockets, inotify)
}

fn owner_matches(status: &[u8], uid: u32) -> bool {
    let Some(line) = status.split(|&b| b == b'\n').find_map(|line| line.strip_prefix(b"Uid:")) else {
        return false;
    };
    let ids: Vec<Option<u32>> =
        line.split(u8::is_ascii_whitespace).filter(|f| !f.is_empty()).take(2).map(parse_ascii).collect();
    ids.len() == 2 && ids.iter().all(|id| *id == Some(uid))
}

fn is_daemon(cmdline: &[u8]) -> bool {
    let mut args = cmdline.split(|&b| b == 0);
    let is_git =
        args.next().is_some_and(|argv0| Path::new(OsStr::from_bytes(argv0)).file_name() == Some("git".as_ref()));
    let rest: Vec<OsString> = args.map(|arg| OsStr::from_bytes(arg).to_os_string()).collect();
    let action = |at: usize| rest.get(at + 1).is_some_and(|arg| arg == "run");
    is_git && args::parse(&rest).subcommand.is_some_and(|(at, name)| name == "fsmonitor--daemon" && action(at))
}

pub(crate) fn start_time(stat: &[u8]) -> Option<u64> {
    let after_comm = &stat[stat.iter().rposition(|&b| b == b')')? + 1..];
    after_comm.split(u8::is_ascii_whitespace).filter(|f| !f.is_empty()).nth(19).and_then(parse_ascii)
}

fn parse_ascii<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// The [`IPC_NAME`] socket among `inodes`, from the text of `/proc/<pid>/net/unix`.
fn listening_socket(table: &[u8], inodes: &[u64]) -> Option<PathBuf> {
    table.split(|&b| b == b'\n').skip(1).find_map(|line| {
        let mut rest = line;
        let mut fields = [&b""[..]; 7];
        for field in &mut fields {
            rest = trim_start(rest);
            let end = rest.iter().position(|&b| b == b' ').unwrap_or(rest.len());
            (*field, rest) = rest.split_at(end);
        }
        let inode: u64 = parse_ascii(fields[6])?;
        let path = Path::new(OsStr::from_bytes(rest.strip_prefix(b" ")?));
        (inodes.contains(&inode) && path.file_name() == Some(IPC_NAME.as_ref())).then(|| path.to_path_buf())
    })
}

fn trim_start(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|&b| b != b' ').unwrap_or(bytes.len());
    &bytes[start..]
}

/// The inotify watch with descriptor 1, the first one a daemon adds: its working tree root.
fn root_watch(fdinfo: &[u8]) -> Option<FileId> {
    let line = fdinfo.split(|&b| b == b'\n').find(|line| line.starts_with(b"inotify wd:1 "))?;
    let field = |name: &[u8]| {
        let value = line.split(|&b| b == b' ').find_map(|f| f.strip_prefix(name))?;
        u64::from_str_radix(std::str::from_utf8(value).ok()?, 16).ok()
    };
    Some(FileId { dev: user_dev(field(b"sdev:")?), ino: field(b"ino:")? })
}

/// Converts a kernel `dev_t`, as fdinfo prints it, to the encoding `stat` returns.
fn user_dev(kernel: u64) -> u64 {
    let (major, minor) = (kernel >> 20, kernel & 0xf_ffff);
    ((major & !0xfff) << 32) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12) | (minor & 0xff)
}

fn environ(bytes: &[u8]) -> Vec<(String, OsString)> {
    bytes
        .split(|&b| b == 0)
        .filter_map(|entry| {
            let at = entry.iter().position(|&b| b == b'=')?;
            let (key, value) = (std::str::from_utf8(&entry[..at]).ok()?, &entry[at + 1..]);
            (ENV_KEYS.contains(&key) && !value.is_empty())
                .then(|| (key.to_owned(), OsStr::from_bytes(value).to_owned()))
        })
        .collect()
}

/// Why a daemon's repository counts as gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gone {
    /// The git dir its socket names no longer exists.
    GitDir,
    /// Its working tree no longer exists.
    WorkTree,
    /// Its working tree path holds a directory other than the one it watches.
    Replaced,
}

/// Where a daemon's repository is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The repository it serves.
    Repo(Repo),
    /// The path that is gone, and how.
    Gone {
        /// The git dir or working tree path.
        path: PathBuf,
        /// What is gone.
        why: Gone,
    },
    /// Its repository cannot be told.
    Unknown,
}

impl Place {
    /// The path a line names: the working tree, or the path that is gone.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Repo(repo) => Some(&repo.work_tree),
            Self::Gone { path, .. } => Some(path),
            Self::Unknown => None,
        }
    }
}

/// Finds the repository `daemon` serves: see the module docs.
#[must_use]
pub fn locate(daemon: &Daemon) -> Place {
    let from_socket =
        daemon.socket.as_deref().filter(|s| s.is_absolute()).and_then(Path::parent).map(Path::to_path_buf);
    let from_env = daemon.var("GIT_DIR").map(PathBuf::from).filter(|p| p.is_absolute());
    match (from_socket, from_env) {
        (Some(git_dir), _) => locate_git_dir(daemon, fsmonitor::normalize(&git_dir), true),
        (None, Some(git_dir)) if daemon.root.is_some() => locate_git_dir(daemon, fsmonitor::normalize(&git_dir), false),
        (None, Some(_)) => Place::Unknown,
        (None, None) => discover(daemon),
    }
}

fn locate_git_dir(daemon: &Daemon, git_dir: PathBuf, from_socket: bool) -> Place {
    if FileId::of_dir(&git_dir).is_err_and(|err| gone(&err)) {
        return if from_socket { Place::Gone { path: git_dir, why: Gone::GitDir } } else { Place::Unknown };
    }
    let env_work_tree = daemon.var("GIT_WORK_TREE").map(PathBuf::from).filter(|p| p.is_absolute());
    if let (Some(work_tree), Some(root)) = (env_work_tree.map(|w| fsmonitor::normalize(&w)), daemon.root) {
        if FileId::of_dir(&work_tree).is_ok_and(|id| id.matches(root) == Some(true)) {
            return Place::Repo(Repo { index: git_dir.join("index"), work_tree, git_dir });
        }
    }
    let (work_tree, from_git_dir) = match linked_work_tree(&git_dir) {
        Some(work_tree) => (work_tree, true),
        None if git_dir.file_name() == Some(".git".as_ref()) => match git_dir.parent() {
            Some(parent) => (parent.to_path_buf(), true),
            None => return Place::Unknown,
        },
        None => match daemon.var("GIT_WORK_TREE").map(PathBuf::from).filter(|p| p.is_absolute()) {
            Some(work_tree) => (fsmonitor::normalize(&work_tree), false),
            None => return Place::Unknown,
        },
    };
    let id = match FileId::of_dir(&work_tree) {
        Ok(id) => id,
        Err(err) if gone(&err) && from_socket => return Place::Gone { path: work_tree, why: Gone::WorkTree },
        Err(_) => return Place::Unknown,
    };
    match daemon.root.map(|root| id.matches(root)) {
        Some(Some(false)) if from_git_dir && from_socket => Place::Gone { path: work_tree, why: Gone::Replaced },
        Some(Some(false) | None) => Place::Unknown,
        Some(Some(true)) | None => Place::Repo(Repo { index: git_dir.join("index"), work_tree, git_dir }),
    }
}

fn gone(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// The working tree a linked worktree's git dir names in its `gitdir` file.
fn linked_work_tree(git_dir: &Path) -> Option<PathBuf> {
    let text = fsmonitor::read_small(&git_dir.join("gitdir"))?;
    let dot_git = text.trim_end_matches(['\n', '\r']);
    (!dot_git.is_empty()).then(|| fsmonitor::normalize(&git_dir.join(dot_git)).parent().map(Path::to_path_buf))?
}

fn discover(daemon: &Daemon) -> Place {
    let (Some(root), Some(pwd)) = (daemon.root, daemon.var("PWD").map(PathBuf::from).filter(|p| p.is_absolute()))
    else {
        return Place::Unknown;
    };
    let var = |name: &str| if name == "PWD" { None } else { daemon.var(name) };
    match Repo::find(&Globals::default(), &pwd, var) {
        Some(repo) if FileId::of_dir(&repo.work_tree).is_ok_and(|id| id.matches(root) == Some(true)) => {
            Place::Repo(Repo { index: repo.git_dir.join("index"), ..repo })
        }
        _ => Place::Unknown,
    }
}

/// What to do with a daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Its repository is gone.
    Orphaned(Gone),
    /// An `exclude` entry covers its repository, or `mode` is `never` when `by_mode` is set.
    Excluded {
        /// `mode` is `never`.
        by_mode: bool,
    },
    /// `auto` mode, no `include` entry, and fewer than `min` index entries.
    BelowThreshold {
        /// The index entry count.
        count: u32,
        /// `min_tracked_files`.
        min: u64,
    },
    /// The repository qualifies, but has seen no git activity for `hours`, at least `limit`.
    Idle {
        /// Whole hours since the last git activity.
        hours: u64,
        /// `idle_hours`.
        limit: u64,
    },
    /// The repository still qualifies, or its index cannot be read.
    Kept,
    /// Its repository cannot be told.
    Unknown,
}

impl Verdict {
    /// Whether the daemon is stopped.
    #[must_use]
    pub fn stops(self) -> bool {
        matches!(self, Self::Orphaned(_) | Self::Excluded { .. } | Self::BelowThreshold { .. } | Self::Idle { .. })
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Orphaned(_) => "orphaned",
            Self::Excluded { .. } => "excluded",
            Self::BelowThreshold { .. } => "below-threshold",
            Self::Idle { .. } => "idle",
            Self::Kept => "kept",
            Self::Unknown => "unknown",
        })
    }
}

/// Judges the daemon at `place` with the shim's rules, and its git activity against `now`.
#[must_use]
pub fn classify(settings: &Fsmonitor, place: &Place, now: SystemTime) -> Verdict {
    match place {
        Place::Unknown => Verdict::Unknown,
        Place::Gone { why, .. } => Verdict::Orphaned(*why),
        Place::Repo(repo) => match fsmonitor::judge(settings, repo) {
            Judgment::Never => Verdict::Excluded { by_mode: true },
            Judgment::Excluded => Verdict::Excluded { by_mode: false },
            Judgment::BelowThreshold { count } => Verdict::BelowThreshold { count, min: settings.min_tracked_files },
            Judgment::NoIndex | Judgment::Qualifies => idle(settings.idle_hours, &repo.git_dir, now),
        },
    }
}

/// [`Verdict::Idle`] when `git_dir` has seen no git activity for `limit` hours before `now`,
/// otherwise [`Verdict::Kept`]. A `limit` of `0`, an unreadable git dir, or activity after `now`
/// keeps the daemon.
fn idle(limit: u64, git_dir: &Path, now: SystemTime) -> Verdict {
    let Some(last) = last_activity(git_dir).filter(|_| limit > 0) else { return Verdict::Kept };
    let Ok(quiet) = now.duration_since(last) else { return Verdict::Kept };
    let hours = quiet.as_secs() / 3600;
    if hours >= limit { Verdict::Idle { hours, limit } } else { Verdict::Kept }
}

/// The newest modification time among `git_dir`, its `index`, its `HEAD` and its [`COOKIE_DIR`]: see
/// the module docs.
#[must_use]
pub fn last_activity(git_dir: &Path) -> Option<SystemTime> {
    [git_dir.to_path_buf(), git_dir.join("index"), git_dir.join("HEAD"), git_dir.join(COOKIE_DIR)]
        .iter()
        .filter_map(|path| fs::metadata(path).and_then(|meta| meta.modified()).ok())
        .max()
}

/// What happened to a daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Not stopped, by its verdict.
    LeftRunning,
    /// `--dry-run`, or the config file was ignored.
    WouldStop,
    /// `git fsmonitor--daemon stop` stopped it.
    Stopped,
    /// `SIGTERM` stopped it.
    Signaled,
    /// It exited, or its PID changed hands, before drawbar acted.
    AlreadyGone,
    /// It could not be stopped, and why.
    Failed(String),
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LeftRunning => f.write_str("left running"),
            Self::WouldStop => f.write_str("would stop"),
            Self::Stopped => f.write_str("stopped"),
            Self::Signaled => f.write_str("stopped with SIGTERM"),
            Self::AlreadyGone => f.write_str("already exited"),
            Self::Failed(why) => write!(f, "not stopped: {why}"),
        }
    }
}

/// The one output line for a daemon: PID, verdict, path, detail, and outcome.
#[must_use]
pub fn line(pid: u32, place: &Place, verdict: Verdict, outcome: &Outcome) -> String {
    let path = place.path().map_or_else(|| "-".to_owned(), |p| p.display().to_string());
    let detail = match verdict {
        Verdict::Orphaned(Gone::GitDir) => " (git dir is gone)".to_owned(),
        Verdict::Orphaned(Gone::WorkTree) => " (working tree is gone)".to_owned(),
        Verdict::Orphaned(Gone::Replaced) => " (working tree now holds another directory)".to_owned(),
        Verdict::Excluded { by_mode: true } => " (fsmonitor.mode is never)".to_owned(),
        Verdict::Excluded { by_mode: false } => " (fsmonitor.exclude)".to_owned(),
        Verdict::BelowThreshold { count, min } => format!(" ({count} tracked files, under {min})"),
        Verdict::Idle { hours, limit } => format!(" (no git activity for {hours}h, idle_hours is {limit})"),
        Verdict::Unknown => " (cannot tell which repository it serves)".to_owned(),
        Verdict::Kept => String::new(),
    };
    let line = format!("{pid} {verdict} {path}{detail}: {outcome}");
    line.replace('\n', "\\n").replace('\r', "\\r")
}

/// Stops `daemon`: `git fsmonitor--daemon stop` when its repository exists and `git` can run it,
/// then `SIGTERM` when it is still running.
pub fn stop(proc: &Proc, git: Option<&RealGit>, daemon: &Daemon, place: &Place) -> Outcome {
    if !proc.is_same(daemon) {
        return Outcome::AlreadyGone;
    }
    if let (Place::Repo(repo), Some(git)) = (place, git.filter(|git| git.version >= MIN_GIT)) {
        if git_stop(git, repo) && wait_gone(proc, daemon, EXIT_TIMEOUT) {
            return Outcome::Stopped;
        }
    }
    if !proc.is_same(daemon) {
        return Outcome::AlreadyGone;
    }
    match terminate(proc, daemon) {
        Ok(true) if wait_gone(proc, daemon, EXIT_TIMEOUT) => Outcome::Signaled,
        Ok(true) => Outcome::Failed(format!("still running {}s after SIGTERM", EXIT_TIMEOUT.as_secs())),
        Ok(false) => Outcome::AlreadyGone,
        Err(err) => Outcome::Failed(format!("SIGTERM failed: {err}")),
    }
}

fn git_stop(git: &RealGit, repo: &Repo) -> bool {
    let args = ["--git-dir".as_ref(), repo.git_dir.as_os_str(), "--work-tree".as_ref(), repo.work_tree.as_os_str()]
        .into_iter()
        .chain(["fsmonitor--daemon", "stop"].map(OsStr::new))
        .map(OsStr::to_os_string);
    let mut cmd = shim::command(&git.path, args, resolve::depth_from_env());
    cmd.current_dir(&repo.work_tree).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    run_with_timeout(&mut cmd, STOP_TIMEOUT)
}

fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> bool {
    let Ok(mut child) = cmd.spawn() else { return false };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn wait_gone(proc: &Proc, daemon: &Daemon, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while proc.is_same(daemon) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL);
    }
    true
}

/// Sends `SIGTERM` to `daemon` through a pidfd opened before its identity is checked again, so a
/// PID that changes hands after the check is never signaled. Returns `false` when the PID no
/// longer names the daemon.
///
/// # Errors
///
/// The error from `pidfd_open` or `pidfd_send_signal`, other than the process being gone.
pub fn terminate(proc: &Proc, daemon: &Daemon) -> io::Result<bool> {
    use rustix::io::Errno;
    use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
    let pid = libc::pid_t::try_from(daemon.pid).ok().and_then(Pid::from_raw);
    let pid = pid.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let gone = |err: Errno| if err == Errno::SRCH { Ok(false) } else { Err(io::Error::from(err)) };
    let pidfd = match pidfd_open(pid, PidfdFlags::empty()) {
        Ok(pidfd) => pidfd,
        Err(err) => return gone(err),
    };
    if !proc.is_same(daemon) {
        return Ok(false);
    }
    pidfd_send_signal(&pidfd, Signal::TERM).map_or_else(gone, |()| Ok(true))
}

#[cfg(test)]
mod tests;
