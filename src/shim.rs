//! Git shim mode: resolve the real git and replace this process with it.
//!
//! Every command runs with `-c gc.auto=0` ahead of the caller's arguments, so a `git gc --auto` that
//! an agent's command starts finds no work to do while sibling worktrees are busy. Explicit `gc` and `maintenance` run without it,
//! and [`GC_AUTO_GUARD_ENV`] set to `0` turns it off.
//!
//! Before the exec, [`fsmonitor::inject`] may prepend `core.fsmonitor` flags for a large repository.
//!
//! The shim `exec`s the real git, so git keeps the shim's PID, stdio, signal dispositions and
//! parent. Signals sent to the shim reach git with no forwarding, and the caller sees git's own
//! exit status, including death by signal, exactly as if it had run git directly.
//!
//! Commands that must hold a lock while git runs need a spawn-and-wait path instead. That path
//! builds the same [`command`] and waits on it rather than calling [`exec`].

use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};

use crate::args;
use crate::resolve::{self, DEPTH_ENV, REAL_GIT_ENV, ResolveError};
use crate::{config, fsmonitor};

/// Environment variable that turns the auto-GC guard off when set to `0`.
pub const GC_AUTO_GUARD_ENV: &str = "DRAWBAR_GC_AUTO_GUARD";

/// Exit status when the real git cannot be resolved: a loop, the depth limit, or no git found.
///
/// `EX_CONFIG` from `sysexits.h`. Git itself never exits with it.
pub const RESOLVE_FAILED: u8 = 78;
/// Exit status when the resolved git exists but cannot be executed, as a shell reports it.
pub const EXEC_FAILED: u8 = 126;
/// Exit status when the resolved git disappeared before it could be executed, as a shell reports it.
pub const EXEC_NOT_FOUND: u8 = 127;

/// Runs shim mode with the arguments after argv\[0\]. Returns only when git could not be started.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let depth = resolve::depth_from_env();
    let real = match resolve::check_depth(depth).and_then(|()| resolve::resolve()) {
        Ok(real) => real,
        Err(err) => {
            eprintln!("drawbar: {}", diagnostic(&err));
            return ExitCode::from(RESOLVE_FAILED);
        }
    };
    let settings = config::load().fsmonitor;
    let args = fsmonitor::inject(&settings, real.version, args.into_iter().collect());
    let guard = gc_auto_guard(env::var_os(GC_AUTO_GUARD_ENV).as_deref());
    exec(&mut command(&real.path, git_args(args, guard), depth))
}

/// Whether the auto-GC guard is on for this value of [`GC_AUTO_GUARD_ENV`]: anything but `0` is on.
fn gc_auto_guard(value: Option<&OsStr>) -> bool {
    value != Some(OsStr::new("0"))
}

/// The arguments the real git runs with: `-c gc.auto=0` ahead of the caller's own while `guard` is
/// on, unless the subcommand is an explicit `gc` or `maintenance`. A later `-c gc.auto=<n>` from the
/// caller still wins, because git keeps the last value.
fn git_args(args: Vec<OsString>, guard: bool) -> Vec<OsString> {
    let explicit = args::parse(&args).name().is_some_and(|name| name == "gc" || name == "maintenance");
    if !guard || explicit {
        return args;
    }
    let mut guarded = Vec::with_capacity(args.len() + 2);
    guarded.extend([OsString::from("-c"), OsString::from("gc.auto=0")]);
    guarded.extend(args);
    guarded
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
    eprintln!("drawbar: cannot run {}: {err}", Path::new(cmd.get_program()).display());
    ExitCode::from(if err.kind() == io::ErrorKind::NotFound { EXEC_NOT_FOUND } else { EXEC_FAILED })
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
        let args = args.iter().map(OsString::from).collect();
        git_args(args, guard).into_iter().map(|a| a.into_string().unwrap()).collect()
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
    fn only_zero_turns_the_guard_off() {
        assert!(!gc_auto_guard(Some(OsStr::new("0"))));
        for value in [None, Some(""), Some("1"), Some("false"), Some(" 0")] {
            assert!(gc_auto_guard(value.map(OsStr::new)), "{value:?}");
        }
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
