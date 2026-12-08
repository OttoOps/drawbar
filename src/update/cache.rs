//! The release cache: the latest release last seen per release host and
//! target, in `$XDG_CACHE_HOME/drawbar/releases.json`.
//!
//! Only a plain `drawbar update` that looks up the latest release and the maintenance timer job write
//! it; `drawbar status` only reads it, through [`peek`]. A release host can carry a token in its path, so entries name each host by the SHA-256 of
//! its URL, never the URL itself.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{FlockOperation, flock};
use rustix::process::geteuid;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{HINT_MAX_AGE_SECS, Version};

/// The cache file's name in drawbar's cache directory.
pub const FILE: &str = "releases.json";

/// One host and target's latest release, and when it was looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The latest release.
    pub latest: Version,
    /// When it was looked up, in seconds since the Unix epoch.
    pub checked: u64,
}

/// drawbar's cache directory: `$XDG_CACHE_HOME/drawbar`, else `~/.cache/drawbar`, when either is
/// an absolute path.
#[must_use]
pub fn dir(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| env(name).map(PathBuf::from).filter(|p| p.is_absolute());
    absolute("XDG_CACHE_HOME").or_else(|| absolute("HOME").map(|home| home.join(".cache"))).map(|d| d.join("drawbar"))
}

/// The cache key for a release host and target.
#[must_use]
pub fn key(base: &str, target: &str) -> String {
    let host: String = Sha256::digest(base.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("{host} {target}")
}

/// Seconds since the Unix epoch.
#[must_use]
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The entry for `base` and `target` in the cache file at `path`, when it holds a valid one.
#[must_use]
pub fn read(path: &Path, base: &str, target: &str) -> Option<Entry> {
    entry(&serde_json::from_slice(&fs::read(path).ok()?).ok()?, base, target)
}

/// The most of the cache file [`peek`] reads.
const PEEK_LIMIT: u64 = 1 << 20;

/// The cache file in `dir`, for a reader that must change nothing and never wait. It creates,
/// fixes and locks nothing. `None` when the file is larger than [`PEEK_LIMIT`] or not JSON, and
/// unless `dir` is a directory,
/// not a link, that this user owns and only this user can write, every directory above it passes
/// the checks [`private`] makes, and the file is a regular file, not a link, that this user owns and
/// only this user can write, so no other user can plant an entry.
#[must_use]
pub fn peek(dir: &Path) -> Option<Value> {
    let me = geteuid().as_raw();
    let unshared = |meta: &fs::Metadata| meta.uid() == me && meta.mode() & 0o022 == 0;
    let meta = fs::symlink_metadata(dir).ok()?;
    if !meta.is_dir() || !unshared(&meta) {
        return None;
    }
    let resolved = fs::canonicalize(dir).ok()?;
    for above in [dir, resolved.as_path()].into_iter().filter_map(Path::parent) {
        guarded(above, "XDG_CACHE_HOME").ok()?;
    }
    let file =
        OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(dir.join(FILE)).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !unshared(&meta) {
        return None;
    }
    let mut raw = Vec::new();
    file.take(PEEK_LIMIT + 1).read_to_end(&mut raw).ok()?;
    if raw.len() as u64 > PEEK_LIMIT {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

/// The entry for `base` and `target` in a cache document, when it holds a valid one.
#[must_use]
pub fn entry(doc: &Value, base: &str, target: &str) -> Option<Entry> {
    record(doc.get("entries")?.get(key(base, target))?)
}

/// Every valid entry in a cache document, whatever its release host and target.
pub fn entries(doc: &Value) -> impl Iterator<Item = Entry> + '_ {
    doc.get("entries").and_then(Value::as_object).into_iter().flat_map(|map| map.values()).filter_map(record)
}

fn record(entry: &Value) -> Option<Entry> {
    Some(Entry { latest: Version::parse(entry.get("latest")?.as_str()?)?, checked: entry.get("checked")?.as_u64()? })
}

/// Records `latest` for `base` and `target` in the cache file at `path`, keeping other entries
/// that are not stale, as [`edit`] says.
///
/// # Errors
///
/// A message naming the file that could not be written.
pub fn write(path: &Path, base: &str, target: &str, entry: &Entry) -> Result<(), String> {
    edit(path, entry.checked, |doc| {
        doc["entries"][key(base, target)] = json!({ "latest": entry.latest.to_string(), "checked": entry.checked });
        true
    })
    .map(|_| ())
}

/// Claims the lookup for `base` and `target` at `now`: records the attempt and returns `true`,
/// unless a lookup started or succeeded less than `max_age` seconds ago. A time later than `now`,
/// left by a clock that was ahead, counts as stale. One locked transaction, so two concurrent runs
/// never both claim it.
///
/// # Errors
///
/// A message naming the file that could not be written.
pub fn claim(path: &Path, base: &str, target: &str, now: u64, max_age: u64) -> Result<bool, String> {
    let key = key(base, target);
    edit(path, now, |doc| {
        let checked = doc["entries"].get(&key).and_then(|entry| entry.get("checked")).and_then(Value::as_u64);
        let attempted = doc["attempts"].get(&key).and_then(Value::as_u64);
        let last = [checked, attempted].into_iter().flatten().filter(|&last| last <= now).max();
        if last.is_some_and(|last| now - last < max_age) {
            return false;
        }
        doc["attempts"][key.as_str()] = json!(now);
        true
    })
}

/// Creates `dir` for drawbar's cache, or checks the one there: it must be a directory, not a link,
/// that this user owns, and it is made private to this user. Every directory above it, as named and
/// as resolved, must belong to this user or root and be writable by neither group nor others unless
/// sticky, since a group can hold other users, so
/// no other user can rename it away and put a link or another directory in its place.
///
/// # Errors
///
/// When it cannot be created, another user owns it, or another user can change a directory above it.
pub fn private(dir: &Path) -> Result<(), String> {
    let fail = |err: io::Error| format!("cannot create {}: {err}", dir.display());
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent).map_err(fail)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(fail(err)),
        _ => {}
    }
    let resolved = fs::canonicalize(dir).map_err(fail)?;
    for above in [dir, resolved.as_path()].into_iter().filter_map(Path::parent) {
        guarded(above, "XDG_CACHE_HOME")?;
    }
    let meta = fs::symlink_metadata(dir).map_err(fail)?;
    if !meta.is_dir() || meta.uid() != geteuid().as_raw() {
        return Err(format!(
            "{} is not a directory this user owns, so drawbar will not use it; set XDG_CACHE_HOME to a private directory",
            dir.display()
        ));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(fail)?;
    }
    Ok(())
}

/// Checks that `path` and every directory above it belongs to this user or root, and that group and
/// others can write none of them unless it is sticky. `var` names the variable that moves drawbar's
/// files elsewhere.
///
/// # Errors
///
/// The first directory another user can change, or one that cannot be checked.
pub fn guarded(path: &Path, var: &str) -> Result<(), String> {
    let me = geteuid().as_raw();
    for dir in path.ancestors().filter(|dir| !dir.as_os_str().is_empty()) {
        let meta = fs::symlink_metadata(dir).map_err(|err| format!("cannot check {}: {err}", dir.display()))?;
        let mode = meta.mode();
        let shared = mode & 0o022 != 0;
        if (meta.uid() != 0 && meta.uid() != me) || (meta.is_dir() && shared && mode & 0o1000 == 0) {
            return Err(format!(
                "another user can change {}, through its owner, group or other write access, so drawbar will not \
                 keep its files under it; remove that access with chmod, or set {var} to a directory only you and \
                 root can change",
                dir.display()
            ));
        }
    }
    Ok(())
}

/// Applies `change` to the cache file at `path` under an exclusive lock on `<path>.lock`, so two
/// writers never drop each other's entries, and replaces the file through a rename when `change`
/// returns `true`. Returns what `change` returned. A replaced file drops every entry and attempt
/// from more than [`HINT_MAX_AGE_SECS`] before `now`, which neither status nor a claim reads, so a
/// release host that is no longer used does not keep its records and the file stays small.
fn edit(path: &Path, now: u64, change: impl FnOnce(&mut Value) -> bool) -> Result<bool, String> {
    let fail = |err: io::Error| format!("cannot write {}: {err}", path.display());
    if let Some(parent) = path.parent() {
        private(parent)?;
    }
    let mut lock_path = path.to_owned().into_os_string();
    lock_path.push(".lock");
    let lock = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(lock_path).map_err(fail)?;
    flock(&lock, FlockOperation::LockExclusive).map_err(|err| fail(err.into()))?;
    let mut doc: Value = fs::read(path).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or(Value::Null);
    if !doc.is_object() {
        doc = json!({});
    }
    for section in ["entries", "attempts"] {
        if !doc.get(section).is_some_and(Value::is_object) {
            doc[section] = json!({});
        }
    }
    if !change(&mut doc) {
        return Ok(false);
    }
    let horizon = now.saturating_sub(HINT_MAX_AGE_SECS);
    for section in ["entries", "attempts"] {
        if let Some(records) = doc[section].as_object_mut() {
            records.retain(|_, record| {
                record.get("checked").unwrap_or(record).as_u64().is_some_and(|time| time >= horizon)
            });
        }
    }
    let mut tmp = path.to_owned().into_os_string();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    let result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| file.write_all(format!("{doc}\n").as_bytes()))
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map(|()| true).map_err(fail)
}
