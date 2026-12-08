use super::*;
use crate::config::FsmonitorMode;
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;
use std::sync::atomic::{AtomicU64, Ordering};

const UID: u32 = 1000;
const DAEMON: &[&str] = &["/opt/acme/libexec/git-core/git", "fsmonitor--daemon", "run", "--detach", "--ipc-threads=8"];

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-gcd-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("proc")).unwrap();
        Self(dir)
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn proc(&self) -> Proc {
        Proc::new(self.at("proc"), UID)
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
        fs::create_dir_all(&admin).unwrap();
        fs::write(root.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("gitdir"), format!("{}\n", root.join(".git").display())).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        write_index(&admin.join("index"), entries);
        root
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn kernel_dev(user: u64) -> u64 {
    let major = ((user >> 8) & 0xfff) | ((user >> 32) & !0xfff);
    let minor = (user & 0xff) | ((user >> 12) & !0xff);
    (major << 20) | minor
}

fn write_index(path: &Path, entries: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.extend_from_slice(&entries.to_be_bytes());
    bytes.extend_from_slice(&[0; 20]);
    fs::write(path, bytes).unwrap();
}

#[derive(Clone)]
struct Fake<'a> {
    uid: u32,
    argv: &'a [&'a str],
    start: u64,
    socket: Option<&'a Path>,
    root: Option<&'a Path>,
    env: &'a [(&'a str, &'a Path)],
}

impl Default for Fake<'_> {
    fn default() -> Self {
        Self { uid: UID, argv: DAEMON, start: 4242, socket: None, root: None, env: &[] }
    }
}

impl TempDir {
    fn process(&self, pid: u32, fake: &Fake<'_>) {
        let dir = self.at(&format!("proc/{pid}"));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["fd", "fdinfo", "net"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let uid = fake.uid;
        fs::write(dir.join("status"), format!("Name:\tgit\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n")).unwrap();
        fs::write(dir.join("cmdline"), fake.argv.iter().map(|a| format!("{a}\0")).collect::<String>()).unwrap();
        let fields: Vec<String> = (3..=21).map(|n| n.to_string()).collect();
        fs::write(dir.join("stat"), format!("{pid} (git (x) y) {} {} 0 0\n", fields.join(" "), fake.start)).unwrap();
        symlink("/dev/null", dir.join("fd/0")).unwrap();
        symlink("socket:[700]", dir.join("fd/4")).unwrap();
        symlink("socket:[701]", dir.join("fd/5")).unwrap();
        let mut unix = "Num       RefCount Protocol Flags    Type St Inode Path\n".to_owned();
        unix.push_str("0000000000000000: 00000003 00000000 00000000 0001 03   700\n");
        unix.push_str("0000000000000000: 00000002 00000000 00010000 0001 01  9999 /elsewhere/fsmonitor--daemon.ipc\n");
        if let Some(socket) = fake.socket {
            unix.push_str(&format!(
                "0000000000000000: 00000002 00000000 00010000 0001 01   701 {}\n",
                socket.display()
            ));
        }
        fs::write(dir.join("net/unix"), unix).unwrap();
        if let Some(root) = fake.root {
            symlink("anon_inode:inotify", dir.join("fd/3")).unwrap();
            let id = FileId::of_dir(root).unwrap();
            let info = format!(
                "pos:\t0\nflags:\t04000\ninotify wd:2 ino:1 sdev:1 mask:fc6\ninotify wd:1 ino:{:x} sdev:{:x} mask:fc6 ignored_mask:0\n",
                id.ino,
                kernel_dev(id.dev)
            );
            fs::write(dir.join("fdinfo/3"), info).unwrap();
        }
        let env: String = fake.env.iter().map(|(k, v)| format!("{k}={}\0", v.display())).collect();
        fs::write(dir.join("environ"), format!("HOME=/home/acme\0{env}GIT_PREFIX=\0")).unwrap();
    }
}

fn ipc(git_dir: &Path) -> PathBuf {
    git_dir.join(IPC_NAME)
}

fn place_of(dir: &TempDir, fake: &Fake<'_>) -> Place {
    dir.process(1, fake);
    locate(&dir.proc().daemon(1).unwrap())
}

fn verdict_of(dir: &TempDir, settings: &Fsmonitor, fake: &Fake<'_>) -> Verdict {
    classify(settings, &place_of(dir, fake), SystemTime::now())
}

#[test]
fn parses_proc_fields() {
    assert_eq!(start_time(b"7 (a) b) c) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 99 20"), Some(99));
    assert_eq!(start_time(b"7 (a) S 1"), None);
    assert!(owner_matches(b"Name:\tgit\nUid:\t1000\t1000\t1000\t1000\n", 1000));
    assert!(!owner_matches(b"Uid:\t1000\t0\t1000\t1000\n", 1000));
    assert!(!owner_matches(b"Name:\tgit\n", 1000));
    assert!(is_daemon(b"/usr/lib/git-core/git\0fsmonitor--daemon\0run\0--detach\0"));
    assert!(!is_daemon(b"git\0fsmonitor--daemon\0start\0"));
    assert!(!is_daemon(b"vim\0fsmonitor--daemon\0run\0"));
    assert!(!is_daemon(b"git\0log\0--all\0--\0fsmonitor--daemon\0run\0"));
    assert!(is_daemon(b"git\0-C\0/src/widgets\0-c\0core.fsmonitor=true\0fsmonitor--daemon\0run\0"));
    assert!(!is_daemon(b"git\0-C\0fsmonitor--daemon\0run\0"));
    assert!(!is_daemon(b""));
    let table = b"Num RefCount Protocol Flags Type St Inode Path\n\
        0000000000000000: 00000002 00000000 00010000 0001 01    12 /a b/.git/fsmonitor--daemon.ipc\n\
        0000000000000000: 00000002 00000000 00010000 0001 01 13 fsmonitor--daemon.ipc\n\
        0000000000000000: 00000002 00000000 00010000 0001 01 14 @fsmonitor--daemon.ipc\n\
        0000000000000000: 00000002 00000000 00010000 0001 01 15 /x/other.sock\n";
    assert_eq!(listening_socket(table, &[12]), Some(PathBuf::from("/a b/.git/fsmonitor--daemon.ipc")));
    assert_eq!(listening_socket(table, &[13]), Some(PathBuf::from(IPC_NAME)));
    assert_eq!(listening_socket(table, &[14, 15, 16]), None);
    let info = b"pos:\t0\ninotify wd:11 ino:5 sdev:1 mask:0\ninotify wd:1 ino:47c453 sdev:800030 mask:fc6\n";
    assert_eq!(root_watch(info), Some(FileId { dev: 0x830, ino: 0x47_c453 }));
    assert_eq!(user_dev(0x80_0030), 0x830);
    assert_eq!(user_dev((259 << 20) | 0x1_2345), 0x1231_0345);
    assert_eq!(kernel_dev(0x1231_0345), (259 << 20) | 0x1_2345);
    assert_eq!(root_watch(b"pos:\t0\n"), None);
    let env = environ(b"PWD=/w\0GIT_DIR=\0GIT_WORK_TREE=.\0HOME=/h\0junk\0");
    assert_eq!(env, [("PWD".to_owned(), OsString::from("/w")), ("GIT_WORK_TREE".to_owned(), OsString::from("."))]);
}

#[test]
fn lists_only_the_users_daemons_in_pid_order() {
    let dir = TempDir::new();
    let repo = dir.repo("repo", 1);
    let socket = ipc(&repo.join(".git"));
    let ours = Fake { socket: Some(&socket), root: Some(&repo), ..Fake::default() };
    dir.process(30, &ours);
    dir.process(7, &Fake { start: 1, ..Fake::default() });
    dir.process(8, &Fake { uid: 0, ..ours.clone() });
    dir.process(9, &Fake { argv: &["git", "status"], ..ours.clone() });
    fs::create_dir_all(dir.at("proc/self")).unwrap();
    fs::write(dir.at("proc/stat"), "cpu 0\n").unwrap();
    let daemons = dir.proc().daemons().unwrap();
    assert_eq!(daemons.iter().map(|d| d.pid).collect::<Vec<_>>(), [7, 30]);
    let daemon = &daemons[1];
    assert_eq!((daemon.start, daemon.socket.as_deref()), (4242, Some(socket.as_path())));
    assert_eq!(daemon.root, Some(FileId::of_dir(&repo).unwrap()));
    assert_eq!((daemons[0].socket.as_ref(), daemons[0].root), (None, None));
}

#[test]
fn the_shims_rules_decide_for_live_repositories() {
    let dir = TempDir::new();
    let small = dir.repo("src/small", 10);
    let large = dir.repo("src/large", 5000);
    let socket = ipc(&small.join(".git"));
    let fake = Fake { socket: Some(&socket), root: Some(&small), ..Fake::default() };
    let auto = Fsmonitor::default();
    assert_eq!(verdict_of(&dir, &auto, &fake), Verdict::BelowThreshold { count: 10, min: 3000 });
    let include = Fsmonitor { include: vec![dir.at("src")], ..Fsmonitor::default() };
    assert_eq!(verdict_of(&dir, &include, &fake), Verdict::Kept);
    let exclude = Fsmonitor { exclude: vec![small.clone()], ..include };
    assert_eq!(verdict_of(&dir, &exclude, &fake), Verdict::Excluded { by_mode: false });
    let never = Fsmonitor { mode: FsmonitorMode::Never, ..Fsmonitor::default() };
    assert_eq!(verdict_of(&dir, &never, &fake), Verdict::Excluded { by_mode: true });
    let large_socket = ipc(&large.join(".git"));
    let large_fake = Fake { socket: Some(&large_socket), root: Some(&large), ..Fake::default() };
    assert_eq!(verdict_of(&dir, &auto, &large_fake), Verdict::Kept);
    fs::remove_file(large.join(".git/index")).unwrap();
    assert_eq!(verdict_of(&dir, &auto, &large_fake), Verdict::Kept);
}

#[test]
fn linked_worktrees_resolve_through_their_admin_dir() {
    let dir = TempDir::new();
    dir.repo("main", 9000);
    let wt = dir.worktree("main", "wt", 12);
    let admin = dir.at("main/.git/worktrees/wt");
    let socket = ipc(&admin);
    let fake = Fake { socket: Some(&socket), root: Some(&wt), ..Fake::default() };
    let Place::Repo(repo) = place_of(&dir, &fake) else { panic!("not found") };
    assert_eq!((repo.work_tree, repo.git_dir, repo.index), (wt.clone(), admin.clone(), admin.join("index")));
    let main_listed = Fsmonitor { exclude: vec![dir.at("main")], ..Fsmonitor::default() };
    assert_eq!(verdict_of(&dir, &main_listed, &fake), Verdict::Excluded { by_mode: false });
}

#[test]
fn orphans_are_daemons_whose_repository_is_gone() {
    let dir = TempDir::new();
    let moved = dir.repo("moved", 10);
    let socket = ipc(&dir.at("was-here/.git"));
    let fake = Fake { socket: Some(&socket), root: Some(&moved), ..Fake::default() };
    assert_eq!(place_of(&dir, &fake), Place::Gone { path: dir.at("was-here/.git"), why: Gone::GitDir });

    dir.repo("main", 10);
    let wt = dir.worktree("main", "wt", 10);
    let admin_socket = ipc(&dir.at("main/.git/worktrees/wt"));
    let wt_fake = Fake { socket: Some(&admin_socket), root: Some(&moved), ..Fake::default() };
    fs::remove_dir_all(&wt).unwrap();
    assert_eq!(place_of(&dir, &wt_fake), Place::Gone { path: wt.clone(), why: Gone::WorkTree });

    let replaced = dir.repo("replaced", 10);
    let replaced_socket = ipc(&replaced.join(".git"));
    let replaced_fake = Fake { socket: Some(&replaced_socket), root: Some(&moved), ..Fake::default() };
    assert_eq!(place_of(&dir, &replaced_fake), Place::Gone { path: replaced.clone(), why: Gone::Replaced });
    assert_eq!(verdict_of(&dir, &Fsmonitor::default(), &replaced_fake), Verdict::Orphaned(Gone::Replaced));
}

#[test]
fn a_relative_socket_falls_back_to_the_environment() {
    let dir = TempDir::new();
    dir.repo("main", 10);
    let wt = dir.worktree("main", "wt", 10);
    let admin = dir.at("main/.git/worktrees/wt");
    let bare = PathBuf::from(IPC_NAME);
    let main = dir.at("main");
    let src = wt.join("src");
    fs::create_dir_all(&src).unwrap();

    let by_git_dir =
        Fake { socket: Some(&bare), root: Some(&wt), env: &[("GIT_DIR", &admin), ("PWD", &main)], ..Fake::default() };
    assert!(matches!(place_of(&dir, &by_git_dir), Place::Repo(repo) if repo.work_tree == wt));
    let no_watch = Fake { root: None, ..by_git_dir.clone() };
    assert_eq!(place_of(&dir, &no_watch), Place::Unknown);
    let elsewhere = Fake { root: Some(&main), ..by_git_dir.clone() };
    assert_eq!(place_of(&dir, &elsewhere), Place::Unknown);
    let stale = dir.at("main/.git/worktrees/stale");
    let stale_env = Fake { env: &[("GIT_DIR", &stale)], ..by_git_dir.clone() };
    assert_eq!(place_of(&dir, &stale_env), Place::Unknown);

    let by_pwd = Fake { socket: Some(&bare), root: Some(&wt), env: &[("PWD", &src)], ..Fake::default() };
    assert!(
        matches!(place_of(&dir, &by_pwd), Place::Repo(repo) if repo.git_dir == admin && repo.index == admin.join("index"))
    );

    let wrong_pwd = Fake { env: &[("PWD", &main)], ..by_pwd.clone() };
    assert_eq!(place_of(&dir, &wrong_pwd), Place::Unknown);
    let no_root = Fake { root: None, ..by_pwd.clone() };
    assert_eq!(place_of(&dir, &no_root), Place::Unknown);
    assert_eq!(classify(&Fsmonitor::default(), &Place::Unknown, SystemTime::now()), Verdict::Unknown);
    assert!(!Verdict::Unknown.stops() && !Verdict::Kept.stops());
}

#[test]
fn a_separate_git_dir_needs_an_absolute_work_tree_that_matches() {
    let dir = TempDir::new();
    write_index(&dir.at("store/repo.git/index"), 10);
    let work = dir.at("work");
    fs::create_dir_all(&work).unwrap();
    let other = dir.at("other");
    fs::create_dir_all(&other).unwrap();
    let socket = ipc(&dir.at("store/repo.git"));
    let fake = Fake { socket: Some(&socket), root: Some(&work), env: &[("GIT_WORK_TREE", &work)], ..Fake::default() };
    assert!(matches!(place_of(&dir, &fake), Place::Repo(repo) if repo.work_tree == work));
    let mismatch = Fake { root: Some(&other), ..fake.clone() };
    assert_eq!(place_of(&dir, &mismatch), Place::Unknown);
    let no_work_tree = Fake { env: &[], ..fake };
    assert_eq!(place_of(&dir, &no_work_tree), Place::Unknown);
}

#[test]
fn a_reused_pid_is_not_the_same_daemon() {
    let dir = TempDir::new();
    dir.process(5, &Fake::default());
    let daemon = dir.proc().daemon(5).unwrap();
    assert!(dir.proc().is_same(&daemon));
    dir.process(5, &Fake { start: 9999, ..Fake::default() });
    assert!(!dir.proc().is_same(&daemon));
    dir.process(5, &Fake { argv: &["sleep", "60"], ..Fake::default() });
    assert!(!dir.proc().is_same(&daemon));
    fs::remove_dir_all(dir.at("proc/5")).unwrap();
    assert!(!dir.proc().is_same(&daemon));
}

#[test]
fn terminate_signals_only_a_pid_that_still_names_the_daemon() {
    let dir = TempDir::new();
    let mut child = Command::new("sleep").arg("60").spawn().unwrap();
    dir.process(child.id(), &Fake::default());
    let daemon = dir.proc().daemon(child.id()).unwrap();

    dir.process(child.id(), &Fake { start: 1, ..Fake::default() });
    assert!(!terminate(&dir.proc(), &daemon).unwrap());
    assert!(child.try_wait().unwrap().is_none(), "a reused PID was signaled");
    let outcome = stop(&dir.proc(), None, &daemon, &Place::Unknown);
    assert_eq!(outcome, Outcome::AlreadyGone);
    assert!(child.try_wait().unwrap().is_none());

    dir.process(child.id(), &Fake::default());
    assert!(terminate(&dir.proc(), &daemon).unwrap());
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
}

#[test]
fn options_parse_flags_and_scope_paths() {
    let parse = |args: &[&str]| Options::parse(args.iter().map(OsString::from));
    assert_eq!(parse(&[]).unwrap(), Options::default());
    let opts = parse(&["-n", "/a/b/../c", "--", "--odd"]).unwrap();
    let cwd = std::env::current_dir().unwrap();
    assert_eq!((opts.dry_run, opts.paths), (true, vec![PathBuf::from("/a/c"), cwd.join("--odd")]));
    assert!(parse(&["--help"]).unwrap().help);
    assert_eq!(parse(&["--force"]).unwrap_err(), "unknown option '--force'");
    assert!(parse(&[""]).is_err());

    let scoped = parse(&["/src"]).unwrap();
    let repo =
        |tree: &str| Place::Repo(Repo { work_tree: tree.into(), git_dir: "/g".into(), index: "/g/index".into() });
    assert!(scoped.covers(&repo("/src/widgets")));
    assert!(scoped.covers(&Place::Gone { path: "/src/old/.git".into(), why: Gone::GitDir }));
    assert!(!scoped.covers(&repo("/srcs/widgets")));
    assert!(!scoped.covers(&Place::Unknown));
    assert!(Options::default().covers(&Place::Unknown));
}

#[test]
fn lines_name_pid_verdict_path_detail_and_outcome() {
    let repo = Place::Repo(Repo { work_tree: "/src/w\nx".into(), git_dir: "/g".into(), index: "/g/index".into() });
    let below = Verdict::BelowThreshold { count: 12, min: 3000 };
    assert_eq!(
        line(7, &repo, below, &Outcome::Stopped),
        "7 below-threshold /src/w\\nx (12 tracked files, under 3000): stopped"
    );
    assert_eq!(line(8, &repo, Verdict::Kept, &Outcome::LeftRunning), "8 kept /src/w\\nx: left running");
    let gone = Place::Gone { path: "/old/.git".into(), why: Gone::GitDir };
    assert_eq!(
        line(9, &gone, Verdict::Orphaned(Gone::GitDir), &Outcome::Signaled),
        "9 orphaned /old/.git (git dir is gone): stopped with SIGTERM"
    );
    assert_eq!(
        line(10, &Place::Unknown, Verdict::Unknown, &Outcome::LeftRunning),
        "10 unknown - (cannot tell which repository it serves): left running"
    );
    let failed = Outcome::Failed("still running 5s after SIGTERM".to_owned());
    assert_eq!(
        line(11, &repo, Verdict::Excluded { by_mode: true }, &failed),
        "11 excluded /src/w\\nx (fsmonitor.mode is never): not stopped: still running 5s after SIGTERM"
    );
}

#[test]
fn an_explicit_work_tree_that_the_daemon_watches_wins() {
    let dir = TempDir::new();
    let a = dir.repo("a", 10);
    let b = dir.at("b");
    fs::create_dir_all(&b).unwrap();
    let socket = ipc(&a.join(".git"));
    let fake = Fake { socket: Some(&socket), root: Some(&b), env: &[("GIT_WORK_TREE", &b)], ..Fake::default() };
    assert!(
        matches!(place_of(&dir, &fake), Place::Repo(repo) if repo.work_tree == b && repo.git_dir == a.join(".git"))
    );
    let include = Fsmonitor { include: vec![b.clone()], ..Fsmonitor::default() };
    assert_eq!(verdict_of(&dir, &include, &fake), Verdict::Kept);
}

#[test]
fn a_device_only_mismatch_matches_except_on_a_subvolume_root() {
    let stat = |dev, ino| FileId { dev, ino };
    assert_eq!(stat(0x830, 1234).matches(stat(0x830, 1234)), Some(true));
    assert_eq!(stat(0x830, 1234).matches(stat(0x830, 99)), Some(false));
    assert_eq!(stat(0x2d, 1234).matches(stat(0x830, 99)), Some(false));
    assert_eq!(stat(0x2d, 1234).matches(stat(0x830, 1234)), Some(true));
    assert_eq!(stat(0x2d, BTRFS_SUBVOLUME_ROOT_INO).matches(stat(0x830, BTRFS_SUBVOLUME_ROOT_INO)), None);
    assert_eq!(stat(0x830, BTRFS_SUBVOLUME_ROOT_INO).matches(stat(0x830, BTRFS_SUBVOLUME_ROOT_INO)), Some(true));

    let dir = TempDir::new();
    let repo = dir.repo("repo", 10);
    let socket = ipc(&repo.join(".git"));
    let live = Fake { socket: Some(&socket), root: Some(&repo), ..Fake::default() };
    dir.process(1, &live);
    let mut daemon = dir.proc().daemon(1).unwrap();
    daemon.root = daemon.root.map(|root| FileId { dev: root.dev ^ 1, ..root });
    assert!(matches!(locate(&daemon), Place::Repo(found) if found.work_tree == repo));
}

const HOUR: Duration = Duration::from_secs(3600);

fn set_mtime(path: &Path, at: SystemTime) {
    fs::File::open(path).unwrap().set_modified(at).unwrap();
}

#[test]
fn a_qualifying_daemon_with_no_git_activity_for_idle_hours_is_idle() {
    let dir = TempDir::new();
    let large = dir.repo("large", 5000);
    let git_dir = large.join(".git");
    let socket = ipc(&git_dir);
    let fake = Fake { socket: Some(&socket), root: Some(&large), ..Fake::default() };
    let place = place_of(&dir, &fake);
    let last = last_activity(&git_dir).unwrap();
    let auto = Fsmonitor::default();
    assert_eq!(classify(&auto, &place, last + 11 * HOUR + Duration::from_secs(3599)), Verdict::Kept);
    assert_eq!(classify(&auto, &place, last + 12 * HOUR), Verdict::Idle { hours: 12, limit: 12 });
    assert_eq!(classify(&auto, &place, last + 40 * HOUR), Verdict::Idle { hours: 40, limit: 12 });
    assert_eq!(classify(&auto, &place, last - HOUR), Verdict::Kept);
    let never_idle = Fsmonitor { idle_hours: 0, ..Fsmonitor::default() };
    assert_eq!(classify(&never_idle, &place, last + 1000 * HOUR), Verdict::Kept);
    let excluded = Fsmonitor { exclude: vec![large.clone()], ..Fsmonitor::default() };
    assert_eq!(classify(&excluded, &place, last + 40 * HOUR), Verdict::Excluded { by_mode: false });
    assert!(Verdict::Idle { hours: 12, limit: 12 }.stops());
}

#[test]
fn git_activity_is_the_newest_of_the_git_dir_its_index_head_and_cookie_dir() {
    let dir = TempDir::new();
    let repo = dir.repo("repo", 5000);
    let git_dir = repo.join(".git");
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(git_dir.join(COOKIE_DIR)).unwrap();
    let base = SystemTime::UNIX_EPOCH + 1_000_000 * HOUR;
    for path in [&git_dir, &git_dir.join("index"), &git_dir.join("HEAD"), &git_dir.join(COOKIE_DIR)] {
        set_mtime(path, base);
    }
    assert_eq!(last_activity(&git_dir), Some(base));
    set_mtime(&git_dir.join(COOKIE_DIR), base + HOUR);
    assert_eq!(last_activity(&git_dir), Some(base + HOUR));
    set_mtime(&git_dir.join("HEAD"), base + 2 * HOUR);
    assert_eq!(last_activity(&git_dir), Some(base + 2 * HOUR));
    set_mtime(&git_dir.join("index"), base + 3 * HOUR);
    assert_eq!(last_activity(&git_dir), Some(base + 3 * HOUR));
    set_mtime(&git_dir, base + 5 * HOUR);
    assert_eq!(last_activity(&git_dir), Some(base + 5 * HOUR));
    assert_eq!(last_activity(&dir.at("missing/.git")), None);
}

#[test]
fn a_linked_worktree_is_idle_by_its_own_admin_dir() {
    let dir = TempDir::new();
    dir.repo("main", 9000);
    let wt = dir.worktree("main", "wt", 9000);
    let admin = dir.at("main/.git/worktrees/wt");
    let socket = ipc(&admin);
    let fake = Fake { socket: Some(&socket), root: Some(&wt), ..Fake::default() };
    let place = place_of(&dir, &fake);
    let base = SystemTime::UNIX_EPOCH + 1_000_000 * HOUR;
    for path in [&admin, &admin.join("index")] {
        set_mtime(path, base);
    }
    set_mtime(&dir.at("main/.git"), base + 20 * HOUR);
    assert_eq!(classify(&Fsmonitor::default(), &place, base + 21 * HOUR), Verdict::Idle { hours: 21, limit: 12 });
}

#[test]
fn an_idle_line_names_the_quiet_hours_and_the_limit() {
    let repo = Place::Repo(Repo { work_tree: "/src/w".into(), git_dir: "/src/w/.git".into(), index: "/i".into() });
    assert_eq!(
        line(7, &repo, Verdict::Idle { hours: 30, limit: 12 }, &Outcome::Stopped),
        "7 idle /src/w (no git activity for 30h, idle_hours is 12): stopped"
    );
}
