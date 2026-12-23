//! `drawbar` - system-wide Git shim and maintenance toolkit for concurrent coding agents.

use std::ffi::OsStr;
use std::path::Path;

pub mod args;
pub mod bench;
pub mod build_git;
pub mod config;
pub mod daemon;
pub mod doctor;
pub mod events;
pub mod fsmonitor;
#[cfg(target_os = "linux")]
pub mod gc_daemons;
pub mod install;
pub mod lane;
pub mod lease;
pub mod maintenance;
pub mod operation;
pub mod output;
#[cfg(target_os = "linux")]
pub mod pool;
pub mod protocol;
pub mod registry;
pub mod resolve;
pub mod shim;
pub mod stall;
pub mod status;
pub mod update;
pub mod worktree;

/// Returns the crate version string.
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Determines whether argv[0] indicates invocation in Git shim mode.
#[must_use]
pub fn is_git_shim_invocation(argv0: Option<&OsStr>) -> bool {
    let Some(raw) = argv0 else {
        return false;
    };
    let name = Path::new(raw).file_name().unwrap_or(raw);
    name == "git" || name.to_str().is_some_and(|n| n.eq_ignore_ascii_case("git.exe"))
}

/// Determines whether argv[0] names the `boat` shim (ADR 0041).
#[must_use]
pub fn is_boat_shim_invocation(argv0: Option<&OsStr>) -> bool {
    argv0.is_some_and(|raw| Path::new(raw).file_name().unwrap_or(raw) == "boat")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_boat_shim_invocation() {
        assert!(is_boat_shim_invocation(Some(OsStr::new("boat"))));
        assert!(is_boat_shim_invocation(Some(OsStr::new("/home/acme/.local/bin/boat"))));
        assert!(!is_boat_shim_invocation(Some(OsStr::new("drawbar"))));
        assert!(!is_boat_shim_invocation(Some(OsStr::new("boat-pool"))));
        assert!(!is_boat_shim_invocation(None));
    }

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }

    #[test]
    fn detects_git_shim_invocation() {
        use std::os::unix::ffi::OsStrExt;
        let shim = |s: &str| is_git_shim_invocation(Some(OsStr::new(s)));
        assert!(shim("git"));
        assert!(shim("/usr/local/bin/git"));
        assert!(shim("git.exe"));
        assert!(is_git_shim_invocation(Some(OsStr::from_bytes(b"/home/caf\xff/bin/git"))));
        assert!(!shim("drawbar"));
        assert!(!shim("/usr/local/bin/drawbar"));
        assert!(!is_git_shim_invocation(Some(OsStr::from_bytes(b"gi\xfft"))));
        assert!(!is_git_shim_invocation(None));
    }
}
