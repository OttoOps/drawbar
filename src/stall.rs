//! Ends a fetch that has stalled, so a hung one cannot hold the lease until everyone waiting for it
//! gives up. See ADR 0055.
//!
//! A fetch makes progress while any process in its tree reads or writes a byte, touches new memory,
//! uses the CPU, waits on a disk, starts or exits. A transport that waits for a silent peer does
//! none of these, whether it is `ssh`, `git-remote-https` or a credential helper, and in whichever
//! phase it hangs. New memory counts because `/proc` does not count what libcurl receives from a
//! socket, and a list of refs fills memory before git writes any of it on. What `/proc` cannot show
//! counts as progress, so a fetch is ended only on evidence. Linux only.

use std::collections::BTreeMap;
use std::fs;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};

/// How long a stalled fetch has to exit after `SIGTERM`, and again after `SIGKILL`.
pub const GRACE: Duration = Duration::from_secs(5);
const MAX_PERIOD: Duration = Duration::from_secs(5);
const MIN_PERIOD: Duration = Duration::from_millis(20);
const SAMPLES_PER_LIMIT: u32 = 12;
/// The CPU share, as one part in this many, below which a waiting process counts as idle: libcurl
/// wakes now and then while it waits.
const IDLE_CPU_SHARE: u64 = 50;

/// Watches the process tree of one fetch.
pub struct Watch {
    git: u32,
    limit: Duration,
    period: Duration,
    sampled: Instant,
    idle: Duration,
    last: Option<Tree>,
}

impl Watch {
    /// Watches `git` and everything it starts, to end it after `limit` without progress. `None` when
    /// `limit` is zero, or where there is no Linux `/proc` that [`numbers_pids_as_we_do`].
    #[must_use]
    pub fn start(git: u32, limit: Duration) -> Option<Self> {
        (!limit.is_zero() && numbers_pids_as_we_do()).then(|| Self::new(git, limit))
    }

    fn new(git: u32, limit: Duration) -> Self {
        Self {
            git,
            limit,
            period: (limit / SAMPLES_PER_LIMIT).clamp(MIN_PERIOD, MAX_PERIOD),
            sampled: Instant::now(),
            idle: Duration::ZERO,
            last: None,
        }
    }

    /// Whether the fetch has made no progress for the limit. Reads `/proc` only when a sample is due,
    /// so it is cheap to call often. A sample taken late, as after a freeze, counts for one period.
    pub fn stalled(&mut self) -> bool {
        let since = self.sampled.elapsed();
        if since < self.period {
            return false;
        }
        self.sampled = Instant::now();
        self.observe(tree(self.git), since)
    }

    /// Adds a sample taken `since` after the last one, and returns whether the limit is reached. A
    /// process caught running without a sign of progress neither adds idle time nor clears it: libcurl
    /// is caught so while it waits, and a process starved of the CPU is caught so each time.
    fn observe(&mut self, now: Option<Tree>, since: Duration) -> bool {
        match (&self.last, &now) {
            (Some(before), Some(now)) if !moved(before, now, since) => {
                if !now.values().any(|process| process.running) {
                    self.idle += self.period;
                }
            }
            _ => self.idle = Duration::ZERO,
        }
        self.last = now;
        self.idle >= self.limit
    }

    /// Watches until `finished` closes, and ends the fetch if it stalls. Returns whether it did.
    #[must_use]
    pub fn run(mut self, finished: &Receiver<()>) -> bool {
        while finished.recv_timeout(self.period) == Err(RecvTimeoutError::Timeout) {
            if self.stalled() {
                self.end();
                return true;
            }
        }
        false
    }

    /// Ends the fetch: `SIGTERM` to git, which then removes its lock files, and to everything it
    /// started, then `SIGKILL` to what is left after [`GRACE`], with anything started meanwhile.
    /// Returns once all of it has exited, or [`GRACE`] after the first `SIGKILL`. The caller must not
    /// have reaped git yet.
    pub fn end(&self) {
        let mut tree = self.living(&self.last.clone().unwrap_or_default());
        signal(&tree, Signal::TERM);
        let started = Instant::now();
        while !tree.is_empty() && started.elapsed() < GRACE * 2 {
            thread::sleep(MIN_PERIOD);
            tree = self.living(&tree);
            if started.elapsed() >= GRACE {
                signal(&tree, Signal::KILL);
            }
        }
    }

    /// Git, those of `known` that still run, and every process below them.
    fn living(&self, known: &Tree) -> Tree {
        let all = processes();
        let same = |pid: &u32, was: &Process| all.get(pid).is_some_and(|now| now.start == was.start);
        let known = known.iter().filter(|(pid, was)| same(pid, was)).map(|(pid, _)| *pid);
        below(&all, known.chain([self.git]).collect())
    }
}

fn signal(tree: &Tree, signal: Signal) {
    for (&pid, _) in tree.iter().filter(|(pid, process)| process.alive(**pid)) {
        if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, signal);
        }
    }
}

/// Whether a process ID names the same process in `/proc` and in a signal. In a PID namespace that
/// kept its parent's `/proc` it does not, and `NSpid` there lists an ID for each namespace.
fn numbers_pids_as_we_do() -> bool {
    let me = std::process::id().to_string();
    fs::read_to_string("/proc/self/status").is_ok_and(|status| {
        let ids = status.lines().find_map(|line| line.strip_prefix("NSpid:"));
        ids.is_some_and(|ids| ids.split_whitespace().eq([me.as_str()]))
    })
}

type Tree = BTreeMap<u32, Process>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Process {
    parent: u32,
    start: u64,
    ticks: u64,
    running: bool,
    busy: bool,
    faults: u64,
    io: Option<[u64; 4]>,
}

impl Process {
    /// The live process `pid`, without its [`io`]. A zombie counts as gone. A process that
    /// waits on a disk or is stopped is busy: it is not waiting for a peer.
    fn read(pid: u32) -> Option<Self> {
        Self::parse(&fs::read(format!("/proc/{pid}/stat")).ok()?)
    }

    fn parse(stat: &[u8]) -> Option<Self> {
        let after = stat.iter().rposition(|&b| b == b')')? + 1;
        let fields: Vec<&str> = std::str::from_utf8(&stat[after..]).ok()?.split_whitespace().collect();
        let number = |at: usize| fields.get(at)?.parse::<u64>().ok();
        let state = *fields.first()?;
        (!matches!(state, "Z" | "X")).then_some(Self {
            parent: u32::try_from(number(1)?).ok()?,
            start: number(19)?,
            ticks: number(11)? + number(12)?,
            running: state == "R",
            busy: matches!(state, "D" | "T" | "t"),
            faults: number(7)? + number(9)?,
            io: None,
        })
    }

    fn alive(&self, pid: u32) -> bool {
        Self::read(pid).is_some_and(|now| now.start == self.start)
    }
}

/// The bytes `pid` has read and written through files and pipes, and from and to disks. The counts of
/// calls are left out, because libcurl's failed polls raise them while it waits.
fn io(pid: u32) -> Option<[u64; 4]> {
    let text = fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(": ")?.parse().ok());
    Some([field("rchar")?, field("wchar")?, field("read_bytes")?, field("write_bytes")?])
}

/// Every live process, without its [`io`].
fn processes() -> Tree {
    let pids =
        fs::read_dir("/proc").into_iter().flatten().filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok());
    pids.filter_map(|pid| Some((pid, Process::read(pid)?))).collect()
}

/// Those of `pids` that are in `all`, and every process below them.
fn below(all: &Tree, mut pids: Vec<u32>) -> Tree {
    let mut out = Tree::new();
    while let Some(pid) = pids.pop() {
        if let Some(process) = all.get(&pid).filter(|_| !out.contains_key(&pid)) {
            out.insert(pid, process.clone());
            pids.extend(all.iter().filter(|(_, process)| process.parent == pid).map(|(pid, _)| *pid));
        }
    }
    out
}

/// `git` and every process below it, or `None` when git is gone or `/proc` does not show the I/O of
/// one of them.
fn tree(git: u32) -> Option<Tree> {
    let mut tree = below(&processes(), vec![git]);
    tree.get(&git)?;
    for (&pid, process) in &mut tree {
        process.io = io(pid);
        if process.io.is_none() && process.alive(pid) {
            return None;
        }
    }
    tree.retain(|_, process| process.io.is_some());
    Some(tree)
}

/// Whether the tree did anything between two samples taken `elapsed` apart. One clock tick is left out
/// of the CPU time, because two readings can differ by that much more than was used.
fn moved(before: &Tree, now: &Tree, elapsed: Duration) -> bool {
    let elapsed_ticks = elapsed.as_secs_f64() * rustix::param::clock_ticks_per_second() as f64;
    before.len() != now.len()
        || now.iter().any(|(pid, process)| {
            process.busy
                || before.get(pid).is_none_or(|was| {
                    let ticks = process.ticks.saturating_sub(was.ticks).saturating_sub(1);
                    was.start != process.start
                        || was.faults != process.faults
                        || was.io != process.io
                        || (ticks * IDLE_CPU_SHARE) as f64 > elapsed_ticks
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process() -> Process {
        Process { parent: 1, start: 7, ticks: 100, running: false, busy: false, faults: 5, io: Some([1, 2, 3, 4]) }
    }

    fn trees(change: impl FnOnce(&mut Tree)) -> (Tree, Tree) {
        let before = Tree::from([(10, process()), (11, process())]);
        let mut now = before.clone();
        change(&mut now);
        (before, now)
    }

    #[test]
    fn a_tree_moves_when_any_process_in_it_does_anything() {
        let second = Duration::from_secs(1);
        let moves = |change: fn(&mut Tree)| {
            let (before, now) = trees(change);
            moved(&before, &now, second)
        };
        assert!(!moves(|_| {}));
        assert!(moves(|now| now.get_mut(&11).unwrap().io = Some([1, 3, 3, 4])));
        assert!(moves(|now| now.get_mut(&11).unwrap().faults += 1));
        assert!(moves(|now| now.get_mut(&11).unwrap().busy = true));
        assert!(moves(|now| now.get_mut(&11).unwrap().start += 1));
        assert!(moves(|now| _ = now.remove(&11)));
        assert!(moves(|now| _ = now.insert(12, process())));
    }

    #[test]
    fn a_waiting_process_may_wake_now_and_then() {
        let per_second = rustix::param::clock_ticks_per_second();
        let (before, now) = trees(|now| now.get_mut(&11).unwrap().ticks += 1);
        assert!(!moved(&before, &now, Duration::from_secs(5)));
        let (before, now) = trees(|now| now.get_mut(&11).unwrap().ticks += per_second);
        assert!(moved(&before, &now, Duration::from_secs(5)));
        let (before, now) = trees(|now| now.get_mut(&11).unwrap().ticks += 2);
        assert!(!moved(&before, &now, Duration::from_millis(660)));
    }

    /// Runs itself again in a PID namespace that keeps its parent's `/proc`. Skips where `unshare`
    /// cannot make one.
    #[test]
    #[cfg(target_os = "linux")]
    fn nothing_is_watched_through_the_proc_of_another_pid_namespace() {
        const INSIDE: &str = "DRAWBAR_TEST_INSIDE_PID_NAMESPACE";
        if std::env::var_os(INSIDE).is_some() {
            assert!(Watch::start(std::process::id(), Duration::from_secs(60)).is_none());
            return;
        }
        assert!(Watch::start(std::process::id(), Duration::from_secs(60)).is_some());
        let unshare = |args: &[&str]| {
            let mut command = std::process::Command::new("unshare");
            command.args(["--user", "--map-root-user", "--pid", "--fork"]).args(args);
            command
        };
        if !unshare(&["true"]).status().is_ok_and(|status| status.success()) {
            eprintln!("skipped: unprivileged namespaces are not available here");
            return;
        }
        let test = std::env::current_exe().unwrap();
        let name = "stall::tests::nothing_is_watched_through_the_proc_of_another_pid_namespace";
        let args = [test.to_str().unwrap(), "--exact", name, "--test-threads=1"];
        assert!(unshare(&args).env(INSIDE, "1").status().unwrap().success());
    }

    fn samples_until_stalled(change: fn(u32, &mut Tree)) -> Option<u32> {
        let mut watch = Watch::new(1, Duration::from_secs(60));
        let mut tree = trees(|_| {}).0;
        (0..100).find(|&at| {
            change(at, &mut tree);
            watch.observe(Some(tree.clone()), Duration::from_secs(5))
        })
    }

    #[test]
    fn a_process_caught_running_delays_the_end_and_does_not_restart_the_limit() {
        assert_eq!(samples_until_stalled(|_, _| {}), Some(12));
        assert_eq!(samples_until_stalled(|at, now| now.get_mut(&11).unwrap().running = at % 6 == 5), Some(14));
        assert_eq!(samples_until_stalled(|_, now| now.get_mut(&11).unwrap().running = true), None);
        assert_eq!(samples_until_stalled(|at, now| now.get_mut(&11).unwrap().faults += u64::from(at == 6)), Some(18));
        assert_eq!(samples_until_stalled(|at, now| now.get_mut(&11).unwrap().faults += u64::from(at % 12 == 11)), None);
    }

    #[test]
    fn a_stat_line_is_read_past_a_command_name_with_spaces_and_parentheses() {
        let stat = |state: &str| {
            format!("42 (a) b (c) {state} 9 42 42 0 -1 4194304 50 0 3 0 11 22 0 0 20 0 1 0 777 1 2 3").into_bytes()
        };
        let read = Process::parse(&stat("S")).unwrap();
        assert_eq!((read.parent, read.start, read.ticks, read.faults), (9, 777, 33, 53));
        assert!(!read.busy && !read.running);
        assert!(Process::parse(&stat("R")).unwrap().running);
        assert!(Process::parse(&stat("D")).unwrap().busy);
        assert!(Process::parse(&stat("Z")).is_none());
        assert!(Process::parse(b"42 (cut").is_none());
    }

    #[test]
    fn a_zero_limit_watches_nothing() {
        assert!(Watch::start(std::process::id(), Duration::ZERO).is_none());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_tree_holds_a_process_and_its_children_and_no_one_else() {
        let mut child = std::process::Command::new("/bin/sh").args(["-c", "sleep 30 & wait"]).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let seen = loop {
            let seen = tree(child.id()).unwrap();
            if seen.len() == 2 || Instant::now() > deadline {
                break seen;
            }
            thread::sleep(MIN_PERIOD);
        };
        let watch = Watch::start(child.id(), Duration::from_secs(60)).unwrap();
        watch.end();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen.contains_key(&child.id()) && !seen.contains_key(&std::process::id()));
        assert!(seen.iter().all(|(pid, process)| !process.alive(*pid)), "end left a process running");
        assert!(tree(child.id()).is_none());
        child.wait().unwrap();
    }
}
