use super::*;
use std::os::unix::ffi::OsStrExt;

fn porcelain(records: &[&[&str]]) -> Vec<u8> {
    let mut out = Vec::new();
    for record in records {
        for field in *record {
            out.extend_from_slice(field.as_bytes());
            out.push(0);
        }
        out.push(0);
    }
    out
}

fn args(list: &[&str]) -> Result<Options, String> {
    Options::parse(list.iter().map(OsString::from))
}

#[test]
fn parses_every_porcelain_field() {
    let sha = "1234567890abcdef1234567890abcdef12345678";
    let head = format!("HEAD {sha}");
    let out = porcelain(&[
        &["worktree /src/acme/widgets", &head, "branch refs/heads/main"],
        &["worktree /src/acme/wt/feat", &head, "branch refs/heads/feat/x", "locked agent busy"],
        &["worktree /src/acme/wt/detached", &head, "detached", "locked"],
        &[
            "worktree /src/acme/wt/gone",
            &head,
            "branch refs/heads/gone",
            "prunable gitdir file points to non-existent location",
        ],
    ]);
    let entries = parse_porcelain(&out);
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].path, PathBuf::from("/src/acme/widgets"));
    assert_eq!(entries[0].branch_name(), Some("main"));
    assert_eq!(entries[1].head.as_deref(), Some(sha));
    assert_eq!(entries[1].branch_name(), Some("feat/x"));
    assert_eq!(entries[1].locked.as_deref(), Some("agent busy"));
    assert!(entries[2].detached);
    assert_eq!(entries[2].branch, None);
    assert_eq!(entries[2].locked.as_deref(), Some(""));
    assert_eq!(entries[3].prunable.as_deref(), Some("gitdir file points to non-existent location"));
    assert!(entries.iter().all(|e| !e.bare));
}

#[test]
fn porcelain_keeps_odd_paths_and_marks_bare_and_unborn() {
    let mut out = b"worktree /srv/caf\xff\nx\0bare\0\0".to_vec();
    out.extend(porcelain(&[&[
        "worktree /srv/new",
        "HEAD 0000000000000000000000000000000000000000",
        "branch refs/heads/main",
    ]]));
    let entries = parse_porcelain(&out);
    assert_eq!(entries[0].path.as_os_str().as_bytes(), b"/srv/caf\xff\nx");
    assert!(entries[0].bare);
    assert_eq!(entries[1].head, None);
}

#[test]
fn counts_status_records() {
    assert_eq!(parse_status(b""), Changes::default());
    let out = b" M src/lib.rs\0?? notes.txt\0R  new.rs\0old.rs\0A  added.rs\0UU both.rs\0?? scratch/\0";
    assert_eq!(parse_status(out), Changes { tracked: 4, untracked: 2 });
    assert!(parse_status(b"?? x\0").dirty());
    assert!(!Changes::default().dirty());
}

#[test]
fn sizes_read_in_binary_units() {
    assert_eq!(human(0), "0 B");
    assert_eq!(human(1023), "1023 B");
    assert_eq!(human(1024), "1.0 KiB");
    assert_eq!(human(1536 * 1024 * 1024), "1.5 GiB");
    assert_eq!(human(u64::MAX), "16384.0 PiB");
}

#[test]
fn short_refs_drop_their_namespace() {
    assert_eq!(short_ref("refs/remotes/origin/main"), "origin/main");
    assert_eq!(short_ref("refs/heads/main"), "main");
    assert_eq!(short_ref("refs/tags/v1"), "refs/tags/v1");
}

#[test]
fn parses_the_audit_action_and_its_options() {
    assert_eq!(args(&["audit"]), Ok(Options::default()));
    assert_eq!(args(&["--help"]), Ok(Options { help: true, ..Options::default() }));
    assert_eq!(
        args(&["audit", "--json", "/srv/acme"]).map(|o| (o.json, o.repos)),
        Ok((true, vec![PathBuf::from("/srv/acme")]))
    );
    assert_eq!(args(&["audit", "--", "--json"]).map(|o| o.json), Ok(false));
    assert_eq!(args(&[]), Err("missing worktree action".to_owned()));
    assert_eq!(args(&["tidy"]), Err("unknown worktree action 'tidy'".to_owned()));
    assert_eq!(args(&["audit", "--all"]), Err("unknown argument '--all'".to_owned()));
    assert_eq!(args(&["audit", "--apply"]), Err("unknown argument '--apply'".to_owned()));
    assert_eq!(args(&["audit", "--branches"]), Err("unknown argument '--branches'".to_owned()));
}

#[test]
fn parses_the_prune_action_and_its_options() {
    let prune = args(&["prune"]).unwrap();
    assert_eq!((prune.action, prune.apply, prune.merged, prune.allow), (Action::Prune, false, false, Allow::default()));
    assert!(!prune.branches);
    let full = args(&["prune", "--apply", "--merged", "--branches", "--allow", "dirty", "--allow=locked", "/srv/acme"])
        .unwrap();
    assert!(full.apply && full.merged && full.branches);
    assert_eq!(full.allow, Allow { dirty: true, locked: true, ..Allow::default() });
    assert_eq!(full.repos, [PathBuf::from("/srv/acme")]);
    assert!(!args(&["prune", "-n"]).unwrap().apply);
    assert_eq!(args(&["prune", "--dry-run", "--apply"]), Err("--dry-run and --apply cannot be combined".to_owned()));
    assert_eq!(args(&["prune", "--json"]), Err("unknown argument '--json'".to_owned()));
    assert_eq!(args(&["prune", "--allow"]), Err("--allow needs a value".to_owned()));
    assert_eq!(args(&["prune", "--allow", "unchecked"]), Err("unchecked worktrees cannot be allowed".to_owned()));
    assert!(args(&["prune", "--allow=missing"]).unwrap_err().starts_with("unknown --allow value 'missing'"));
    assert_eq!(args(&["prune", "--", "--apply"]).map(|o| o.apply), Ok(false));
}

#[test]
fn warnings_name_what_needs_a_look() {
    let audit = Audit {
        entry: Entry { path: PathBuf::from("/srv/acme/wt"), locked: Some("busy".to_owned()), ..Entry::default() },
        exists: false,
        presence: Presence::Missing,
        merge: Merge::Unmerged(2),
        changes: Some(Changes { tracked: 1, untracked: 3 }),
        upstream: None,
        unpushed: Some(2),
        sessions: Some(vec![Session { pid: 41, command: "sh".to_owned(), cwd: PathBuf::from("/srv/acme/wt") }]),
        disk: None,
        errors: vec!["git status: boom".to_owned()],
    };
    let shown: Vec<String> = audit.warnings().iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        ["missing", "locked (busy)", "dirty (1 changed, 3 untracked)", "unpushed 2", "session (pid 41)", "unchecked"]
    );
    let clean = Audit {
        entry: Entry::default(),
        exists: true,
        changes: Some(Changes::default()),
        unpushed: Some(0),
        sessions: Some(Vec::new()),
        errors: Vec::new(),
        ..audit
    };
    assert!(clean.warnings().is_empty());
    let blind = Audit { sessions: None, ..clean };
    assert_eq!(blind.warnings(), [Warning::Unchecked], "a session check that cannot run is not a pass");
}

fn noise(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

#[test]
fn measures_artifacts_largest_first_without_nesting() {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("drawbar-wt-unit-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::create_dir_all(root.join("web/node_modules/a/node_modules")).unwrap();
    std::fs::write(root.join("target/debug/blob"), noise(256 * 1024)).unwrap();
    std::fs::write(root.join("web/node_modules/a/node_modules/b.js"), noise(32 * 1024)).unwrap();
    std::fs::write(root.join("README.md"), b"widgets\n").unwrap();
    std::fs::hard_link(root.join("target/debug/blob"), root.join("target/debug/blob2")).unwrap();
    let disk = Disk::measure(&root);
    let _ = std::fs::remove_dir_all(&root);
    let paths: Vec<&Path> = disk.artifacts.iter().map(|a| a.path.as_path()).collect();
    assert_eq!(paths, [Path::new("target"), Path::new("web/node_modules")]);
    assert!(disk.artifacts[0].bytes >= 256 * 1024 && disk.artifacts[0].bytes < 512 * 1024, "{disk:?}");
    assert!(disk.artifacts[1].bytes >= 32 * 1024, "{disk:?}");
    assert!(disk.bytes >= disk.artifacts[0].bytes + disk.artifacts[1].bytes);
    assert!(disk.complete);
}

#[test]
fn a_bare_repository_inside_is_foreign() {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("drawbar-wt-bare-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for dir in ["target/backup.git/objects", "target/backup.git/refs", "src/HEAD-notes", "docs/refs"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("target/backup.git/HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(root.join("docs/HEAD"), b"not a repository\n").unwrap();
    let disk = Disk::measure(&root);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(disk.foreign, [PathBuf::from("target/backup.git")]);
}

#[test]
fn control_characters_are_escaped_for_the_table() {
    assert_eq!(printable("/srv/acme/new\nline\t\u{1b}[31m"), "/srv/acme/new\\nline\\t\\u{1b}[31m");
    assert_eq!(printable("/srv/acme/café"), "/srv/acme/café");
}

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("drawbar-wt-{tag}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn script(root: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = root.join("git");
    let tmp = root.join("git.tmp");
    std::fs::write(&tmp, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, &path).unwrap();
    path
}

#[test]
fn a_git_with_a_deadline_returns_its_output_in_time() {
    let root = scratch("deadline-ok");
    let git = Git::new(script(&root, "echo out; echo err >&2; exit 1"));
    let soon = git.until(std::time::Instant::now() + std::time::Duration::from_secs(30));
    assert_eq!(soon.run(&root, &["x"], &[1]), Ok((1, b"out\n".to_vec())));
    assert_eq!(soon.read(&root, &["x"]), Err("git x: err".to_owned()));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_git_still_running_at_the_deadline_is_killed() {
    let root = scratch("deadline-kill");
    let git = Git::new(script(&root, "exec sleep 30"))
        .until(std::time::Instant::now() + std::time::Duration::from_millis(200));
    let started = std::time::Instant::now();
    assert_eq!(git.read(&root, &["status"]), Err(format!("git status: {OUT_OF_TIME}")));
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    assert!(git.expired());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn no_git_starts_after_the_deadline() {
    let root = scratch("deadline-past");
    let git = Git::new(script(&root, "touch \"$0.ran\"")).until(std::time::Instant::now());
    assert_eq!(git.read(&root, &["status"]), Err(format!("git status: {OUT_OF_TIME}")));
    assert!(!root.join("git.ran").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_size_walk_past_its_deadline_is_incomplete() {
    let root = scratch("deadline-walk");
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::write(root.join("target/debug/blob"), noise(64 * 1024)).unwrap();
    assert!(Disk::measure_until(&root, None).complete);
    let late = Disk::measure_until(&root, Some(std::time::Instant::now()));
    let _ = std::fs::remove_dir_all(&root);
    assert!(!late.complete);
    assert!(late.artifacts.is_empty(), "{late:?}");
}

#[test]
fn a_count_cut_short_by_the_deadline_is_unknown() {
    let root = scratch("deadline-count");
    let git = Git::new(script(&root, "exec sleep 30"))
        .until(std::time::Instant::now() + std::time::Duration::from_millis(200));
    assert_eq!(reclaim::count(&git, &[Root::named(root.clone())]), None);
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
fn gone_within(pid: &str, limit: std::time::Duration) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < limit {
        let state = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        if state.is_empty() || state.split(") ").nth(1).is_some_and(|rest| rest.starts_with('Z')) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

#[cfg(target_os = "linux")]
#[test]
fn a_timeout_kills_the_git_a_wrapper_started() {
    let root = scratch("deadline-wrapper");
    let pidfile = root.join("child.pid");
    let body = format!("sleep 30 &\necho $! > '{}'\nwait", pidfile.display());
    let git = Git::new(script(&root, &body)).until(std::time::Instant::now() + std::time::Duration::from_millis(300));
    assert_eq!(git.read(&root, &["status"]), Err(format!("git status: {OUT_OF_TIME}")));
    let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_owned();
    let _ = std::fs::remove_dir_all(&root);
    assert!(gone_within(&pid, std::time::Duration::from_secs(5)), "the wrapper's child {pid} still runs");
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_left_holding_the_output_is_killed_at_the_deadline() {
    let root = scratch("deadline-orphan");
    let pidfile = root.join("child.pid");
    let body = format!("sleep 30 &\necho $! > '{}'", pidfile.display());
    let git = Git::new(script(&root, &body)).until(std::time::Instant::now() + std::time::Duration::from_millis(300));
    let started = std::time::Instant::now();
    assert_eq!(git.read(&root, &["status"]), Err(format!("git status: {OUT_OF_TIME}")));
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_owned();
    let _ = std::fs::remove_dir_all(&root);
    assert!(gone_within(&pid, std::time::Duration::from_secs(5)), "the leftover {pid} still runs");
}

#[test]
fn a_size_walk_stops_at_its_deadline() {
    let root = scratch("deadline-stop");
    for i in 0..50 {
        std::fs::create_dir_all(root.join(format!("d{i}/target/x"))).unwrap();
    }
    let late = Disk::measure_until(&root, Some(std::time::Instant::now()));
    let _ = std::fs::remove_dir_all(&root);
    assert!(!late.complete);
    assert!(late.artifacts.is_empty(), "{late:?}");
}
