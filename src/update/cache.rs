//! The release cache: the latest release last seen per release host and
//! target, in `$XDG_CACHE_HOME/drawbar/releases.json`.
//!
//! Only a plain `drawbar update` that looks up the latest release and the maintenance timer job write
//! it. A release host can carry a token in its path, so entries name each host by the SHA-256 of
//! its URL, never the URL itself.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{FlockOperation, flock};
use rustix::process::geteuid;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::Version;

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
    let doc: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let entry = doc.get("entries")?.get(key(base, target))?;
    Some(Entry { latest: Version::parse(entry.get("latest")?.as_str()?)?, checked: entry.get("checked")?.as_u64()? })
}

/// Records `latest` for `base` and `target` in the cache file at `path`, keeping other entries.
///
/// # Errors
///
/// A message naming the file that could not be written.
pub fn write(path: &Path, base: &str, target: &str, entry: &Entry) -> Result<(), String> {
    edit(path, |doc| {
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
    edit(path, |doc| {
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
        guarded(above)?;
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

fn guarded(path: &Path) -> Result<(), String> {
    let me = geteuid().as_raw();
    for dir in path.ancestors().filter(|dir| !dir.as_os_str().is_empty()) {
        let meta = fs::symlink_metadata(dir).map_err(|err| format!("cannot check {}: {err}", dir.display()))?;
        let mode = meta.mode();
        let shared = mode & 0o022 != 0;
        if (meta.uid() != 0 && meta.uid() != me) || (meta.is_dir() && shared && mode & 0o1000 == 0) {
            return Err(format!(
                "another user can change {}, through its owner, group or other write access, so drawbar will not \
                 keep its cache under it; remove that access with chmod, or set XDG_CACHE_HOME to a directory only \
                 you and root can change",
                dir.display()
            ));
        }
    }
    Ok(())
}

/// Applies `change` to the cache file at `path` under an exclusive lock on `<path>.lock`, so two
/// writers never drop each other's entries, and replaces the file through a rename when `change`
/// returns `true`. Returns what `change` returned.
fn edit(path: &Path, change: impl FnOnce(&mut Value) -> bool) -> Result<bool, String> {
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
