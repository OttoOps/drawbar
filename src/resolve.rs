//! Real-git resolution with loop guards and a metadata-validated cache.
//!
//! Candidates are tried in order: `$DRAWBAR_REAL_GIT`, `$AGENT_GIT_REAL`, the newest
//! `<opt>/git-2.56.*/bin/git`, the newest `<opt>/git-2.*/bin/git`, then `/usr/bin/git`.
//! A candidate is rejected when it is the running executable, when its bytes carry
//! [`SELF_MARKER`] (a copy of any drawbar build), or when `--version` run under
//! `DRAWBAR_DEPTH=MAX_DEPTH` does not answer like git (a wrapper that execs drawbar).
//! Rejected candidates are skipped, except that an explicit override naming drawbar itself
//! or a copy of it fails resolution with [`ResolveError::OverrideLoops`].
//!
//! A warm cache costs one small file read and a `stat` of the opt root, the cached target, and each
//! higher-priority candidate that was skipped, and never spawns git.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Environment variable carrying the shim recursion depth.
pub const DEPTH_ENV: &str = "DRAWBAR_DEPTH";
/// Depth at which the shim refuses to run.
pub const MAX_DEPTH: u32 = 16;
/// Explicit real-git override.
pub const REAL_GIT_ENV: &str = "DRAWBAR_REAL_GIT";
/// Legacy real-git override from the shell-wrapper prototype.
pub const LEGACY_REAL_GIT_ENV: &str = "AGENT_GIT_REAL";
/// Fallback system git.
pub const SYSTEM_GIT: &str = "/usr/bin/git";
/// Git series preferred among user-local builds.
pub const PREFERRED_SERIES: (u32, u32) = (2, 56);

/// Byte string embedded in every drawbar binary so copies of it are recognizable on disk.
#[used]
pub static SELF_MARKER: [u8; 40] = *b"\0drawbar:self-marker:7c1e94b2d05a3f68\0\0\0";

const CACHE_HEADER: &str = "drawbar-real-git-cache 2";
const SCAN_CHUNK: usize = 64 * 1024;
const BUSY_RETRIES: u32 = 5;
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_OUTPUT_LIMIT: u64 = 4096;

/// A parsed `(major, minor, patch)` git version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GitVersion {
    /// Major version.
    pub major: u32,
    /// Minor version.
    pub minor: u32,
    /// Patch version, `0` when the version string has none.
    pub patch: u32,
}

impl GitVersion {
    /// Builds a version from its parts.
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self { major, minor, patch }
    }

    /// Parses a dotted version such as `2.56.1`, `2.39.3 (Apple Git-146)` or `2.45.0.windows.1`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let token = text.split_whitespace().next()?;
        let mut parts = token.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().map_or(Some(0), leading_number)?;
        Some(Self { major, minor, patch })
    }

    /// Parses `git --version` output such as `git version 2.56.1`.
    #[must_use]
    pub fn from_version_output(output: &str) -> Option<Self> {
        Self::parse(output.trim_start().strip_prefix("git version ")?)
    }
}

impl fmt::Display for GitVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn leading_number(part: &str) -> Option<u32> {
    let end = part.find(|c: char| !c.is_ascii_digit()).unwrap_or(part.len());
    if end == 0 { Some(0) } else { part[..end].parse().ok() }
}

/// The resolved real git binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealGit {
    /// Path to execute.
    pub path: PathBuf,
    /// Version reported by `--version` when the binary was last probed.
    pub version: GitVersion,
}

/// Why a candidate was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// An override that is not an absolute path.
    NotAbsolute,
    /// Nothing exists at the path.
    Missing,
    /// Not a regular file with an execute bit.
    NotExecutable,
    /// The running executable itself, by canonical path or `(dev, ino)`.
    IsSelf,
    /// A file carrying [`SELF_MARKER`].
    ShimCopy,
    /// `--version` failed or did not answer like git.
    ProbeFailed(String),
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute => f.write_str("not an absolute path"),
            Self::Missing => f.write_str("does not exist"),
            Self::NotExecutable => f.write_str("not an executable file"),
            Self::IsSelf => f.write_str("is the drawbar shim itself"),
            Self::ShimCopy => f.write_str("is a copy of the drawbar shim"),
            Self::ProbeFailed(why) => write!(f, "`--version` probe failed: {why}"),
        }
    }
}

/// A candidate and the reason it was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    /// The candidate path.
    pub path: PathBuf,
    /// Why it was skipped.
    pub reason: Rejection,
}

/// What the resolve cache holds for a resolver's inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheState {
    /// No cache file, because neither `XDG_CACHE_HOME` nor `HOME` is an absolute path.
    Disabled,
    /// No file at the cache path yet.
    Missing,
    /// A valid entry the next call uses without probing.
    Fresh(RealGit),
    /// A file the next call ignores and rewrites: unreadable, malformed, or out of date.
    Stale,
}

/// Resolution failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// `DRAWBAR_DEPTH` reached [`MAX_DEPTH`]: the shim is calling itself.
    DepthExceeded {
        /// The depth this process was started with.
        depth: u32,
    },
    /// An explicit override names drawbar itself or a copy of it, so following it would loop.
    OverrideLoops {
        /// The environment variable that set the override.
        var: &'static str,
        /// The override path.
        path: PathBuf,
        /// [`Rejection::IsSelf`] or [`Rejection::ShimCopy`].
        reason: Rejection,
    },
    /// Every candidate was rejected.
    NotFound {
        /// Each candidate tried, in order.
        rejected: Vec<Rejected>,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DepthExceeded { depth } => {
                write!(f, "{DEPTH_ENV}={depth} reached the limit of {MAX_DEPTH}; git resolves back to drawbar")
            }
            Self::OverrideLoops { var, path, reason } => write!(f, "{var}={} {reason}", path.display()),
            Self::NotFound { rejected } => {
                f.write_str("no usable real git found")?;
                for r in rejected {
                    write!(f, "\n  {}: {}", r.path.display(), r.reason)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ResolveError {}

/// Reads [`DEPTH_ENV`] from the process environment.
#[must_use]
pub fn depth_from_env() -> u32 {
    parse_depth(std::env::var_os(DEPTH_ENV).as_deref())
}

/// Parses a depth value; anything missing or malformed counts as `0`.
#[must_use]
pub fn parse_depth(raw: Option<&OsStr>) -> u32 {
    raw.and_then(OsStr::to_str).and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

/// Fails when `depth` has reached [`MAX_DEPTH`].
///
/// # Errors
///
/// [`ResolveError::DepthExceeded`] at or above the limit.
pub fn check_depth(depth: u32) -> Result<(), ResolveError> {
    if depth >= MAX_DEPTH { Err(ResolveError::DepthExceeded { depth }) } else { Ok(()) }
}

/// The depth to pass to a child git through [`DEPTH_ENV`].
#[must_use]
pub fn child_depth(depth: u32) -> u32 {
    depth.saturating_add(1)
}

/// Inputs to resolution. [`Resolver::from_env`] fills them from the process; tests inject them.
#[derive(Debug, Clone, Default)]
pub struct Resolver {
    /// Value of [`REAL_GIT_ENV`].
    pub real_git: Option<PathBuf>,
    /// Value of [`LEGACY_REAL_GIT_ENV`].
    pub legacy_real_git: Option<PathBuf>,
    /// Directory holding `git-<version>/bin/git` builds, normally `~/.local/opt`.
    pub opt_root: Option<PathBuf>,
    /// Final fallback, normally [`SYSTEM_GIT`].
    pub system_git: PathBuf,
    /// Cache file, or `None` to disable caching.
    pub cache_file: Option<PathBuf>,
    /// The running executable, or `None` to ask [`std::env::current_exe`] on a cache miss.
    pub self_exe: Option<PathBuf>,
    /// Current recursion depth.
    pub depth: u32,
}

impl Resolver {
    /// Builds a resolver from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var_os(name))
    }

    /// Builds a resolver from an environment lookup.
    #[must_use]
    pub fn from_lookup(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let absolute = |name| non_empty(var(name)).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = absolute("HOME");
        let cache_dir = absolute("XDG_CACHE_HOME").or_else(|| home.as_ref().map(|h| h.join(".cache")));
        Self {
            real_git: non_empty(var(REAL_GIT_ENV)).map(PathBuf::from),
            legacy_real_git: non_empty(var(LEGACY_REAL_GIT_ENV)).map(PathBuf::from),
            opt_root: home.map(|h| h.join(".local/opt")),
            system_git: PathBuf::from(SYSTEM_GIT),
            cache_file: cache_dir.map(|d| d.join("drawbar/real-git.cache")),
            self_exe: None,
            depth: parse_depth(var(DEPTH_ENV).as_deref()),
        }
    }

    /// Resolves the real git, from the cache when it is still valid.
    ///
    /// # Errors
    ///
    /// [`ResolveError::DepthExceeded`] when the depth guard trips, or
    /// [`ResolveError::NotFound`] when every candidate is rejected.
    pub fn resolve(&self) -> Result<RealGit, ResolveError> {
        check_depth(self.depth)?;
        let opt_stamp = self.opt_root.as_deref().and_then(dir_stamp);
        if let Some(hit) = self.cache_file.as_deref().and_then(|f| self.read_cache(f, opt_stamp)) {
            return Ok(hit);
        }
        let probed = self.probe_candidates()?;
        if let Some(file) = self.cache_file.as_deref().filter(|_| probed.cacheable) {
            let _ = self.write_cache(file, &probed, opt_stamp);
        }
        Ok(probed.found)
    }

    /// Reports what the cache file holds for these inputs, without probing or writing anything.
    #[must_use]
    pub fn cache_state(&self) -> CacheState {
        let Some(file) = self.cache_file.as_deref() else {
            return CacheState::Disabled;
        };
        if matches!(file.symlink_metadata(), Err(err) if err.kind() == io::ErrorKind::NotFound) {
            return CacheState::Missing;
        }
        let opt_stamp = self.opt_root.as_deref().and_then(dir_stamp);
        self.read_cache(file, opt_stamp).map_or(CacheState::Stale, CacheState::Fresh)
    }

    /// Candidate paths in resolution order.
    #[must_use]
    pub fn candidates(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.real_git.iter().chain(&self.legacy_real_git).cloned().collect();
        if let Some(root) = &self.opt_root {
            out.extend(opt_candidates(root));
        }
        out.push(self.system_git.clone());
        out
    }

    fn probe_candidates(&self) -> Result<Probed, ResolveError> {
        let me = self.self_exe.clone().or_else(|| std::env::current_exe().ok()).and_then(|p| SelfId::of(&p));
        let mut rejected = Vec::new();
        let mut skipped = Vec::new();
        let mut cacheable = true;
        for path in self.candidates() {
            match vet(&path, me.as_ref()) {
                Ok((version, target)) => {
                    return Ok(Probed { found: RealGit { path, version }, target, skipped, cacheable });
                }
                Err((reason, id)) => {
                    if matches!(reason, Rejection::IsSelf | Rejection::ShimCopy) {
                        if let Some(var) = self.override_var(&path) {
                            return Err(ResolveError::OverrideLoops { var, path, reason });
                        }
                    }
                    cacheable &= !matches!(reason, Rejection::ProbeFailed(_));
                    if reason != Rejection::NotAbsolute {
                        skipped.push((path.clone(), id));
                    }
                    rejected.push(Rejected { path, reason });
                }
            }
        }
        Err(ResolveError::NotFound { rejected })
    }

    fn override_var(&self, path: &Path) -> Option<&'static str> {
        if self.real_git.as_deref() == Some(path) {
            Some(REAL_GIT_ENV)
        } else if self.legacy_real_git.as_deref() == Some(path) {
            Some(LEGACY_REAL_GIT_ENV)
        } else {
            None
        }
    }

    fn read_cache(&self, file: &Path, opt_stamp: Option<Stamp>) -> Option<RealGit> {
        let text = fs::read_to_string(file).ok()?;
        let entry = CacheEntry::parse(&text)?;
        let inputs_match = entry.real_git == self.real_git
            && entry.legacy_real_git == self.legacy_real_git
            && entry.opt_root == self.opt_root
            && entry.opt_stamp == opt_stamp
            && entry.system_git == self.system_git;
        if !inputs_match {
            return None;
        }
        let target_unchanged = FileId::stat(&entry.path) == Some(entry.target);
        let skipped_unchanged = entry.skipped.iter().all(|(path, id)| FileId::stat(path) == *id);
        (target_unchanged && skipped_unchanged).then_some(RealGit { path: entry.path, version: entry.version })
    }

    fn write_cache(&self, file: &Path, probed: &Probed, opt_stamp: Option<Stamp>) -> io::Result<()> {
        let entry = CacheEntry {
            path: probed.found.path.clone(),
            version: probed.found.version,
            target: probed.target,
            real_git: self.real_git.clone(),
            legacy_real_git: self.legacy_real_git.clone(),
            opt_root: self.opt_root.clone(),
            opt_stamp,
            system_git: self.system_git.clone(),
            skipped: probed.skipped.clone(),
        };
        write_atomic(file, entry.render().as_bytes())
    }
}

struct Probed {
    found: RealGit,
    target: FileId,
    skipped: Vec<(PathBuf, Option<FileId>)>,
    cacheable: bool,
}

/// Resolves the real git from the process environment.
///
/// # Errors
///
/// See [`Resolver::resolve`].
pub fn resolve() -> Result<RealGit, ResolveError> {
    Resolver::from_env().resolve()
}

fn non_empty(value: Option<OsString>) -> Option<OsString> {
    value.filter(|v| !v.is_empty())
}

fn opt_candidates(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut builds: Vec<(GitVersion, OsString)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name();
            let version = GitVersion::parse(name.to_str()?.strip_prefix("git-")?)?;
            (version.major == 2).then_some((version, name))
        })
        .collect();
    builds.sort_by(|a, b| b.cmp(a));
    let preferred = |v: &GitVersion| (v.major, v.minor) == PREFERRED_SERIES;
    let (first, rest): (Vec<_>, Vec<_>) = builds.into_iter().partition(|(v, _)| preferred(v));
    first.into_iter().chain(rest).map(|(_, name)| root.join(name).join("bin/git")).collect()
}

struct SelfId {
    canonical: PathBuf,
    dev: u64,
    ino: u64,
}

impl SelfId {
    fn of(path: &Path) -> Option<Self> {
        let canonical = fs::canonicalize(path).ok()?;
        let meta = fs::metadata(&canonical).ok()?;
        Some(Self { canonical, dev: meta.dev(), ino: meta.ino() })
    }
}

fn vet(path: &Path, me: Option<&SelfId>) -> Result<(GitVersion, FileId), (Rejection, Option<FileId>)> {
    if !path.is_absolute() {
        return Err((Rejection::NotAbsolute, None));
    }
    let meta = fs::metadata(path).map_err(|_| (Rejection::Missing, None))?;
    let id = FileId::of(&meta);
    let reject = |reason| Err((reason, Some(id)));
    if !meta.is_file() || meta.mode() & 0o111 == 0 {
        return reject(Rejection::NotExecutable);
    }
    if let Some(me) = me {
        let same_inode = meta.dev() == me.dev && meta.ino() == me.ino;
        if same_inode || fs::canonicalize(path).is_ok_and(|c| c == me.canonical) {
            return reject(Rejection::IsSelf);
        }
    }
    match carries_marker(path) {
        Ok(true) => return reject(Rejection::ShimCopy),
        Ok(false) => {}
        Err(e) => return reject(Rejection::ProbeFailed(format!("unreadable: {e}"))),
    }
    match probe(path) {
        Ok(version) => Ok((version, id)),
        Err(reason) => reject(reason),
    }
}

/// Whether the file at `path`, after symlinks, is a drawbar binary this user can run: a regular file
/// that `access(2)` allows executing and that carries [`SELF_MARKER`].
#[must_use]
pub fn is_drawbar_binary(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
        && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
        && carries_marker(path).unwrap_or(false)
}

/// Whether the file at `path`, after symlinks, carries [`SELF_MARKER`].
///
/// # Errors
///
/// When `path` cannot be opened or read to scan for the marker.
pub fn has_drawbar_marker(path: &Path) -> io::Result<bool> {
    carries_marker(path)
}

fn carries_marker(path: &Path) -> io::Result<bool> {
    let needle = &SELF_MARKER[..];
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; SCAN_CHUNK + needle.len()];
    let mut kept = 0;
    loop {
        let n = file.read(&mut buf[kept..])?;
        if n == 0 {
            return Ok(false);
        }
        let filled = kept + n;
        if contains(&buf[..filled], needle) {
            return Ok(true);
        }
        kept = (needle.len() - 1).min(filled);
        buf.copy_within(filled - kept..filled, 0);
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    let mut from = 0;
    while let Some(pos) = hay[from..].iter().position(|&b| b == first) {
        let start = from + pos + 1;
        if hay.len() - start < rest.len() {
            return false;
        }
        if &hay[start..start + rest.len()] == rest {
            return true;
        }
        from = start;
    }
    false
}

/// Runs `path --version` with the probe's timeout and output limit and parses the version.
///
/// # Errors
///
/// [`Rejection::ProbeFailed`] when it does not answer like git.
pub fn probe(path: &Path) -> Result<GitVersion, Rejection> {
    let failed = |why: String| Rejection::ProbeFailed(why);
    let mut child = spawn_probe(path).map_err(|e| failed(e.to_string()))?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut stdout = child.stdout.take().ok_or_else(|| failed("no stdout pipe".to_owned()))?;
    let stderr = child.stderr.take().map(drain);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let read = (&mut stdout).take(PROBE_OUTPUT_LIMIT + 1).read_to_end(&mut buf);
        let _ = tx.send(read.map(|_| buf));
    });
    let outcome = match rx.recv_timeout(PROBE_TIMEOUT) {
        Ok(Ok(buf)) if buf.len() as u64 > PROBE_OUTPUT_LIMIT => {
            Err(failed(format!("wrote more than {PROBE_OUTPUT_LIMIT} bytes")))
        }
        Ok(Ok(buf)) => wait_until(&mut child, deadline).map(|status| (status, buf)),
        Ok(Err(e)) => Err(failed(e.to_string())),
        Err(_) => Err(failed(format!("no answer within {PROBE_TIMEOUT:?}"))),
    };
    let (status, buf) = outcome.inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })?;
    if !status.success() {
        let wait = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(100));
        let stderr = stderr.and_then(|rx| rx.recv_timeout(wait).ok()).unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr);
        let said = stderr.lines().map(str::trim).find(|line| !line.is_empty());
        return Err(failed(
            said.map_or_else(|| format!("exited with {status}"), |line| format!("exited with {status}: {line}")),
        ));
    }
    let stdout = String::from_utf8_lossy(&buf);
    GitVersion::from_version_output(&stdout).ok_or_else(|| {
        let shown: String = stdout.trim().chars().take(80).collect();
        failed(format!("unexpected output {shown:?}"))
    })
}

/// Reads `pipe` to its end on a thread, so the child never blocks on a full pipe, and sends the
/// first [`PROBE_OUTPUT_LIMIT`] bytes.
fn drain(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let room = usize::try_from(PROBE_OUTPUT_LIMIT).unwrap_or(usize::MAX).saturating_sub(kept.len());
                    kept.extend_from_slice(&chunk[..n.min(room)]);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(kept);
    });
    rx
}

fn spawn_probe(path: &Path) -> io::Result<Child> {
    let mut attempt = 0;
    loop {
        let result = Command::new(path)
            .arg("--version")
            .env(DEPTH_ENV, MAX_DEPTH.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match result {
            Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy && attempt < BUSY_RETRIES => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

fn wait_until(child: &mut Child, deadline: Instant) -> Result<ExitStatus, Rejection> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            Ok(None) => return Err(Rejection::ProbeFailed(format!("did not exit within {PROBE_TIMEOUT:?}"))),
            Err(e) => return Err(Rejection::ProbeFailed(e.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    secs: i64,
    nanos: i64,
}

fn dir_stamp(dir: &Path) -> Option<Stamp> {
    let meta = fs::metadata(dir).ok()?;
    Some(Stamp { secs: meta.mtime(), nanos: meta.mtime_nsec() })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
    size: u64,
    mode: u32,
    mtime: Stamp,
}

impl FileId {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mode: meta.mode(),
            mtime: Stamp { secs: meta.mtime(), nanos: meta.mtime_nsec() },
        }
    }

    fn stat(path: &Path) -> Option<Self> {
        fs::metadata(path).ok().map(|m| Self::of(&m))
    }

    fn render(&self) -> String {
        format!("{} {} {} {} {} {}", self.dev, self.ino, self.size, self.mode, self.mtime.secs, self.mtime.nanos)
    }

    fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.split(' ');
        let id = Self {
            dev: parts.next()?.parse().ok()?,
            ino: parts.next()?.parse().ok()?,
            size: parts.next()?.parse().ok()?,
            mode: parts.next()?.parse().ok()?,
            mtime: Stamp { secs: parts.next()?.parse().ok()?, nanos: parts.next()?.parse().ok()? },
        };
        parts.next().is_none().then_some(id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheEntry {
    path: PathBuf,
    version: GitVersion,
    target: FileId,
    real_git: Option<PathBuf>,
    legacy_real_git: Option<PathBuf>,
    opt_root: Option<PathBuf>,
    opt_stamp: Option<Stamp>,
    system_git: PathBuf,
    skipped: Vec<(PathBuf, Option<FileId>)>,
}

impl CacheEntry {
    fn render(&self) -> String {
        use fmt::Write as _;
        let opt_stamp = self.opt_stamp.map_or_else(|| "-".to_owned(), |s| format!("{} {}", s.secs, s.nanos));
        let mut out = format!(
            "{CACHE_HEADER}\npath {}\nversion {} {} {}\ntarget {}\nreal_git {}\nlegacy_real_git {}\nopt_root {}\n\
             opt_stamp {opt_stamp}\nsystem_git {}\n",
            hex(&self.path),
            self.version.major,
            self.version.minor,
            self.version.patch,
            self.target.render(),
            opt_hex(self.real_git.as_deref()),
            opt_hex(self.legacy_real_git.as_deref()),
            opt_hex(self.opt_root.as_deref()),
            hex(&self.system_git),
        );
        for (path, id) in &self.skipped {
            let _ = writeln!(out, "skip {} {}", hex(path), id.map_or_else(|| "-".to_owned(), |id| id.render()));
        }
        out.push_str("end\n");
        out
    }

    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != CACHE_HEADER {
            return None;
        }
        let mut field = |key: &str| lines.next()?.strip_prefix(key)?.strip_prefix(' ');
        let path = unhex(field("path")?)?;
        let [major, minor, patch] = numbers::<u32, 3>(field("version")?)?;
        let target = FileId::parse(field("target")?)?;
        let real_git = opt_unhex(field("real_git")?)?;
        let legacy_real_git = opt_unhex(field("legacy_real_git")?)?;
        let opt_root = opt_unhex(field("opt_root")?)?;
        let opt_stamp = match field("opt_stamp")? {
            "-" => None,
            raw => {
                let [secs, nanos] = numbers::<i64, 2>(raw)?;
                Some(Stamp { secs, nanos })
            }
        };
        let system_git = unhex(field("system_git")?)?;
        let mut skipped = Vec::new();
        loop {
            let line = lines.next()?;
            if line == "end" {
                break;
            }
            let (path, id) = line.strip_prefix("skip ")?.split_once(' ')?;
            let id = if id == "-" { None } else { Some(FileId::parse(id)?) };
            skipped.push((unhex(path)?, id));
        }
        if lines.next().is_some() {
            return None;
        }
        Some(Self {
            path,
            version: GitVersion::new(major, minor, patch),
            target,
            real_git,
            legacy_real_git,
            opt_root,
            opt_stamp,
            system_git,
            skipped,
        })
    }
}

fn numbers<T: std::str::FromStr + Copy + Default, const N: usize>(raw: &str) -> Option<[T; N]> {
    let mut out = [T::default(); N];
    let mut parts = raw.split(' ');
    for slot in &mut out {
        *slot = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn hex(path: &Path) -> String {
    use fmt::Write as _;
    path.as_os_str().as_bytes().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn opt_hex(path: Option<&Path>) -> String {
    path.map_or_else(|| "-".to_owned(), hex)
}

fn unhex(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.len() % 2 != 0 {
        return None;
    }
    let bytes = (0..raw.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(raw.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

fn opt_unhex(raw: &str) -> Option<Option<PathBuf>> {
    if raw == "-" { Some(None) } else { unhex(raw).map(Some) }
}

fn write_atomic(file: &Path, contents: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = file.parent().ok_or_else(|| io::Error::other("cache path has no parent"))?;
    fs::create_dir_all(dir)?;
    let name = file.file_name().ok_or_else(|| io::Error::other("cache path has no file name"))?;
    let mut tmp_name = OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let tmp = dir.join(tmp_name);
    let result = File::create(&tmp).and_then(|mut f| f.write_all(contents)).and_then(|()| fs::rename(&tmp, file));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests;
