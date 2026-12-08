//! The `daemons` checks: the user's `git fsmonitor--daemon` processes, found and judged the way
//! `drawbar gc-daemons` finds and judges them, and the user's inotify watches against
//! `fs.inotify.max_user_watches`.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{Check, Context};
use crate::gc_daemons::{Proc, Verdict, classify, locate};

/// The environment variable naming the `/proc` tree doctor reads, `/proc` when unset or empty.
pub const PROC_ENV: &str = "DRAWBAR_PROC";
/// The share of `max_user_watches`, in percent, at which inotify use warns.
pub const INOTIFY_WARN_PERCENT: u64 = 90;

const DAEMONS: &str = "daemons.fsmonitor";
const INOTIFY: &str = "daemons.inotify";

/// The fsmonitor daemon report and the inotify watch count.
#[must_use]
pub fn checks(ctx: &Context<'_>) -> Vec<Check> {
    let root = (ctx.var)(PROC_ENV).map_or_else(|| PathBuf::from("/proc"), PathBuf::from);
    let proc = match Proc::at(&root) {
        Ok(proc) => proc,
        Err(err) => {
            let why = format!("cannot read {}: {err}", root.join("self").display());
            return vec![Check::skip(DAEMONS, why.clone()), Check::skip(INOTIFY, why)];
        }
    };
    let (daemons, daemon_watches) = fsmonitor(ctx, &proc, &root);
    vec![daemons, inotify(&proc, &root, daemon_watches)]
}

#[derive(Default)]
struct Tally {
    watching: usize,
    orphaned: usize,
    unneeded: usize,
    idle: usize,
    unknown: usize,
}

fn fsmonitor(ctx: &Context<'_>, proc: &Proc, root: &Path) -> (Check, Option<u64>) {
    let daemons = match proc.daemons() {
        Ok(daemons) => daemons,
        Err(err) => return (Check::skip(DAEMONS, format!("cannot list {}: {err}", root.display())), None),
    };
    if daemons.is_empty() {
        return (Check::ok(DAEMONS, "no git fsmonitor--daemon is running"), Some(0));
    }
    let settings = &ctx.settings().fsmonitor;
    let mut tally = Tally::default();
    let now = SystemTime::now();
    let (mut rss, mut watches) = (0, 0);
    for daemon in &daemons {
        match classify(settings, &locate(daemon), now) {
            Verdict::Kept => tally.watching += 1,
            Verdict::Orphaned(_) => tally.orphaned += 1,
            Verdict::Excluded { .. } | Verdict::BelowThreshold { .. } => tally.unneeded += 1,
            Verdict::Idle { .. } => tally.idle += 1,
            Verdict::Unknown => tally.unknown += 1,
        }
        rss += proc.rss_kib(daemon.pid).unwrap_or(0);
        watches += proc.inotify_watches(daemon.pid);
    }
    let parts = [
        (tally.watching, "watching a repository that qualifies"),
        (tally.orphaned, "orphaned"),
        (tally.unneeded, "excluded or below the tracked-file threshold"),
        (tally.idle, "idle for fsmonitor.idle_hours"),
        (tally.unknown, "serving a repository that cannot be told"),
    ];
    let shown: Vec<String> = parts.iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
    let message = format!(
        "{} git fsmonitor--daemon processes use {} RSS and {watches} inotify watches: {}",
        daemons.len(),
        mib(rss),
        shown.join(", ")
    );
    let check = if tally.orphaned + tally.unneeded > 0 {
        Check::warn(DAEMONS, message, "run `drawbar gc-daemons` to stop the orphaned and unneeded daemons")
    } else {
        Check::ok(DAEMONS, message)
    };
    (check, Some(watches))
}

fn mib(kib: u64) -> String {
    format!("{}.{} MiB", kib / 1024, kib % 1024 * 10 / 1024)
}

fn inotify(proc: &Proc, root: &Path, daemon_watches: Option<u64>) -> Check {
    let limit_path = root.join("sys/fs/inotify/max_user_watches");
    let limit = std::fs::read_to_string(&limit_path).ok().and_then(|text| text.trim().parse::<u64>().ok());
    let Some(limit) = limit else {
        return Check::skip(INOTIFY, format!("cannot read {}", limit_path.display()));
    };
    let pids = match proc.pids() {
        Ok(pids) => pids,
        Err(err) => return Check::skip(INOTIFY, format!("cannot list {}: {err}", root.display())),
    };
    let used: u64 = pids.iter().map(|&pid| proc.inotify_watches(pid)).sum();
    let share = daemon_watches.map_or_else(String::new, |n| format!(", {n} of them by fsmonitor daemons"));
    let message = format!("{used} of {limit} inotify watches (fs.inotify.max_user_watches) in use{share}");
    if used.saturating_mul(100) >= limit.saturating_mul(INOTIFY_WARN_PERCENT) {
        let raised = limit.saturating_mul(2).max(65536);
        Check::warn(
            INOTIFY,
            format!("{message}, near the limit past which new fsmonitor daemons and file watchers fail"),
            format!(
                "raise the limit: `echo fs.inotify.max_user_watches={raised} | sudo tee \
                 /etc/sysctl.d/60-drawbar-inotify.conf && sudo sysctl --system`, or run `drawbar gc-daemons`"
            ),
        )
    } else {
        Check::ok(INOTIFY, message)
    }
}
