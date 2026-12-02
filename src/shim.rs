//! Git shim mode: resolve the real git and replace this process with it.
//!
//! The shim `exec`s the real git, so git keeps the shim's PID, stdio, signal dispositions and
//! parent. Signals sent to the shim reach git with no forwarding, and the caller sees git's own
//! exit status, including death by signal, exactly as if it had run git directly.
//!
//! Commands that must hold a lock while git runs need a spawn-and-wait path instead. That path
//! builds the same [`command`] and waits on it rather than calling [`exec`].

use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};

use crate::resolve::{self, DEPTH_ENV, REAL_GIT_ENV, ResolveError};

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
    exec(&mut command(&real.path, args, depth))
}

/// The real git invocation: the caller's arguments unchanged, with the child depth in the environment.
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
