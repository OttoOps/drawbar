//! The event log: one JSON object per line, appended to `$XDG_STATE_HOME/drawbar/events.jsonl` or
//! else `~/.local/state/drawbar/events.jsonl`, by the shim after a slow or failed lease wait and by
//! `drawbard` for every request it answers. See ADR 0023.
//!
//! Appending never fails the caller: every error is ignored, and nothing is written when neither
//! `XDG_STATE_HOME` nor `HOME` is an absolute path. The directory is `0700` and the file `0600`,
//! both owned by the user, whatever the caller's umask, which is never changed; a directory or file owned by anyone else, a
//! link in place of either, a file with more than one link, or a directory below one that another
//! user could change, is never written to or changed. Once the file
//! reaches [`MAX_BYTES`] it is renamed to `events.jsonl.1`, replacing the one before, and a record
//! that finds the file full and cannot rotate it is dropped, so the log never holds more than about
//! twice that. Each record is one `write`; one that is cut short, as on a full disk, is ended with a
//! newline when possible, so a reader skips the one line that is not JSON.
//!
//! Records hold only what is listed in `docs/src/drawbard.md`: times, process ids, repository
//! paths, a subcommand name, durations, exit statuses, drawbard's reason names and its keyed ids of
//! requests. They carry no arguments, remote URLs, environment values or file contents.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fs::{FlockOperation, flock};
use rustix::process::{geteuid, getpid};
use serde_json::{Map, Value, json};

use crate::protocol::trusted_dir;

pub mod summary;

/// The log's path below the state directory.
pub const FILE: &str = "drawbar/events.jsonl";
/// The size at which the log is rotated to [`ROTATED`].
pub const MAX_BYTES: u64 = 4 << 20;
/// The suffix of the one rotated log kept beside the live one.
pub const ROTATED: &str = ".1";
/// The record format's version, in every record's `v`.
pub const VERSION: u64 = 1;

/// The log file: `$XDG_STATE_HOME/drawbar/events.jsonl`, else `~/.local/state/drawbar/events.jsonl`,
/// or `None` when neither is an absolute path.
#[must_use]
pub fn path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    let dir = absolute("XDG_STATE_HOME").or_else(|| absolute("HOME").map(|home| home.join(".local/state")));
    dir.map(|dir| dir.join(FILE))
}

/// A record from `src` for `event`: `t`, `v`, `src`, `pid` and `event`, with `fields`, its keys in
/// sorted order.
#[must_use]
pub fn record(src: &str, event: &str, fields: Value) -> Value {
    let mut out = Map::new();
    out.insert("t".into(), json!(now()));
    out.insert("v".into(), json!(VERSION));
    out.insert("src".into(), json!(src));
    out.insert("pid".into(), json!(getpid().as_raw_nonzero().get()));
    out.insert("event".into(), json!(event));
    if let Value::Object(fields) = fields {
        out.extend(fields);
    }
    Value::Object(out)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whole milliseconds in `d`, saturating.
#[must_use]
pub fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Appends `record` as one line to the log at `path`, ignoring every error.
pub fn append(path: &Path, record: &Value) {
    let _ = try_append(path, record);
}

/// Appends `record` as one line to the log at `path`, with its `t` set to now.
///
/// # Errors
///
/// When the directory or file cannot be made, is not this user's, is full and cannot be rotated,
/// or cannot be written whole.
pub fn try_append(path: &Path, record: &Value) -> io::Result<()> {
    let mut record = record.clone();
    if let Some(fields) = record.as_object_mut() {
        fields.insert("t".into(), json!(now()));
    }
    let mut line = serde_json::to_vec(&record)?;
    line.push(b'\n');
    private_dir(path.parent().ok_or_else(|| io::Error::other("the log has no directory"))?)?;
    let mut file = open(path)?;
    if file.metadata()?.len() >= MAX_BYTES {
        if !rotate(path, &file) {
            return Err(io::Error::other("the log is full and could not be rotated"));
        }
        file = open(path)?;
        if file.metadata()?.len() >= MAX_BYTES {
            return Err(io::Error::other("the log is full and could not be rotated"));
        }
    }
    if file.write(&line)? < line.len() {
        let _ = file.write(b"\n");
        return Err(io::Error::new(io::ErrorKind::WriteZero, "the record was cut short"));
    }
    Ok(())
}

/// Creates `dir`, and each missing directory above it, as `0700`; refuses one that is a link, not
/// a directory, or another user's, or one below a directory another user could change; and sets
/// one with any other mode to `0700`.
fn private_dir(dir: &Path) -> io::Result<()> {
    make_dir(dir.parent().ok_or_else(|| io::Error::other("the log directory has no parent"))?)?;
    match DirBuilder::new().mode(0o700).create(dir) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
        _ => {}
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != geteuid().as_raw() {
        return Err(io::Error::other("the log directory is not this user's"));
    }
    if meta.mode() & 0o777 != 0o700 {
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Makes sure no other user can replace `dir` or any directory above it, creating each missing
/// one as `0700` below the nearest one that is already there and passes [`trusted_dir`].
fn make_dir(dir: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dir).is_ok() {
        return trusted_dir(dir).map_err(io::Error::other);
    }
    make_dir(dir.parent().ok_or_else(|| io::Error::other("no directory to make the log in"))?)?;
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => fs::set_permissions(dir, Permissions::from_mode(0o700)),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => trusted_dir(dir).map_err(io::Error::other),
        Err(err) => Err(err),
    }
}

/// Opens the log for appending, creating it as `0600`. A link, a file with another link, or a file
/// that is not this user's regular file, is refused; one with any other mode is set to `0600`,
/// before it is opened when the mode would stop the open. The directory is the user's own `0700`
/// one, so the file cannot change between the check and the open.
fn open(path: &Path) -> io::Result<File> {
    let mine = |meta: &fs::Metadata| meta.is_file() && meta.uid() == geteuid().as_raw() && meta.nlink() == 1;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if mine(&meta) && meta.mode() & 0o777 != 0o600 {
            fs::set_permissions(path, Permissions::from_mode(0o600))?;
        }
    }
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !mine(&meta) {
        return Err(io::Error::other("the log is not this user's own file"));
    }
    if meta.mode() & 0o777 != 0o600 {
        file.set_permissions(Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Renames the full log at `path`, open as `file`, to its [`ROTATED`] name, unless another writer is
/// rotating it or already has. Returns whether `path` now names a new file.
fn rotate(path: &Path, file: &File) -> bool {
    if flock(file, FlockOperation::NonBlockingLockExclusive).is_err() {
        return false;
    }
    let ours = file.metadata().ok().map(|meta| (meta.dev(), meta.ino()));
    let still =
        fs::symlink_metadata(path).ok().filter(|meta| meta.len() >= MAX_BYTES).map(|meta| (meta.dev(), meta.ino()));
    if ours.is_none() || ours != still {
        return still.is_none();
    }
    let mut rotated = path.as_os_str().to_owned();
    rotated.push(ROTATED);
    fs::rename(path, rotated).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("drawbar-events-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn lines(path: &Path) -> Vec<Value> {
        fs::read_to_string(path).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    #[test]
    fn path_prefers_xdg_state_home_then_home() {
        let at =
            |vars: &[(&str, &str)]| path(|name| vars.iter().find(|(n, _)| *n == name).map(|(_, v)| OsString::from(v)));
        assert_eq!(at(&[("HOME", "/home/acme")]), Some(PathBuf::from("/home/acme/.local/state/drawbar/events.jsonl")));
        assert_eq!(
            at(&[("HOME", "/home/acme"), ("XDG_STATE_HOME", "/srv/state")]),
            Some(PathBuf::from("/srv/state/drawbar/events.jsonl"))
        );
        assert_eq!(
            at(&[("HOME", "/home/acme"), ("XDG_STATE_HOME", "state")]),
            Some(PathBuf::from("/home/acme/.local/state/drawbar/events.jsonl"))
        );
        assert_eq!(at(&[("HOME", "home")]), None);
        assert_eq!(at(&[]), None);
    }

    #[test]
    fn records_carry_the_common_fields() {
        let got = record("shim", "lease", json!({"wait_ms": 5}));
        let keys: Vec<&str> = got.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["event", "pid", "src", "t", "v", "wait_ms"]);
        assert_eq!(got["src"], "shim");
        assert_eq!(got["v"], VERSION);
        assert_eq!(got["pid"], std::process::id());
    }

    #[test]
    fn append_makes_a_private_directory_and_file_and_adds_one_line_each() {
        let dir = Dir::new("append");
        let path = dir.0.join("state").join(FILE);
        try_append(&path, &json!({"n": 1})).unwrap();
        append(&path, &json!({"n": 2, "repo": "/srv/a\nb"}));
        let got = lines(&path);
        assert_eq!((got[0]["n"].as_u64(), got[1]["repo"].as_str()), (Some(1), Some("/srv/a\nb")));
        assert!(got.iter().all(|record| record["t"].as_u64().unwrap() >= now() - 60));
        try_append(&path, &json!({"t": 1})).unwrap();
        assert!(lines(&path)[2]["t"].as_u64().unwrap() > 1, "t is when the record is written");
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn append_takes_group_and_other_access_away() {
        let dir = Dir::new("tighten");
        let path = dir.0.join(FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), Permissions::from_mode(0o755)).unwrap();
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        try_append(&path, &json!({})).unwrap();
        assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_link_or_fifo_in_place_of_the_log_is_not_written() {
        let dir = Dir::new("link");
        let path = dir.0.join(FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let target = dir.0.join("elsewhere");
        fs::write(&target, "kept").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(try_append(&path, &json!({})).is_err());
        append(&path, &json!({}));
        assert_eq!(fs::read_to_string(&target).unwrap(), "kept");

        fs::remove_file(&path).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
        assert!(try_append(&path, &json!({})).is_err());
    }

    #[test]
    fn a_hard_link_in_place_of_the_log_is_not_written() {
        let dir = Dir::new("hard-link");
        let path = dir.0.join(FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let other = dir.0.join("other");
        fs::write(&other, "kept").unwrap();
        fs::set_permissions(&other, Permissions::from_mode(0o644)).unwrap();
        fs::hard_link(&other, &path).unwrap();
        assert!(try_append(&path, &json!({})).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "kept");
        assert_eq!(fs::metadata(&other).unwrap().permissions().mode() & 0o777, 0o644);
    }

    #[test]
    fn owner_access_is_put_back_on_the_directory_and_file() {
        let dir = Dir::new("owner");
        let path = dir.0.join("state").join(FILE);
        try_append(&path, &json!({"n": 1})).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        fs::set_permissions(path.parent().unwrap(), Permissions::from_mode(0o500)).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        try_append(&path, &json!({"n": 2})).unwrap();
        assert_eq!((mode(path.parent().unwrap()), mode(&path)), (0o700, 0o600));
        fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();
        try_append(&path, &json!({"n": 3})).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(lines(&path).len(), 3);
    }

    #[test]
    fn a_full_log_that_cannot_be_rotated_takes_no_more_records() {
        let dir = Dir::new("stuck");
        let path = dir.0.join(FILE);
        fs::create_dir_all(dir.0.join(format!("{FILE}{ROTATED}"))).unwrap();
        fs::write(&path, vec![b'x'; usize::try_from(MAX_BYTES).unwrap()]).unwrap();
        assert!(try_append(&path, &json!({"n": 1})).is_err());
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_BYTES);
    }

    #[test]
    fn a_linked_directory_is_not_written() {
        let dir = Dir::new("linked-dir");
        let real = dir.0.join("real");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(dir.0.join("state")).unwrap();
        std::os::unix::fs::symlink(&real, dir.0.join("state/drawbar")).unwrap();
        assert!(try_append(&dir.0.join("state").join(FILE), &json!({})).is_err());
        assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    }

    #[test]
    fn a_log_below_a_directory_another_user_could_change_is_not_written() {
        let dir = Dir::new("open-parent");
        let open = dir.0.join("open");
        fs::create_dir_all(open.join("state/drawbar")).unwrap();
        fs::set_permissions(open.join("state/drawbar"), Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&open, Permissions::from_mode(0o777)).unwrap();
        assert!(try_append(&open.join("state").join(FILE), &json!({})).is_err());
        assert!(try_append(&open.join("new").join(FILE), &json!({})).is_err());
        assert!(!open.join("state").join(FILE).exists());
        assert!(!open.join("new").exists());
        assert_eq!(fs::metadata(open.join("state/drawbar")).unwrap().mode() & 0o777, 0o755);
    }

    #[test]
    fn a_full_log_is_rotated_once_and_the_new_record_starts_a_new_file() {
        let dir = Dir::new("rotate");
        let path = dir.0.join(FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rotated = dir.0.join(format!("{FILE}{ROTATED}"));
        fs::write(&rotated, "oldest\n").unwrap();
        let full = vec![b'x'; usize::try_from(MAX_BYTES).unwrap()];
        fs::write(&path, &full).unwrap();
        try_append(&path, &json!({"n": 1})).unwrap();
        assert_eq!(fs::read(&rotated).unwrap(), full);
        assert_eq!(lines(&path).iter().map(|r| r["n"].clone()).collect::<Vec<_>>(), [json!(1)]);
        try_append(&path, &json!({"n": 2})).unwrap();
        assert_eq!(lines(&path).len(), 2);
    }

    #[test]
    fn a_missing_directory_that_cannot_be_made_is_ignored() {
        let dir = Dir::new("blocked");
        fs::write(dir.0.join("state"), "a file, not a directory").unwrap();
        let path = dir.0.join("state").join(FILE);
        assert!(try_append(&path, &json!({})).is_err());
        append(&path, &json!({}));
    }
}
