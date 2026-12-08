//! Processes whose working directory lies inside a worktree, read from Linux `/proc`.
//!
//! Only the caller's own processes are visible: `/proc/<pid>/cwd` of another user's process cannot
//! be read, so it is skipped. On other platforms nothing is listed and the audit says the check did
//! not run.

use std::path::PathBuf;

/// A running process and its working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Its PID.
    pub pid: u32,
    /// Its command name, from `/proc/<pid>/comm`.
    pub command: String,
    /// Its working directory.
    pub cwd: PathBuf,
}

/// Every process of this user except this one, by PID, or `None` where processes cannot be listed.
#[cfg(target_os = "linux")]
#[must_use]
pub fn list() -> Option<Vec<Session>> {
    let me = std::process::id();
    let mut out: Vec<Session> = std::fs::read_dir("/proc")
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok().filter(|&pid| pid != me)?;
            let cwd = std::fs::read_link(entry.path().join("cwd")).ok()?;
            let command = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default().trim_end().to_owned();
            Some(Session { pid, command, cwd })
        })
        .collect();
    out.sort_by_key(|s| s.pid);
    Some(out)
}

/// Every process of this user except this one, or `None` where processes cannot be listed.
#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn list() -> Option<Vec<Session>> {
    None
}
