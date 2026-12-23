//! The per-repository lease: an exclusive `flock` on `<common-dir>/drawbar-lease.lock` that
//! shared-state commands hold while git runs, so linked worktrees of one clone take turns
//! rewriting refs and packs instead of racing on them.
//!
//! The lock file is opened close-on-exec, so git and anything git starts never inherit it, and the
//! kernel releases it the moment the shim exits, however it exits.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use rustix::fs::{FlockOperation, Mode, RawMode, Timespec, Timestamps, UTIME_NOW, UTIME_OMIT, flock, futimens};
use rustix::io::Errno;
use rustix::process::umask;

use serde_json::{Value, json};

use crate::{events, shim};

/// Lock file name inside the repository's common directory.
pub const LOCK_FILE: &str = "drawbar-lease.lock";
/// Environment variable with the lease wait in whole seconds. It beats every other source.
pub const WAIT_ENV: &str = "DRAWBAR_LEASE_WAIT";
/// The shell wrapper's name for [`WAIT_ENV`], read when [`WAIT_ENV`] is unset.
pub const LEGACY_WAIT_ENV: &str = "AGENT_GIT_LEASE_WAIT";
/// Exit status when the lease was not taken, because it stayed held past the wait or the lock file
/// could not be opened or locked, and when drawbar ended a stalled fetch to free it: `EX_TEMPFAIL`
/// from `sysexits.h`.
pub const TIMED_OUT: u8 = 75;
/// The shortest lease wait the shim records in the event log. A wait that ends without the lease is
/// recorded whatever its length.
pub const SLOW_WAIT: Duration = Duration::from_millis(100);

/// The lock file for the repository that `context` (the caller's `-C`, `-c`, `--git-dir`,
/// `--work-tree`, `--bare` and `--config-env`, in order) selects, or `None` when git cannot name
/// its common directory, such as outside a repository.
///
/// Git may print the common directory relative to the directory it runs in, so the answer is
/// resolved against the directory the caller's `-C` flags lead to. The shim does not ask for
/// `--path-format=absolute`, because git before 2.31 prints that option back and exits 0.
#[must_use]
pub fn lock_path(real_git: &Path, context: &[&OsStr], depth: u32) -> Option<PathBuf> {
    let dir = start_dir(context)?.join(common_dir(real_git, context, depth)?);
    (dir.is_absolute() && dir.is_dir()).then(|| dir.join(LOCK_FILE))
}

fn common_dir(real_git: &Path, context: &[&OsStr], depth: u32) -> Option<PathBuf> {
    let query = ["rev-parse", "--git-common-dir"].map(OsString::from);
    let args = context.iter().map(|&a| a.to_owned()).chain(query);
    let out = shim::command(real_git, args, depth)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let mut dir = out.stdout;
    if dir.last() == Some(&b'\n') {
        dir.pop();
    }
    (!dir.is_empty()).then(|| PathBuf::from(OsString::from_vec(dir)))
}

/// The directory git starts from: this process's working directory, moved by each non-empty `-C`.
fn start_dir(context: &[&OsStr]) -> Option<PathBuf> {
    Some(start_dir_from(std::env::current_dir().ok()?, context))
}

/// The directory git starts from when it runs in `dir`: `dir`, moved by each non-empty `-C` in
/// `context`.
#[must_use]
pub fn start_dir_from(mut dir: PathBuf, context: &[&OsStr]) -> PathBuf {
    let mut flags = context.iter();
    while let Some(&flag) = flags.next() {
        let takes_value = ["-C", "-c", "--git-dir", "--work-tree", "--config-env"].iter().any(|f| flag == *f);
        let value = if takes_value { flags.next() } else { None };
        if let Some(value) = value.filter(|v| flag == "-C" && !v.is_empty()) {
            dir.push(value);
        }
    }
    dir
}

/// How long to wait for the lease: [`WAIT_ENV`], else [`LEGACY_WAIT_ENV`], else `config_secs`.
///
/// An empty variable counts as unset. A value that is not a whole number of seconds is skipped
/// after one warning line passed to `warn`.
pub fn wait(
    var: impl Fn(&str) -> Option<OsString>,
    config_secs: impl FnOnce() -> u64,
    mut warn: impl FnMut(&str),
) -> Duration {
    for name in [WAIT_ENV, LEGACY_WAIT_ENV] {
        let Some(value) = var(name).filter(|v| !v.is_empty()) else { continue };
        match value.to_str().and_then(|v| v.parse::<u64>().ok()) {
            Some(secs) => return Duration::from_secs(secs),
            None => warn(&escape(&format!(
                "drawbar: ignoring {name}={}: not a whole number of seconds",
                value.to_string_lossy()
            ))),
        }
    }
    Duration::from_secs(config_secs())
}

/// Why the lease was not taken.
#[derive(Debug)]
pub enum AcquireError {
    /// The lock file could not be opened or locked.
    Io(io::Error),
    /// Another process held the lease for the whole wait.
    TimedOut,
}

/// Takes the lease at `path`, waiting up to `wait` for another holder to release it.
///
/// The lease is held until the returned file is dropped or the process exits.
///
/// # Errors
///
/// [`AcquireError::TimedOut`] when the lease stays held for `wait`, [`AcquireError::Io`] when the
/// lock file cannot be opened or locked.
pub fn acquire(path: &Path, wait: Duration) -> Result<File, AcquireError> {
    let file = match create(path) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => File::open(path),
        created => created,
    }
    .map_err(AcquireError::Io)?;
    match lock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => return Ok(stamp(file)),
        Err(Errno::WOULDBLOCK) if !wait.is_zero() => {}
        Err(Errno::WOULDBLOCK) => return Err(AcquireError::TimedOut),
        Err(err) => return Err(AcquireError::Io(err.into())),
    }
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let locked = lock(&file, FlockOperation::LockExclusive).map(|()| file);
        let _ = tx.send(locked);
    });
    match rx.recv_timeout(wait) {
        Ok(Ok(file)) => Ok(stamp(file)),
        Ok(Err(err)) => Err(AcquireError::Io(err.into())),
        Err(_) => Err(AcquireError::TimedOut),
    }
}

/// Sets the lock file's modification time to now, so `drawbar doctor` can tell how long the lease
/// has been held. A user who cannot write the file leaves it as it was.
fn stamp(file: File) -> File {
    let now = Timespec { tv_sec: 0, tv_nsec: UTIME_NOW };
    let omit = Timespec { tv_sec: 0, tv_nsec: UTIME_OMIT };
    let _ = futimens(&file, &Timestamps { last_access: omit, last_modification: now });
    file
}

/// Creates the lock file as `0644` whatever the caller's umask, so every user of the repository can
/// open it to lock it from the moment it exists.
fn create(path: &Path) -> io::Result<File> {
    with_umask(0o022, || OpenOptions::new().read(true).write(true).create_new(true).mode(0o644).open(path))
}

/// Runs `f` with the process umask set to `mask`, then puts the umask back.
///
/// The umask belongs to the whole process, so every caller that changes it goes through here and
/// takes turns. A process that starts children from several threads, as `drawbard` does, spawns
/// them inside `f` so each child starts with the umask it was meant to have.
pub fn with_umask<T>(mask: u32, f: impl FnOnce() -> T) -> T {
    let _turn = UMASK_TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let caller = umask(Mode::from_bits_truncate(RawMode::try_from(mask & 0o777).unwrap_or(0o077)));
    let out = f();
    umask(caller);
    out
}

/// The process umask. Reading it means setting it, so this takes the same turn as [`with_umask`].
#[must_use]
#[allow(clippy::useless_conversion, reason = "the raw mode is u16 on macOS")]
pub fn current_umask() -> u32 {
    let _turn = UMASK_TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let caller = umask(Mode::from_bits_truncate(0o077));
    umask(caller);
    u32::from(caller.bits())
}

static UMASK_TURN: Mutex<()> = Mutex::new(());

fn lock(file: &File, operation: FlockOperation) -> Result<(), Errno> {
    loop {
        match flock(file, operation) {
            Err(Errno::INTR) => {}
            other => return other,
        }
    }
}

/// The event-log record for a wait of `waited` on the lease `lock`, allowed `limit`, by the command
/// `cmd`, that ended with `failed` or with the lease.
#[must_use]
pub fn wait_record(
    src: &str,
    lock: &Path,
    cmd: Option<&str>,
    waited: Duration,
    limit: Duration,
    failed: Option<&AcquireError>,
) -> Value {
    let mut fields = json!({
        "repo": lock.parent().unwrap_or(lock).to_string_lossy(),
        "cmd": cmd,
        "wait_ms": events::millis(waited),
        "limit_secs": limit.as_secs(),
        "outcome": match failed {
            None => "acquired",
            Some(AcquireError::TimedOut) => "timed-out",
            Some(AcquireError::Io(_)) => "error",
        },
    });
    if failed.is_some() {
        fields["exit"] = json!(TIMED_OUT);
    }
    events::record(src, "lease", fields)
}

/// The stderr line for a lease that stayed held past the wait.
#[must_use]
pub fn timeout_diagnostic(path: &Path, wait: Duration) -> String {
    let shown = path.display().to_string();
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-+@%,:=".contains(c);
    let quoted = if shown.chars().all(safe) { shown.clone() } else { format!("'{}'", shown.replace('\'', r"'\''")) };
    escape(&format!(
        "drawbar: gave up after {}s waiting for the lease {shown}; see who holds it with `fuser -v {quoted}`, \
         or set {WAIT_ENV} to wait longer",
        wait.as_secs()
    ))
}

/// The stderr line for a fetch drawbar ended because it made no progress for `limit`.
#[must_use]
pub fn stall_diagnostic(limit: Duration) -> String {
    format!(
        "drawbar: ended `git fetch` after {}s with no progress, to free the lease for this repository; try again, or \
         raise lease.fetch_stall_secs in the config if the remote can be silent for that long",
        limit.as_secs()
    )
}

/// The event-log record for a fetch the shim ended under the lease `lock` after `limit` with no progress.
#[must_use]
pub fn stall_record(lock: &Path, limit: Duration) -> Value {
    let repo = lock.parent().unwrap_or(lock).to_string_lossy();
    events::record(
        "shim",
        "stalled",
        json!({ "repo": repo, "cmd": "fetch", "limit_secs": limit.as_secs(), "exit": TIMED_OUT }),
    )
}

/// The stderr line for a lock file that could not be opened or locked.
#[must_use]
pub fn io_diagnostic(path: &Path, err: &io::Error) -> String {
    escape(&format!(
        "drawbar: cannot take the lease {}: {err}; git did not run, so make the lock file readable by everyone \
         who runs git in this repository",
        path.display()
    ))
}

fn escape(line: &str) -> String {
    line.replace('\n', "\\n").replace('\r', "\\r")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::time::Instant;

    fn wait_with(vars: &[(&str, &str)], config: u64) -> (Duration, Vec<String>) {
        let vars: HashMap<String, OsString> = vars.iter().map(|(k, v)| ((*k).to_owned(), OsString::from(v))).collect();
        let warnings = RefCell::new(Vec::new());
        let got = wait(|name| vars.get(name).cloned(), || config, |line| warnings.borrow_mut().push(line.to_owned()));
        (got, warnings.into_inner())
    }

    #[test]
    fn start_dir_follows_each_dash_capital_c_only() {
        let here = std::env::current_dir().unwrap();
        let flags = |args: &[&str]| start_dir(&args.iter().map(OsStr::new).collect::<Vec<_>>()).unwrap();
        assert_eq!(flags(&[]), here);
        assert_eq!(flags(&["-C", "acme", "-C", "widgets"]), here.join("acme/widgets"));
        assert_eq!(flags(&["-C", "/srv/acme", "-C", ""]), PathBuf::from("/srv/acme"));
        assert_eq!(flags(&["-c", "-C", "--git-dir", "-C", "--bare", "--git-dir=x"]), here);
    }

    #[test]
    fn wait_prefers_drawbar_then_legacy_then_config() {
        let secs = |vars: &[(&str, &str)]| wait_with(vars, 120).0.as_secs();
        assert_eq!(secs(&[]), 120);
        assert_eq!(secs(&[(LEGACY_WAIT_ENV, "7")]), 7);
        assert_eq!(secs(&[(WAIT_ENV, "3"), (LEGACY_WAIT_ENV, "7")]), 3);
        assert_eq!(secs(&[(WAIT_ENV, "0"), (LEGACY_WAIT_ENV, "7")]), 0);
        assert_eq!(secs(&[(WAIT_ENV, ""), (LEGACY_WAIT_ENV, "7")]), 7);
    }

    #[test]
    fn wait_skips_a_bad_value_with_one_warning() {
        let (got, warnings) = wait_with(&[(WAIT_ENV, "2.5"), (LEGACY_WAIT_ENV, "9")], 120);
        assert_eq!(got.as_secs(), 9);
        assert_eq!(warnings, ["drawbar: ignoring DRAWBAR_LEASE_WAIT=2.5: not a whole number of seconds"]);
        let (got, warnings) = wait_with(&[(LEGACY_WAIT_ENV, "-1\nx")], 30);
        assert_eq!(got.as_secs(), 30);
        assert_eq!(warnings, ["drawbar: ignoring AGENT_GIT_LEASE_WAIT=-1\\nx: not a whole number of seconds"]);
    }

    #[test]
    fn config_is_not_read_when_the_environment_decides() {
        let got = wait(|name| (name == WAIT_ENV).then(|| OsString::from("4")), || unreachable!(), |_| {});
        assert_eq!(got.as_secs(), 4);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().canonicalize().unwrap().join(format!("drawbar-lease-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(LOCK_FILE)
    }

    #[test]
    fn acquire_waits_for_the_holder_then_times_out() {
        let path = scratch("timeout");
        let held = acquire(&path, Duration::ZERO).unwrap();
        assert!(matches!(acquire(&path, Duration::ZERO), Err(AcquireError::TimedOut)));
        let started = Instant::now();
        assert!(matches!(acquire(&path, Duration::from_millis(200)), Err(AcquireError::TimedOut)));
        assert!(started.elapsed() >= Duration::from_millis(200));
        drop(held);
        drop(acquire(&path, Duration::from_secs(5)).unwrap());
    }

    #[test]
    fn acquire_takes_the_lease_as_soon_as_it_is_released() {
        let path = scratch("handover");
        let held = acquire(&path, Duration::ZERO).unwrap();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        let started = Instant::now();
        acquire(&path, Duration::from_secs(10)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        release.join().unwrap();
    }

    #[test]
    fn acquire_locks_a_lock_file_it_cannot_write() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch("read-only");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let held = acquire(&path, Duration::ZERO).unwrap();
        assert!(matches!(acquire(&path, Duration::ZERO), Err(AcquireError::TimedOut)));
        drop(held);
    }

    #[test]
    fn acquire_creates_a_lock_file_every_user_can_read() {
        let path = scratch("mode");
        drop(acquire(&path, Duration::ZERO).unwrap());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
    }

    #[test]
    fn acquire_reports_a_missing_directory() {
        let path = scratch("missing").with_file_name("no-such-dir").join(LOCK_FILE);
        assert!(matches!(acquire(&path, Duration::ZERO), Err(AcquireError::Io(_))));
    }

    #[test]
    fn wait_records_name_the_repository_and_exit_75_when_the_lease_was_not_taken() {
        let lock = Path::new("/srv/acme/widgets.git/drawbar-lease.lock");
        let ok = wait_record("shim", lock, Some("fetch"), Duration::from_millis(1500), Duration::from_secs(120), None);
        assert_eq!(ok["event"], "lease");
        assert_eq!(ok["repo"], "/srv/acme/widgets.git");
        assert_eq!(ok["cmd"], "fetch");
        assert_eq!(ok["wait_ms"], 1500);
        assert_eq!(ok["limit_secs"], 120);
        assert_eq!(ok["outcome"], "acquired");
        assert!(ok.get("exit").is_none());
        let late = wait_record("shim", lock, None, Duration::ZERO, Duration::ZERO, Some(&AcquireError::TimedOut));
        assert_eq!(
            (late["outcome"].as_str(), late["exit"].as_u64(), late["cmd"].is_null()),
            (Some("timed-out"), Some(75), true)
        );
        let broken = AcquireError::Io(io::Error::other("acme"));
        assert_eq!(wait_record("shim", lock, None, Duration::ZERO, Duration::ZERO, Some(&broken))["outcome"], "error");
    }

    #[test]
    fn diagnostics_are_one_line_naming_the_lock_and_fuser() {
        let path = Path::new("/srv/acme/widgets.git/drawbar-lease.lock");
        let line = timeout_diagnostic(path, Duration::from_secs(120));
        assert!(line.starts_with("drawbar: gave up after 120s"), "{line}");
        assert!(line.contains("fuser -v /srv/acme/widgets.git/drawbar-lease.lock"), "{line}");
        assert!(line.contains(WAIT_ENV), "{line}");
        let odd = timeout_diagnostic(Path::new("/srv/a\nb/drawbar-lease.lock"), Duration::ZERO);
        assert!(!odd.contains('\n'), "{odd:?}");
        let spaced = timeout_diagnostic(Path::new("/srv/it's acme/drawbar-lease.lock"), Duration::ZERO);
        assert!(spaced.contains(r"`fuser -v '/srv/it'\''s acme/drawbar-lease.lock'`"), "{spaced}");
    }
}
