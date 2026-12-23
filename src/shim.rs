//! Git shim mode: resolve the real git and run it, holding the per-repo lease around commands that
//! rewrite state shared by worktrees.
//!
//! Every command runs with `-c gc.auto=0` ahead of the caller's arguments, so a `git gc --auto` that
//! an agent's command starts finds no work to do while sibling worktrees are busy. Explicit `gc` and
//! `maintenance` run without it. [`GC_AUTO_GUARD_ENV`] turns it off with `0` and on with any other
//! value; when it is unset, the config's `lease.suppress_auto_gc` decides.
//!
//! Commands that need no lease `exec` the real git, so git keeps the shim's PID, stdio, signal
//! dispositions and parent, and the caller sees git's own exit status, death by signal included.
//!
//! Before git runs, [`fsmonitor::inject`] may prepend `core.fsmonitor` flags for a large repository.
//!
//! Leased commands ([`args::Lease::Leased`]) take the lease, then spawn git and wait on it. The shim
//! forwards `SIGTERM`, `SIGINT`, `SIGHUP` and `SIGQUIT` to git, releases the lease once git exits,
//! and then exits with git's status, or dies of the signal that killed git. A fetch with no
//! controlling terminal that makes no progress for `lease.fetch_stall_secs` is ended ([`Watch`]), and
//! the shim exits [`lease::TIMED_OUT`].
//!
//! Before a leased command waits for the lease, the shim records its repository in the
//! [`registry`], which `drawbar worktree` reads when `worktree.roots` is unset.
//!
//! A leased `git fetch` first asks `drawbard` to run it ([`coalesce`]), holding no lease while it
//! waits, and replays the answer. With no daemon, or any answer but a fetch's result, it runs its own
//! fetch under the lease.
//!
//! A lease wait of [`lease::SLOW_WAIT`] or more, or one that ends without the lease, appends one
//! record to the [`events`] log, never while the shim holds the lease: after git exits and the
//! lease is released, or before the shim exits 75. A faster wait writes nothing.

mod coalesce;

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitCode, ExitStatus};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{
    Pid, Resource, Rlimit, Signal, WaitId, WaitIdOptions, getrlimit, kill_process, setrlimit, waitid,
};
use signal_hook::iterator::Signals;

use crate::args::{self, Invocation};
use crate::lease::{self, AcquireError};
use crate::protocol::Status;
use crate::resolve::{self, DEPTH_ENV, REAL_GIT_ENV, ResolveError};
use crate::stall::Watch;
use crate::{config, events, fsmonitor, registry};

/// Environment variable that turns the auto-GC guard off with `0` and on with any other value.
pub const GC_AUTO_GUARD_ENV: &str = "DRAWBAR_GC_AUTO_GUARD";
/// Signals the shim passes on to a git it waits on.
pub const FORWARDED: [Signal; 4] = [Signal::TERM, Signal::INT, Signal::HUP, Signal::QUIT];

/// Exit status when the real git cannot be resolved: a loop, the depth limit, or no git found.
///
/// `EX_CONFIG` from `sysexits.h`. Git itself never exits with it.
pub const RESOLVE_FAILED: u8 = 78;
/// Exit status when the resolved git exists but cannot be executed, as a shell reports it.
pub const EXEC_FAILED: u8 = 126;
/// Exit status when the resolved git disappeared before it could be executed, as a shell reports it.
pub const EXEC_NOT_FOUND: u8 = 127;

/// Runs shim mode with the arguments after argv\[0\]. Returns once git is done, or could not run.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let depth = resolve::depth_from_env();
    let real = match resolve::check_depth(depth).and_then(|()| resolve::resolve()) {
        Ok(real) => real,
        Err(err) => {
            eprintln!("drawbar: {}", diagnostic(&err));
            return ExitCode::from(RESOLVE_FAILED);
        }
    };
    let settings = config::load();
    let args: Vec<OsString> = args.into_iter().collect();
    let invocation = args::parse(&args);
    let guard = wants_guard(&invocation)
        && gc_auto_guard(env::var_os(GC_AUTO_GUARD_ENV).as_deref(), || settings.lease.suppress_auto_gc);
    let lock = match invocation.lease {
        args::Lease::Leased => lease::lock_path(&real.path, &invocation.context, depth),
        args::Lease::Unleased => None,
    };
    let fetch = invocation.name().is_some_and(|name| name == "fetch");
    let name = lock.as_ref().and(invocation.name()).map(|name| event_name(name).to_owned());
    let args = git_args(fsmonitor::inject(&settings.fsmonitor, real.version, args), guard, lock.is_some());
    let Some(lock) = lock else { return exec(&mut command(&real.path, args, depth)) };
    if let (Some(dir), Some(common_dir)) = (registry::dir(), lock.parent()) {
        let _ = registry::record(&dir, common_dir);
    }
    let wait = lease::wait(|name| env::var_os(name), || settings.lease.timeout_secs, |line| eprintln!("{line}"));
    let lock = match fetch.then(|| coalesce::fetch(&real.path, &args, wait)) {
        Some(coalesce::Delegated::Answered(code)) => return code,
        Some(coalesce::Delegated::Relock) => match lease::lock_path(&real.path, &args::parse(&args).context, depth) {
            Some(lock) => lock,
            None => return exec(&mut command(&real.path, args, depth)),
        },
        Some(coalesce::Delegated::Declined) | None => lock,
    };
    let mut cmd = command(&real.path, args, depth);
    let asked = Instant::now();
    let acquired = lease::acquire(&lock, wait);
    let waited = asked.elapsed();
    let record = (acquired.is_err() || waited >= lease::SLOW_WAIT)
        .then(|| lease::wait_record("shim", &lock, name.as_deref(), waited, wait, acquired.as_ref().err()));
    match acquired {
        Ok(held) => {
            let limit = Duration::from_secs(settings.lease.fetch_stall_secs);
            let stall = (fetch && !has_terminal()).then_some(limit);
            supervise(&mut cmd, held, stall, |stalled| {
                log_event(record);
                if stalled {
                    log_event(Some(lease::stall_record(&lock, limit)));
                    eprintln!("{}", lease::stall_diagnostic(limit));
                }
            })
        }
        Err(AcquireError::TimedOut) => {
            log_event(record);
            eprintln!("{}", lease::timeout_diagnostic(&lock, wait));
            ExitCode::from(lease::TIMED_OUT)
        }
        Err(AcquireError::Io(err)) => {
            log_event(record);
            eprintln!("{}", lease::io_diagnostic(&lock, &err));
            ExitCode::from(lease::TIMED_OUT)
        }
    }
}

/// Whether git could ask someone for a password: it has a controlling terminal, whoever is typing on
/// it may be slow, and they can interrupt a hung fetch themselves.
fn has_terminal() -> bool {
    File::open("/dev/tty").is_ok()
}

fn log_event(record: Option<serde_json::Value>) {
    if let (Some(record), Some(log)) = (record, events::path(|name| env::var_os(name))) {
        events::append(&log, &record);
    }
}

/// The subcommand name as the event log records it: the name itself when it is a short run of
/// letters, digits, `-` and `_`, as every git command and alias name is, else `other`, so nothing
/// that could carry a URL or a secret reaches the log.
fn event_name(name: &OsStr) -> &str {
    name.to_str()
        .filter(|name| name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .unwrap_or("other")
}

/// Whether the auto-GC guard applies to this command at all: every command but an explicit `gc` or
/// `maintenance`.
fn wants_guard(invocation: &Invocation<'_>) -> bool {
    !invocation.name().is_some_and(|name| name == "gc" || name == "maintenance")
}

/// Whether the auto-GC guard is on: [`GC_AUTO_GUARD_ENV`] set to `0` turns it off and any other
/// non-empty value turns it on. Unset or empty, `config` decides.
pub fn gc_auto_guard(value: Option<&OsStr>, config: impl FnOnce() -> bool) -> bool {
    match value.filter(|v| !v.is_empty()) {
        Some(v) => v != "0",
        None => config(),
    }
}

/// The arguments the real git runs with: `-c gc.auto=0` ahead of the caller's own while `guard` is
/// on, and, for a command that runs under the lease, `gc.autoDetach` and `maintenance.autoDetach`
/// off so automatic housekeeping finishes before the lease is released. A later `-c` from the caller
/// still wins, because git keeps the last value.
fn git_args(args: Vec<OsString>, guard: bool, leased: bool) -> Vec<OsString> {
    let leased_config = ["gc.autoDetach=false", "maintenance.autoDetach=false"];
    let config = leased_config.iter().filter(|_| leased).chain(["gc.auto=0"].iter().filter(|_| guard));
    let mut out: Vec<OsString> = config.flat_map(|c| [OsString::from("-c"), OsString::from(c)]).collect();
    out.extend(args);
    out
}

/// The real git invocation: the given arguments unchanged, with the child depth in the environment.
pub fn command(real_git: &Path, args: impl IntoIterator<Item = OsString>, depth: u32) -> Command {
    let mut cmd = Command::new(real_git);
    cmd.args(args).env(DEPTH_ENV, resolve::child_depth(depth).to_string());
    cmd
}

/// Replaces this process with `cmd`. Returns only when the exec fails.
pub fn exec(cmd: &mut Command) -> ExitCode {
    let err = cmd.exec();
    start_failed(cmd, &err)
}

fn start_failed(cmd: &Command, err: &io::Error) -> ExitCode {
    eprintln!("drawbar: cannot run {}: {err}", Path::new(cmd.get_program()).display());
    ExitCode::from(if err.kind() == io::ErrorKind::NotFound { EXEC_NOT_FOUND } else { EXEC_FAILED })
}

/// Runs `cmd` as a child while `lease` stays held, forwarding [`FORWARDED`] signals to it. Releases
/// the lease once the child exits and runs `released`, then returns its exit code or dies of the
/// signal that killed it. A child that makes no progress for `stall` is ended with everything it
/// started before the lease is released; `released` is then told so, and the exit is
/// [`lease::TIMED_OUT`].
pub fn supervise(cmd: &mut Command, lease: File, stall: Option<Duration>, released: impl FnOnce(bool)) -> ExitCode {
    let mut signals = match Signals::new(FORWARDED.map(Signal::as_raw)) {
        Ok(signals) => signals,
        Err(err) => {
            drop(lease);
            released(false);
            eprintln!("drawbar: cannot forward signals to git: {err}");
            return ExitCode::from(EXEC_FAILED);
        }
    };
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            drop(lease);
            released(false);
            return start_failed(cmd, &err);
        }
    };
    let pid = Pid::from_child(&child);
    let handle = signals.handle();
    let exited = Arc::new(Mutex::new(false));
    let forwarder = {
        let exited = Arc::clone(&exited);
        move || {
            for signo in signals.forever() {
                let exited = exited.lock().unwrap_or_else(PoisonError::into_inner);
                if *exited {
                    return;
                }
                if let Some(signal) = Signal::from_named_raw(signo) {
                    let _ = kill_process(pid, signal);
                }
            }
        }
    };
    thread::spawn(forwarder);
    let (running, finished) = mpsc::channel();
    let watcher = stall
        .and_then(|limit| Watch::start(child.id(), limit))
        .map(|watch| thread::spawn(move || watch.run(&finished)));
    while let Err(Errno::INTR) = waitid(WaitId::Pid(pid), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT) {}
    *exited.lock().unwrap_or_else(PoisonError::into_inner) = true;
    handle.close();
    drop(running);
    let ended = watcher.is_some_and(|watcher| watcher.join().unwrap_or(false));
    let status = child.wait();
    let stalled = ended && !status.as_ref().is_ok_and(ExitStatus::success);
    drop(lease);
    released(stalled);
    match status {
        _ if stalled => ExitCode::from(lease::TIMED_OUT),
        Ok(status) => {
            exit_with(status.code().map_or_else(|| Status::Signaled(status.signal().unwrap_or(0)), Status::Exited))
        }
        Err(err) => {
            eprintln!("drawbar: cannot wait for git: {err}");
            ExitCode::from(EXEC_FAILED)
        }
    }
}

/// Exits the way `status` says git did: its exit code, or death by the same signal with no core
/// dump. A signal this process cannot die of falls back to `128 + signo`.
pub fn exit_with(status: Status) -> ExitCode {
    let signo = match status {
        Status::Exited(code) => return ExitCode::from(u8::try_from(code).unwrap_or(u8::MAX)),
        Status::Signaled(signo) => signo,
    };
    let maximum = getrlimit(Resource::Core).maximum;
    let _ = setrlimit(Resource::Core, Rlimit { current: Some(0), maximum });
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let _ = rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable);
    let _ = signal_hook::low_level::emulate_default_handler(signo);
    ExitCode::from(u8::try_from(128 + signo).unwrap_or(u8::MAX))
}

/// One stderr line saying what failed and how to fix it.
#[must_use]
pub fn diagnostic(err: &ResolveError) -> String {
    let fix = format!("set {REAL_GIT_ENV} to the absolute path of a real git binary");
    let line = match err {
        ResolveError::DepthExceeded { .. } => {
            format!("{err}; {fix}, not the shim or a wrapper that runs `git` from PATH")
        }
        ResolveError::OverrideLoops { .. } => format!("{err}, so running it would loop; {fix}"),
        ResolveError::NotFound { rejected } => {
            let tried: Vec<String> = rejected.iter().map(|r| format!("{}: {}", r.path.display(), r.reason)).collect();
            format!("no usable real git found ({}); install git or {fix}", tried.join("; "))
        }
    };
    line.replace('\n', "\\n").replace('\r', "\\r")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::{LEGACY_REAL_GIT_ENV, MAX_DEPTH, Rejected, Rejection};
    use std::path::PathBuf;

    #[test]
    fn diagnostics_are_one_actionable_line() {
        let errors = [
            ResolveError::DepthExceeded { depth: MAX_DEPTH },
            ResolveError::OverrideLoops {
                var: LEGACY_REAL_GIT_ENV,
                path: PathBuf::from("/opt/acme/git\nx"),
                reason: Rejection::ShimCopy,
            },
            ResolveError::NotFound {
                rejected: vec![
                    Rejected { path: PathBuf::from("relative/git"), reason: Rejection::NotAbsolute },
                    Rejected { path: PathBuf::from("/usr/bin/git"), reason: Rejection::Missing },
                ],
            },
        ];
        for err in &errors {
            let line = diagnostic(err);
            assert!(!line.contains('\n'), "{line:?}");
            assert!(line.contains(REAL_GIT_ENV), "{line:?}");
        }
        assert!(diagnostic(&errors[0]).contains("DRAWBAR_DEPTH=16"));
        assert!(diagnostic(&errors[1]).contains("AGENT_GIT_REAL=/opt/acme/git\\nx is a copy of the drawbar shim"));
        assert!(diagnostic(&errors[2]).contains("relative/git: not an absolute path; /usr/bin/git: does not exist"));
    }

    fn guarded(args: &[&str], guard: bool) -> Vec<String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let guard = guard && wants_guard(&args::parse(&args));
        git_args(args, guard, false).into_iter().map(|a| a.into_string().unwrap()).collect()
    }

    #[test]
    fn leased_commands_keep_housekeeping_in_the_foreground() {
        let args = |args: &[&str], guard| {
            let args = args.iter().map(OsString::from).collect();
            git_args(args, guard, true).into_iter().map(|a| a.into_string().unwrap()).collect::<Vec<_>>()
        };
        let detach = ["-c", "gc.autoDetach=false", "-c", "maintenance.autoDetach=false"];
        assert_eq!(args(&["gc", "--auto"], false), [&detach[..], &["gc", "--auto"]].concat());
        assert_eq!(args(&["fetch"], true), [&detach[..], &["-c", "gc.auto=0", "fetch"]].concat());
    }

    #[test]
    fn guard_puts_gc_auto_off_ahead_of_every_command_but_gc_and_maintenance() {
        assert_eq!(guarded(&["status"], true), ["-c", "gc.auto=0", "status"]);
        assert_eq!(guarded(&["-C", "gc", "fetch"], true), ["-c", "gc.auto=0", "-C", "gc", "fetch"]);
        assert_eq!(guarded(&["--version"], true), ["-c", "gc.auto=0", "--version"]);
        assert_eq!(guarded(&[], true), ["-c", "gc.auto=0"]);
        assert_eq!(guarded(&["gc", "--auto"], true), ["gc", "--auto"]);
        assert_eq!(guarded(&["-C", "widgets", "maintenance", "run"], true), ["-C", "widgets", "maintenance", "run"]);
        assert_eq!(guarded(&["status"], false), ["status"]);
    }

    #[test]
    fn environment_beats_config_and_only_zero_turns_the_guard_off() {
        assert!(!gc_auto_guard(Some(OsStr::new("0")), || true));
        for value in ["1", "false", " 0"] {
            assert!(gc_auto_guard(Some(OsStr::new(value)), || false), "{value:?}");
        }
        for value in [None, Some("")] {
            assert!(gc_auto_guard(value.map(OsStr::new), || true), "{value:?}");
            assert!(!gc_auto_guard(value.map(OsStr::new), || false), "{value:?}");
        }
        assert!(!gc_auto_guard(Some(OsStr::new("0")), || unreachable!()));
    }

    #[test]
    fn event_names_keep_only_plain_command_names() {
        assert_eq!(event_name(OsStr::new("fetch")), "fetch");
        assert_eq!(event_name(OsStr::new("my-alias_2")), "my-alias_2");
        assert_eq!(event_name(OsStr::new("https://user:token@example.com/acme/widgets")), "other");
        assert_eq!(event_name(OsStr::new("a b")), "other");
        assert_eq!(event_name(OsStr::new(&"x".repeat(65))), "other");
    }

    #[test]
    fn command_passes_args_unchanged_and_bumps_depth() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(b"caf\xff with space".to_vec());
        let cmd = command(Path::new("/opt/acme/git"), [OsString::from("log"), raw.clone()], 3);
        assert_eq!(cmd.get_program(), "/opt/acme/git");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), [OsString::from("log").as_os_str(), raw.as_os_str()]);
        let depth: Vec<_> = cmd.get_envs().filter(|(k, _)| *k == DEPTH_ENV).map(|(_, v)| v).collect();
        assert_eq!(depth, [Some(std::ffi::OsStr::new("4"))]);
    }
}
