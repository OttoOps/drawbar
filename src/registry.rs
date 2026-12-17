//! The repositories the shim has taken a lease in, kept as one symlink per repository in
//! `$XDG_STATE_HOME/drawbar/repositories`, or else `~/.local/state/drawbar/repositories`.
//!
//! Each link's target is the repository's canonical common directory, and its name is a hash of that
//! path followed by the directory's identity: its device, inode and birth time. A directory whose
//! file system keeps no birth time is not recorded, since its inode alone can be reused. Recording a
//! repository already recorded is one `symlink` call that fails with `EEXIST`. Recording never
//! stops git from running: every error is ignored. Reading keeps a link only while its target still
//! has the identity its name records, so a repository made later at a recorded path, or moved
//! there, is not taken for the one recorded until drawbar leases in it.
//!
//! Both sides use the registry only when it is a directory, not a link, that this user owns and
//! only this user can open, under directories no other user can change ([`trusted`]), so no other
//! user can add a repository to it or learn the ones in it.
//!
//! `drawbar worktree` audits and prunes the recorded repositories that have linked worktrees
//! ([`discoverable`]) when `worktree.roots` is unset.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, Metadata, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rustix::process::geteuid;

use crate::update::cache::guarded;

/// The registry directory below the state directory.
pub const DIR: &str = "drawbar/repositories";

/// The registry directory for an environment lookup: `$XDG_STATE_HOME/drawbar/repositories`, else
/// `~/.local/state/drawbar/repositories`, or `None` when neither is an absolute path.
#[must_use]
pub fn dir_from_lookup(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name| var(name).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    let state = absolute("XDG_STATE_HOME").or_else(|| absolute("HOME").map(|home| home.join(".local/state")))?;
    Some(state.join(DIR))
}

/// The registry directory for the process environment.
#[must_use]
pub fn dir() -> Option<PathBuf> {
    dir_from_lookup(|name| std::env::var_os(name))
}

/// A directory's device, inode and birth time in nanoseconds, the last `None` when its file system
/// keeps none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Identity {
    /// The device it is on.
    pub dev: u64,
    /// Its inode.
    pub ino: u64,
    /// When it was made, in nanoseconds since the epoch.
    pub born: Option<u128>,
}

impl Identity {
    /// The identity of the directory whose metadata is `meta`.
    #[must_use]
    pub fn of(meta: &Metadata) -> Self {
        let born = meta.created().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos());
        Self { dev: meta.dev(), ino: meta.ino(), born }
    }

    /// The identity a link name records, or `None` when `name` is not one.
    fn recorded_in(name: &OsStr) -> Option<Self> {
        let mut parts = name.to_str()?.split('-');
        let hash = parts.next()?;
        let [dev, ino, born] = [parts.next()?, parts.next()?, parts.next()?];
        if hash.len() != 16 || parts.next().is_some() {
            return None;
        }
        u64::from_str_radix(hash, 16).ok()?;
        Some(Self {
            dev: u64::from_str_radix(dev, 16).ok()?,
            ino: u64::from_str_radix(ino, 16).ok()?,
            born: Some(u128::from_str_radix(born, 16).ok()?),
        })
    }
}

/// The link name for the common directory at `common_dir` whose metadata is `meta`: the 64-bit
/// FNV-1a hash of the path's bytes, then the directory's [`Identity`], in hex. `None` when the file
/// system keeps no birth time.
#[must_use]
pub fn link_name(common_dir: &Path, meta: &Metadata) -> Option<String> {
    let hash = common_dir
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    let Identity { dev, ino, born } = Identity::of(meta);
    Some(format!("{hash:016x}-{dev:x}-{ino:x}-{:x}", born?))
}

/// Records the repository whose common directory is `common_dir` in the registry at `dir`,
/// creating the registry as a private directory when it is missing.
///
/// # Errors
///
/// When `common_dir` cannot be resolved, its file system keeps no birth time, the registry is not
/// [`trusted`], or the link cannot be made. A link already there is success.
pub fn record(dir: &Path, common_dir: &Path) -> io::Result<()> {
    let target = common_dir.canonicalize()?;
    let name = link_name(&target, &fs::metadata(&target)?)
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "the file system keeps no birth time"))?;
    make_private(dir)?;
    trusted(dir).map_err(io::Error::other)?;
    match symlink(&target, dir.join(name)) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// Creates `dir` and each missing directory above it as `0700`, whatever the umask.
pub(crate) fn make_private(dir: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dir).is_ok() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        make_private(parent)?;
    }
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => fs::set_permissions(dir, Permissions::from_mode(0o700)),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

/// Checks that `dir` is a directory, not a link, that this user owns and that group and others
/// cannot open, and that no other user can change a directory above it, as named or as resolved.
///
/// # Errors
///
/// What is wrong, naming the directory.
pub fn trusted(dir: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir).map_err(|err| format!("cannot check {}: {err}", dir.display()))?;
    if !meta.is_dir() || meta.uid() != geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(format!(
            "{} is not a directory only this user can open, so drawbar will not use it; remove it, or set \
             XDG_STATE_HOME to a private directory",
            dir.display()
        ));
    }
    let resolved = fs::canonicalize(dir).map_err(|err| format!("cannot resolve {}: {err}", dir.display()))?;
    for above in [dir, resolved.as_path()].into_iter().filter_map(Path::parent) {
        guarded_through_links(above, 0)?;
    }
    Ok(())
}

/// Runs [`guarded`] on `path`, then again on the target of every symbolic link among its
/// directories, so no step of its resolution is a directory or link another user can change.
fn guarded_through_links(path: &Path, depth: u8) -> Result<(), String> {
    if depth > 40 {
        return Err(format!("cannot resolve {}: too many levels of symbolic links", path.display()));
    }
    guarded(path, "XDG_STATE_HOME")?;
    for hop in path.ancestors().filter(|hop| !hop.as_os_str().is_empty()) {
        let meta = fs::symlink_metadata(hop).map_err(|err| format!("cannot check {}: {err}", hop.display()))?;
        if meta.is_symlink() {
            let target = fs::read_link(hop).map_err(|err| format!("cannot resolve {}: {err}", hop.display()))?;
            guarded_through_links(&hop.parent().unwrap_or(Path::new("/")).join(target), depth + 1)?;
        }
    }
    Ok(())
}

/// The common directories recorded in the registry at `dir` that still have the identity they
/// were recorded with, each with that identity, sorted, each once. A missing registry is empty. A
/// target that is gone is left out; one whose identity cannot be read for another reason is kept,
/// so the caller's next read of it reports why.
///
/// # Errors
///
/// When the registry exists but is not [`trusted`], or it or a link in it cannot be read.
pub fn recorded(dir: &Path) -> Result<Vec<(PathBuf, Identity)>, String> {
    if fs::symlink_metadata(dir).is_err_and(|err| err.kind() == io::ErrorKind::NotFound) {
        return Ok(Vec::new());
    }
    trusted(dir)?;
    let entries = fs::read_dir(dir).map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
    let current = |name: &OsString, target: &Path| match fs::metadata(target) {
        Ok(meta) => link_name(target, &meta).is_some_and(|current| *name == *current),
        Err(err) => !matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory),
    };
    let mut out: Vec<(PathBuf, Identity)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
        let name = entry.file_name();
        let target = match fs::read_link(entry.path()) {
            Ok(target) => target,
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) => continue,
            Err(err) => return Err(format!("cannot read {}: {err}", entry.path().display())),
        };
        if let Some(identity) = Identity::recorded_in(&name)
            && target.is_absolute()
            && current(&name, &target)
        {
            out.push((target, identity));
        }
    }
    out.sort();
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(out)
}

/// Whether the common directory `common_dir` has a linked worktree entry.
///
/// # Errors
///
/// When it cannot be checked for a reason other than its absence.
pub fn discoverable(common_dir: &Path) -> io::Result<bool> {
    match fs::read_dir(common_dir.join("worktrees")) {
        Ok(mut entries) => Ok(entries.next().transpose()?.is_some()),
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn paths(registry: &Path) -> Vec<PathBuf> {
        recorded(registry).unwrap().into_iter().map(|(path, _)| path).collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("drawbar-registry-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[test]
    fn the_directory_follows_xdg_state_home_then_home() {
        let lookup = |pairs: &'static [(&str, &str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| OsString::from(v))
        };
        const BOTH: [(&str, &str); 2] = [("XDG_STATE_HOME", "/var/state/acme"), ("HOME", "/home/acme")];
        assert_eq!(dir_from_lookup(lookup(&BOTH)), Some(PathBuf::from("/var/state/acme/drawbar/repositories")));
        const RELATIVE: [(&str, &str); 2] = [("XDG_STATE_HOME", "state"), ("HOME", "/home/acme")];
        assert_eq!(
            dir_from_lookup(lookup(&RELATIVE)),
            Some(PathBuf::from("/home/acme/.local/state/drawbar/repositories"))
        );
        assert_eq!(dir_from_lookup(lookup(&[("HOME", "")])), None);
    }

    #[test]
    fn link_names_hash_the_path_and_carry_the_identity() {
        let root = scratch("names");
        let meta = fs::metadata(&root).unwrap();
        let name = link_name(Path::new(""), &meta).unwrap();
        assert!(name.starts_with(&format!("cbf29ce484222325-{:x}-{:x}-", meta.dev(), meta.ino())), "{name}");
        assert_eq!(Identity::recorded_in(OsStr::new(&name)), Some(Identity::of(&meta)));
        for other in ["cbf29ce484222325-1-2", "cbf29ce48422232-1-2-3", "cbf29ce484222325-1-2-3-4", "unnamed"] {
            assert_eq!(Identity::recorded_in(OsStr::new(other)), None, "{other}");
        }
        assert_eq!(
            link_name(Path::new("/srv/acme/widgets/.git"), &meta),
            link_name(Path::new("/srv/acme/widgets/.git"), &meta)
        );
        assert_ne!(
            link_name(Path::new("/srv/acme/widgets/.git"), &meta),
            link_name(Path::new("/srv/acme/gadgets/.git"), &meta)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_directory_made_later_at_a_recorded_path_is_not_recorded() {
        let root = scratch("replaced");
        let registry = root.join("registry");
        let widgets = root.join("widgets/.git");
        fs::create_dir_all(&widgets).unwrap();
        let keep = root.join("keep");
        fs::create_dir_all(&keep).unwrap();
        record(&registry, &widgets).unwrap();
        assert_eq!(paths(&registry), vec![widgets.clone()]);
        fs::rename(&widgets, keep.join(".git")).unwrap();
        assert_eq!(paths(&registry), Vec::<PathBuf>::new());
        fs::create_dir_all(&widgets).unwrap();
        assert_eq!(paths(&registry), Vec::<PathBuf>::new());
        record(&registry, &widgets).unwrap();
        assert_eq!(paths(&registry), vec![widgets.clone()]);
        assert_eq!(fs::read_dir(&registry).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn records_each_repository_once_in_a_private_directory() {
        let root = scratch("record");
        let registry = root.join("state/drawbar/repositories");
        let widgets = root.join("widgets/.git");
        fs::create_dir_all(&widgets).unwrap();
        record(&registry, &widgets).unwrap();
        record(&registry, &root.join("widgets/./.git")).unwrap();
        assert_eq!(
            recorded(&registry).unwrap(),
            vec![(widgets.clone(), Identity::of(&fs::metadata(&widgets).unwrap()))]
        );
        assert_eq!(fs::read_dir(&registry).unwrap().count(), 1);
        assert_eq!(fs::metadata(&registry).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(record(&registry, &root.join("missing")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_registry_others_can_open_or_reach_through_a_link_is_refused() {
        let root = scratch("untrusted");
        let widgets = root.join("widgets/.git");
        fs::create_dir_all(&widgets).unwrap();
        let open = root.join("open");
        fs::create_dir_all(&open).unwrap();
        symlink(&widgets, open.join("a")).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(recorded(&open).unwrap_err().contains("not a directory only this user can open"));
        assert!(record(&open, &widgets).is_err());

        let real = root.join("real");
        fs::create_dir_all(&real).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&real, root.join("linked")).unwrap();
        assert!(recorded(&root.join("linked")).is_err());
        assert!(record(&root.join("linked"), &widgets).is_err());
        assert_eq!(fs::read_dir(&real).unwrap().count(), 0);

        let open_hop = root.join("open-hop");
        fs::create_dir_all(&open_hop).unwrap();
        let private = root.join("private");
        fs::create_dir_all(private.join("drawbar")).unwrap();
        fs::set_permissions(private.join("drawbar"), fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&private, open_hop.join("hop")).unwrap();
        symlink(open_hop.join("hop"), root.join("state")).unwrap();
        fs::set_permissions(&open_hop, fs::Permissions::from_mode(0o777)).unwrap();
        let through = root.join("state/drawbar");
        assert!(recorded(&through).unwrap_err().contains("another user can change"));
        assert!(record(&through, &widgets).is_err());
        assert_eq!(fs::read_dir(private.join("drawbar")).unwrap().count(), 0);
        fs::set_permissions(&open_hop, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(recorded(&through).unwrap(), Vec::new());

        let shared = root.join("shared");
        fs::create_dir_all(shared.join("registry")).unwrap();
        fs::set_permissions(shared.join("registry"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(recorded(&shared.join("registry")).unwrap_err().contains("another user can change"));
        assert!(record(&shared.join("registry"), &widgets).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reads_only_absolute_targets_and_a_missing_registry_is_empty() {
        let root = scratch("read");
        let registry = root.join("registry");
        assert_eq!(paths(&registry), Vec::<PathBuf>::new());
        fs::create_dir_all(&registry).unwrap();
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
        let widgets = root.join("widgets/.git");
        fs::create_dir_all(&widgets).unwrap();
        let name = link_name(&widgets, &fs::metadata(&widgets).unwrap()).unwrap();
        symlink("relative/.git", registry.join(&name)).unwrap();
        symlink(&widgets, registry.join(format!("{name}-copy"))).unwrap();
        symlink(&widgets, registry.join("unnamed")).unwrap();
        fs::write(registry.join("plain"), widgets.as_os_str().as_bytes()).unwrap();
        assert_eq!(paths(&registry), Vec::<PathBuf>::new());
        fs::remove_file(registry.join(&name)).unwrap();
        symlink(&widgets, registry.join(&name)).unwrap();
        assert_eq!(paths(&registry), vec![widgets]);
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o600)).unwrap();
        let unsearchable = recorded(&registry);
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
        if !geteuid().is_root() {
            assert!(unsearchable.unwrap_err().starts_with("cannot read "));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn discoverable_needs_a_linked_worktree() {
        let root = scratch("discoverable");
        assert!(!discoverable(&root.join("gone")).unwrap());
        assert!(!discoverable(&root).unwrap());
        fs::create_dir_all(root.join("worktrees/feature")).unwrap();
        assert!(discoverable(&root).unwrap());
        fs::remove_dir(root.join("worktrees/feature")).unwrap();
        assert!(!discoverable(&root).unwrap());
        fs::create_dir_all(root.join("worktrees/feature")).unwrap();
        fs::set_permissions(root.join("worktrees"), fs::Permissions::from_mode(0o000)).unwrap();
        if geteuid().as_raw() != 0 {
            assert!(discoverable(&root).is_err());
        }
        fs::set_permissions(root.join("worktrees"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
