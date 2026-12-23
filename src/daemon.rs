//! `drawbard`, run as `drawbar daemon`: a per-user fetch coalescer on a private Unix socket.
//!
//! Each connection carries one [`Request`]: a `git fetch` exactly as the caller would run it. The
//! request itself is its [`Key`], so two requests share a fetch only when they would start the same
//! git with the same arguments, environment and umask in the same directory. The first caller with a
//! key runs one real fetch under the per-repo lease; callers with the same key that arrive while it
//! runs join it and get its exit status, stdout and stderr, as long as the repository is still as
//! that fetch found it. With `drawbard.coalesce_ttl_secs` above `0`, a successful fetch also answers
//! later requests with its key for that many seconds, as long as the repository's config, current
//! branch and `FETCH_HEAD` are still as that fetch left them.
//!
//! The daemon refuses anything it does not run, and the caller then runs its own fetch under the
//! lease. See ADR 0014.
//!
//! With `drawbard.share_worktrees` on, a request that passes the rules in [`share`] is seated under a
//! repository key instead, which leaves out the working directory and some of the environment, so
//! equivalent fetches from different worktrees of one clone share one fetch. A caller from another
//! worktree then adopts the result under the lease: drawbard checks that the repository is still as
//! the fetch left it and writes the caller's own `FETCH_HEAD`. See ADR 0037.
//!
//! After each answer it appends one record to the [`events`] log: the fetch it ran, the fetch it
//! joined or reused, its lease wait that ran out, or why it refused the request or gave no answer.
//! Every record of a request it read carries an id of its key, equal for equal keys within one
//! run of the daemon, and an id of each part of the key and of each environment variable in it, so
//! the log shows which part differs between two requests. See ADR 0035.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::hash::Hash;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::config::{self, Config};
use crate::lease::{self, AcquireError};
use crate::protocol::{self, MAX_REQUEST, Request, Response, Status};
use crate::resolve::{self, DEPTH_ENV};
use crate::stall::Watch;
use crate::worktree::trust;
use crate::{args, events, shim};

pub mod error;
mod key_id;
pub mod share;

use error::{ErrorClass, Failure};
use key_id::KeyIds;
use share::{Eligible, Narrow, RepoKey};

/// The lock file beside the socket that keeps a second daemon from taking it over.
pub const LOCK_FILE: &str = "drawbard.lock";
/// Environment variables left out of the key: the shell's bookkeeping, which no git reads.
pub const IGNORED_ENV: [&str; 4] = ["PWD", "OLDPWD", "SHLVL", "_"];
/// What drawbard sends to `$NOTIFY_SOCKET` once its socket listens, so that systemd's start of the
/// `Type=notify` unit returns only then. See ADR 0021.
pub const READY: &[u8] = b"READY=1";
const USAGE: &str = "\
Usage: drawbar daemon

Run drawbard, which runs one git fetch for each set of equivalent fetches in flight and hands its
result to every caller. It listens on $XDG_RUNTIME_DIR/drawbar/drawbard.sock and stops on SIGTERM
or SIGINT once the fetches it is running finish.";
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs the daemon until a signal stops it.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    run_observed(args, |_| {})
}

/// Runs the same server with an in-process observer attached before it accepts connections.
pub fn run_observed(args: impl IntoIterator<Item = OsString>, observe: impl FnOnce(Arc<Daemon>)) -> ExitCode {
    match args.into_iter().next() {
        None => {}
        Some(arg) if arg == "-h" || arg == "--help" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(arg) => {
            eprintln!("drawbar: unexpected argument '{}' (run `drawbar daemon --help`)", arg.to_string_lossy());
            return ExitCode::from(2);
        }
    }
    if rustix::process::setsid().is_err() && File::open("/dev/tty").is_ok() {
        eprintln!(
            "drawbar: cannot start drawbard: it has a controlling terminal, which the fetches it runs could prompt \
             on; run it as a service or under `setsid`"
        );
        return ExitCode::FAILURE;
    }
    let settings = config::load();
    let Some(socket) = protocol::socket_path(|name| env::var_os(name)) else {
        eprintln!("drawbar: cannot start drawbard: XDG_RUNTIME_DIR is not set to an absolute path");
        return ExitCode::FAILURE;
    };
    let server = match Server::bind(&socket) {
        Ok(server) => server,
        Err(message) => {
            eprintln!("drawbar: cannot start drawbard: {message}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("drawbard: listening on {}", socket.display());
    let daemon = Daemon { events: events::path(|name| env::var_os(name)), ..Daemon::new(&settings) };
    if daemon.ids.is_none() {
        eprintln!("drawbard: cannot read /dev/urandom, so the event log's records carry no key");
    }
    let daemon = Arc::new(daemon);
    observe(Arc::clone(&daemon));
    server.serve(daemon)
}

/// The bound socket and the lock that makes this daemon its only owner.
struct Server {
    listener: UnixListener,
    socket: PathBuf,
    inode: u64,
    _lock: File,
}

impl Server {
    /// Checks that no other user can replace the runtime directory, makes the socket directory private, takes the instance lock, replaces a stale socket, and
    /// binds a new one with mode `0600`. Runs before any thread starts, so the umask change reaches
    /// no other file.
    fn bind(socket: &Path) -> Result<Self, String> {
        let dir = socket.parent().ok_or("the socket path has no directory")?;
        protocol::trusted_dir(dir.parent().ok_or("the socket directory has no parent")?)?;
        private_dir(dir)?;
        let lock = instance_lock(&dir.join(LOCK_FILE))?;
        match fs::symlink_metadata(socket) {
            Ok(meta) if meta.file_type().is_socket() => {
                fs::remove_file(socket)
                    .map_err(|err| format!("cannot remove the stale {}: {err}", socket.display()))?;
            }
            Ok(_) => return Err(format!("{} exists and is not a socket; remove it", socket.display())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("cannot inspect {}: {err}", socket.display())),
        }
        let listener = lease::with_umask(0o177, || UnixListener::bind(socket))
            .map_err(|err| format!("cannot listen on {}: {err}", socket.display()))?;
        fs::set_permissions(socket, Permissions::from_mode(0o600))
            .map_err(|err| format!("cannot make {} private: {err}", socket.display()))?;
        let inode =
            fs::symlink_metadata(socket).map_err(|err| format!("cannot inspect {}: {err}", socket.display()))?;
        Ok(Self { listener, socket: socket.to_path_buf(), inode: inode.ino(), _lock: lock })
    }

    /// Answers connections, one thread each, until `SIGTERM`, `SIGINT` or `SIGHUP`. On a signal it
    /// removes the socket, so new callers take the lease, waits for open connections to be answered,
    /// and exits 0.
    fn serve(self, daemon: Arc<Daemon>) -> ExitCode {
        let open = Arc::new(Open::default());
        let mut signals = match Signals::new([SIGTERM, SIGINT, SIGHUP]) {
            Ok(signals) => signals,
            Err(err) => {
                eprintln!("drawbar: cannot start drawbard: cannot handle signals: {err}");
                return ExitCode::FAILURE;
            }
        };
        let stop = {
            let open = Arc::clone(&open);
            let (socket, inode) = (self.socket.clone(), self.inode);
            move || {
                if signals.forever().next().is_some() {
                    if fs::symlink_metadata(&socket).is_ok_and(|meta| meta.ino() == inode) {
                        let _ = fs::remove_file(&socket);
                    }
                    open.wait_idle();
                    std::process::exit(0);
                }
            }
        };
        thread::spawn(stop);
        if let Err(err) = notify_ready(env::var_os("NOTIFY_SOCKET").as_deref()) {
            eprintln!("drawbard: cannot tell systemd it is ready through $NOTIFY_SOCKET: {err}");
        }
        for stream in self.listener.incoming() {
            match stream {
                Ok(stream) => {
                    let seat = Open::enter(&open);
                    let daemon = Arc::clone(&daemon);
                    thread::spawn(move || {
                        daemon.handle(stream);
                        drop(seat);
                    });
                }
                Err(err) => eprintln!("drawbard: cannot accept a connection: {err}"),
            }
        }
        ExitCode::FAILURE
    }
}

/// Sends [`READY`] to the service manager's socket `target`, a path or, after `@`, a Linux abstract
/// socket name. Does nothing when `target` is unset or empty, as for a daemon run by hand.
fn notify_ready(target: Option<&OsStr>) -> io::Result<()> {
    let Some(target) = target.filter(|target| !target.is_empty()) else {
        return Ok(());
    };
    let sender = UnixDatagram::unbound()?;
    match target.as_bytes() {
        [b'@', name @ ..] => send_abstract(&sender, name),
        [b'/', ..] => sender.send_to(READY, target).map(drop),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is neither an absolute path nor an abstract socket name", target.to_string_lossy()),
        )),
    }
}

#[cfg(target_os = "linux")]
fn send_abstract(sender: &UnixDatagram, name: &[u8]) -> io::Result<()> {
    use std::os::linux::net::SocketAddrExt;
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    sender.send_to_addr(READY, &addr).map(drop)
}

#[cfg(not(target_os = "linux"))]
fn send_abstract(_: &UnixDatagram, _: &[u8]) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "abstract socket names are Linux-only"))
}

/// Creates `dir` as `0700` when it is missing; refuses one that is a symlink, not a directory, or
/// owned by another user; and takes group and other access away from one that has it.
fn private_dir(dir: &Path) -> Result<(), String> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(format!("cannot create {}: {err}", dir.display())),
    }
    let meta = fs::symlink_metadata(dir).map_err(|err| format!("cannot inspect {}: {err}", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(format!("{} belongs to another user", dir.display()));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, Permissions::from_mode(0o700))
            .map_err(|err| format!("cannot make {} private: {err}", dir.display()))?;
    }
    Ok(())
}

fn instance_lock(path: &Path) -> Result<File, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    match flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(file),
        Err(Errno::WOULDBLOCK) => Err(format!("another drawbard holds {}", path.display())),
        Err(err) => Err(format!("cannot lock {}: {err}", path.display())),
    }
}

/// Counts connections still being answered, so a stop can wait for them.
#[derive(Default)]
struct Open {
    count: Mutex<usize>,
    idle: Condvar,
}

struct Seat(Arc<Open>);

impl Open {
    fn enter(open: &Arc<Self>) -> Seat {
        *lock(&open.count) += 1;
        Seat(Arc::clone(open))
    }

    fn wait_idle(&self) {
        let mut count = lock(&self.count);
        while *count > 0 {
            count = self.idle.wait(count).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        *lock(&self.0.count) -= 1;
        self.0.idle.notify_all();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a fetch left behind for every caller that shares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// How the fetch ended.
    pub status: Status,
    /// Its standard output.
    pub stdout: Vec<u8>,
    /// Its standard error.
    pub stderr: Vec<u8>,
    /// The repository as the fetch found it, which a caller that joined it must still find to keep
    /// its result. `None` when no fetch started.
    pub start: Option<View>,
    /// The repository as the fetch left it, which a later request must still find to reuse the
    /// result. `None` for a result that is never reused.
    pub state: Option<State>,
    /// Where the fetch's runner spent its time, for the event log. `None` when nothing was timed.
    pub took: Option<Took>,
    /// What callers from other worktrees need of a fetch run under a repository key. `None` under
    /// ADR 0014's key.
    pub shared: Option<Shared>,
    /// The classified error and redacted `fatal:`/`error:` line when a fetch git ran ended with a
    /// nonzero exit or a signal. `None` for exit 0 or when git did not run.
    pub failure: Option<Failure>,
}

/// What a fetch run under a repository key left for callers from other worktrees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shared {
    /// The first caller's `FETCH_HEAD`, whose callers are served as under ADR 0014.
    leader: PathBuf,
    /// What another caller adopts, `None` when the result answers no other worktree: the fetch
    /// failed, the repository was not as the key had it or changed while git ran, its state could
    /// not be read, or its `FETCH_HEAD` was too large to keep.
    adopt: Option<Adopt>,
}

/// A result another worktree can adopt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adopt {
    /// The `FETCH_HEAD` the fetch wrote, `None` when it left the file as it was.
    fetch_head: Option<Vec<u8>>,
    /// The repository's remote-tracking refs, tags and shallow file as the fetch left them.
    refs: [u8; 32],
}

/// The largest `FETCH_HEAD` a shared fetch keeps for other worktrees.
pub const MAX_FETCH_HEAD: u64 = 1 << 20;

/// Where a fetch's runner spent its time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Took {
    /// The repository's common directory.
    pub repo: PathBuf,
    /// How long the runner waited for the lease.
    pub lease_wait: Duration,
    /// The longest it was allowed to wait.
    pub limit: Duration,
    /// How long git ran, or, when the lease was not taken, `timed-out` or `error`.
    pub ran: Result<Duration, &'static str>,
}

/// What a fetch's result depends on beyond the request: the `FETCH_HEAD` it writes, the effective
/// config with the identity of every file it came from, and the current branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    fetch_head: PathBuf,
    config: [u8; 32],
    head: Option<Vec<u8>>,
}

/// The repository after a fetch, and the `FETCH_HEAD` the fetch wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    view: View,
    written: Option<Stamp>,
}

type Stamp = (u64, u64, u64, i64, i64, i64, i64);

/// Why a seat in the table got no outcome: the fetch's runner stopped without one.
pub const NO_OUTCOME: &str = "drawbard stopped running the fetch before it finished";

/// A fetch's result for its callers, or the one line saying why the daemon did not run it.
pub type Answer = Result<Arc<Outcome>, String>;

/// The single-flight table: one running fetch per key, and with a TTL, recent successful results.
pub struct Table<K> {
    slots: Mutex<HashMap<K, Slot>>,
    ttl: Duration,
}

enum Slot {
    Running(Arc<Flight>),
    Done(Arc<Outcome>, Instant),
}

#[derive(Default)]
struct Flight {
    result: Mutex<Option<Answer>>,
    ready: Condvar,
    joiners: AtomicUsize,
    // Only callers already waiting on this flight may keep its lease. Cached outcomes outlive it.
    adoptions: OnceLock<Adoptions>,
}

struct Adoptions {
    lease: File,
    active: Mutex<usize>,
    available: Condvar,
    writes: Mutex<()>,
}

struct AdoptionPermit<'a>(&'a Adoptions);

impl Adoptions {
    fn new(lease: File) -> Self {
        Self { lease, active: Mutex::new(0), available: Condvar::new(), writes: Mutex::new(()) }
    }

    fn enter(&self) -> AdoptionPermit<'_> {
        const MAX_CHECKS: usize = 8;
        let mut active =
            self.available.wait_while(lock(&self.active), |n| *n >= MAX_CHECKS).unwrap_or_else(PoisonError::into_inner);
        *active += 1;
        AdoptionPermit(self)
    }

    fn holds(&self, path: &Path) -> bool {
        let (Ok(held), Ok(named)) = (self.lease.metadata(), fs::metadata(path)) else { return false };
        (held.dev(), held.ino()) == (named.dev(), named.ino())
    }
}

impl Drop for AdoptionPermit<'_> {
    fn drop(&mut self) {
        *lock(&self.0.active) -= 1;
        self.0.available.notify_one();
    }
}

impl Flight {
    fn wait(&self) -> Answer {
        let mut result = lock(&self.result);
        loop {
            if let Some(result) = result.as_ref() {
                return result.clone();
            }
            result = self.ready.wait(result).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn settle(&self, result: Answer) {
        *lock(&self.result) = Some(result);
        self.ready.notify_all();
    }
}

enum Place {
    Lead(Arc<Flight>),
    Join(Arc<Flight>),
    Cached(Arc<Outcome>),
}

/// How a request was answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    /// This request's own fetch, with the number of requests it answered while it ran, this one
    /// included.
    Ran {
        /// Callers that waited on this fetch, the one that ran it included.
        waiters: usize,
    },
    /// Another caller's fetch that was running when this request arrived.
    Joined,
    /// A finished fetch's result, still current within the TTL.
    Reused,
}

impl<K: Hash + Eq + Clone> Table<K> {
    /// A table that keeps successful results for `ttl` after they finish; zero keeps none.
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        Self { slots: Mutex::new(HashMap::new()), ttl }
    }

    /// Runs `fetch` for `key` unless a fetch with the same key is running, or finished within the
    /// TTL with a result that `fresh` accepts; then returns that fetch's answer instead. A joined
    /// fetch whose outcome `joinable` rejects is not this caller's, which seats itself again. The
    /// flag says whether the answer came from another caller's fetch. A joiner whose runner
    /// panicked gets [`NO_OUTCOME`].
    pub fn run(
        &self,
        key: K,
        fresh: impl Fn(&Outcome) -> bool,
        joinable: impl Fn(&Outcome) -> bool,
        fetch: impl FnOnce() -> Result<Outcome, String>,
    ) -> (Answer, bool) {
        let (answer, served) = self.serve(key, fresh, joinable, fetch);
        (answer, !matches!(served, Served::Ran { .. }))
    }

    /// [`Table::run`], saying how the answer was served.
    pub fn serve(
        &self,
        key: K,
        fresh: impl Fn(&Outcome) -> bool,
        joinable: impl Fn(&Outcome) -> bool,
        fetch: impl FnOnce() -> Result<Outcome, String>,
    ) -> (Answer, Served) {
        let (answer, served, _) = self.serve_in_flight(key, fresh, joinable, |_| fetch());
        (answer, served)
    }

    fn serve_in_flight(
        &self,
        key: K,
        fresh: impl Fn(&Outcome) -> bool,
        joinable: impl Fn(&Outcome) -> bool,
        fetch: impl FnOnce(&Flight) -> Result<Outcome, String>,
    ) -> (Answer, Served, Option<Arc<Flight>>) {
        let flight = loop {
            match self.place(&key, &fresh) {
                Place::Cached(outcome) => return (Ok(outcome), Served::Reused, None),
                Place::Join(flight) => {
                    let answer = flight.wait();
                    if answer.as_ref().is_ok_and(|outcome| !joinable(outcome)) {
                        continue;
                    }
                    return (answer, Served::Joined, Some(flight));
                }
                Place::Lead(flight) => break flight,
            }
        };
        let mut lead = Lead { table: self, key: Some(key), flight };
        let answer = fetch(&lead.flight).map(Arc::new);
        let joiners = lead.finish(answer.clone());
        (answer, Served::Ran { waiters: joiners + 1 }, None)
    }

    /// Seats `key`. A finished result is checked with `fresh` outside the table's lock, because the
    /// check runs git, and is used only if it is still in the table and unexpired after the check; a
    /// result it rejects is replaced by a new fetch.
    fn place(&self, key: &K, fresh: &dyn Fn(&Outcome) -> bool) -> Place {
        let mut checked: Option<Arc<Outcome>> = None;
        let mut stale: Option<Arc<Outcome>> = None;
        loop {
            let mut slots = lock(&self.slots);
            let now = Instant::now();
            slots.retain(|_, slot| !matches!(slot, Slot::Done(_, at) if now.duration_since(*at) >= self.ttl));
            let same = |seen: &Option<Arc<Outcome>>, outcome: &Arc<Outcome>| {
                seen.as_ref().is_some_and(|seen| Arc::ptr_eq(seen, outcome))
            };
            let outcome = match slots.get(key) {
                Some(Slot::Running(flight)) => {
                    flight.joiners.fetch_add(1, Ordering::Relaxed);
                    return Place::Join(Arc::clone(flight));
                }
                Some(Slot::Done(outcome, _)) if same(&checked, outcome) => return Place::Cached(Arc::clone(outcome)),
                Some(Slot::Done(outcome, _)) if !same(&stale, outcome) => Arc::clone(outcome),
                _ => {
                    let flight = Arc::new(Flight::default());
                    slots.insert(key.clone(), Slot::Running(Arc::clone(&flight)));
                    return Place::Lead(flight);
                }
            };
            drop(slots);
            if fresh(&outcome) {
                checked = Some(outcome);
            } else {
                stale = Some(outcome);
            }
        }
    }
}

struct Lead<'a, K: Hash + Eq> {
    table: &'a Table<K>,
    key: Option<K>,
    flight: Arc<Flight>,
}

impl<K: Hash + Eq> Lead<'_, K> {
    /// Settles the flight with `result` and returns how many callers joined it. The count is read
    /// once the flight has left the table, so no caller can join it after.
    fn finish(&mut self, result: Answer) -> usize {
        let Some(key) = self.key.take() else { return 0 };
        let mut slots = lock(&self.table.slots);
        let ours = matches!(slots.get(&key), Some(Slot::Running(flight)) if Arc::ptr_eq(flight, &self.flight));
        if ours {
            match &result {
                Ok(outcome) if !self.table.ttl.is_zero() && outcome.status.success() && outcome.state.is_some() => {
                    slots.insert(key, Slot::Done(Arc::clone(outcome), Instant::now()));
                }
                _ => {
                    slots.remove(&key);
                }
            }
        }
        let joiners = self.flight.joiners.load(Ordering::Relaxed);
        drop(slots);
        self.flight.settle(result);
        joiners
    }
}

impl<K: Hash + Eq> Drop for Lead<'_, K> {
    fn drop(&mut self) {
        self.finish(Err(NO_OUTCOME.to_owned()));
    }
}

/// Where a request is seated in the table: under ADR 0014's key, whose scope is its worktree, or
/// under ADR 0037's repository key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Seated {
    /// ADR 0014's key.
    Worktree(Key),
    /// ADR 0037's key.
    Repository(RepoKey),
}

/// Under which key a request was answered, for the event log.
enum Scope {
    Worktree(Narrow),
    Repository(RepoKey),
}

/// How a request under the repository key ended: answered, or to be seated again under ADR 0014's
/// key.
enum Taken {
    Answer(Response, Value),
    Reseat,
}

/// What became of a caller's adoption of another worktree's result.
enum Adopted {
    /// The result is the caller's, with its `FETCH_HEAD` written when the flag says so.
    Yes(bool),
    /// The result is no longer current, or the lease was not free in time: seat the caller again.
    Stale,
    /// Writing the caller's `FETCH_HEAD` failed.
    WriteFailed,
}

/// A request's equivalence key: the request itself, with its environment as git gets it. Two
/// requests share a fetch only when they would start the same git, with the same arguments and
/// environment, in the same directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    git: PathBuf,
    cwd: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    umask: u32,
    wait_secs: Option<u64>,
    cwd_id: Option<(u64, u64)>,
}

impl Key {
    /// The key for `request`.
    #[must_use]
    pub fn of(request: &Request) -> Self {
        Self {
            git: request.git.clone(),
            cwd: request.cwd.clone(),
            args: request.args.clone(),
            env: git_env(&request.env),
            umask: request.umask,
            wait_secs: request.wait_secs,
            cwd_id: request.cwd_id,
        }
    }
}

/// The environment the daemon starts git with: the last value of each name, sorted by name,
/// without [`IGNORED_ENV`].
#[must_use]
pub fn git_env(env: &[(OsString, OsString)]) -> Vec<(OsString, OsString)> {
    let last: BTreeMap<_, _> = env.iter().map(|(name, value)| (name, value)).collect();
    last.into_iter()
        .filter(|(name, _)| !IGNORED_ENV.iter().any(|n| name == n))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// The daemon's state: its settings, the single-flight table, and the event log it appends to.
pub struct Daemon {
    table: Table<Seated>,
    lease_secs: u64,
    stall: Duration,
    share_worktrees: bool,
    key_ignore_env: Vec<String>,
    events: Option<PathBuf>,
    ids: Option<KeyIds>,
}

impl Daemon {
    /// A daemon with the given settings.
    #[must_use]
    pub fn new(settings: &Config) -> Self {
        Self {
            table: Table::new(Duration::from_secs(settings.drawbard.coalesce_ttl_secs)),
            lease_secs: settings.lease.timeout_secs,
            stall: Duration::from_secs(settings.lease.fetch_stall_secs),
            share_worktrees: settings.drawbard.share_worktrees,
            key_ignore_env: settings.drawbard.key_ignore_env.clone(),
            events: None,
            ids: KeyIds::random().ok(),
        }
    }

    /// The most callers seated on any one running fetch, including its leader.
    #[must_use]
    pub fn largest_flight(&self) -> usize {
        lock(&self.table.slots)
            .values()
            .filter_map(|slot| match slot {
                Slot::Running(flight) => Some(1 + flight.joiners.load(Ordering::Relaxed)),
                Slot::Done(_, _) => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// Answers one connection, then appends its record to the event log, so the caller never waits
    /// on the write. A [`protocol::probe`], and a connection that closes before a whole request
    /// arrives, ask for no fetch and leave no record. An answer that cannot be written to the caller
    /// served no one, so its record becomes a `fallback`.
    fn handle(&self, mut stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let request = protocol::read_frame(&mut stream, MAX_REQUEST).and_then(|payload| Ok(Request::decode(&payload)?));
        let (response, record) = match request {
            Ok(request) if request.is_probe() => (self.answer(&request), None),
            Ok(request) => self.serve(&request),
            Err(err) => {
                let (response, record) = refused(format!("cannot read the request: {err}"));
                (response, record.filter(|_| err.kind() != io::ErrorKind::UnexpectedEof))
            }
        };
        let delivered = protocol::write_frame(&mut stream, &response.encode()).is_ok();
        if let (Some(log), Some(record)) = (&self.events, record) {
            events::append(log, &undelivered(record, delivered));
        }
    }

    /// Runs or joins the fetch `request` asks for.
    #[must_use]
    pub fn answer(&self, request: &Request) -> Response {
        self.serve(request).0
    }

    /// Runs or joins the fetch `request` asks for, and returns the answer with its event-log record,
    /// which names the request's key and each of its parts.
    #[must_use]
    pub fn serve(&self, request: &Request) -> (Response, Option<Value>) {
        let key = Key::of(request);
        let named = self.ids.as_ref().map(|ids| ids.fields(&key));
        let private = || request.cwd_id.and_then(|_| trust::my_private_group());
        let (response, mut record, scope) =
            match check(request).and_then(|()| only_mine(&request.cwd, private)).and_then(|()| pin_cwd(request)) {
                Err(reason) => {
                    let (response, record) = refused(reason);
                    (response, record, None)
                }
                Ok(cwd) => {
                    let (response, record, scope) = self.seat(request, &cwd, key);
                    drop(cwd);
                    (response, Some(record), Some(scope))
                }
            };
        if let Some(Value::Object(record)) = &mut record {
            if let Some(named) = named {
                record.extend(named);
            }
            match scope {
                Some(Scope::Repository(key)) => {
                    record.insert("scope".into(), json!("repository"));
                    if let Some(ids) = &self.ids {
                        record.insert("key".into(), json!(ids.of_repository(&key)));
                        if let Some(Value::Object(parts)) = record.get_mut("parts") {
                            for (name, id) in ids.repository_parts(&key) {
                                parts.insert(name.into(), json!(id));
                            }
                        }
                    }
                }
                Some(Scope::Worktree(narrow)) => {
                    record.insert("scope".into(), json!("worktree"));
                    record.insert("narrow".into(), json!(narrow.code()));
                }
                None => {}
            }
        }
        (response, record)
    }

    /// Seats `request`, which runs in the pinned directory `cwd`, under the repository key when
    /// `drawbard.share_worktrees` is on and it passes ADR 0037's rules, else under `key`.
    fn seat(&self, request: &Request, cwd: &Pinned, key: Key) -> (Response, Value, Scope) {
        let worktree = |narrow| {
            let pinned = Request { cwd: cwd.path.clone(), env: git_env(&request.env), ..request.clone() };
            let (response, record) = self.take(&pinned, &request.cwd, key.clone());
            (response, record, Scope::Worktree(narrow))
        };
        if !self.share_worktrees {
            return worktree(Narrow::Disabled);
        }
        let env = share::repo_env(&request.env, &self.key_ignore_env);
        let pinned = Request { cwd: cwd.path.clone(), env, ..request.clone() };
        match share::eligible(&pinned) {
            Err(narrow) => worktree(narrow),
            Ok(eligible) => match self.take_shared(&pinned, &request.cwd, &eligible) {
                Taken::Answer(response, record) => (response, record, Scope::Repository(eligible.key)),
                Taken::Reseat => worktree(Narrow::Reseated),
            },
        }
    }

    /// Runs or joins the fetch for `request`, which has passed [`check`] and runs in the pinned
    /// directory the caller named `caller`, under `key`.
    fn take(&self, request: &Request, caller: &Path, key: Key) -> (Response, Value) {
        let mut ran = None;
        let (answer, served) = self.table.serve(
            Seated::Worktree(key),
            |done| still_current(request, done),
            |done| still_as_found(request, done),
            || self.fetch(request, caller, &mut ran, None),
        );
        respond(answer, served, ran, false)
    }

    /// Runs or joins the fetch for `request` under its repository key. A caller from the first
    /// caller's worktree that joins the fetch is served as under ADR 0014; any other caller that
    /// joins it, and every caller that reuses its result, adopts it under the lease. A caller that
    /// finds the result no longer current is seated again under the same key, and one that joined a
    /// failed fetch from another worktree, or could not write its `FETCH_HEAD`, under ADR 0014's.
    fn take_shared(&self, request: &Request, caller: &Path, eligible: &Eligible) -> Taken {
        let mut rejected: Vec<Arc<Outcome>> = Vec::new();
        loop {
            let mut ran = None;
            let (answer, served, flight) = self.table.serve_in_flight(
                Seated::Repository(eligible.key.clone()),
                |done| done.state.is_some() && !rejected.iter().any(|seen| std::ptr::eq(Arc::as_ptr(seen), done)),
                |_| true,
                |flight| self.fetch(request, caller, &mut ran, Some((eligible, flight))),
            );
            let outcome = match (&answer, served) {
                (Ok(outcome), Served::Joined | Served::Reused) => Arc::clone(outcome),
                _ => {
                    let (response, record) = respond(answer, served, ran, false);
                    return Taken::Answer(response, record);
                }
            };
            let leader = outcome.shared.as_ref().map(|shared| &shared.leader);
            if served == Served::Joined && leader == Some(&eligible.fetch_head) {
                drop(flight);
                if still_as_found(request, &outcome) {
                    let (response, record) = respond(answer, served, None, false);
                    return Taken::Answer(response, record);
                }
            } else if !outcome.status.success() {
                return Taken::Reseat;
            } else {
                match self.adopt(request, caller, eligible, &outcome, flight) {
                    Adopted::Yes(written) => {
                        let (response, record) = respond(answer, served, None, written);
                        return Taken::Answer(response, record);
                    }
                    Adopted::WriteFailed => return Taken::Reseat,
                    Adopted::Stale => {}
                }
            }
            rejected.push(outcome);
        }
    }

    fn adopt(
        &self,
        request: &Request,
        caller: &Path,
        eligible: &Eligible,
        outcome: &Outcome,
        flight: Option<Arc<Flight>>,
    ) -> Adopted {
        let Some(adopt) = outcome.shared.as_ref().and_then(|shared| shared.adopt.as_ref()) else {
            return Adopted::Stale;
        };
        let joined = flight.as_ref().and_then(|f| f.adoptions.get());
        let _check = joined.map(Adoptions::enter);
        let Ok(common) = pin_repository(request) else { return Adopted::Stale };
        if common.id != eligible.key.repo {
            return Adopted::Stale;
        }
        let path = common.path.join(lease::LOCK_FILE);
        let own;
        let batch = match joined {
            Some(batch) => batch,
            None => {
                let wait = self.lease_wait(request, |_| {});
                let Ok(held) = acquire(&path, wait) else { return Adopted::Stale };
                own = Adoptions::new(held);
                &own
            }
        };
        if !still_eligible(request, eligible) {
            return Adopted::Stale;
        }
        let Some(mut inputs) = eligible.adoption_inputs(request, &common.path) else { return Adopted::Stale };
        let _write = lock(&batch.writes);
        let refs_match = || refs_state(request, &common.path) == Some(adopt.refs);
        if !eligible.index_matches(request) || !refs_match() {
            return Adopted::Stale;
        }
        if eligible.confirm_config(request, &mut inputs).is_none() {
            return Adopted::Stale;
        }
        let Ok(paths) = share::repository_paths(request) else { return Adopted::Stale };
        // Keep the ref scan last. Git outside the lease can advance refs during any earlier query.
        if !refs_match() {
            return Adopted::Stale;
        }
        let Some(live) = eligible.live_repository(paths, &inputs) else { return Adopted::Stale };
        if !batch.holds(&live.path.join(lease::LOCK_FILE)) || same_dir(caller, request.cwd_id).is_err() {
            return Adopted::Stale;
        }
        let Some(bytes) = &adopt.fetch_head else { return Adopted::Yes(false) };
        match write_fetch_head(request.umask, &eligible.fetch_head, bytes) {
            Ok(()) => Adopted::Yes(true),
            Err(_) => Adopted::WriteFailed,
        }
    }

    /// How long `request` may wait for the lease: the wait the shim sent, else the one its
    /// environment and the config give, passing any diagnostic line to `say`.
    fn lease_wait(&self, request: &Request, say: impl FnMut(&str)) -> Duration {
        match request.wait_secs {
            Some(secs) => Duration::from_secs(secs),
            None => lease::wait(|name| lookup(&request.env, name), || self.lease_secs, say),
        }
    }

    /// Runs the request's fetch under the repository's lease, reading the repository before it and,
    /// with a TTL or under a repository key, after it while still holding the lease. A repository
    /// that changed during the fetch leaves a result that is never reused. Once git has run, `ran`
    /// holds its outcome without the output, even when the fetch then has no answer for its
    /// callers. Under a repository key, `shared` is the caller's eligibility, and the outcome
    /// keeps what callers from other worktrees need to adopt it.
    fn fetch(
        &self,
        request: &Request,
        caller: &Path,
        ran: &mut Option<Outcome>,
        shared: Option<(&Eligible, &Flight)>,
    ) -> Result<Outcome, String> {
        let (shared, flight) = shared.unzip();
        if resolve::is_drawbar_binary(&request.git) {
            return Err("the git path is the drawbar shim, not the real git".to_owned());
        }
        same_dir(caller, request.cwd_id)?;
        let common = pin_repository(request)?;
        let common_dir = real_path(common.path.clone())?;
        let mut stderr = Vec::new();
        let wait = self.lease_wait(request, |line| {
            stderr.extend_from_slice(line.as_bytes());
            stderr.push(b'\n');
        });
        let lock = common.path.join(lease::LOCK_FILE);
        let shown = common_dir.join(lease::LOCK_FILE);
        let asked = Instant::now();
        let acquired = acquire(&lock, wait);
        let took = |ran| Some(Took { repo: common_dir.clone(), lease_wait: asked.elapsed(), limit: wait, ran });
        let leader = |adopt| shared.map(|eligible| Shared { leader: eligible.fetch_head.clone(), adopt });
        let held = match acquired {
            Ok(held) => held,
            Err(err) => {
                let (line, why) = match err {
                    AcquireError::TimedOut => (lease::timeout_diagnostic(&shown, wait), "timed-out"),
                    AcquireError::Io(err) => (lease::io_diagnostic(&shown, &err), "error"),
                };
                stderr.extend_from_slice(line.as_bytes());
                stderr.push(b'\n');
                let status = Status::Exited(i32::from(lease::TIMED_OUT));
                let took = took(Err(why));
                let shared = leader(None);
                return Ok(Outcome {
                    status,
                    stdout: Vec::new(),
                    stderr,
                    start: None,
                    state: None,
                    took,
                    shared,
                    failure: None,
                });
            }
        };
        let lease_wait = asked.elapsed();
        same_dir(caller, request.cwd_id)?;
        let now = pin_repository(request)?.id;
        if now != common.id || shared.is_some_and(|eligible| eligible.key.repo != now) {
            return Err("the repository changed while drawbard waited for its lease".to_owned());
        }
        let (start, before) = snapshot(request)?;
        let keyed = shared.is_some_and(|eligible| still_eligible(request, eligible));
        let head_before = stamp(&start.fetch_head);
        let mut cmd = command(request);
        cmd.args(fetch_args(&request.args));
        same_dir(caller, request.cwd_id)?;
        let started = Instant::now();
        let output =
            capture(&mut cmd, request.umask, true, self.stall).map_err(|err| format!("cannot run git: {err}"))?;
        let ran_for = started.elapsed();
        let after = (shared.is_some() || !self.table.ttl.is_zero()).then(|| snapshot(request).ok()).flatten();
        let unchanged = after.as_ref().filter(|(view, _)| *view == start).map(|(view, read)| (view.clone(), read));
        let adopt = shared.and_then(|eligible| {
            let as_keyed = |read: &Snapshot| {
                read.config == eligible.key.config
                    && eligible.key.upstream.as_ref().is_none_or(|expected| read.upstream == *expected)
            };
            let (view, after) = unchanged.as_ref()?;
            if !(keyed && output.status.success() && as_keyed(&before) && as_keyed(after)) {
                return None;
            }
            let refs = refs_state(request, &common.path)?;
            let fetch_head = match stamp(&view.fetch_head) {
                now if now == head_before => None,
                _ => Some(read_kept(&view.fetch_head)?),
            };
            Some(Adopt { fetch_head, refs })
        });
        let state = match shared {
            Some(_) if adopt.is_none() => None,
            _ => unchanged.map(|(view, _)| {
                let written = stamp(&view.fetch_head);
                State { view, written }
            }),
        };
        let took = Some(Took { repo: common_dir, lease_wait, limit: wait, ran: Ok(ran_for) });
        let status =
            if output.stalled { Status::Exited(i32::from(lease::TIMED_OUT)) } else { status_of(output.status) };
        let failure = (!status.success()).then(|| {
            let read = Failure::from_stderr(&output.stderr);
            if output.stalled { Failure { class: ErrorClass::Timeout, ..read } } else { read }
        });
        *ran = Some(Outcome {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
            start: None,
            state: None,
            took,
            shared: None,
            failure: failure.clone(),
        });
        if output.stdout.len() + output.stderr.len() + stderr.len() > MAX_OUTPUT {
            return Err(format!("the fetch wrote more than {MAX_OUTPUT} bytes of output"));
        }
        stderr.extend_from_slice(&output.stderr);
        if output.stalled {
            stderr.extend_from_slice(lease::stall_diagnostic(self.stall).as_bytes());
            stderr.push(b'\n');
        }
        let took = ran.as_ref().and_then(|ran| ran.took.clone());
        if let Some(flight) = flight.filter(|_| adopt.is_some()) {
            flight.adoptions.get_or_init(|| Adoptions::new(held));
        }
        let shared = leader(adopt);
        Ok(Outcome { status, stdout: output.stdout, stderr, start: Some(start), state, took, shared, failure })
    }
}

/// The answer and event-log record for a request served `answer`, noting a `FETCH_HEAD` drawbard
/// wrote for it. A request whose fetch gave no answer falls back, with what `ran` says of the git
/// it ran.
fn respond(answer: Answer, served: Served, ran: Option<Outcome>, written: bool) -> (Response, Value) {
    match answer {
        Ok(outcome) => {
            let mut record = served_record(&outcome, served);
            if written {
                record["fetch_head"] = json!("written");
            }
            let response = Response::Done {
                status: outcome.status,
                joined: !matches!(served, Served::Ran { .. }),
                stdout: outcome.stdout.clone(),
                stderr: outcome.stderr.clone(),
            };
            (response, record)
        }
        Err(reason) => {
            let mut record = events::record(SRC, "fallback", json!({ "reason": reason_code(&reason) }));
            if let (Some(outcome), Served::Ran { waiters }) = (ran, served) {
                let ran = served_record(&outcome, served);
                for field in ["repo", "ms", "lease_wait_ms", "exit", "signal", "error", "stderr"] {
                    if let Some(value) = ran.get(field) {
                        record[field] = value.clone();
                    }
                }
                record["waiters"] = json!(waiters);
            }
            (Response::Refused { reason }, record)
        }
    }
}

/// Whether `request`, read again now, passes every rule of ADR 0037 under the key and with the
/// `FETCH_HEAD` it was seated with.
fn still_eligible(request: &Request, eligible: &Eligible) -> bool {
    share::eligible(request).is_ok_and(|now| now.key == eligible.key && now.fetch_head == eligible.fetch_head)
}

/// The bytes of `path`, the `FETCH_HEAD` a fetch wrote, when it can be read and holds at most
/// [`MAX_FETCH_HEAD`] bytes.
fn read_kept(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(MAX_FETCH_HEAD + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FETCH_HEAD).then_some(bytes)
}

/// Makes the caller's `FETCH_HEAD` hold `bytes`, as git writes it: the path `git rev-parse
/// --git-path FETCH_HEAD` names from the caller's directory, followed as git follows it, an
/// existing file truncated in place and a missing one created with mode `0666` less the caller's
/// umask.
fn write_fetch_head(umask: u32, path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let open = || OpenOptions::new().write(true).create(true).truncate(true).mode(0o666).open(path);
    let mut file = lease::with_umask(umask, open)?;
    file.write_all(bytes)
}

/// A digest of what a fetch can change in the common directory that an answer reads: every ref
/// under `refs/remotes/` and `refs/tags/` with the object it names and, for a symbolic ref, its
/// target, and the identity, size and times of the shallow file git uses. `None` when git cannot
/// list the refs.
fn refs_state(request: &Request, common: &Path) -> Option<[u8; 32]> {
    let format = "--format=%(objectname) %(symref) %(refname)";
    let refs = query(request, &["for-each-ref", format, "refs/remotes/", "refs/tags/"]).ok()?;
    if !refs.status.success() || refs.stdout.len() > MAX_OUTPUT {
        return None;
    }
    let shallow = lookup(&request.env, "GIT_SHALLOW_FILE").map_or_else(|| common.join("shallow"), PathBuf::from);
    let mut digest = Sha256::new();
    digest.update(&refs.stdout);
    digest.update(format!("\0{:?}", stamp(&shallow)));
    Some(digest.finalize().into())
}

/// The `src` of drawbard's event-log records.
const SRC: &str = "drawbard";

/// A refusal and its event-log record.
fn refused(reason: String) -> (Response, Option<Value>) {
    let record = events::record(SRC, "refused", json!({ "reason": reason_code(&reason) }));
    (Response::Refused { reason }, Some(record))
}

/// The event log's name for each reason drawbard refuses a request or has no answer for it, by
/// how the reason starts. The log records the name, never the reason, which can hold a path.
pub const REASONS: [(&str, &str); 15] = [
    ("the git path is not absolute", "git-not-absolute"),
    ("the working directory is not absolute", "cwd-not-absolute"),
    ("the command is not a git fetch", "not-a-fetch"),
    ("the fetch reads its standard input", "reads-stdin"),
    ("another user could replace the working directory", "cwd-not-private"),
    ("cannot read the request", "bad-request"),
    ("the git path is the drawbar shim", "git-is-shim"),
    ("the working directory is no longer the caller's", "cwd-replaced"),
    ("cannot resolve", "unresolvable-path"),
    ("git cannot name the repository", "no-repository"),
    ("git cannot read the config", "unreadable-config"),
    ("cannot run git", "git-failed"),
    ("the repository changed while drawbard waited", "repository-changed"),
    ("the fetch wrote more than", "output-too-large"),
    (NO_OUTCOME, "no-outcome"),
];

/// The event log's name for `reason`, or `other`.
#[must_use]
pub fn reason_code(reason: &str) -> &'static str {
    REASONS.iter().find(|(start, _)| reason.starts_with(start)).map_or("other", |(_, code)| code)
}

/// `record` as it stands once the answer was or was not written to the caller: a request served
/// with an answer that never arrived becomes a `fallback`, because the caller runs its own fetch.
fn undelivered(mut record: Value, delivered: bool) -> Value {
    let served = ["fetch", "joined", "reused", "lease"].iter().any(|event| record["event"] == *event);
    if !delivered && served {
        record["event"] = json!("fallback");
        record["reason"] = json!("undelivered");
    }
    record
}

/// The event-log record for a request answered with `outcome`: `fetch` for a fetch it ran, `lease`
/// for a lease wait that ran out before one, and `joined` or `reused` for another caller's fetch.
fn served_record(outcome: &Outcome, served: Served) -> Value {
    let repo = outcome.took.as_ref().map(|took| took.repo.to_string_lossy().into_owned());
    let mut fields = json!({ "repo": repo });
    match outcome.status {
        Status::Exited(code) => fields["exit"] = json!(code),
        Status::Signaled(signo) => fields["signal"] = json!(signo),
    }
    let lease_failed = matches!(outcome.took, Some(Took { ran: Err(_), .. }));
    if !lease_failed && !outcome.status.success() {
        let computed;
        let failure = match &outcome.failure {
            Some(failure) => failure,
            None => {
                computed = Failure::from_stderr(&outcome.stderr);
                &computed
            }
        };
        fields["error"] = json!(failure.class.as_str());
        if let Some(stderr) = &failure.stderr {
            fields["stderr"] = json!(stderr);
        }
    }
    let event = match (served, &outcome.took) {
        (Served::Joined, _) => "joined",
        (Served::Reused, _) => "reused",
        (Served::Ran { waiters }, took) => {
            fields["waiters"] = json!(waiters);
            match took {
                Some(Took { lease_wait, limit, ran: Err(why), .. }) => {
                    fields["cmd"] = json!("fetch");
                    fields["wait_ms"] = json!(events::millis(*lease_wait));
                    fields["limit_secs"] = json!(limit.as_secs());
                    fields["outcome"] = json!(why);
                    "lease"
                }
                Some(Took { lease_wait, ran: Ok(ran), .. }) => {
                    fields["ms"] = json!(events::millis(*ran));
                    fields["lease_wait_ms"] = json!(events::millis(*lease_wait));
                    "fetch"
                }
                None => "fetch",
            }
        }
    };
    events::record(SRC, event, fields)
}

/// Largest stdout and stderr together that fit in a response.
pub const MAX_OUTPUT: usize = protocol::MAX_RESPONSE as usize - (64 << 10);
const LEASE_POLL: Duration = Duration::from_millis(50);
const DRAIN: Duration = Duration::from_secs(1);
const COMMON_DIR: &[&str] = &["rev-parse", "--git-common-dir"];
/// Config that keeps a fetch from starting a git that outlives it in drawbard's service: auto
/// maintenance stays attached, through `maintenance.autoDetach` from git 2.47 and `gc.autoDetach`
/// before it, and reading the index starts no fsmonitor daemon. `core.fsmonitor` is empty because
/// git before 2.36 runs a non-empty value as a hook command found on the caller's `PATH`, and every
/// git reads the empty value as off.
const NOTHING_LEFT_RUNNING: [&str; 6] =
    ["-c", "maintenance.autoDetach=false", "-c", "gc.autoDetach=false", "-c", "core.fsmonitor="];

/// The arguments drawbard runs a fetch with: the caller's, with [`NOTHING_LEFT_RUNNING`] just before
/// the subcommand, after any `-c` of the caller's, so git keeps these values.
fn fetch_args(args: &[OsString]) -> Vec<OsString> {
    let Some((at, _)) = args::parse(args).subcommand else { return args.to_vec() };
    let config = NOTHING_LEFT_RUNNING.iter().map(OsString::from);
    args[..at].iter().cloned().chain(config).chain(args[at..].iter().cloned()).collect()
}

/// Takes the lease, trying again every [`LEASE_POLL`] until `wait` runs out, so a wait that times out
/// leaves no thread blocked on the lock behind it.
fn acquire(lock: &Path, wait: Duration) -> Result<File, AcquireError> {
    let deadline = Instant::now().checked_add(wait);
    loop {
        match lease::acquire(lock, Duration::ZERO) {
            Err(AcquireError::TimedOut) => {
                let left = deadline.map_or(LEASE_POLL, |deadline| deadline.saturating_duration_since(Instant::now()));
                if left.is_zero() {
                    return Err(AcquireError::TimedOut);
                }
                thread::sleep(left.min(LEASE_POLL));
            }
            other => return other,
        }
    }
}

/// Refuses a request whose working directory path, `caller`, no longer names the directory the
/// caller runs in, so the daemon does not fetch into a directory put in its place, or reach the
/// pinned directory's new parents after it was moved.
fn same_dir(caller: &Path, id: Option<(u64, u64)>) -> Result<(), String> {
    let Some(id) = id else { return Ok(()) };
    match fs::metadata(caller) {
        Ok(meta) if (meta.dev(), meta.ino()) == id => Ok(()),
        _ => Err("the working directory is no longer the caller's".to_owned()),
    }
}

/// A directory held open while a request is served, and a path that names it, not whatever
/// takes its place at the path it was opened by.
struct Pinned {
    _dir: File,
    path: PathBuf,
    id: (u64, u64),
}

/// Opens the directory at `path`. On Linux it is named by its descriptor under `/proc/self/fd`,
/// which the daemon and each git it starts, which inherits the descriptor until it runs, resolve
/// to that directory. Elsewhere `path` names it.
fn pin(path: &Path) -> io::Result<Pinned> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::O_DIRECTORY | libc::O_PATH;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = libc::O_DIRECTORY;
    let dir = OpenOptions::new().read(true).custom_flags(flags).open(path)?;
    let meta = dir.metadata()?;
    let id = (meta.dev(), meta.ino());
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let path = {
        use std::os::fd::AsRawFd;
        let named = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        match fs::metadata(&named) {
            Ok(meta) if (meta.dev(), meta.ino()) == id => named,
            _ => return Err(io::Error::other("/proc cannot name the open directory")),
        }
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let path = path.to_path_buf();
    Ok(Pinned { _dir: dir, path, id })
}

/// Opens the request's working directory for the daemon and every git it starts, refusing it
/// unless it is the directory the caller runs in, so no directory put in its place after the
/// checks is the one the daemon fetches into.
fn pin_cwd(request: &Request) -> Result<Pinned, String> {
    let pinned = pin(&request.cwd).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            "the working directory is no longer the caller's".to_owned()
        }
        _ => format!("cannot resolve {}: {err}", request.cwd.display()),
    })?;
    match request.cwd_id {
        Some(id) if id != pinned.id => Err("the working directory is no longer the caller's".to_owned()),
        _ => Ok(pinned),
    }
}

/// Opens the repository's common directory, as git names it from the pinned working directory,
/// so the lease is taken in the repository that was checked.
fn pin_repository(request: &Request) -> Result<Pinned, String> {
    let common_dir = path_query(request, COMMON_DIR)?;
    pin(&common_dir).map_err(|err| format!("cannot resolve {}: {err}", common_dir.display()))
}

/// Refuses a working directory another user could rename, or put another directory in place of.
/// A directory on the path that only the group `private`, this user's private group, can write to,
/// with no access ACL, is no other user's to change. A refused caller fetches under its own lease,
/// from the directory it runs in. `private` is asked only on reaching a directory only its group
/// can write to. [`pin_cwd`] then holds the directory itself for every git the daemon starts, and
/// [`same_dir`] checks the path again before the fetch.
fn only_mine(cwd: &Path, private: impl FnOnce() -> Option<u32>) -> Result<(), String> {
    protocol::trusted_dir_asking(cwd, private)
        .map_err(|why| format!("another user could replace the working directory: {why}"))
}

/// Refuses what the daemon does not run, before it spends a process on it: relative paths,
/// anything but a fetch, and a fetch that reads refspecs from its standard input.
fn check(request: &Request) -> Result<(), String> {
    if !request.git.is_absolute() {
        return Err("the git path is not absolute".to_owned());
    }
    if !request.cwd.is_absolute() {
        return Err("the working directory is not absolute".to_owned());
    }
    let Some((at, name)) = args::parse(&request.args).subcommand else {
        return Err("the command is not a git fetch".to_owned());
    };
    if name != "fetch" {
        return Err("the command is not a git fetch".to_owned());
    }
    let reads_stdin = request.args[at + 1..]
        .iter()
        .map(|arg| arg.as_encoded_bytes())
        .take_while(|arg| *arg != b"--")
        .any(|arg| arg.len() >= 4 && b"--stdin".starts_with(arg));
    if reads_stdin {
        return Err("the fetch reads its standard input".to_owned());
    }
    Ok(())
}

/// Whether a caller that joined `done` finds the repository as that fetch found it.
fn still_as_found(request: &Request, done: &Outcome) -> bool {
    done.start.as_ref().is_none_or(|start| view(request).is_ok_and(|now| now == *start))
}

/// Whether the repository still looks the way it did when `done` finished, with the `FETCH_HEAD`
/// that fetch wrote.
fn still_current(request: &Request, done: &Outcome) -> bool {
    done.state.as_ref().is_some_and(|state| {
        view(request).is_ok_and(|now| now == state.view && stamp(&now.fetch_head) == state.written)
    })
}

/// Reads the repository a fetch's result depends on.
fn view(request: &Request) -> Result<View, String> {
    snapshot(request).map(|(view, _)| view)
}

/// What a repository key holds of the repository: the config's names and values, and the upstream.
struct Snapshot {
    config: [u8; 32],
    upstream: share::Upstream,
}

fn read_head(request: &Request) -> Result<Option<Vec<u8>>, String> {
    let head = query(request, &["symbolic-ref", "-q", "HEAD"])?;
    match head.status.code() {
        Some(0) if !head.stdout.is_empty() && head.stdout.len() <= MAX_OUTPUT => Ok(Some(head.stdout)),
        Some(1) if head.stdout.is_empty() => Ok(None),
        _ => Err("git cannot resolve HEAD".to_owned()),
    }
}

/// Reads the repository a fetch's result depends on, and what a repository key holds of it. The
/// config is read as `git fetch` reads it, without `GIT_CONFIG`, which only `git config` honours;
/// relative config paths are git's, from the top of the worktree.
fn snapshot(request: &Request) -> Result<(View, Snapshot), String> {
    let fetch_head = fetch_head_path(request)?;
    let as_fetch_reads_it = Request {
        env: request.env.iter().filter(|(name, _)| name != "GIT_CONFIG").cloned().collect(),
        ..request.clone()
    };
    let config = query(&as_fetch_reads_it, &["config", "--list", "--show-origin", "-z"])?;
    if !config.status.success() {
        return Err("git cannot read the config".to_owned());
    }
    let mut digest = Sha256::new();
    digest.update(&config.stdout);
    for file in config_files(request, &config.stdout) {
        digest.update(format!("{:?}\0", stamp(&file)));
    }
    let head = read_head(request)?;
    let entries = share::entries(&config.stdout, true);
    let keep_branch_config = share::request_keeps_all_branch_config(request, &entries);
    let keyed = Snapshot {
        config: share::config_digest(&entries, head.as_deref(), keep_branch_config),
        upstream: share::upstream(&entries, head.as_deref()),
    };
    Ok((View { fetch_head, config: digest.finalize().into(), head }, keyed))
}

fn config_root(request: &Request) -> PathBuf {
    path_query(request, &["rev-parse", "--show-toplevel"]).unwrap_or_else(|_| start_dir(request))
}

fn config_files(request: &Request, config: &[u8]) -> Vec<PathBuf> {
    let files: BTreeSet<_> =
        config.split(|b| *b == 0).step_by(2).filter_map(|origin| origin.strip_prefix(b"file:")).collect();
    let top = if files.iter().any(|file| !file.starts_with(b"/")) { config_root(request) } else { PathBuf::new() };
    files.into_iter().map(|file| top.join(OsStr::from_bytes(file))).collect()
}

/// The `FETCH_HEAD` a fetch from `request`'s directory writes, with every symlink in its directory
/// resolved.
fn fetch_head_path(request: &Request) -> Result<PathBuf, String> {
    let fetch_head = path_query(request, &["rev-parse", "--git-path", "FETCH_HEAD"])?;
    canonical_fetch_head(&fetch_head)
}

fn canonical_fetch_head(fetch_head: &Path) -> Result<PathBuf, String> {
    Ok(real_path(fetch_head.parent().map_or_else(PathBuf::new, Path::to_path_buf))?.join("FETCH_HEAD"))
}

/// Runs git with the request's global options and `words`, as the caller would, with stderr dropped.
fn query(request: &Request, words: &[&str]) -> Result<Captured, String> {
    query_os(request, &words.iter().map(OsStr::new).collect::<Vec<_>>())
}

/// [`query`] with words that need not be UTF-8.
fn query_os(request: &Request, words: &[&OsStr]) -> Result<Captured, String> {
    let invocation = args::parse(&request.args);
    let mut cmd = command(request);
    cmd.args(&invocation.context).args(words);
    capture(&mut cmd, request.umask, false, Duration::ZERO).map_err(|err| format!("cannot run git: {err}"))
}

/// The one path a git query prints, resolved against the directory git ran in. Only the final
/// newline is git's; any other byte belongs to the path.
fn path_query(request: &Request, words: &[&str]) -> Result<PathBuf, String> {
    let out = query(request, words)?;
    let path = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
    if !out.status.success() || path.is_empty() {
        return Err("git cannot name the repository".to_owned());
    }
    Ok(start_dir(request).join(OsStr::from_bytes(path)))
}

/// The path with every symlink resolved, so two answers name the same directory only when they
/// are the same directory.
fn real_path(path: PathBuf) -> Result<PathBuf, String> {
    fs::canonicalize(&path).map_err(|err| format!("cannot resolve {}: {err}", path.display()))
}

/// The directory git starts in for this request, after any `-C`.
fn start_dir(request: &Request) -> PathBuf {
    lease::start_dir_from(request.cwd.clone(), &args::parse(&request.args).context)
}

fn status_of(status: ExitStatus) -> Status {
    match (status.code(), status.signal()) {
        (Some(code), _) => Status::Exited(code),
        (None, Some(signo)) => Status::Signaled(signo),
        (None, None) => Status::Exited(i32::from(shim::EXEC_FAILED)),
    }
}

/// The last value of `name` in `env`, as a process started with it would see it.
fn lookup(env: &[(OsString, OsString)], name: &str) -> Option<OsString> {
    env.iter().rev().find(|(n, _)| n == name).map(|(_, value)| value.clone())
}

/// The request's git with the caller's environment and directory, one level deeper.
fn command(request: &Request) -> Command {
    let depth = resolve::parse_depth(lookup(&request.env, DEPTH_ENV).as_deref());
    let mut cmd = Command::new(&request.git);
    cmd.env_clear()
        .envs(request.env.iter().map(|(name, value)| (name, value)))
        .env(DEPTH_ENV, resolve::child_depth(depth).to_string())
        .current_dir(&request.cwd)
        .stdin(Stdio::null());
    cmd
}

/// How a git the daemon ran ended, and what it wrote.
struct Captured {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stalled: bool,
}

/// Starts `cmd` with the caller's umask, capturing stdout and, when `stderr` says so, stderr, each
/// up to just past [`MAX_OUTPUT`]. Once git exits, its output gets [`DRAIN`] to arrive; then the
/// pipes close, so a process git left running with them open holds neither the lease nor anything
/// of the daemon's. A git that makes no progress for `stall`, unless that is zero, is ended with
/// everything it started.
fn capture(cmd: &mut Command, umask: u32, stderr: bool, stall: Duration) -> io::Result<Captured> {
    cmd.stdout(Stdio::piped()).stderr(if stderr { Stdio::piped() } else { Stdio::null() });
    let mut child = lease::with_umask(umask, || cmd.spawn())?;
    let mut streams =
        [Stream::of(child.stdout.take().map(OwnedFd::from))?, Stream::of(child.stderr.take().map(OwnedFd::from))?];
    let mut watch = Watch::start(child.id(), stall);
    let mut ended = false;
    let mut status = None;
    let mut deadline = None;
    while streams.iter().any(|stream| stream.fd.is_some()) {
        if status.is_none() {
            status = child.try_wait()?;
            if status.is_some() {
                deadline = Some(Instant::now() + DRAIN);
            } else {
                ended |= end_if_stalled(&mut watch);
            }
        }
        let wait = match deadline {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()).min(EXIT_POLL),
            None => EXIT_POLL,
        };
        if wait.is_zero() {
            break;
        }
        let mut fds: Vec<_> =
            streams.iter().filter_map(|stream| stream.fd.as_ref()).map(|fd| PollFd::new(fd, PollFlags::IN)).collect();
        match poll(&mut fds, Timespec::try_from(wait).ok().as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(err) => return Err(err.into()),
        }
        drop(fds);
        for stream in &mut streams {
            stream.read()?;
        }
    }
    let mut pause = Duration::from_millis(1);
    while status.is_none() && watch.is_some() {
        status = child.try_wait()?;
        if status.is_none() {
            ended |= end_if_stalled(&mut watch);
            thread::sleep(pause);
            pause = (pause * 2).min(EXIT_POLL);
        }
    }
    let status = match status {
        Some(status) => status,
        None => child.wait()?,
    };
    let [out, err] = streams;
    Ok(Captured { status, stdout: out.kept, stderr: err.kept, stalled: ended && !status.success() })
}

/// Ends the fetch `watch` watches if it has stalled, and returns whether it did.
fn end_if_stalled(watch: &mut Option<Watch>) -> bool {
    watch.take_if(|watch| watch.stalled()).inspect(Watch::end).is_some()
}

/// How often a capture whose git still runs checks whether it has exited.
const EXIT_POLL: Duration = Duration::from_millis(50);

/// One of git's output pipes, read without blocking, and what it has kept of it.
struct Stream {
    fd: Option<OwnedFd>,
    kept: Vec<u8>,
}

impl Stream {
    fn of(fd: Option<OwnedFd>) -> io::Result<Self> {
        if let Some(fd) = &fd {
            rustix::io::ioctl_fionbio(fd, true)?;
        }
        Ok(Self { fd, kept: Vec::new() })
    }

    /// Reads what is waiting, keeping it while it fits, and closes the pipe at its end.
    fn read(&mut self) -> io::Result<()> {
        let Some(fd) = &self.fd else { return Ok(()) };
        let mut chunk = [0; 8192];
        match rustix::io::read(fd, &mut chunk) {
            Ok(0) => self.fd = None,
            Ok(n) => {
                if self.kept.len() <= MAX_OUTPUT {
                    self.kept.extend_from_slice(&chunk[..n]);
                }
            }
            Err(Errno::AGAIN | Errno::INTR) => {}
            Err(err) => return Err(err.into()),
        }
        Ok(())
    }
}

/// The file's device, inode, size, and modification and change times, to tell whether something
/// rewrote it.
fn stamp(path: &Path) -> Option<Stamp> {
    fs::metadata(path).ok().map(|meta| {
        (meta.dev(), meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec())
    })
}

#[cfg(test)]
mod tests;
