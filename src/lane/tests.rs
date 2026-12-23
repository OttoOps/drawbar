use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn browser_lane_follows_shell_assignments_and_command_options() {
    for prefix in ["env --", "env -u CI", "command --", "LABEL='browser checks'", r"env LABEL=browser\ checks"] {
        let cmd = format!("{prefix} browser-lane -- npx cypress run");
        assert!(!needs_browser_lane("e2e", &cmd), "{cmd}");
        assert!(needs_browser_lane("e2e", &format!("{cmd} && cypress run")));
    }
    assert!(needs_browser_lane("e2e", "env -u browser-lane cypress run"));
    assert!(needs_browser_lane("e2e", "cypress run --tag browser-lane"));
}

#[test]
fn browser_lane_covers_only_its_own_shell_command() {
    let remote = r#"CI=1 browser-lane -- sh -c "echo \"a&b\"; npx cypress run""#;
    assert!(!needs_browser_lane("e2e", remote));
    for op in ["&&", "||", ";", "|", "\n"] {
        assert!(needs_browser_lane("e2e", &format!("{remote} {op} cypress run")));
    }
    assert!(needs_browser_lane("e2e", "sh -c 'echo browser-lane && cypress run'"));
}

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new() -> Self {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let name = format!("drawbar-lane-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn contrib() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("contrib/cargo-lane")
}

#[test]
fn carries_every_script_and_library_in_contrib() {
    let mut want = Vec::new();
    for dir in ["bin", "lib", "npm"] {
        for entry in fs::read_dir(contrib().join(dir)).unwrap() {
            want.push(format!("cargo-lane/{dir}/{}", entry.unwrap().file_name().to_string_lossy()));
        }
    }
    want.sort();
    let mut carried: Vec<String> = FILES.iter().map(|file| file.path.to_owned()).collect();
    carried.sort();
    assert_eq!(carried, want);
    for file in FILES {
        let on_disk = contrib().join(file.path.trim_start_matches("cargo-lane/"));
        assert_eq!(fs::read_to_string(&on_disk).unwrap(), file.contents, "{}", file.path);
        let executable = on_disk.metadata().unwrap().permissions().mode() & 0o111 != 0;
        assert_eq!(file.executable, executable, "{}", file.path);
    }
    let scripts: Vec<&str> =
        FILES.iter().filter(|f| f.executable).filter_map(|f| f.path.strip_prefix("cargo-lane/bin/")).collect();
    assert_eq!(scripts, SCRIPTS);
}

#[test]
fn the_directory_is_named_for_the_version_and_a_digest_of_the_files() {
    let digest = digest();
    assert_eq!(digest.len(), 16);
    assert!(digest.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{digest}");
    assert_eq!(dir_name(), format!("{}-{digest}", crate::version()));
}

#[test]
fn names_the_script_for_each_lane_link() {
    let named = |argv0: &str| script_for(Some(OsStr::new(argv0)));
    assert_eq!(named("cargo"), Some("cargo"));
    assert_eq!(named("/home/acme/.local/bin/cargo-lane"), Some("cargo-lane"));
    assert_eq!(named("boat-cargo"), Some("boat-cargo"));
    assert_eq!(named("./mutants-remote"), Some("mutants-remote"));
    assert_eq!(named("browser-lane"), Some("browser-lane"));
    for other in ["git", "drawbar", "cargo-clippy", "Cargo", "cargo.exe", ""] {
        assert_eq!(named(other), None, "{other}");
    }
    assert_eq!(script_for(None), None);
}

#[test]
fn the_root_is_below_the_install_directory_of_an_absolute_home() {
    let lookup = |home: &'static str| move |name: &str| (name == "HOME").then(|| OsString::from(home));
    assert_eq!(root_from_lookup(lookup("/home/acme")), Some(PathBuf::from("/home/acme/.local/opt/drawbar/lane")));
    assert_eq!(root_from_lookup(lookup("relative")), None);
    assert_eq!(root_from_lookup(lookup("")), None);
}

#[test]
fn the_shim_list_puts_this_binary_first_once_and_keeps_the_others() {
    let exe = Path::new("/home/acme/.local/opt/drawbar/drawbar");
    let list = |inherited: Option<&str>| shim_list(exe, inherited.map(OsString::from));
    assert_eq!(list(None), "/home/acme/.local/opt/drawbar/drawbar");
    assert_eq!(list(Some("")), "/home/acme/.local/opt/drawbar/drawbar");
    assert_eq!(
        list(Some("/opt/acme/drawbar::/home/acme/.local/opt/drawbar/drawbar")),
        "/home/acme/.local/opt/drawbar/drawbar:/opt/acme/drawbar"
    );
    let deleted = Path::new("/home/acme/.local/opt/drawbar/drawbar (deleted)");
    assert_eq!(shim_list(deleted, None), "/home/acme/.local/opt/drawbar/drawbar");
}

#[test]
fn ensure_writes_each_file_once_with_its_mode() {
    let tmp = TempDir::new();
    let root = tmp.0.join("lane");
    let dir = root.join(dir_name());
    assert!(ensure(&root, &dir).unwrap());
    for file in FILES {
        let path = dir.join(file.path);
        assert_eq!(fs::read_to_string(&path).unwrap(), file.contents, "{}", file.path);
        let mode = path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode & 0o111 != 0, file.executable, "{}: {mode:o}", file.path);
    }
    assert_eq!(fs::read_to_string(dir.join(MARKER)).unwrap(), MARKER_TEXT);
    let names: Vec<_> = fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [OsString::from(dir_name())], "no temporary directory is left");
    fs::write(dir.join("cargo-lane/lib/common.sh"), "edited").unwrap();
    assert!(!ensure(&root, &dir).unwrap(), "an existing directory is never rewritten");
    assert_eq!(fs::read_to_string(dir.join("cargo-lane/lib/common.sh")).unwrap(), "edited");
}

#[test]
fn differences_name_what_a_lane_directory_lacks_or_holds_besides_the_carried_files() {
    let tmp = TempDir::new();
    let root = tmp.0.join("lane");
    let dir = root.join(dir_name());
    assert_eq!(differences(&dir).unwrap_err().kind(), io::ErrorKind::NotFound);
    ensure(&root, &dir).unwrap();
    assert_eq!(differences(&dir).unwrap(), Vec::<String>::new());

    fs::remove_file(dir.join("cargo-lane/lib/common.sh")).unwrap();
    fs::create_dir(dir.join("cargo-lane/lib/common.sh")).unwrap();
    fs::write(dir.join("cargo-lane/bin/boat-cargo"), "#!/bin/sh\n").unwrap();
    fs::create_dir(dir.join("cargo-lane/target")).unwrap();
    assert_eq!(
        differences(&dir).unwrap(),
        [
            "cargo-lane/bin/boat-cargo differs",
            "cargo-lane/lib/common.sh is not a regular file",
            "cargo-lane/target is not a file drawbar carries"
        ]
    );

    let link = root.join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert_eq!(differences(&link).unwrap(), ["it is not a directory"]);
}

#[test]
fn open_holds_a_shared_lock_that_blocks_removal_and_closes_on_exec() {
    let tmp = TempDir::new();
    let root = tmp.0.join("lane");
    let (dir, held) = open(&root).unwrap();
    assert_eq!(dir, root.join(dir_name()));
    assert!(std::os::fd::AsRawFd::as_raw_fd(&held) >= LOCK_FD_MIN);
    assert!(rustix::io::fcntl_getfd(&held).unwrap().contains(FdFlags::CLOEXEC));
    let (_, second) = open(&root).unwrap();

    fs::create_dir_all(root.join("0.1.0-0000000000000000/cargo-lane")).unwrap();
    fs::write(root.join("0.1.0-0000000000000000").join(MARKER), MARKER_TEXT).unwrap();
    let removed = remove_unused(&root, Some(&dir_name())).unwrap();
    assert_eq!(removed, [Removal::Removed(root.join("0.1.0-0000000000000000"))]);
    assert_eq!(remove_unused(&root, None).unwrap(), [Removal::InUse(dir.clone())]);
    drop(held);
    assert_eq!(remove_unused(&root, None).unwrap(), [Removal::InUse(dir.clone())]);
    drop(second);
    // A sibling test's fork retains the same open file description until exec closes it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let removed = remove_unused(&root, None).unwrap();
        if removed != [Removal::InUse(dir.clone())] || std::time::Instant::now() >= deadline {
            assert_eq!(removed, [Removal::Removed(dir.clone())]);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let left: Vec<_> = fs::read_dir(&root).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn open_writes_the_directory_again_when_it_was_removed() {
    let tmp = TempDir::new();
    let root = tmp.0.join("lane");
    let (dir, held) = open(&root).unwrap();
    drop(held);
    fs::remove_dir_all(&dir).unwrap();
    let (again, _held) = open(&root).unwrap();
    assert_eq!(again, dir);
    assert!(dir.join("cargo-lane/bin/cargo").is_file());
}

#[test]
fn remove_unused_leaves_files_and_a_missing_root_alone() {
    let tmp = TempDir::new();
    assert_eq!(remove_unused(&tmp.0.join("missing"), None).unwrap(), []);
    fs::write(tmp.0.join("notes"), "").unwrap();
    assert_eq!(remove_unused(&tmp.0, None).unwrap(), []);
    assert!(tmp.0.join("notes").is_file());
}

#[test]
fn remove_unused_removes_only_directories_drawbar_names() {
    let tmp = TempDir::new();
    let lane = |name: &str| {
        fs::create_dir_all(tmp.0.join(name)).unwrap();
        fs::write(tmp.0.join(name).join(MARKER), MARKER_TEXT).unwrap();
        for part in ["bin", "lib"] {
            fs::create_dir_all(tmp.0.join(name).join("cargo-lane").join(part)).unwrap();
            fs::write(tmp.0.join(name).join("cargo-lane").join(part).join("script"), "").unwrap();
        }
    };
    let ours = ["0.1.0-0123456789abcdef", "1.2.3-rc.1-fedcba9876543210", ".tmp-12-3", ".old-4-56"];
    let theirs = ["photos", "0.9.0-0123456789ABCDEF", "0.1.0-0123", "v0.1.0-0123456789abcdef", ".tmp-x-1", ".old-1"];
    for name in ours.iter().chain(&theirs) {
        lane(name);
    }
    fs::create_dir_all(tmp.0.join("2026-backup-0123456789abcdef/cargo-lane/bin")).unwrap();
    fs::write(tmp.0.join("2026-backup-0123456789abcdef/cargo-lane/bin/notes"), "").unwrap();
    lane("0.1.1-0123456789abcdef");
    fs::write(tmp.0.join("0.1.1-0123456789abcdef").join(MARKER), "mine\n").unwrap();
    lane("0.1.2-0123456789abcdef");
    fs::write(tmp.0.join("0.1.2-0123456789abcdef/notes"), "").unwrap();
    lane("0.2.0-0123456789abcdef");
    fs::create_dir_all(tmp.0.join("0.2.0-0123456789abcdef/cargo-lane/share")).unwrap();
    lane("0.3.0-0123456789abcdef");
    fs::create_dir_all(tmp.0.join("0.3.0-0123456789abcdef/cargo-lane/bin/sub")).unwrap();
    lane("0.4.0-0123456789abcdef");
    std::os::unix::fs::symlink("/", tmp.0.join("0.4.0-0123456789abcdef/cargo-lane/lib/root")).unwrap();
    lane("0.5.0-0123456789abcdef");
    fs::create_dir_all(tmp.0.join("0.5.0-0123456789abcdef/cargo-lane/npm")).unwrap();
    fs::write(tmp.0.join("0.5.0-0123456789abcdef/cargo-lane/npm/notes"), "").unwrap();
    let mut removed = remove_unused(&tmp.0, None).unwrap();
    removed.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    let mut want: Vec<Removal> = ours.iter().map(|name| Removal::Removed(tmp.0.join(name))).collect();
    want.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    assert_eq!(removed, want);
    let kept = [
        "2026-backup-0123456789abcdef",
        "0.1.1-0123456789abcdef",
        "0.1.2-0123456789abcdef",
        "0.2.0-0123456789abcdef",
        "0.3.0-0123456789abcdef",
        "0.4.0-0123456789abcdef",
        "0.5.0-0123456789abcdef",
    ];
    for name in theirs.iter().chain(&kept) {
        assert!(tmp.0.join(name).is_dir(), "{name}");
    }
}

#[test]
fn remove_unused_refuses_a_root_that_is_a_symbolic_link() {
    let tmp = TempDir::new();
    let target = tmp.0.join("elsewhere");
    fs::create_dir_all(target.join("0.1.0-0123456789abcdef")).unwrap();
    std::os::unix::fs::symlink(&target, tmp.0.join("lane")).unwrap();
    let err = remove_unused(&tmp.0.join("lane"), None).unwrap_err();
    assert!(err.contains("is not a directory drawbar made"), "{err}");
    assert!(target.join("0.1.0-0123456789abcdef").is_dir());
}
