use super::*;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-fsmonitor-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn repo(&self, rel: &str, entries: u32) -> PathBuf {
        let root = self.at(rel);
        write_index(&root.join(".git/index"), entries);
        root
    }

    fn worktree(&self, main: &str, rel: &str, entries: u32) -> PathBuf {
        let admin = self.at(main).join(".git/worktrees/wt");
        let root = self.at(rel);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        write_index(&admin.join("index"), entries);
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        root
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn header(signature: &[u8; 4], version: u32, entries: u32) -> [u8; INDEX_HEADER_LEN] {
    let mut out = [0; INDEX_HEADER_LEN];
    out[..4].copy_from_slice(signature);
    out[4..8].copy_from_slice(&version.to_be_bytes());
    out[8..].copy_from_slice(&entries.to_be_bytes());
    out
}

fn write_index(path: &Path, entries: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = header(b"DIRC", 2, entries).to_vec();
    bytes.extend_from_slice(&[0; 20]);
    fs::write(path, bytes).unwrap();
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

fn settings(mode: FsmonitorMode, min: u64) -> Fsmonitor {
    Fsmonitor { mode, min_tracked_files: min, ..Fsmonitor::default() }
}

const NEW: GitVersion = GitVersion::new(2, 56, 1);
const NO_ENV: fn(&str) -> Option<OsString> = |_| None;

fn decide(settings: &Fsmonitor, cwd: &Path, argv: &[&str]) -> bool {
    qualifies(settings, NEW, &args(argv), Some(cwd), NO_ENV)
}

#[test]
fn parses_valid_headers_only() {
    assert_eq!(parse_header(&header(b"DIRC", 2, 3000)), Some(3000));
    assert_eq!(parse_header(&header(b"DIRC", 4, u32::MAX)), Some(u32::MAX));
    assert_eq!(parse_header(&header(b"DIRX", 2, 1)), None);
    assert_eq!(parse_header(&header(b"DIRC", 1, 1)), None);
    assert_eq!(parse_header(&header(b"DIRC", 5, 1)), None);
}

#[test]
fn entry_count_fails_open_on_missing_short_or_odd_files() {
    let dir = TempDir::new();
    assert_eq!(entry_count(&dir.at("missing")), None);
    fs::write(dir.at("short"), b"DIRC\0\0\0\x02").unwrap();
    assert_eq!(entry_count(&dir.at("short")), None);
    assert_eq!(entry_count(&dir.0), None);
    assert!(std::process::Command::new("mkfifo").arg(dir.at("fifo")).status().unwrap().success());
    assert_eq!(entry_count(&dir.at("fifo")), None);
    write_index(&dir.at("index"), 42);
    assert_eq!(entry_count(&dir.at("index")), Some(42));
}

#[test]
fn auto_mode_uses_the_threshold() {
    let dir = TempDir::new();
    let small = dir.repo("small", 2999);
    let large = dir.repo("large", 3000);
    let auto = Fsmonitor::default();
    assert!(!decide(&auto, &small, &["status"]));
    assert!(decide(&auto, &large, &["status"]));
    assert!(decide(&auto, &large.join("deep/below"), &["status"]));
}

#[test]
fn never_and_always_modes() {
    let dir = TempDir::new();
    let small = dir.repo("small", 1);
    let large = dir.repo("large", 100_000);
    assert!(!decide(&settings(FsmonitorMode::Never, 0), &large, &["status"]));
    assert!(decide(&settings(FsmonitorMode::Always, u64::MAX), &small, &["status"]));
}

#[test]
fn old_git_never_gets_the_flags() {
    let dir = TempDir::new();
    let large = dir.repo("large", 100_000);
    let always = settings(FsmonitorMode::Always, 0);
    let argv = args(&["status"]);
    assert!(!qualifies(&always, GitVersion::new(2, 54, 9), &argv, Some(&large), NO_ENV));
    assert!(qualifies(&always, GitVersion::new(2, 55, 0), &argv, Some(&large), NO_ENV));
}

#[test]
fn no_repo_or_a_bad_index_means_no_flags() {
    let dir = TempDir::new();
    let always = settings(FsmonitorMode::Always, 0);
    fs::create_dir_all(dir.at("plain")).unwrap();
    assert!(!qualifies(&always, NEW, &args(&["status"]), None, NO_ENV));
    fs::create_dir_all(dir.at("fresh/.git")).unwrap();
    assert!(!decide(&always, &dir.at("fresh"), &["status"]));
    fs::create_dir_all(dir.at("bad/.git")).unwrap();
    fs::write(dir.at("bad/.git/index"), b"not an index").unwrap();
    assert!(!decide(&always, &dir.at("bad"), &["status"]));
    fs::create_dir_all(dir.at("broken")).unwrap();
    fs::write(dir.at("broken/.git"), "nonsense\n").unwrap();
    assert!(!decide(&always, &dir.at("broken"), &["status"]));
}

#[test]
fn finds_a_linked_worktree_index() {
    let dir = TempDir::new();
    dir.repo("main", 1);
    let wt = dir.worktree("main", "wt", 5000);
    let repo = Repo::find(&Globals::default(), &wt.join("src"), NO_ENV).unwrap();
    assert_eq!(repo.work_tree, wt);
    assert_eq!(repo.index, dir.at("main/.git/worktrees/wt/index"));
    assert_eq!(repo.main_work_tree(), Some(dir.at("main")));
    assert!(decide(&Fsmonitor::default(), &wt, &["status"]));
    assert!(!decide(&Fsmonitor::default(), &dir.at("main"), &["status"]));
}

#[test]
fn relative_gitdir_files_resolve_against_their_directory() {
    let dir = TempDir::new();
    write_index(&dir.at("store/wt/index"), 9000);
    fs::create_dir_all(dir.at("wt")).unwrap();
    fs::write(dir.at("wt/.git"), "gitdir: ../store/wt").unwrap();
    let repo = Repo::find(&Globals::default(), &dir.at("wt"), NO_ENV).unwrap();
    assert_eq!(repo.index, dir.at("store/wt/index"));
}

#[test]
fn include_opts_in_and_exclude_wins() {
    let dir = TempDir::new();
    let small = dir.repo("src/small", 10);
    let large = dir.repo("src/large", 10_000);
    let mut s = Fsmonitor { include: vec![small.clone()], ..Fsmonitor::default() };
    assert!(decide(&s, &small, &["status"]));
    s.include = vec![dir.at("src")];
    assert!(decide(&s, &small, &["status"]));
    s.exclude = vec![small.clone()];
    assert!(!decide(&s, &small, &["status"]));
    s.include.clear();
    s.exclude = vec![dir.at("src/")];
    assert!(!decide(&s, &large, &["status"]));
    s.mode = FsmonitorMode::Always;
    assert!(!decide(&s, &large, &["status"]));
    s.exclude = vec![dir.at("src/lar")];
    assert!(decide(&s, &large, &["status"]));
}

#[test]
fn judge_names_the_rule_that_decided() {
    let dir = TempDir::new();
    let small = dir.repo("src/small", 10);
    let find = |path: &Path| Repo::find(&Globals::default(), path, NO_ENV).unwrap();
    let small = find(&small);
    assert_eq!(judge(&Fsmonitor::default(), &small), Judgment::BelowThreshold { count: 10 });
    assert_eq!(judge(&settings(FsmonitorMode::Never, 0), &small), Judgment::Never);
    assert_eq!(judge(&settings(FsmonitorMode::Always, u64::MAX), &small), Judgment::Qualifies);
    let excluded = Fsmonitor { exclude: vec![dir.at("src")], include: vec![dir.at("src")], ..Fsmonitor::default() };
    assert_eq!(judge(&excluded, &small), Judgment::Excluded);
    fs::create_dir_all(dir.at("fresh/.git")).unwrap();
    assert_eq!(judge(&settings(FsmonitorMode::Always, 0), &find(&dir.at("fresh"))), Judgment::NoIndex);
}

#[test]
fn entries_covering_the_main_tree_cover_its_worktrees() {
    let dir = TempDir::new();
    dir.repo("main", 1);
    let wt = dir.worktree("main", "elsewhere/wt", 10);
    let include = Fsmonitor { include: vec![dir.at("main")], ..Fsmonitor::default() };
    assert!(decide(&include, &wt, &["status"]));
    let exclude = Fsmonitor { exclude: vec![dir.at("main")], ..settings(FsmonitorMode::Always, 0) };
    assert!(!decide(&exclude, &wt, &["status"]));
}

#[test]
fn honors_dash_c_paths() {
    let dir = TempDir::new();
    let large = dir.repo("a/large", 10_000);
    let auto = Fsmonitor::default();
    let outside = dir.at("a");
    assert!(!decide(&auto, &outside, &["status"]));
    assert!(decide(&auto, &outside, &["-C", "large", "status"]));
    assert!(decide(&auto, &dir.0, &["-C", "a", "-C", "", "-C", "large/../large", "status"]));
    assert!(decide(&auto, &dir.0, &["-C", large.to_str().unwrap(), "status"]));
    assert!(!decide(&auto, &large, &["-C", "..", "status"]));
    assert!(!decide(&auto, &outside, &["status", "-C", "large"]));
    assert!(!decide(&auto, &outside, &["-C", "missing", "status"]));
}

#[test]
fn dash_c_through_a_symlink_matches_the_physical_path() {
    let dir = TempDir::new();
    let large = dir.repo("real/large", 10_000);
    std::os::unix::fs::symlink(dir.at("real"), dir.at("link")).unwrap();
    let excluded = Fsmonitor { exclude: vec![large], ..Fsmonitor::default() };
    assert!(!decide(&excluded, &dir.0, &["-C", "link/large", "status"]));
    assert!(decide(&Fsmonitor::default(), &dir.0, &["-C", "link/large", "status"]));
}

#[test]
fn honors_git_dir_work_tree_and_index_file() {
    let dir = TempDir::new();
    write_index(&dir.at("store/index"), 10_000);
    write_index(&dir.at("store/small-index"), 1);
    fs::create_dir_all(dir.at("tree")).unwrap();
    let auto = Fsmonitor::default();
    let tree = dir.at("tree");
    let store = dir.at("store");
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| OsString::from(v))
    };
    let argv = args(&["--git-dir", "../store", "status"]);
    assert!(qualifies(&auto, NEW, &argv, Some(&tree), NO_ENV));
    let argv = args(&["--git-dir=../store", "status"]);
    assert!(qualifies(&auto, NEW, &argv, Some(&tree), NO_ENV));
    let st = args(&["status"]);
    assert!(qualifies(&auto, NEW, &st, Some(&tree), env(&[("GIT_DIR", "../store")])));
    let small = env(&[("GIT_DIR", "../store"), ("GIT_INDEX_FILE", "../store/small-index")]);
    assert!(!qualifies(&auto, NEW, &st, Some(&tree), small));
    assert!(!qualifies(&auto, NEW, &st, Some(&tree), env(&[("GIT_DIR", "")])));
    let excluded = Fsmonitor { exclude: vec![tree.clone()], ..Fsmonitor::default() };
    assert!(!qualifies(&excluded, NEW, &args(&["--git-dir", "../store", "status"]), Some(&tree), NO_ENV));
    let wt = args(&["--git-dir", "../store", "--work-tree", "/elsewhere", "status"]);
    assert!(qualifies(&excluded, NEW, &wt, Some(&tree), NO_ENV));
    assert!(!qualifies(&auto, NEW, &args(&["--bare", "status"]), Some(&store), NO_ENV));
}

#[test]
fn a_relative_index_file_resolves_against_the_working_tree() {
    let dir = TempDir::new();
    let root = dir.repo("repo", 1);
    write_index(&root.join("big-index"), 10_000);
    write_index(&root.join("sub/big-index"), 1);
    let env = |name: &str| (name == "GIT_INDEX_FILE").then(|| "big-index".into());
    assert!(qualifies(&Fsmonitor::default(), NEW, &args(&["status"]), Some(&root.join("sub")), env));
}

#[test]
fn an_explicit_git_dir_may_be_a_gitfile() {
    let dir = TempDir::new();
    dir.repo("main", 1);
    let wt = dir.worktree("main", "wt", 10_000);
    let env = |name: &str| (name == "GIT_DIR").then(|| ".git".into());
    assert!(qualifies(&Fsmonitor::default(), NEW, &args(&["status"]), Some(&wt), env));
    assert!(decide(&Fsmonitor::default(), &wt, &["--git-dir=.git", "status"]));
}

#[test]
fn caller_settings_for_fsmonitor_win() {
    let dir = TempDir::new();
    let large = dir.repo("large", 10_000);
    let auto = Fsmonitor::default();
    assert!(!decide(&auto, &large, &["-c", "core.fsmonitor=false", "status"]));
    assert!(!decide(&auto, &large, &["-c", "Core.FSMonitor", "status"]));
    assert!(!decide(&auto, &large, &["--config-env=core.fsmonitor=HOOK", "status"]));
    assert!(!decide(&auto, &large, &["--config-env", "core.fsmonitor=HOOK", "status"]));
    assert!(decide(&auto, &large, &["-c", "core.fsmonitorhookversion=2", "status"]));
    assert!(decide(&auto, &large, &["-c", "core.untrackedCache=false", "status"]));
    assert!(decide(&auto, &large, &["commit", "-c", "core.fsmonitor=false"]));

    let st = args(&["status"]);
    let params = |value: &'static str| move |name: &str| (name == "GIT_CONFIG_PARAMETERS").then(|| value.into());
    assert!(!qualifies(&auto, NEW, &st, Some(&large), params("'core.fsmonitor'='false'")));
    assert!(!qualifies(&auto, NEW, &st, Some(&large), params("'user.name'='x' 'CORE.fsmonitor=true'")));
    assert!(qualifies(&auto, NEW, &st, Some(&large), params("'core.fsmonitorhookversion'='2'")));
    let keyed = |name: &str| match name {
        "GIT_CONFIG_COUNT" => Some("2".into()),
        "GIT_CONFIG_KEY_0" => Some("user.name".into()),
        "GIT_CONFIG_KEY_1" => Some("core.FSMonitor".into()),
        _ => None,
    };
    assert!(!qualifies(&auto, NEW, &st, Some(&large), keyed));
    let huge = |name: &str| (name == "GIT_CONFIG_COUNT").then(|| "4294967295".into());
    let start = std::time::Instant::now();
    assert!(qualifies(&auto, NEW, &st, Some(&large), huge));
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn inject_prepends_the_flags_and_keeps_the_callers_args() {
    let dir = TempDir::new();
    let large = dir.repo("large", 10_000);
    let small = dir.repo("small", 1);
    let auto = Fsmonitor::default();
    let caller = args(&["-c", "core.untrackedCache=false", "status", "--short"]);
    let out = inject_with(&auto, NEW, caller.clone(), Some(&large), NO_ENV);
    assert_eq!(out[..4], args(&FLAGS)[..]);
    assert_eq!(out[4..], caller[..]);
    assert_eq!(inject_with(&auto, NEW, caller.clone(), Some(&small), NO_ENV), caller);
}

#[test]
fn normalize_is_lexical() {
    assert_eq!(normalize(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
    assert_eq!(normalize(Path::new("/../a")), PathBuf::from("/a"));
    assert_eq!(normalize(Path::new("../a")), PathBuf::from("../a"));
}

#[test]
fn decision_names_the_rule_that_settles_it() {
    let tmp = TempDir::new();
    let big = tmp.repo("big", 5000);
    let small = tmp.repo("small", 10);
    let auto = settings(FsmonitorMode::Auto, 3000);
    let why = |s: &Fsmonitor, git, argv: &[&str], cwd: &Path| super::decide(s, git, &args(argv), Some(cwd), NO_ENV);
    let old = GitVersion::new(2, 54, 9);
    assert_eq!(why(&settings(FsmonitorMode::Never, 0), old, &[], &big), Decision::Never);
    assert_eq!(why(&auto, old, &[], &big), Decision::OldGit);
    assert_eq!(why(&auto, NEW, &["--bare", "status"], &big), Decision::Bare);
    assert_eq!(why(&auto, NEW, &["-c", "core.fsmonitor=false", "status"], &big), Decision::CallerSets);
    assert_eq!(why(&auto, NEW, &[], &tmp.at("")), Decision::NoRepo);
    assert_eq!(why(&auto, NEW, &[], &small), Decision::Judged(Judgment::BelowThreshold { count: 10 }));
    assert_eq!(why(&auto, NEW, &[], &big), Decision::Judged(Judgment::Qualifies));
    let env_sets = |name: &str| (name == "GIT_CONFIG_PARAMETERS").then(|| OsString::from("'core.fsmonitor'='true'"));
    assert_eq!(super::decide(&auto, NEW, &[], Some(&big), env_sets), Decision::CallerSets);
}
