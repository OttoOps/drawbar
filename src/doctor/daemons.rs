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
pub const INOTIFY_WARN_PERCENT: u64 = 70;
/// How many fsmonitor daemons, those holding the most watches, the inotify warning names.
pub const INOTIFY_TOP_DAEMONS: usize = 3;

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
    let (daemons, holders) = fsmonitor(ctx, &proc, &root);
    vec![daemons, inotify(&proc, &root, holders.as_deref())]
}

/// One fsmonitor daemon's inotify watches and the repository it serves, as the inotify warning names it.
struct Holder {
    watches: u64,
    repo: String,
}

#[derive(Default)]
struct Tally {
    watching: usize,
    orphaned: usize,
    unneeded: usize,
    idle: usize,
    unknown: usize,
}

fn fsmonitor(ctx: &Context<'_>, proc: &Proc, root: &Path) -> (Check, Option<Vec<Holder>>) {
    let daemons = match proc.daemons() {
        Ok(daemons) => daemons,
        Err(err) => return (Check::skip(DAEMONS, format!("cannot list {}: {err}", root.display())), None),
    };
    if daemons.is_empty() {
        return (Check::ok(DAEMONS, "no git fsmonitor--daemon is running"), Some(Vec::new()));
    }
    let settings = &ctx.settings().fsmonitor;
    let mut tally = Tally::default();
    let now = SystemTime::now();
    let (mut rss, mut watches) = (0, 0);
    let mut holders = Vec::with_capacity(daemons.len());
    for daemon in &daemons {
        let place = locate(daemon);
        let held = proc.inotify_watches(daemon.pid);
        let repo = place
            .path()
            .map_or_else(|| format!("PID {} (repository unknown)", daemon.pid), |path| path.display().to_string());
        holders.push(Holder { watches: held, repo });
        match classify(settings, &place, now) {
            Verdict::Kept => tally.watching += 1,
            Verdict::Orphaned(_) => tally.orphaned += 1,
            Verdict::Excluded { .. } | Verdict::BelowThreshold { .. } => tally.unneeded += 1,
            Verdict::Idle { .. } => tally.idle += 1,
            Verdict::Unknown => tally.unknown += 1,
        }
        rss += proc.rss_kib(daemon.pid).unwrap_or(0);
        watches += held;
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
    (check, Some(holders))
}

fn mib(kib: u64) -> String {
    format!("{}.{} MiB", kib / 1024, kib % 1024 * 10 / 1024)
}

fn inotify(proc: &Proc, root: &Path, holders: Option<&[Holder]>) -> Check {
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
    let share = holders.map_or_else(String::new, |holders| {
        format!(", {} of them by fsmonitor daemons", holders.iter().map(|h| h.watches).sum::<u64>())
    });
    let message = format!("{used} of {limit} inotify watches (fs.inotify.max_user_watches) in use{share}");
    if used.saturating_mul(100) >= limit.saturating_mul(INOTIFY_WARN_PERCENT) {
        let raised = limit.saturating_mul(2).max(65536);
        Check::warn(
            INOTIFY,
            format!(
                "{message}, near the limit past which new fsmonitor daemons and file watchers fail{}",
                holders.map_or_else(String::new, top_holders)
            ),
            format!(
                "raise the limit: `echo fs.inotify.max_user_watches={raised} | sudo tee \
                 /etc/sysctl.d/60-drawbar-inotify.conf && sudo sysctl --system`, or run `drawbar gc-daemons`"
            ),
        )
    } else {
        Check::ok(INOTIFY, message)
    }
}

fn top_holders(holders: &[Holder]) -> String {
    let mut top: Vec<&Holder> = holders.iter().filter(|h| h.watches > 0).collect();
    top.sort_by(|a, b| b.watches.cmp(&a.watches).then_with(|| a.repo.cmp(&b.repo)));
    if top.is_empty() {
        return String::new();
    }
    let named: Vec<String> =
        top.iter().take(INOTIFY_TOP_DAEMONS).map(|h| format!("{} ({} watches)", h.repo, h.watches)).collect();
    format!("; the fsmonitor daemons holding the most watches serve {}", named.join(", "))
}
