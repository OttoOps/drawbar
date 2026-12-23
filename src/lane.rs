//! The cargo lane: `contrib/cargo-lane`'s scripts, carried in the binary (ADR 0041).
//!
//! The binary writes the scripts into a directory below `~/.local/opt/drawbar/lane` named for its
//! version and a digest of the files it carries ([`dir_name`]), through a temporary directory and a
//! rename, and nothing changes that directory afterwards. The scripts sit in its `cargo-lane/bin`,
//! `cargo-lane/npm` and `cargo-lane/lib`, where they find each other as they do in `contrib/cargo-lane`.
//!
//! Linked as one of [`SCRIPTS`], the binary runs the lane script of that name from the directory by
//! absolute path, writing the directory first when it is missing. The run holds a shared `flock` on
//! the directory for as long as it lasts, through a descriptor the script and every process it
//! starts inherit, and [`remove_unused`] removes a directory only when it can take that lock
//! exclusively without waiting. The binary also adds its own path to [`SHIM_ENV`], which the
//! scripts skip when they look for the real cargo on `PATH`, and hands the script the settings it
//! read from the config file ([`config::lane::for_run`]), so the scripts parse no config file.

#[cfg(target_os = "linux")]
pub mod agents;
#[cfg(target_os = "linux")]
mod policy;
#[cfg(target_os = "linux")]
use policy::agent;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    Standard,
    Boat,
    Permit,
}

impl Policy {
    #[cfg(not(target_os = "linux"))]
    fn current() -> Self {
        Self::Standard
    }

    fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Boat => "boat",
            Self::Permit => "permit",
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn agent(_policy: Policy) -> bool {
    config::lane::AGENT_ENV.iter().any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
}

pub(crate) fn managed_home() -> Option<PathBuf> {
    if Policy::current() == Policy::Standard {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let home = exe.ancestors().nth(4)?;
    (home.join(".local/opt/drawbar/drawbar") == exe).then(|| home.to_owned())
}

pub(crate) fn location() -> config::Location {
    managed_home().map_or_else(config::Location::from_env, |home| {
        config::Location::from_lookup(|key| (key == "HOME").then(|| home.as_os_str().to_owned()))
    })
}

use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use rustix::fs::{FlockOperation, Mode, OFlags, flock};
use rustix::io::{Errno, FdFlags};
use sha2::{Digest, Sha256};

use crate::config::{self, lane::REFUSED_ENV, lane::SETTINGS_ENV, lane::SOURCE_ENV};

/// The names the binary runs a lane script for, which install links in `~/.local/bin`.
pub const SCRIPTS: [&str; 5] = ["cargo", "cargo-lane", "boat-cargo", "mutants-remote", "browser-lane"];
/// The directory below `~/.local/opt/drawbar` that holds the lane directories.
pub const DIR: &str = "lane";
/// The environment variable holding the drawbar binaries that ran a lane script, separated by `:`,
/// which the script skips when it looks for the real cargo.
pub const SHIM_ENV: &str = "CARGO_LANE_SHIM";
/// The environment variable holding the version of the drawbar that ran a lane script, which
/// `cargo-lane status` reports.
pub const RELEASE_ENV: &str = "CARGO_LANE_RELEASE";
/// The environment variable counting how many lane runs started this one, as `DRAWBAR_DEPTH` counts
/// git shims.
pub const DEPTH_ENV: &str = "CARGO_LANE_DEPTH";
/// The depth at which a lane run refuses to start, which only a `cargo` on `PATH` that runs the lane
/// again reaches.
pub const MAX_DEPTH: u32 = 16;
/// Exit status when the lane script cannot run.
pub const RUN_FAILED: u8 = 127;
/// The file [`ensure`] writes first in each lane directory, so [`remove_unused`] removes only
/// directories drawbar wrote.
pub const MARKER: &str = ".drawbar-lane";
/// What [`MARKER`] holds.
pub const MARKER_TEXT: &str = "drawbar wrote this cargo lane directory, and removes it once no cargo run uses it.\n";
/// The lowest descriptor the run's lock moves to, above the ones the lane's scripts redirect.
const LOCK_FD_MIN: i32 = 64;
/// How often a run writes the lane directory again when it disappears before the run locks it.
const ATTEMPTS: u32 = 5;

/// One file the binary carries for the lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneFile {
    /// The path below the lane directory.
    pub path: &'static str,
    /// The file's contents.
    pub contents: &'static str,
    /// Whether the file is a script the lane runs, rather than one it sources.
    pub executable: bool,
}

const fn script(path: &'static str, contents: &'static str) -> LaneFile {
    LaneFile { path, contents, executable: true }
}

const fn library(path: &'static str, contents: &'static str) -> LaneFile {
    LaneFile { path, contents, executable: false }
}

/// Every file the binary writes into a lane directory, from `contrib/cargo-lane`.
pub const FILES: [LaneFile; 15] = [
    script("cargo-lane/bin/cargo", include_str!("../contrib/cargo-lane/bin/cargo")),
    script("cargo-lane/bin/cargo-lane", include_str!("../contrib/cargo-lane/bin/cargo-lane")),
    script("cargo-lane/bin/boat-cargo", include_str!("../contrib/cargo-lane/bin/boat-cargo")),
    script("cargo-lane/bin/mutants-remote", include_str!("../contrib/cargo-lane/bin/mutants-remote")),
    script("cargo-lane/bin/browser-lane", include_str!("../contrib/cargo-lane/bin/browser-lane")),
    script("cargo-lane/npm/playwright", include_str!("../contrib/cargo-lane/npm/playwright")),
    script("cargo-lane/npm/vitest", include_str!("../contrib/cargo-lane/npm/vitest")),
    script("cargo-lane/npm/vite", include_str!("../contrib/cargo-lane/npm/vite")),
    script("cargo-lane/npm/tsc", include_str!("../contrib/cargo-lane/npm/tsc")),
    library("cargo-lane/lib/npm-command.sh", include_str!("../contrib/cargo-lane/lib/npm-command.sh")),
    library("cargo-lane/lib/artifacts.py", include_str!("../contrib/cargo-lane/lib/artifacts.py")),
    library("cargo-lane/lib/browser-remote.sh", include_str!("../contrib/cargo-lane/lib/browser-remote.sh")),
    library("cargo-lane/lib/common.sh", include_str!("../contrib/cargo-lane/lib/common.sh")),
    library("cargo-lane/lib/pool.sh", include_str!("../contrib/cargo-lane/lib/pool.sh")),
    library("cargo-lane/lib/pool-sync.sh", include_str!("../contrib/cargo-lane/lib/pool-sync.sh")),
];

/// The first 16 hex digits of a SHA-256 over every file in [`FILES`]: its path, whether it is
/// executable, and its contents.
#[must_use]
pub fn digest() -> &'static str {
    static DIGEST: OnceLock<String> = OnceLock::new();
    DIGEST.get_or_init(|| {
        let mut hasher = Sha256::new();
        for file in FILES {
            hasher.update(file.path.as_bytes());
            hasher.update([0, u8::from(file.executable)]);
            hasher.update((file.contents.len() as u64).to_le_bytes());
            hasher.update(file.contents.as_bytes());
        }
        hasher.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// The lane directory's name: the crate version and [`digest`].
#[must_use]
pub fn dir_name() -> String {
    format!("{}-{}", crate::version(), digest())
}

/// The lane script argv\[0\] names, when it names one of [`SCRIPTS`].
#[must_use]
pub fn script_for(argv0: Option<&OsStr>) -> Option<&'static str> {
    let raw = argv0?;
    let name = Path::new(raw).file_name().unwrap_or(raw);
    SCRIPTS.into_iter().find(|script| name == *script)
}

/// `~/.local/opt/drawbar/lane`, when `HOME` is an absolute path in the environment lookup.
#[must_use]
pub fn root_from_lookup(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let home = env("HOME").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute())?;
    Some(home.join(crate::install::INSTALL_DIR).join(DIR))
}

fn shell_split(cmd: &str, separator: fn(char) -> bool) -> impl Iterator<Item = &str> {
    let mut quote = None;
    let mut escaped = false;
    cmd.split(move |ch| {
        match ch {
            _ if escaped => escaped = false,
            '\\' if quote != Some('\'') => escaped = true,
            _ if quote == Some(ch) => quote = None,
            _ if quote.is_some() => {}
            '\'' | '"' => quote = Some(ch),
            _ => return separator(ch),
        }
        false
    })
    .filter(|part| !part.is_empty())
}

fn invokes_browser_lane(cmd: &str) -> bool {
    let mut words =
        shell_split(cmd, |ch| matches!(ch, ' ' | '\t')).map(|word| word.trim_matches(['\'', '"'])).peekable();
    while let Some(word) = words.next() {
        match word {
            "browser-lane" => return true,
            "env" | "/usr/bin/env" | "exec" | "command" => {
                while let Some(option) = words.next_if(|s| s.starts_with('-')) {
                    match option {
                        "--" => break,
                        "-u" | "--unset" | "-C" | "--chdir" | "-a" | "--argv0" => {
                            words.next();
                        }
                        _ => {}
                    }
                }
            }
            assignment if assignment.contains('=') => {}
            _ => return false,
        }
    }
    false
}

fn needs_browser_lane(event: &str, cmd: &str) -> bool {
    let explicit = ["browser-lane", "playwright test", "vitest run"];
    let script = matches!(event, "e2e" | "test:e2e" | "test:browser" | "browser" | "screenshots" | "screenshot");
    if script && !explicit.iter().any(|name| cmd.contains(name)) {
        return true;
    }
    shell_split(cmd, |ch| matches!(ch, ';' | '&' | '|' | '\n')).any(|part| {
        if invokes_browser_lane(part) {
            return false;
        }
        [
            "puppeteer",
            "cypress",
            "require('playwright",
            "require(\"playwright",
            "/playwright ",
            "/playwright/cli.js",
            "/vitest ",
            "/tsc ",
        ]
        .iter()
        .any(|tool| part.contains(tool))
            || (part.contains("playwright.") && !part.contains("playwright test"))
            || (part.contains("/vite") && part.split_whitespace().any(|word| word == "build"))
    })
}

/// Runs the lane script `name` with the arguments after argv\[0\], handing it drawbar's settings
/// ([`config::lane::for_run`]). Returns only when it cannot run.
pub fn run(name: &str, args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let fail = |message: String| {
        eprintln!("drawbar: {message}");
        ExitCode::from(RUN_FAILED)
    };
    let mut args = args.into_iter().peekable();
    let policy = Policy::current();
    let agent = agent(policy);
    let set = |key: &str| std::env::var_os(key).is_some_and(|value| !value.is_empty());
    let npm = name == "browser-lane" && args.peek().is_some_and(|arg| arg == "-c") && set("npm_lifecycle_event");
    let local_browser = policy == Policy::Standard
        || (policy == Policy::Permit && std::env::var_os("BROWSER_LANE").as_deref() == Some(OsStr::new("local")));
    if npm && (!agent || (set("BROWSER_LANE_RUN") && local_browser)) {
        return fail(format!("cannot run npm's shell: {}", Command::new("/bin/sh").args(args).exec()));
    }
    let depth = std::env::var(DEPTH_ENV).ok().and_then(|depth| depth.parse::<u32>().ok()).unwrap_or(0);
    if depth >= MAX_DEPTH {
        return fail(format!(
            "the cargo lane's {name} ran itself {depth} times; a cargo on PATH after ~/.local/bin runs the lane \
             again, so set CARGO_LANE_REAL to the real cargo"
        ));
    }
    let Some(root) = root_from_lookup(|name| std::env::var_os(name)) else {
        return fail(format!("cannot run the cargo lane's {name}: HOME is not an absolute path"));
    };
    let (dir, lock) = match open(&root) {
        Ok(found) => found,
        Err(err) => {
            return fail(format!(
                "cannot set up the cargo lane in {}: {err}; run `drawbar install` again",
                root.display()
            ));
        }
    };
    if let Err(err) = rustix::io::fcntl_setfd(&lock, FdFlags::empty()) {
        return fail(format!("cannot keep the cargo lane in {} locked for its run: {err}", dir.display()));
    }
    if npm {
        let mut shell = Command::new("/bin/sh");
        shell.args(args);
        let cmd = shell.get_args().nth(1).unwrap_or_default().to_string_lossy();
        let event = std::env::var("npm_lifecycle_event").unwrap_or_default();
        if policy != Policy::Standard && needs_browser_lane(&event, &cmd) {
            eprintln!(
                "browser-lane: use browser-lane -- npm run <script> for a custom browser command or explicit tool path."
            );
            return ExitCode::from(77);
        }
        if cmd.contains("playwright") || (policy != Policy::Standard && (cmd.contains("vite") || cmd.contains("tsc"))) {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let paths = std::iter::once(dir.join("cargo-lane/npm")).chain(std::env::split_paths(&path));
            let Ok(path) = std::env::join_paths(paths) else {
                return fail("cannot put npm's browser lane on PATH".to_owned());
            };
            let Ok(exe) = std::env::current_exe() else {
                return fail("cannot find drawbar for npm's browser lane".to_owned());
            };
            shell.env("PATH", path).env("DRAWBAR_NPM_LANE", exe);
        }
        return fail(format!("cannot run npm's shell: {}", shell.exec()));
    }
    let path = dir.join("cargo-lane/bin").join(name);
    let location = location();
    let mut command = Command::new(&path);
    let local = if name == "browser-lane" { "BROWSER_LANE" } else { "CARGO_LANE" };
    let active = match policy {
        _ if !agent => Policy::Standard,
        Policy::Permit if std::env::var_os(local).as_deref() != Some(OsStr::new("local")) => Policy::Boat,
        other => other,
    };
    command.env("DRAWBAR_AGENT_POLICY", active.name());
    command.env("DRAWBAR_LOCAL_POLICY", policy.name());
    command.args(args).env(DEPTH_ENV, (depth + 1).to_string()).env(RELEASE_ENV, env!("CARGO_PKG_VERSION"));
    let settings =
        config::lane::for_session(&location, |name| std::env::var_os(name), agent, |line| eprintln!("{line}"));
    command.env(SETTINGS_ENV, settings.settings).env(SOURCE_ENV, settings.source);
    if settings.refused.is_empty() {
        command.env_remove(REFUSED_ENV);
    } else {
        command.env(REFUSED_ENV, settings.refused.join("\n"));
    }
    if let Ok(exe) = std::env::current_exe() {
        command.env(SHIM_ENV, shim_list(&exe, std::env::var_os(SHIM_ENV)));
    }
    let err = command.exec();
    drop(lock);
    fail(format!("cannot run {}: {err}", path.display()))
}

/// `exe`, then each other path in `inherited`, separated by `:`. `/proc/self/exe` names a binary that
/// an update renamed away with a ` (deleted)` suffix, which is dropped so the path names the binary
/// now installed there.
#[must_use]
pub fn shim_list(exe: &Path, inherited: Option<OsString>) -> OsString {
    let raw = exe.as_os_str().as_bytes();
    let exe = raw.strip_suffix(b" (deleted)").unwrap_or(raw);
    let mut out = exe.to_vec();
    for part in inherited.as_deref().map(OsStr::as_bytes).unwrap_or_default().split(|&b| b == b':') {
        if !part.is_empty() && part != exe {
            out.push(b':');
            out.extend_from_slice(part);
        }
    }
    OsString::from_vec(out)
}

/// The lane directory below `root`, written first when it is missing, and a descriptor that holds
/// a shared lock on it and sits at [`LOCK_FD_MIN`] or above when the descriptor limit allows. It
/// closes on exec until [`run`] clears that flag just before it execs the lane, so a process that
/// another thread starts meanwhile does not inherit the lock.
///
/// # Errors
///
/// The error from writing, opening or locking the directory.
pub fn open(root: &Path) -> io::Result<(PathBuf, OwnedFd)> {
    let dir = root.join(dir_name());
    let mut gone = None;
    for _ in 0..ATTEMPTS {
        match ensure(root, &dir).and_then(|_| hold(&dir)) {
            Ok(Some(fd)) => return Ok((dir, fd)),
            Ok(None) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => gone = Some(err),
            Err(err) => return Err(err),
        }
    }
    Err(gone.unwrap_or_else(|| io::Error::other("it was removed each time it was written")))
}

/// Writes the lane directory `dir` below `root` unless something is already there: `true` when this
/// call wrote it.
///
/// # Errors
///
/// The error from writing the temporary directory or renaming it into place.
pub fn ensure(root: &Path, dir: &Path) -> io::Result<bool> {
    match dir.symlink_metadata() {
        Ok(_) => return Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    fs::create_dir_all(root)?;
    let tmp = root.join(format!(".tmp-{}-{}", std::process::id(), sequence()));
    fs::create_dir(&tmp)?;
    let result = lock_dir(&tmp, FlockOperation::NonBlockingLockExclusive).and_then(|_guard| {
        write_files(&tmp)?;
        fs::rename(&tmp, dir)
    });
    match result {
        Ok(()) => Ok(true),
        Err(err) => {
            let _ = fs::remove_dir_all(&tmp);
            if dir.symlink_metadata().is_ok() { Ok(false) } else { Err(err) }
        }
    }
}

fn write_files(dir: &Path) -> io::Result<()> {
    let mut marker = OpenOptions::new().write(true).create_new(true).mode(0o644).open(dir.join(MARKER))?;
    marker.write_all(MARKER_TEXT.as_bytes())?;
    marker.sync_all()?;
    for file in FILES {
        let path = dir.join(file.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mode = if file.executable { 0o755 } else { 0o644 };
        let mut out = OpenOptions::new().write(true).create_new(true).mode(mode).open(&path)?;
        out.write_all(file.contents.as_bytes())?;
        out.sync_all()?;
    }
    Ok(())
}

fn sequence() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn lock_dir(dir: &Path, operation: FlockOperation) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::open(dir, flags, Mode::empty())?;
    flock(&fd, operation)?;
    Ok(fd)
}

/// A shared lock on `dir` for a run, or `None` when `dir` was removed or replaced before the lock
/// was granted.
fn hold(dir: &Path) -> io::Result<Option<OwnedFd>> {
    let held = match lock_dir(dir, FlockOperation::LockShared) {
        Ok(fd) => fs::File::from(fd),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let locked = held.metadata()?;
    let here = match dir.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if locked.nlink() == 0 || here.dev() != locked.dev() || here.ino() != locked.ino() {
        return Ok(None);
    }
    let fd = OwnedFd::from(held);
    Ok(Some(rustix::io::fcntl_dupfd_cloexec(&fd, LOCK_FD_MIN).unwrap_or(fd)))
}

/// What [`remove_unused`] did with one entry of the lane root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// It removed the directory.
    Removed(PathBuf),
    /// It left the directory, which a run still holds.
    InUse(PathBuf),
}

/// The directories below `root` that drawbar names ([`is_ours`]), except `keep`.
fn candidates(root: &Path, keep: Option<&str>) -> Result<Vec<PathBuf>, String> {
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(format!("{} is not a directory drawbar made; move it away", root.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("cannot read {}: {err}", root.display())),
    }
    let entries = fs::read_dir(root).map_err(|err| format!("cannot read {}: {err}", root.display()))?;
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| format!("cannot read {}: {err}", root.display()))?;
        let name = entry.file_name();
        if keep.is_none_or(|keep| name != keep) && is_ours(&name) && entry.file_type().is_ok_and(|t| t.is_dir()) {
            out.push(entry.path());
        }
    }
    Ok(out)
}

/// The directories [`remove_unused`] removes unless a run holds them, sorted.
///
/// # Errors
///
/// As [`remove_unused`], from reading `root`.
pub fn removable(root: &Path, keep: Option<&str>) -> Result<Vec<PathBuf>, String> {
    let mut dirs = candidates(root, keep)?;
    dirs.retain(|dir| is_lane_dir(dir));
    dirs.sort();
    Ok(dirs)
}

/// Removes every directory below `root` that drawbar names ([`is_ours`]) and wrote
/// ([`is_lane_dir`]), except `keep`, each only when it can take the directory's lock exclusively without
/// waiting. A directory is renamed aside
/// before it is removed, so a run that starts meanwhile writes a fresh one rather than reading a
/// half-removed one.
///
/// # Errors
///
/// The error from reading `root` or removing a directory, or a `root` that is not a directory, such
/// as a symbolic link.
pub fn remove_unused(root: &Path, keep: Option<&str>) -> Result<Vec<Removal>, String> {
    let failed = |path: &Path, err: io::Error| format!("cannot remove {}: {err}", path.display());
    let mut out = Vec::new();
    for path in candidates(root, keep)? {
        let _lock = match lock_dir(&path, FlockOperation::NonBlockingLockExclusive) {
            Ok(lock) => lock,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) if err.raw_os_error() == Some(Errno::WOULDBLOCK.raw_os_error()) => {
                out.push(Removal::InUse(path));
                continue;
            }
            Err(err) => return Err(failed(&path, err)),
        };
        if !is_lane_dir(&path) {
            continue;
        }
        let aside = root.join(format!(".old-{}-{}", std::process::id(), sequence()));
        let doomed = if fs::rename(&path, &aside).is_ok() { aside } else { path.clone() };
        fs::remove_dir_all(&doomed).map_err(|err| failed(&doomed, err))?;
        out.push(Removal::Removed(path));
    }
    Ok(out)
}

/// Whether `dir` is a lane directory drawbar wrote: it holds [`MARKER`] with [`MARKER_TEXT`], and
/// besides it only a `cargo-lane` directory whose `bin`, `npm` and `lib` directories hold only regular
/// files. Anything else in it is not drawbar's, so the directory stays.
fn is_lane_dir(dir: &Path) -> bool {
    let only = |dir: &Path, allowed: &dyn Fn(&OsStr, fs::FileType) -> bool| {
        fs::read_dir(dir).is_ok_and(|entries| {
            entries.into_iter().all(|entry| {
                entry.is_ok_and(|entry| entry.file_type().is_ok_and(|kind| allowed(&entry.file_name(), kind)))
            })
        })
    };
    let files = |_: &OsStr, kind: fs::FileType| kind.is_file();
    let parts = |name: &OsStr, kind: fs::FileType| {
        let path = dir.join("cargo-lane").join(name);
        kind.is_dir()
            && if name == "npm" {
                only(&path, &|name, kind| {
                    matches!(name.to_str(), Some("playwright" | "vitest" | "vite" | "tsc")) && kind.is_file()
                })
            } else {
                (name == "bin" || name == "lib") && only(&path, &files)
            }
    };
    let marked = fs::symlink_metadata(dir.join(MARKER)).is_ok_and(|meta| meta.is_file())
        && fs::read(dir.join(MARKER)).is_ok_and(|text| text == MARKER_TEXT.as_bytes());
    marked
        && only(dir, &|name, kind| {
            (name == MARKER && kind.is_file())
                || (kind.is_dir() && name == "cargo-lane" && only(&dir.join("cargo-lane"), &parts))
        })
}

/// How the lane directory `dir` differs from what [`ensure`] writes: one line per difference, each
/// naming its path below `dir`, and none when `dir` holds [`MARKER`] and every file of [`FILES`] as
/// this binary carries it, a script with its owner's execute bit, and nothing else.
///
/// # Errors
///
/// The error from reading `dir` itself, `NotFound` when nothing is there.
pub fn differences(dir: &Path) -> io::Result<Vec<String>> {
    if !dir.symlink_metadata()?.is_dir() {
        return Ok(vec!["it is not a directory".to_owned()]);
    }
    let mut out = Vec::new();
    let mut compare = |rel: &str, want: &[u8], executable: bool| {
        let path = dir.join(rel);
        match path.symlink_metadata() {
            Err(err) if err.kind() == io::ErrorKind::NotFound => out.push(format!("{rel} is missing")),
            Err(err) => out.push(format!("cannot read {rel}: {err}")),
            Ok(meta) if !meta.is_file() => out.push(format!("{rel} is not a regular file")),
            Ok(meta) => match fs::read(&path) {
                Err(err) => out.push(format!("cannot read {rel}: {err}")),
                Ok(got) if got != want => out.push(format!("{rel} differs")),
                Ok(_) if executable && meta.mode() & 0o100 == 0 => out.push(format!("{rel} is not executable")),
                Ok(_) => {}
            },
        }
    };
    compare(MARKER, MARKER_TEXT.as_bytes(), false);
    for file in FILES {
        compare(file.path, file.contents.as_bytes(), file.executable);
    }
    let mut known: Vec<&str> = vec![MARKER, "cargo-lane", "cargo-lane/bin", "cargo-lane/lib", "cargo-lane/npm"];
    known.extend(FILES.iter().map(|file| file.path));
    for parent in ["", "cargo-lane", "cargo-lane/bin", "cargo-lane/lib", "cargo-lane/npm"] {
        let Ok(entries) = fs::read_dir(dir.join(parent)) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let rel = if parent.is_empty() {
                name.to_string_lossy().into_owned()
            } else {
                format!("{parent}/{}", name.to_string_lossy())
            };
            if !known.contains(&rel.as_str()) {
                out.push(format!("{rel} is not a file drawbar carries"));
            }
        }
    }
    Ok(out)
}

/// Whether `name` is one drawbar gives an entry of the lane root: a lane directory
/// ([`dir_name`]), or one [`ensure`] or [`remove_unused`] is writing or removing.
fn is_ours(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    let numbered = |rest: &str| {
        rest.split_once('-').is_some_and(|(pid, seq)| {
            [pid, seq].iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
    };
    if let Some(rest) = name.strip_prefix(".tmp-").or_else(|| name.strip_prefix(".old-")) {
        return numbered(rest);
    }
    name.rsplit_once('-').is_some_and(|(version, digest)| {
        version.starts_with(|c: char| c.is_ascii_digit())
            && digest.len() == 16
            && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

#[cfg(test)]
mod tests;
