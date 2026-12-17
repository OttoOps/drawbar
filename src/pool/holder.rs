//! A process that holds a pool record, named by its PID and its start time, so a reused PID never
//! keeps a record alive.

use std::fs;

use serde_json::{Value, json};

/// A process, as `/proc/<pid>/stat` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Holder {
    /// Its process id.
    pub pid: u32,
    /// Its start time, in clock ticks since boot.
    pub start: u64,
}

impl Holder {
    /// This process.
    #[must_use]
    pub fn me() -> Option<Self> {
        Self::of(std::process::id())
    }

    /// The live process `pid`, or `None` when there is none or it is a zombie.
    #[must_use]
    pub fn of(pid: u32) -> Option<Self> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, after) = stat.rsplit_once(')')?;
        let fields: Vec<&str> = after.split_whitespace().collect();
        if fields.first().is_none_or(|state| *state == "Z" || *state == "X") {
            return None;
        }
        Some(Self { pid, start: fields.get(19)?.parse().ok()? })
    }

    /// Whether this process is still running.
    #[must_use]
    pub fn alive(&self) -> bool {
        Self::of(self.pid).is_some_and(|now| now.start == self.start)
    }

    /// As JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({ "pid": self.pid, "start": self.start })
    }

    /// From JSON written by [`Holder::to_json`].
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self { pid: u32::try_from(value.get("pid")?.as_u64()?).ok()?, start: value.get("start")?.as_u64()? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn this_process_is_alive() {
        let me = Holder::me().unwrap();
        assert_eq!(me.pid, std::process::id());
        assert!(me.alive());
        assert_eq!(Holder::from_json(&me.to_json()), Some(me));
    }

    #[test]
    fn an_exited_process_or_a_reused_pid_is_not() {
        let mut child = Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = child.id();
        let seen = Holder::of(pid);
        child.wait().unwrap();
        assert!(seen.is_none_or(|h| !h.alive()));
        let me = Holder::me().unwrap();
        assert!(!Holder { start: me.start + 1, ..me }.alive());
    }
}
