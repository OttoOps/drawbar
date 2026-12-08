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
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::config::{self, Config};
use crate::lease::{self, AcquireError};
use crate::protocol::{self, MAX_REQUEST, Request, Response, Status};
use crate::resolve::{self, DEPTH_ENV};
use crate::{args, shim};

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
    server.serve(Arc::new(Daemon::new(&settings)))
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
        let flight = loop {
            match self.place(&key, &fresh) {
                Place::Cached(outcome) => return (Ok(outcome), true),
                Place::Join(flight) => {
                    let answer = flight.wait();
                    if answer.as_ref().is_ok_and(|outcome| !joinable(outcome)) {
                        continue;
                    }
                    return (answer, true);
                }
                Place::Lead(flight) => break flight,
            }
        };
        let mut lead = Lead { table: self, key: Some(key), flight };
        let answer = fetch().map(Arc::new);
        lead.finish(answer.clone());
        (answer, false)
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
                Some(Slot::Running(flight)) => return Place::Join(Arc::clone(flight)),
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
    fn finish(&mut self, result: Answer) {
        let Some(key) = self.key.take() else { return };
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
        drop(slots);
        self.flight.settle(result);
    }
}

impl<K: Hash + Eq> Drop for Lead<'_, K> {
    fn drop(&mut self) {
        self.finish(Err(NO_OUTCOME.to_owned()));
    }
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

/// The daemon's state: its settings and the single-flight table.
pub struct Daemon {
    table: Table<Key>,
    lease_secs: u64,
}

impl Daemon {
    /// A daemon with the given settings.
    #[must_use]
    pub fn new(settings: &Config) -> Self {
        Self {
            table: Table::new(Duration::from_secs(settings.drawbard.coalesce_ttl_secs)),
            lease_secs: settings.lease.timeout_secs,
        }
    }

    fn handle(&self, mut stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let request = protocol::read_frame(&mut stream, MAX_REQUEST)
            .and_then(|payload| Ok(Request::decode(&payload)?))
            .map_err(|err| format!("cannot read the request: {err}"));
        let response = match request {
            Ok(request) => self.answer(&request),
            Err(reason) => Response::Refused { reason },
        };
        let _ = protocol::write_frame(&mut stream, &response.encode());
    }

    /// Runs or joins the fetch `request` asks for.
    #[must_use]
    pub fn answer(&self, request: &Request) -> Response {
        if let Err(reason) = check(request).and_then(|()| only_mine(&request.cwd)) {
            return Response::Refused { reason };
        }
        let request = &Request { env: git_env(&request.env), ..request.clone() };
        let (answer, joined) = self.table.run(
            Key::of(request),
            |done| still_current(request, done),
            |done| still_as_found(request, done),
            || self.fetch(request),
        );
        match answer {
            Ok(outcome) => Response::Done {
                status: outcome.status,
                joined,
                stdout: outcome.stdout.clone(),
                stderr: outcome.stderr.clone(),
            },
            Err(reason) => Response::Refused { reason },
        }
    }

    /// Runs the request's fetch under the repository's lease, reading the repository before it and,
    /// with a TTL, after it while still holding the lease. A repository that changed during the
    /// fetch leaves a result that is never reused.
    fn fetch(&self, request: &Request) -> Result<Outcome, String> {
        if resolve::is_drawbar_binary(&request.git) {
            return Err("the git path is the drawbar shim, not the real git".to_owned());
        }
        same_dir(request)?;
        let common_dir = real_path(path_query(request, COMMON_DIR)?)?;
        let mut stderr = Vec::new();
        let wait = match request.wait_secs {
            Some(secs) => Duration::from_secs(secs),
            None => lease::wait(
                |name| lookup(&request.env, name),
                || self.lease_secs,
                |line| {
                    stderr.extend_from_slice(line.as_bytes());
                    stderr.push(b'\n');
                },
            ),
        };
        let lock = common_dir.join(lease::LOCK_FILE);
        let held = match acquire(&lock, wait) {
            Ok(held) => held,
            Err(err) => {
                let line = match err {
                    AcquireError::TimedOut => lease::timeout_diagnostic(&lock, wait),
                    AcquireError::Io(err) => lease::io_diagnostic(&lock, &err),
                };
                stderr.extend_from_slice(line.as_bytes());
                stderr.push(b'\n');
                let status = Status::Exited(i32::from(lease::TIMED_OUT));
                return Ok(Outcome { status, stdout: Vec::new(), stderr, start: None, state: None });
            }
        };
        if real_path(path_query(request, COMMON_DIR)?)? != common_dir {
            return Err("the repository changed while drawbard waited for its lease".to_owned());
        }
        let start = view(request)?;
        let mut cmd = command(request);
        cmd.args(fetch_args(&request.args));
        same_dir(request)?;
        let output = capture(&mut cmd, request.umask, true).map_err(|err| format!("cannot run git: {err}"))?;
        let state = if self.table.ttl.is_zero() {
            None
        } else {
            view(request).ok().filter(|after| *after == start).map(|view| {
                let written = stamp(&view.fetch_head);
                State { view, written }
            })
        };
        drop(held);
        if output.stdout.len() + output.stderr.len() + stderr.len() > MAX_OUTPUT {
            return Err(format!("the fetch wrote more than {MAX_OUTPUT} bytes of output"));
        }
        stderr.extend_from_slice(&output.stderr);
        Ok(Outcome { status: status_of(output.status), stdout: output.stdout, stderr, start: Some(start), state })
    }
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

/// Refuses a request whose working directory path no longer names the directory the caller runs
/// in, so the daemon does not take a lease for, or fetch into, a directory put in its place.
fn same_dir(request: &Request) -> Result<(), String> {
    let Some(id) = request.cwd_id else { return Ok(()) };
    match fs::metadata(&request.cwd) {
        Ok(meta) if (meta.dev(), meta.ino()) == id => Ok(()),
        _ => Err("the working directory is no longer the caller's".to_owned()),
    }
}

/// Refuses a working directory another user could rename, or put another directory in place of,
/// between any check of its path and a git the daemon starts there. Such a caller fetches under its
/// own lease, from the directory it runs in.
fn only_mine(cwd: &Path) -> Result<(), String> {
    protocol::trusted_dir(cwd).map_err(|why| format!("another user could replace the working directory: {why}"))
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

/// Reads the repository a fetch's result depends on. The config is read as `git fetch` reads it,
/// without `GIT_CONFIG`, which only `git config` honours; relative config paths are git's, from
/// the top of the worktree.
fn view(request: &Request) -> Result<View, String> {
    let fetch_head = path_query(request, &["rev-parse", "--git-path", "FETCH_HEAD"])?;
    let fetch_head = real_path(fetch_head.parent().map_or_else(PathBuf::new, Path::to_path_buf))?.join("FETCH_HEAD");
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
    let files: BTreeSet<_> =
        config.stdout.split(|b| *b == 0).step_by(2).filter_map(|origin| origin.strip_prefix(b"file:")).collect();
    let top = if files.iter().any(|file| !file.starts_with(b"/")) {
        path_query(request, &["rev-parse", "--show-toplevel"]).unwrap_or_else(|_| start_dir(request))
    } else {
        PathBuf::new()
    };
    for file in files {
        digest.update(format!("{:?}\0", stamp(&top.join(OsStr::from_bytes(file)))));
    }
    let head = query(request, &["symbolic-ref", "-q", "HEAD"])?;
    Ok(View { fetch_head, config: digest.finalize().into(), head: head.status.success().then_some(head.stdout) })
}

/// Runs git with the request's global options and `words`, as the caller would, with stderr dropped.
fn query(request: &Request, words: &[&str]) -> Result<Captured, String> {
    let invocation = args::parse(&request.args);
    let mut cmd = command(request);
    cmd.args(&invocation.context).args(words);
    capture(&mut cmd, request.umask, false).map_err(|err| format!("cannot run git: {err}"))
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
}

/// Starts `cmd` with the caller's umask, capturing stdout and, when `stderr` says so, stderr, each
/// up to just past [`MAX_OUTPUT`]. Once git exits, its output gets [`DRAIN`] to arrive; then the
/// pipes close, so a process git left running with them open holds neither the lease nor anything
/// of the daemon's.
fn capture(cmd: &mut Command, umask: u32, stderr: bool) -> io::Result<Captured> {
    cmd.stdout(Stdio::piped()).stderr(if stderr { Stdio::piped() } else { Stdio::null() });
    let mut child = lease::with_umask(umask, || cmd.spawn())?;
    let mut streams =
        [Stream::of(child.stdout.take().map(OwnedFd::from))?, Stream::of(child.stderr.take().map(OwnedFd::from))?];
    let mut status = None;
    let mut deadline = None;
    while streams.iter().any(|stream| stream.fd.is_some()) {
        if status.is_none() {
            status = child.try_wait()?;
            if status.is_some() {
                deadline = Some(Instant::now() + DRAIN);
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
    let status = match status {
        Some(status) => status,
        None => child.wait()?,
    };
    let [out, err] = streams;
    Ok(Captured { status, stdout: out.kept, stderr: err.kept })
}

/// How often a capture whose pipes stay open checks whether git has exited.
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
