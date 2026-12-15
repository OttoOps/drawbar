//! The counters `drawbar status` reads from the event log over the last day: the fetches drawbard
//! ran, the requests it served, and the lease waits the log holds.
//!
//! Reading never fails or blocks the caller. A missing, unreadable or untrusted log, or a line that
//! is not a version-1 record, counts as no data. Each file is opened without following a link and
//! without blocking, must be this user's regular file in a directory no other user can change, and
//! is read for at most [`READ_LIMIT`] bytes from its end, so only the bounded files the writer keeps
//! are read.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::ops::RangeInclusive;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::process::geteuid;
use serde_json::Value;

use super::{MAX_BYTES, ROTATED, VERSION};
use crate::daemon::error::ErrorClass;
use crate::protocol::trusted_dir;

/// The span the counters cover, in seconds.
pub const WINDOW_SECS: u64 = 24 * 60 * 60;
/// The most read from each file: the writer's limit and room for the record that crossed it.
pub const READ_LIMIT: u64 = MAX_BYTES + (1 << 20);

/// What the log holds for the window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    /// drawbard's `fetch` records, and its `fallback` records with an `ms`.
    pub fetches_run: u64,
    /// drawbard's `fetch`, `joined`, `reused` and `lease` records.
    pub requests_served: u64,
    /// Failed fetches drawbard ran, grouped by [`ErrorClass`].
    pub fetch_failures: BTreeMap<ErrorClass, u64>,
    /// Each logged lease wait in milliseconds, sorted: `lease_wait_ms` from drawbard's `fetch` and
    /// `fallback` records, and `wait_ms` from every `lease` record.
    pub lease_waits: Vec<u64>,
}

impl Counts {
    /// Total failed fetches drawbard ran in the window.
    #[must_use]
    pub fn fetch_failure_total(&self) -> u64 {
        self.fetch_failures.values().sum()
    }

    /// The `p`th percentile of the lease waits by nearest rank, or `None` with no waits.
    #[must_use]
    pub fn lease_wait_percentile(&self, p: u64) -> Option<u64> {
        let n = u64::try_from(self.lease_waits.len()).ok().filter(|&n| n > 0)?;
        let rank = (p.min(100) * n).div_ceil(100).max(1);
        self.lease_waits.get(usize::try_from(rank - 1).ok()?).copied()
    }

    fn add(&mut self, line: &[u8], window: &RangeInclusive<u64>) {
        let Ok(record) = serde_json::from_slice::<Value>(line) else { return };
        if record["v"].as_u64() != Some(VERSION) || record["t"].as_u64().is_none_or(|t| !window.contains(&t)) {
            return;
        }
        let drawbard = record["src"] == "drawbard";
        let event = record["event"].as_str().unwrap_or_default();
        let ran = drawbard && (event == "fetch" || (event == "fallback" && record.get("ms").is_some()));
        if ran {
            self.fetches_run += 1;
            let failed = record["exit"].as_i64().is_some_and(|code| code != 0)
                || record["signal"].as_i64().is_some()
                || (record["exit"].is_null() && record["error"].is_string());
            if failed {
                let class = record["error"].as_str().map_or(ErrorClass::Other, ErrorClass::from_log_str);
                *self.fetch_failures.entry(class).or_default() += 1;
            }
        }
        if drawbard && matches!(event, "fetch" | "joined" | "reused" | "lease") {
            self.requests_served += 1;
        }
        let wait = match event {
            "lease" => record["wait_ms"].as_u64(),
            _ if ran => record["lease_wait_ms"].as_u64(),
            _ => None,
        };
        self.lease_waits.extend(wait);
    }

    fn merge(&mut self, other: Self) {
        self.fetches_run += other.fetches_run;
        self.requests_served += other.requests_served;
        for (class, count) in other.fetch_failures {
            *self.fetch_failures.entry(class).or_default() += count;
        }
        self.lease_waits.extend(other.lease_waits);
    }
}

/// The counters read from the log, and how the read went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// The live log, or `None` when neither `XDG_STATE_HOME` nor `HOME` is an absolute path.
    pub path: Option<PathBuf>,
    /// How many of the live and rotated files were read.
    pub files_read: usize,
    /// Why a file that is there was not read, when one was not.
    pub error: Option<String>,
    /// The counters from the files read.
    pub counts: Counts,
}

impl Report {
    /// The read's state: `disabled`, `missing`, `unreadable`, or `read`.
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match (&self.path, self.files_read, &self.error) {
            (None, ..) => "disabled",
            (_, 0, None) => "missing",
            (_, 0, Some(_)) => "unreadable",
            _ => "read",
        }
    }
}

/// Reads the counters for the [`WINDOW_SECS`] up to `now` from the log at `path` and its rotated
/// file. The rotated file is read before and after the live one, and a file already counted is
/// skipped, so a writer that rotates the log during the read neither hides a file nor counts one
/// twice.
#[must_use]
pub fn read(path: Option<&Path>, now: u64) -> Report {
    let mut report = Report { path: path.map(Path::to_path_buf), ..Report::default() };
    let Some(path) = path else { return report };
    let window = now.saturating_sub(WINDOW_SECS)..=now;
    let Some(dir) = path.parent() else { return report };
    match fs::symlink_metadata(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return report,
        Err(err) => {
            report.error = Some(format!("{}: {err}", dir.display()));
            return report;
        }
        Ok(_) => {}
    }
    if let Err(why) = trusted_dir(dir) {
        report.error = Some(why);
        return report;
    }
    let mut rotated = path.as_os_str().to_owned();
    rotated.push(ROTATED);
    let rotated = PathBuf::from(rotated);
    let mut seen = Vec::new();
    for file in [&rotated, path, &rotated] {
        match read_file(file, &window, &seen) {
            Ok(Some((id, counts))) => {
                seen.push(id);
                report.counts.merge(counts);
                report.files_read += 1;
            }
            Ok(_) => {}
            Err(err) => {
                report.error.get_or_insert_with(|| format!("{}: {err}", file.display()));
            }
        }
    }
    report.counts.lease_waits.sort_unstable();
    report
}

/// Counts the records in `window` in the last [`READ_LIMIT`] bytes of `path`, with the file's device
/// and inode, or `None` when there is no file or its device and inode are in `seen`.
fn read_file(
    path: &Path,
    window: &RangeInclusive<u64>,
    seen: &[(u64, u64)],
) -> io::Result<Option<((u64, u64), Counts)>> {
    let mut file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != geteuid().as_raw() {
        return Err(io::Error::other("not this user's regular file"));
    }
    let id = (meta.dev(), meta.ino());
    if seen.contains(&id) {
        return Ok(None);
    }
    let skip = meta.len().saturating_sub(READ_LIMIT);
    if skip > 0 {
        file.seek(SeekFrom::Start(skip - 1))?;
    }
    let mut lines = BufReader::new(file.take(READ_LIMIT + 1)).split(b'\n');
    if skip > 0 {
        lines.next().transpose()?;
    }
    let mut counts = Counts::default();
    for line in lines {
        counts.add(&line?, window);
    }
    Ok(Some((id, counts)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn counts(lines: &[Value], window: RangeInclusive<u64>) -> Counts {
        let mut counts = Counts::default();
        for line in lines {
            counts.add(&serde_json::to_vec(line).unwrap(), &window);
        }
        counts.lease_waits.sort_unstable();
        counts
    }

    #[test]
    fn counts_follow_the_documented_rules() {
        let at = |event: &str, src: &str, fields: Value| {
            let mut record = json!({"t": 100, "v": 1, "src": src, "pid": 1, "event": event});
            record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            record
        };
        let got = counts(
            &[
                at("fetch", "drawbard", json!({"ms": 900, "lease_wait_ms": 40, "waiters": 3, "exit": 0})),
                at("joined", "drawbard", json!({"exit": 0})),
                at("joined", "drawbard", json!({"exit": 0})),
                at("reused", "drawbard", json!({"exit": 0})),
                at("lease", "drawbard", json!({"wait_ms": 120_000, "outcome": "timed-out", "exit": 75})),
                at("fallback", "drawbard", json!({"reason": "repository-changed", "ms": 10, "lease_wait_ms": 7})),
                at("fallback", "drawbard", json!({"reason": "undelivered"})),
                at("refused", "drawbard", json!({"reason": "not-a-fetch"})),
                at("lease", "shim", json!({"wait_ms": 250, "outcome": "acquired"})),
            ],
            0..=100,
        );
        assert_eq!((got.fetches_run, got.requests_served), (2, 5));
        assert!(got.fetch_failures.is_empty(), "{:?}", got.fetch_failures);
        assert_eq!(got.lease_waits, [7, 40, 250, 120_000]);
    }

    #[test]
    fn counts_fetch_failures_by_class_without_double_counting_joiners() {
        let at = |event: &str, fields: Value| {
            let mut record = json!({"t": 100, "v": 1, "src": "drawbard", "pid": 1, "event": event});
            record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            record
        };
        let got = counts(
            &[
                at("fetch", json!({"ms": 50, "lease_wait_ms": 1, "exit": 0})),
                at("fetch", json!({"ms": 50, "lease_wait_ms": 1, "exit": 128, "error": "missing-ref"})),
                at("joined", json!({"exit": 128, "error": "missing-ref"})),
                at("reused", json!({"exit": 128, "error": "missing-ref"})),
                at("fetch", json!({"ms": 50, "lease_wait_ms": 1, "exit": 128, "error": "auth"})),
                at(
                    "fallback",
                    json!({"reason": "output-too-large", "ms": 80, "lease_wait_ms": 2, "exit": 128, "error": "missing-ref"}),
                ),
                at("fallback", json!({"reason": "undelivered", "exit": 128, "error": "network"})),
                at("fetch", json!({"ms": 50, "lease_wait_ms": 1, "exit": 128})),
                at("fetch", json!({"ms": 50, "lease_wait_ms": 1, "signal": 9})),
                at("fetch", json!({"ms": 50, "lease_wait_ms": 1, "exit": 128, "error": "unrecognized-future"})),
                at("lease", json!({"wait_ms": 1000, "outcome": "timed-out", "exit": 75})),
            ],
            0..=100,
        );
        assert_eq!(got.fetches_run, 7);
        assert_eq!(got.fetch_failure_total(), 6);
        assert_eq!(
            got.fetch_failures,
            BTreeMap::from([(ErrorClass::Auth, 1), (ErrorClass::MissingRef, 2), (ErrorClass::Other, 3)])
        );
    }

    #[test]
    fn records_outside_the_window_or_of_another_version_are_skipped() {
        let got = counts(
            &[
                json!({"t": 99, "v": 1, "src": "drawbard", "event": "joined"}),
                json!({"t": 201, "v": 1, "src": "drawbard", "event": "joined"}),
                json!({"t": 200, "v": 1, "src": "drawbard", "event": "joined"}),
                json!({"t": 100, "v": 2, "src": "drawbard", "event": "joined"}),
                json!({"v": 1, "src": "drawbard", "event": "joined"}),
                json!({"t": 100, "v": 1, "src": "drawbard", "event": "joined"}),
                json!("joined"),
            ],
            100..=200,
        );
        assert_eq!(got.requests_served, 2);
    }

    #[test]
    fn percentiles_take_the_nearest_rank() {
        let of =
            |waits: &[u64], p| Counts { lease_waits: waits.to_vec(), ..Counts::default() }.lease_wait_percentile(p);
        assert_eq!(of(&[], 50), None);
        assert_eq!(of(&[8], 50), Some(8));
        assert_eq!(of(&[8], 95), Some(8));
        assert_eq!(of(&[1, 2, 3, 4], 50), Some(2));
        let hundred: Vec<u64> = (1..=100).collect();
        assert_eq!((of(&hundred, 50), of(&hundred, 95)), (Some(50), Some(95)));
        let twenty: Vec<u64> = (1..=20).collect();
        assert_eq!((of(&twenty, 50), of(&twenty, 95)), (Some(10), Some(19)));
    }

    #[test]
    fn a_rotated_file_that_is_the_live_one_just_read_counts_once() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("drawbar-rotation-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let path = dir.join("events.jsonl");
        fs::write(&path, "{\"t\":100,\"v\":1,\"src\":\"drawbard\",\"event\":\"joined\"}\n").unwrap();
        fs::hard_link(&path, dir.join(format!("events.jsonl{ROTATED}"))).unwrap();
        let report = read(Some(&path), 100);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!((report.files_read, report.counts.requests_served, report.error), (1, 1, None));
    }

    #[test]
    fn a_log_larger_than_the_limit_is_read_from_its_last_whole_line() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("drawbar-summary-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let old = serde_json::to_vec(&json!({"t": 100, "v": 1, "src": "drawbard", "event": "joined"})).unwrap();
        let mut body = Vec::new();
        while u64::try_from(body.len()).unwrap() <= READ_LIMIT {
            body.extend_from_slice(&old);
            body.push(b'\n');
        }
        let line = u64::try_from(old.len() + 1).unwrap();
        let lines = u64::try_from(body.len()).unwrap() / line;
        fs::write(&path, &body).unwrap();
        let (_, total) = read_file(&path, &(0..=100), &[]).unwrap().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(total.requests_served, READ_LIMIT / line);
        assert!(total.requests_served < lines);
    }
}
