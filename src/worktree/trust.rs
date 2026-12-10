//! Whether another user could change what prune reads from a repository.
//!
//! Prune decides from the common git directory's refs, index files, `worktrees/<name>/locked` files
//! and config that a worktree is clean, merged and pushed. Another user who can write there could
//! make one look so. [`repository`] checks, before any git runs there, the path to the root, the
//! `.git` git finds from it, each `gitdir` and `commondir` file it follows, and everything in the
//! git directory and common directory they lead to.
//!
//! The rule is [`protocol::trusted_dir`] for the directories down to each of those, and a stricter
//! one for everything inside, where a sticky bit does not help: each entry belongs to root or this
//! user, no other user can write to it, and a symlink leads to something that exists, through
//! directories that pass the first rule. A group-writable entry passes when its group is this
//! user's private group, the primary group when no other user is in it, as under a `002` umask with
//! one group per user, and it has no access ACL. Group membership is read from `/etc/passwd` and
//! `/etc/group`; a group or user found only through another name service is not private. Nor is a
//! group that a process or thread of another user still holds, as one may after its user left the
//! group, or any group while `/proc` cannot show every process and its credentials.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{OUT_OF_TIME, Unread, read_pointer};
use crate::protocol::{others_can_write, trusted_dir_with_group};

/// This user, and their private group when they have one.
#[derive(Debug, Clone, Copy)]
struct Who {
    me: u32,
    group: Option<u32>,
}

impl Who {
    fn current() -> Self {
        let me = rustix::process::geteuid().as_raw();
        Self { me, group: private_group(me, rustix::process::getegid().as_raw()) }
    }
}

/// This user's private group, as the module says, or `None` when they have none.
#[must_use]
pub fn my_private_group() -> Option<u32> {
    Who::current().group
}

/// Checks the repository git finds from `root`, as the module says, and returns its canonical
/// common directory, or `None` when no git directory is found. Stops once `stop` returns true.
///
/// # Errors
///
/// [`Unread::Untrusted`] naming the first path that fails, or that cannot be read, and
/// [`Unread::Failed`] once `stop` returns true.
pub fn repository(root: &Path, stop: &dyn Fn() -> bool) -> Result<Option<PathBuf>, Unread> {
    let who = Who::current();
    let given =
        std::path::absolute(root).map_err(|err| Unread::Failed(format!("cannot resolve {}: {err}", root.display())))?;
    trusted_dir_with_group(&given, who.group).map_err(Unread::Untrusted)?;
    let real =
        given.canonicalize().map_err(|err| Unread::Failed(format!("cannot resolve {}: {err}", given.display())))?;
    for dir in real.ancestors() {
        let dotgit = dir.join(".git");
        match fs::symlink_metadata(&dotgit) {
            Ok(_) => return dot_git(&dotgit, who, stop).map(Some),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(Unread::Untrusted(format!("cannot inspect {}: {err}", dotgit.display()))),
        }
        if is_git_dir(dir) {
            return git_dir(dir, who, stop).map(Some);
        }
    }
    Ok(None)
}

/// Whether git takes `dir` for a git directory: a `HEAD`, and `objects` and `refs` directories or a
/// `commondir` file.
fn is_git_dir(dir: &Path) -> bool {
    let is_dir = |name: &str| dir.join(name).is_dir();
    dir.join("HEAD").symlink_metadata().is_ok()
        && ((is_dir("objects") && is_dir("refs")) || dir.join("commondir").symlink_metadata().is_ok())
}

/// Checks the `.git` at `dotgit`: a git directory, a symlink to one, or a file naming one.
fn dot_git(dotgit: &Path, who: Who, stop: &dyn Fn() -> bool) -> Result<PathBuf, Unread> {
    let target = followed(dotgit, who).map_err(Unread::Untrusted)?;
    if target.is_dir() {
        return git_dir(&target, who, stop);
    }
    let dir = pointer(&target, dotgit.parent().unwrap_or(Path::new("/")), b"gitdir: ", who)?;
    git_dir(&dir, who, stop)
}

/// Checks the git directory `dir`, whose path already passed, its `commondir` file, and the common
/// directory: everything in both. Returns the common directory, canonical.
fn git_dir(dir: &Path, who: Who, stop: &dyn Fn() -> bool) -> Result<PathBuf, Unread> {
    let dir =
        dir.canonicalize().map_err(|err| Unread::Untrusted(format!("cannot resolve {}: {err}", dir.display())))?;
    let file = dir.join("commondir");
    let common = match fs::symlink_metadata(&file) {
        Ok(_) => {
            let target = followed(&file, who).map_err(Unread::Untrusted)?;
            pointer(&target, &dir, b"", who)?
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => dir.clone(),
        Err(err) => return Err(Unread::Untrusted(format!("cannot inspect {}: {err}", file.display()))),
    };
    inside(&common, who, stop)?;
    if !dir.starts_with(&common) {
        inside(&dir, who, stop)?;
    }
    Ok(common)
}

/// The directory a pointer file at `file` names after `prefix`, relative to `base`, canonical,
/// after its path passes [`trusted_dir_with_group`]. `file` already passed as an entry.
fn pointer(file: &Path, base: &Path, prefix: &[u8], who: Who) -> Result<PathBuf, Unread> {
    let untrusted = |why: String| Unread::Untrusted(why);
    let bytes = read_pointer(file)
        .map_err(|err| untrusted(format!("cannot read {}: {err}", file.display())))?
        .ok_or_else(|| untrusted(format!("{} is not a small regular file", file.display())))?;
    let line = bytes.split(|&b| b == b'\n').next().unwrap_or_default();
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let named = line.strip_prefix(prefix).ok_or_else(|| untrusted(format!("cannot parse {}", file.display())))?;
    let dir = base.join(OsStr::from_bytes(named));
    trusted_dir_with_group(&dir, who.group).map_err(untrusted)?;
    dir.canonicalize().map_err(|err| untrusted(format!("cannot resolve {}: {err}", dir.display())))
}

/// Checks `path` as an entry inside a checked directory and, when it is a symlink, each link it
/// leads through and what it leads to, which must exist, through directories that pass
/// [`trusted_dir_with_group`]. Returns the path that holds the content: `path`, or the canonical
/// end of its links.
fn followed(path: &Path, who: Who) -> Result<PathBuf, String> {
    const MAX_LINKS: usize = 40;
    let nowhere = |why: &dyn std::fmt::Display| format!("{} leads nowhere: {why}", path.display());
    if !entry(path, who)?.file_type().is_symlink() {
        return Ok(path.to_path_buf());
    }
    let mut at = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let link = fs::read_link(&at).map_err(|err| nowhere(&err))?;
        let next = at.parent().unwrap_or(Path::new("/")).join(link);
        let dir = match next.file_name() {
            Some(_) => next.parent().unwrap_or(Path::new("/")),
            None => &next,
        };
        trusted_dir_with_group(dir, who.group).map_err(|why| format!("{} leads elsewhere: {why}", path.display()))?;
        match fs::symlink_metadata(&next) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(nowhere(&err)),
            _ => {}
        }
        if !entry(&next, who)?.file_type().is_symlink() {
            return next.canonicalize().map_err(|err| nowhere(&err));
        }
        at = next;
    }
    Err(nowhere(&"too many symlinks"))
}

/// The metadata of `path`, not following a symlink, once it belongs to root or this user and no
/// other user can write to it.
fn entry(path: &Path, who: Who) -> Result<fs::Metadata, String> {
    let meta = fs::symlink_metadata(path).map_err(|err| format!("cannot inspect {}: {err}", path.display()))?;
    if meta.uid() != 0 && meta.uid() != who.me {
        return Err(format!("{} belongs to another user", path.display()));
    }
    if others_can_write(path, &meta, who.group)? {
        return Err(format!("other users can write to {}", path.display()));
    }
    Ok(meta)
}

/// The socket through which `sss` in `/etc/nsswitch.conf` asks sssd for users and groups.
const SSS_NSS_SOCKET: &str = "/var/lib/sss/pipes/nss";

/// Where the services that `systemd` in `/etc/nsswitch.conf` asks for users and groups listen.
const USERDB_SERVICES: &str = "/run/systemd/userdb";

/// The userdb services that serve only users with ids of their own, which no user of the files
/// shares, or, for GDM's greeter users, the group of [`GREETER_GROUPS`]: systemd's, and GDM's.
const LOCAL_USERDB_SERVICES: [&str; 8] = [
    "io.systemd.DropIn",
    "io.systemd.DynamicUser",
    "io.systemd.Home",
    "io.systemd.Machine",
    "io.systemd.Multiplexer",
    "io.systemd.NameServiceSwitch",
    "io.systemd.NamespaceResource",
    "org.gnome.DisplayManager",
];

/// The groups GDM gives its greeter users, which are never private.
const GREETER_GROUPS: [&str; 3] = ["gdm", "gdm-greeter", "gnome-initial-setup"];

/// Whether every service in [`USERDB_SERVICES`] is one of [`LOCAL_USERDB_SERVICES`]. A missing
/// directory has none.
fn userdb_local() -> bool {
    match fs::read_dir(USERDB_SERVICES) {
        Ok(entries) => entries.into_iter().all(|entry| {
            entry
                .is_ok_and(|entry| entry.file_name().to_str().is_some_and(|name| LOCAL_USERDB_SERVICES.contains(&name)))
        }),
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    }
}

/// This user's primary group `gid` when no other user is in it, as `/etc/passwd` and `/etc/group`
/// list them, only when those files, read with [`exhaustive`], list every user and group, and only
/// while [`held_elsewhere`] finds no process of another user holding it.
fn private_group(uid: u32, gid: u32) -> Option<u32> {
    let nsswitch = match fs::read_to_string("/etc/nsswitch.conf") {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    if !exhaustive(&nsswitch, Path::new(SSS_NSS_SOCKET).symlink_metadata().is_ok(), userdb_local()) {
        return None;
    }
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    let group = fs::read_to_string("/etc/group").ok()?;
    (private(&passwd, &group, uid, gid) && !held_elsewhere(uid, gid)).then_some(gid)
}

/// Whether a thread of a user other than `uid` and root may hold the group `gid`, as its real,
/// effective, saved or filesystem group or a supplementary one. True whenever `/proc` may not show
/// every thread and its credentials, as [`proc_shows_every_process`] decides, or when a status
/// file cannot be read.
fn held_elsewhere(uid: u32, gid: u32) -> bool {
    if !proc_shows_every_process() {
        return true;
    }
    let gone = |err: &io::Error| {
        err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error())
    };
    let Ok(processes) = fs::read_dir("/proc") else { return true };
    for process in processes {
        let Ok(process) = process else { return true };
        if !is_pid(&process.file_name()) {
            continue;
        }
        let tasks = match fs::read_dir(process.path().join("task")) {
            Ok(tasks) => tasks,
            Err(err) if gone(&err) => continue,
            Err(_) => return true,
        };
        for task in tasks {
            let Ok(task) = task else { return true };
            if !is_pid(&task.file_name()) {
                continue;
            }
            match fs::read_to_string(task.path().join("status")) {
                Ok(status) if holds(&status, uid, gid) => return true,
                Ok(_) => {}
                Err(err) if gone(&err) => {}
                Err(_) => return true,
            }
        }
    }
    false
}

/// Whether `name` is a process or thread id.
fn is_pid(name: &OsStr) -> bool {
    !name.is_empty() && name.as_bytes().iter().all(u8::is_ascii_digit)
}

/// Whether `/proc` lists every process on the machine with the ids `/etc/passwd` and `/etc/group`
/// use: this process runs in the initial PID and user namespaces, whose inodes are Linux's
/// `PROC_PID_INIT_INO` and `PROC_USER_INIT_INO`, `/proc/self` names it, and the mount `/proc` resolves to, found by its mount id,
/// passes [`shows_every_process`].
#[cfg(any(target_os = "linux", target_os = "android"))]
fn proc_shows_every_process() -> bool {
    use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
    const INITIAL_PID_NAMESPACE: u64 = 0xEFFF_FFFC;
    const INITIAL_USER_NAMESPACE: u64 = 0xEFFF_FFFD;
    let me = rustix::process::getpid().as_raw_nonzero().get().to_string();
    let named = fs::read_link("/proc/self").is_ok_and(|link| link.as_os_str() == me.as_str());
    let initial =
        |kind: &str, inode: u64| fs::metadata(format!("/proc/self/ns/{kind}")).is_ok_and(|meta| meta.ino() == inode);
    let initial = initial("pid", INITIAL_PID_NAMESPACE) && initial("user", INITIAL_USER_NAMESPACE);
    let mount = statx(CWD, "/proc", AtFlags::empty(), StatxFlags::MNT_ID)
        .ok()
        .filter(|stat| stat.stx_mask & StatxFlags::MNT_ID.bits() != 0)
        .map(|stat| stat.stx_mnt_id);
    named
        && initial
        && mount.is_some_and(|id| {
            fs::read_to_string("/proc/self/mountinfo").is_ok_and(|text| shows_every_process(&text, id))
        })
}

/// Whether `/proc` lists every process: never, where drawbar does not read it.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn proc_shows_every_process() -> bool {
    false
}

/// Whether, by the text of `/proc/self/mountinfo`, the mount with id `mount` is a `proc` mount with
/// no `hidepid` option that hides other users' processes.
#[cfg(any(target_os = "linux", target_os = "android", test))]
fn shows_every_process(mountinfo: &str, mount: u64) -> bool {
    let id = mount.to_string();
    mountinfo.lines().filter_map(|line| line.split_once(" - ")).any(|(fields, source)| {
        let mut source = source.split_whitespace();
        fields.split_whitespace().next() == Some(id.as_str())
            && source.next() == Some("proc")
            && source.nth(1).is_some_and(|options| {
                options
                    .split(',')
                    .all(|option| option.strip_prefix("hidepid=").is_none_or(|value| matches!(value, "0" | "off")))
            })
    })
}

/// Whether, by the text of a thread's `status` file, it runs as a user other than `uid` and root
/// and holds the group `gid`. A file without the lines that say so counts as holding it.
fn holds(status: &str, uid: u32, gid: u32) -> bool {
    let ids = |name: &str| -> Option<Vec<u32>> {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        line.split_whitespace().map(|id| id.parse().ok()).collect()
    };
    let (Some(uids), Some(gids), Some(groups)) = (ids("Uid:"), ids("Gid:"), ids("Groups:")) else { return true };
    uids.iter().any(|&id| id != uid && id != 0) && gids.iter().chain(&groups).any(|&id| id == gid)
}

/// Whether, by the text of `/etc/nsswitch.conf`, users and groups come only from the files, or
/// from sources that add none sharing this user's group: `systemd` while every userdb service it
/// asks serves users with ids of their own, `userdb_local`, and `sss` while sssd has no socket,
/// `sss_live` false, to answer on. The `initgroups` line, which names where supplementary groups
/// come from, is held to the same rule. A missing line means the files alone.
fn exhaustive(nsswitch: &str, sss_live: bool, userdb_local: bool) -> bool {
    nsswitch
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .filter_map(|line| line.split_once(':'))
        .filter(|(database, _)| matches!(database.trim(), "passwd" | "group" | "initgroups"))
        .all(|(_, sources)| {
            let mut depth = 0usize;
            let mut words = Vec::new();
            for word in sources.split_whitespace() {
                let opens = word.starts_with('[');
                depth += usize::from(opens);
                if depth == 0 {
                    words.push(word);
                }
                if word.ends_with(']') {
                    depth = depth.saturating_sub(1);
                } else if opens {
                    depth = 1;
                }
            }
            words.into_iter().all(|source| match source {
                "files" | "compat" => true,
                "systemd" => userdb_local,
                "sss" => !sss_live,
                _ => false,
            })
        })
}

/// Whether the group `gid` has no member but the user `uid`, in the text of `/etc/passwd` and
/// `/etc/group`: some group line has that id, none names another member, and no other user has it
/// as primary group. A `+` or `-` line, which pulls in entries from elsewhere, or a group line of
/// that id named in [`GREETER_GROUPS`], makes it not private.
fn private(passwd: &str, group: &str, uid: u32, gid: u32) -> bool {
    let fields = |text: &str| -> Option<Vec<Vec<String>>> {
        let mut out = Vec::new();
        for line in text.lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#')) {
            if line.starts_with(['+', '-']) {
                return None;
            }
            out.push(line.split(':').map(str::to_owned).collect());
        }
        Some(out)
    };
    let (Some(users), Some(groups)) = (fields(passwd), fields(group)) else { return false };
    let id = |entry: &Vec<String>, at: usize| entry.get(at).and_then(|field| field.parse::<u32>().ok());
    let Some(name) = users.iter().find(|user| id(user, 2) == Some(uid)).map(|user| user[0].as_str()) else {
        return false;
    };
    if users.iter().any(|user| id(user, 3) == Some(gid) && id(user, 2) != Some(uid)) {
        return false;
    }
    let mut found = false;
    for entry in groups.iter().filter(|entry| id(entry, 2) == Some(gid)) {
        found = true;
        if GREETER_GROUPS.contains(&entry[0].as_str()) {
            return false;
        }
        let members = entry.get(3).map_or("", String::as_str);
        if members.split(',').map(str::trim).any(|member| !member.is_empty() && member != name) {
            return false;
        }
    }
    found
}

/// Checks `dir` and everything below it with [`followed`], following each symlink. Stops once
/// `stop` returns true.
fn inside(dir: &Path, who: Who, stop: &dyn Fn() -> bool) -> Result<(), Unread> {
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut left: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(at) = left.pop() {
        if stop() {
            return Err(Unread::Failed(OUT_OF_TIME.to_owned()));
        }
        let target = followed(&at, who).map_err(Unread::Untrusted)?;
        let meta = fs::metadata(&target)
            .map_err(|err| Unread::Untrusted(format!("cannot inspect {}: {err}", target.display())))?;
        if meta.is_dir() && seen.insert((meta.dev(), meta.ino())) {
            let read = |err: io::Error| Unread::Untrusted(format!("cannot read {}: {err}", target.display()));
            for entry in fs::read_dir(&target).map_err(read)? {
                if stop() {
                    return Err(Unread::Failed(OUT_OF_TIME.to_owned()));
                }
                left.push(entry.map_err(read)?.path());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\n\
                          acme:x:1000:1000:Acme Dev:/home/acme:/bin/sh\n\
                          other:x:1001:100::/home/other:/bin/sh\n";

    #[test]
    fn a_primary_group_with_no_other_member_is_private() {
        let group = "root:x:0:\nacme:x:1000:\nusers:x:100:acme\n";
        assert!(private(PASSWD, group, 1000, 1000));
        assert!(private(PASSWD, "acme:x:1000:acme\n", 1000, 1000));
    }

    #[test]
    fn a_group_another_user_is_in_is_not_private() {
        assert!(!private(PASSWD, "acme:x:1000:acme,other\n", 1000, 1000));
        assert!(!private(PASSWD, "gdm:x:1000:\n", 1000, 1000));
        assert!(!private(PASSWD, "acme:x:1000:\ngdm-greeter:x:1000:\n", 1000, 1000));
        assert!(!private(PASSWD, "gnome-initial-setup:x:1000:\n", 1000, 1000));
        assert!(!private(PASSWD, "users:x:100:\n", 1000, 100));
        let shared = format!("{PASSWD}twin:x:1002:1000::/home/twin:/bin/sh\n");
        assert!(!private(&shared, "acme:x:1000:\n", 1000, 1000));
    }

    fn exhaustive_local(nsswitch: &str, sss_live: bool) -> bool {
        exhaustive(nsswitch, sss_live, true)
    }

    #[test]
    fn only_the_files_and_sources_that_add_no_shared_group_are_exhaustive() {
        assert!(!exhaustive("passwd: files systemd\ngroup: files systemd\n", false, false));
        assert!(exhaustive("passwd: files\ngroup: files\n", false, false));
        assert!(exhaustive_local("", false));
        assert!(exhaustive_local("passwd: files systemd\ngroup: files [SUCCESS=merge] systemd\nhosts: dns\n", false));
        assert!(exhaustive_local("passwd: compat\ngroup: compat # local only\n", false));
        assert!(exhaustive_local("passwd: files systemd sss\ngroup: files systemd sss\n", false));
        assert!(!exhaustive_local("passwd: files systemd sss\ngroup: files systemd sss\n", true));
        assert!(!exhaustive_local("passwd: files ldap\ngroup: files\n", false));
        assert!(!exhaustive_local("passwd: files\ngroup: files winbind\n", false));
        assert!(!exhaustive_local("group: files [ NOTFOUND=return ] nis\n", false));
        assert!(!exhaustive_local("passwd: files\ngroup: files\ninitgroups: files ldap\n", false));
        assert!(exhaustive_local("passwd: files\ngroup: files\ninitgroups: files\n", false));
    }

    #[test]
    fn a_thread_of_another_user_holding_the_group_holds_it() {
        let status =
            |uid: &str, gid: &str, groups: &str| format!("Name:\tsh\nUid:\t{uid}\nGid:\t{gid}\nGroups:\t{groups}\n");
        assert!(holds(&status("1001 1001 1001 1001", "1000 1000 1000 1000", ""), 1000, 1000));
        assert!(holds(&status("1001 1001 1001 1001", "100 100 100 100", "27 1000 "), 1000, 1000));
        assert!(holds(&status("1000 1001 1000 1000", "1000 1000 1000 1000", "1000"), 1000, 1000));
        assert!(!holds(&status("1001 1001 1001 1001", "100 100 100 100", "27"), 1000, 1000));
        assert!(!holds(&status("1000 1000 1000 1000", "1000 1000 1000 1000", "1000"), 1000, 1000));
        assert!(!holds(&status("0 0 0 0", "1000 1000 1000 1000", ""), 1000, 1000));
        assert!(holds("Name:\tsh\nUid:\t1001 1001 1001 1001\n", 1000, 1000));
        assert!(holds(&status("1001 x 1001 1001", "100 100 100 100", ""), 1000, 1000));
    }

    #[test]
    fn only_the_mount_proc_resolves_to_counts_and_it_must_not_hide_processes() {
        let mount =
            |id: u64, options: &str| format!("{id} 47 0:27 / /proc rw,nosuid shared:12 - proc proc {options}\n");
        assert!(shows_every_process(&mount(55, "rw"), 55));
        assert!(shows_every_process(&mount(55, "rw,hidepid=0"), 55));
        assert!(shows_every_process(&mount(55, "rw,hidepid=off,subset=pid"), 55));
        assert!(!shows_every_process(&mount(55, "rw,hidepid=2,gid=4"), 55));
        assert!(!shows_every_process(&mount(55, "rw,hidepid=invisible"), 55));
        assert!(!shows_every_process(&mount(55, "rw,hidepid=1"), 55));
        let stacked = format!("{}{}", mount(55, "rw"), mount(70, "rw,hidepid=invisible"));
        assert!(!shows_every_process(&stacked, 70));
        assert!(!shows_every_process(&mount(55, "rw"), 70));
        assert!(!shows_every_process("55 1 0:5 / /proc rw - tmpfs none rw\n", 55));
        assert!(!shows_every_process("155 47 0:27 / /proc rw - proc proc rw\n", 55));
    }

    /// Runs the test `name` again inside new namespaces made by `unshare` with `flags`, where it
    /// asserts that `/proc` does not show every process. Skips where `unshare` cannot make them.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn inside_namespaces(name: &str, flags: &[&str]) {
        const INSIDE: &str = "DRAWBAR_TEST_INSIDE_NAMESPACES";
        if std::env::var_os(INSIDE).is_some() {
            assert!(!proc_shows_every_process());
            return;
        }
        let unshare = |args: &[&str]| {
            let mut command = std::process::Command::new("unshare");
            command.args(flags).args(args);
            command
        };
        if !unshare(&["true"]).status().is_ok_and(|status| status.success()) {
            eprintln!("skipped: unprivileged namespaces are not available here");
            return;
        }
        let test = std::env::current_exe().unwrap();
        let name = format!("worktree::trust::tests::{name}");
        let status = unshare(&[test.to_str().unwrap(), "--exact", &name, "--test-threads=1"]).env(INSIDE, "1").status();
        assert!(status.unwrap().success());
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn proc_in_a_nested_pid_namespace_does_not_show_every_process() {
        inside_namespaces(
            "proc_in_a_nested_pid_namespace_does_not_show_every_process",
            &["--user", "--map-root-user", "--pid", "--fork", "--mount-proc"],
        );
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn proc_in_a_nested_user_namespace_does_not_show_every_process() {
        inside_namespaces(
            "proc_in_a_nested_user_namespace_does_not_show_every_process",
            &["--user", "--map-root-user"],
        );
    }

    #[test]
    fn a_group_or_user_not_listed_is_not_private() {
        assert!(!private(PASSWD, "users:x:100:\n", 1000, 1000));
        assert!(!private(PASSWD, "acme:x:1000:\n", 4242, 1000));
        assert!(!private(PASSWD, "acme:x:1000:\n+:::\n", 1000, 1000));
        assert!(!private(&format!("{PASSWD}+::::::\n"), "acme:x:1000:\n", 1000, 1000));
    }

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let dir = base.join(format!("drawbar-trust-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("repo/.git/refs/heads")).unwrap();
        fs::create_dir_all(dir.join("repo/.git/objects")).unwrap();
        fs::write(dir.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(dir.join("repo/.git/refs/heads/main"), "0\n").unwrap();
        let mut left = vec![dir.clone()];
        while let Some(at) = left.pop() {
            let is_dir = at.is_dir();
            mode(&at, if is_dir { 0o700 } else { 0o600 });
            if is_dir {
                left.extend(fs::read_dir(&at).unwrap().map(|entry| entry.unwrap().path()));
            }
        }
        dir
    }

    fn mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn who(group: Option<u32>) -> Who {
        Who { me: rustix::process::geteuid().as_raw(), group }
    }

    fn check(dir: &Path, group: Option<u32>) -> Result<(), String> {
        match inside(dir, who(group), &|| false) {
            Ok(()) => Ok(()),
            Err(Unread::Untrusted(why) | Unread::Failed(why)) => Err(why),
        }
    }

    #[test]
    fn an_entry_others_can_write_fails_wherever_it_is() {
        let dir = scratch("open");
        let common = dir.join("repo/.git");
        assert_eq!(check(&common, None), Ok(()));
        mode(&common.join("refs/heads/main"), 0o602);
        let err = check(&common, None).unwrap_err();
        assert!(err.starts_with("other users can write to") && err.ends_with("refs/heads/main"), "{err}");
        mode(&common.join("refs/heads/main"), 0o600);
        mode(&common.join("refs"), 0o1777);
        assert!(check(&common, None).unwrap_err().ends_with("/refs"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn a_group_writable_entry_passes_only_when_the_group_is_private() {
        let dir = scratch("group");
        let common = dir.join("repo/.git");
        for path in [&dir, &dir.join("repo"), &common, &common.join("refs"), &common.join("refs/heads")] {
            mode(path, 0o2775);
        }
        mode(&common.join("refs/heads/main"), 0o664);
        let gid = fs::metadata(&common).unwrap().gid();
        assert_eq!(trusted_dir_with_group(&common, Some(gid)), Ok(()));
        assert_eq!(check(&common, Some(gid)), Ok(()));
        assert!(trusted_dir_with_group(&common, None).unwrap_err().contains("other users can write to"));
        assert!(check(&common, None).unwrap_err().contains("other users can write to"));
        assert!(check(&common, Some(gid.wrapping_add(1))).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn a_group_writable_entry_with_an_acl_fails_even_in_a_private_group() {
        let dir = scratch("acl");
        let common = dir.join("repo/.git");
        let refs = common.join("refs");
        let gid = fs::metadata(&common).unwrap().gid();
        mode(&refs, 0o770);
        assert_eq!(check(&common, Some(gid)), Ok(()));
        let named = format!("u:{}:rwx", rustix::process::geteuid().as_raw());
        let set = std::process::Command::new("setfacl").args(["-m", &named]).arg(&refs).status();
        if !set.is_ok_and(|status| status.success()) {
            eprintln!("skipped: setfacl is not available here");
            fs::remove_dir_all(&dir).unwrap();
            return;
        }
        let err = check(&common, Some(gid)).unwrap_err();
        assert!(err.starts_with("other users can write to") && err.ends_with("/refs"), "{err}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_symlink_inside_is_checked_where_it_leads() {
        let dir = scratch("link");
        let common = dir.join("repo/.git");
        fs::create_dir_all(dir.join("open/lfs")).unwrap();
        mode(&dir.join("open"), 0o777);
        mode(&dir.join("open/lfs"), 0o700);
        symlink(dir.join("open/lfs"), common.join("lfs")).unwrap();
        let err = check(&common, None).unwrap_err();
        assert!(err.contains("lfs leads elsewhere") && err.contains("other users can write to"), "{err}");
        mode(&dir.join("open"), 0o700);
        assert_eq!(check(&common, None), Ok(()));
        fs::write(dir.join("open/lfs/blob"), "x").unwrap();
        mode(&dir.join("open/lfs/blob"), 0o666);
        assert!(check(&common, None).unwrap_err().ends_with("lfs/blob"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_link_a_symlink_inside_leads_through_is_checked() {
        let dir = scratch("hops");
        let common = dir.join("repo/.git");
        fs::create_dir_all(dir.join("safe/lfs")).unwrap();
        fs::create_dir_all(dir.join("open")).unwrap();
        fs::create_dir_all(dir.join("next")).unwrap();
        symlink(dir.join("safe"), dir.join("open/alias")).unwrap();
        mode(&dir.join("open"), 0o777);
        symlink(dir.join("open/alias/lfs"), common.join("lfs")).unwrap();
        let err = check(&common, None).unwrap_err();
        assert!(err.contains("lfs leads elsewhere") && err.ends_with("/open"), "{err}");
        fs::remove_file(common.join("lfs")).unwrap();
        symlink(dir.join("open/alias/lfs"), dir.join("next/hop")).unwrap();
        symlink(dir.join("next/hop"), common.join("lfs")).unwrap();
        let err = check(&common, None).unwrap_err();
        assert!(err.contains("lfs leads elsewhere") && err.ends_with("/open"), "{err}");
        mode(&dir.join("open"), 0o700);
        assert_eq!(check(&common, None), Ok(()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dangling_symlink_inside_fails() {
        let dir = scratch("dangling");
        let common = dir.join("repo/.git");
        fs::create_dir_all(dir.join("sticky")).unwrap();
        mode(&dir.join("sticky"), 0o1777);
        symlink(dir.join("sticky/config"), common.join("config")).unwrap();
        let err = check(&common, None).unwrap_err();
        assert!(err.contains("config leads nowhere"), "{err}");
        fs::remove_file(common.join("config")).unwrap();
        symlink("loop", common.join("loop")).unwrap();
        assert!(check(&common, None).unwrap_err().contains("loop leads nowhere"));
        fs::remove_file(common.join("loop")).unwrap();
        symlink("..", common.join("refs/up")).unwrap();
        assert_eq!(check(&common, None), Ok(()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_root_follows_its_git_file_and_commondir_before_git_runs() {
        let dir = scratch("pointer");
        let common = dir.join("repo/.git");
        let admin = common.join("worktrees/wt");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        fs::create_dir_all(dir.join("wt/sub")).unwrap();
        fs::write(dir.join("wt/.git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::create_dir_all(dir.join("open")).unwrap();
        mode(&dir.join("open"), 0o777);
        symlink(dir.join("wt/sub"), dir.join("open/alias")).unwrap();
        let err = repository(&dir.join("open/alias"), &|| false).unwrap_err().to_string();
        assert!(err.starts_with("untrusted: other users can write to") && err.ends_with("/open"), "{err}");
        for path in [&common.join("worktrees"), &admin, &dir.join("wt"), &dir.join("wt/sub")] {
            mode(path, 0o700);
        }
        let root = dir.join("wt/sub");
        assert_eq!(repository(&root, &|| false), Ok(Some(common.clone())));
        mode(&dir.join("wt/.git"), 0o622);
        let err = repository(&root, &|| false).unwrap_err().to_string();
        assert!(err.starts_with("untrusted: other users can write to") && err.ends_with("wt/.git"), "{err}");
        mode(&dir.join("wt/.git"), 0o644);
        mode(&dir.join("wt"), 0o777);
        assert!(repository(&root, &|| false).unwrap_err().to_string().ends_with("/wt"));
        mode(&dir.join("wt"), 0o700);
        mode(&common.join("HEAD"), 0o646);
        assert!(repository(&root, &|| false).unwrap_err().to_string().ends_with("repo/.git/HEAD"));
        mode(&common.join("HEAD"), 0o644);
        symlink(&common, dir.join("open/repo")).unwrap();
        fs::write(dir.join("wt/.git"), format!("gitdir: {}\n", dir.join("open/repo/worktrees/wt").display())).unwrap();
        let err = repository(&root, &|| false).unwrap_err().to_string();
        assert!(err.starts_with("untrusted: other users can write to") && err.ends_with("/open"), "{err}");
        fs::write(dir.join("wt/.git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("commondir"), format!("{}\n", dir.join("open/repo").display())).unwrap();
        let err = repository(&root, &|| false).unwrap_err().to_string();
        assert!(err.starts_with("untrusted: other users can write to") && err.ends_with("/open"), "{err}");
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        assert_eq!(repository(&root, &|| true), Err(Unread::Failed(OUT_OF_TIME.to_owned())));
        fs::remove_dir_all(&dir).unwrap();
    }
}
