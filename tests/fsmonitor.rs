use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use drawbar::config::Fsmonitor;
use drawbar::fsmonitor::{self, FLAGS};
use drawbar::resolve::GitVersion;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-fsm-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("home")).unwrap();
        symlink(DRAWBAR, dir.join("bin/git")).unwrap();
        Self(dir)
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn fake_git(&self, version: &str) -> PathBuf {
        let path = self.at(&format!("real-{version}/git"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'git version {version}'; exit 0; fi\nprintf '%s\\n' \"$@\"\n"
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn config(&self, body: &str) {
        let path = self.at("config/drawbar/config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn repo(&self, rel: &str, entries: u32) -> PathBuf {
        let root = self.at(rel);
        write_index(&root.join(".git/index"), entries);
        root
    }

    fn git(&self, real_git: &Path, cwd: &Path) -> Command {
        let mut cmd = Command::new(self.at("bin/git"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("XDG_CONFIG_HOME", self.at("config"))
            .env("DRAWBAR_REAL_GIT", real_git)
            .env("DRAWBAR_GC_AUTO_GUARD", "0")
            .current_dir(cwd)
            .stdin(Stdio::null());
        cmd
    }

    fn argv(&self, real_git: &Path, cwd: &Path, args: &[&str]) -> Vec<String> {
        let out = self.git(real_git, cwd).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_index(path: &Path, entries: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.extend_from_slice(&entries.to_be_bytes());
    bytes.extend_from_slice(&[0; 20]);
    fs::write(path, bytes).unwrap();
}

fn with_flags(args: &[&str]) -> Vec<String> {
    FLAGS.iter().chain(args).map(|s| (*s).to_owned()).collect()
}

fn plain(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn small_repo_gets_no_flags_and_large_repo_gets_them() {
    let sb = Sandbox::new();
    let git = sb.fake_git("2.56.0");
    let small = sb.repo("small", 2999);
    let large = sb.repo("large", 3000);
    assert_eq!(sb.argv(&git, &small, &["status"]), plain(&["status"]));
    assert_eq!(sb.argv(&git, &large, &["status", "--short"]), with_flags(&["status", "--short"]));
}

#[test]
fn config_threshold_and_include_apply() {
    let sb = Sandbox::new();
    let git = sb.fake_git("2.55.0");
    let small = sb.repo("src/small", 10);
    let other = sb.repo("src/other", 10);
    sb.config(&format!("[fsmonitor]\nmin_tracked_files = 50000\ninclude = [\"{}\"]\n", small.display()));
    assert_eq!(sb.argv(&git, &small, &["status"]), with_flags(&["status"]));
    assert_eq!(sb.argv(&git, &other, &["status"]), plain(&["status"]));
    sb.config(&format!("[fsmonitor]\ninclude = [\"{0}\"]\nexclude = [\"{0}\"]\n", small.display()));
    assert_eq!(sb.argv(&git, &small, &["status"]), plain(&["status"]));
}

#[test]
fn old_git_never_gets_the_flags() {
    let sb = Sandbox::new();
    let git = sb.fake_git("2.54.3");
    let large = sb.repo("large", 1_000_000);
    sb.config("[fsmonitor]\nmode = \"always\"\n");
    assert_eq!(sb.argv(&git, &large, &["status"]), plain(&["status"]));
}

#[test]
fn linked_worktree_uses_its_own_index() {
    let sb = Sandbox::new();
    let git = sb.fake_git("2.56.0");
    sb.repo("main", 1);
    let admin = sb.at("main/.git/worktrees/wt");
    write_index(&admin.join("index"), 40_000);
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    let wt = sb.at("wt");
    fs::create_dir_all(wt.join("src")).unwrap();
    fs::write(wt.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    assert_eq!(sb.argv(&git, &wt.join("src"), &["status"]), with_flags(&["status"]));
    assert_eq!(sb.argv(&git, &sb.at("main"), &["status"]), plain(&["status"]));
}

#[test]
fn outside_a_repo_and_caller_settings_get_no_flags() {
    let sb = Sandbox::new();
    let git = sb.fake_git("2.56.0");
    let large = sb.repo("large", 10_000);
    fs::create_dir_all(sb.at("plain")).unwrap();
    assert_eq!(sb.argv(&git, &sb.at("plain"), &["status"]), plain(&["status"]));
    let caller = ["-c", "core.fsmonitor=false", "status"];
    assert_eq!(sb.argv(&git, &large, &caller), plain(&caller));
    assert_eq!(sb.argv(&git, &sb.at("plain"), &["-C", "../large", "log"]), with_flags(&["-C", "../large", "log"]));
}

#[test]
fn a_fifo_config_warns_and_git_still_runs() {
    let sb = Sandbox::new();
    let git = sb.fake_git("2.56.0");
    let large = sb.repo("large", 10_000);
    let path = sb.at("config/drawbar/config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(Command::new("mkfifo").arg(&path).status().unwrap().success());
    let mut child = sb.git(&git, &large).arg("status").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the shim blocked on a FIFO config");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let out: Output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.lines().count(), 1, "{stderr:?}");
    assert!(stderr.contains("not a regular file"), "{stderr:?}");
    let argv: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect();
    assert_eq!(argv, with_flags(&["status"]));
}

/// Runs only with `DRAWBAR_TEST_REAL_GIT` set to a real git `>= 2.55` that supports
/// `fsmonitor--daemon`. Checks that a small repository starts no daemon and a qualifying one does.
#[test]
fn real_git_starts_a_daemon_only_when_the_repo_qualifies() {
    let Some(real) = std::env::var_os("DRAWBAR_TEST_REAL_GIT") else {
        eprintln!("skipped: DRAWBAR_TEST_REAL_GIT is unset");
        return;
    };
    let real = PathBuf::from(real);
    let sb = Sandbox::new();
    let repo = sb.at("repo");
    fs::create_dir_all(&repo).unwrap();
    let raw =
        |args: &[&str]| Command::new(&real).args(args).current_dir(&repo).env("HOME", sb.at("home")).output().unwrap();
    assert!(raw(&["init", "-q"]).status.success());
    fs::write(repo.join("a.txt"), "a\n").unwrap();
    assert!(raw(&["add", "a.txt"]).status.success());
    let watching = || String::from_utf8_lossy(&raw(&["fsmonitor--daemon", "status"]).stdout).contains("is watching");
    let status = |sb: &Sandbox| {
        let out = sb.git(&real, &repo).args(["status", "--short"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };

    status(&sb);
    assert!(!watching(), "a small repository started fsmonitor--daemon");

    sb.config("[fsmonitor]\nmin_tracked_files = 1\n");
    status(&sb);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !watching() {
        assert!(Instant::now() < deadline, "a qualifying repository started no fsmonitor--daemon");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = raw(&["fsmonitor--daemon", "stop"]);
    let config = fs::read_to_string(repo.join(".git/config")).unwrap();
    assert!(!config.contains("fsmonitor"), "core.fsmonitor was written to {config}");
}

/// Times the whole qualification check in a linked worktree; run with `--release --ignored`.
#[test]
#[ignore = "timing; run with cargo test --release -- --ignored --nocapture"]
fn qualification_costs_well_under_200_microseconds() {
    let sb = Sandbox::new();
    let admin = sb.at("main/.git/worktrees/wt");
    write_index(&sb.at("main/.git/index"), 50_000);
    write_index(&admin.join("index"), 50_000);
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    let wt = sb.at("wt");
    fs::create_dir_all(wt.join("a/b/c")).unwrap();
    fs::write(wt.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    let settings =
        Fsmonitor { include: vec![sb.at("elsewhere")], exclude: vec![sb.at("other")], ..Fsmonitor::default() };
    let args: Vec<OsString> = ["status", "--short"].iter().map(OsString::from).collect();
    let git = GitVersion::new(2, 56, 1);

    for (name, cwd) in [("standard repo", sb.at("main")), ("linked worktree, 3 dirs deep", wt.join("a/b/c"))] {
        let mut samples: Vec<Duration> = (0..2000)
            .map(|_| {
                let start = Instant::now();
                assert!(fsmonitor::qualifies(&settings, git, &args, Some(&cwd), |n| std::env::var_os(n)));
                start.elapsed()
            })
            .collect();
        samples.sort();
        let (median, p99) = (samples[samples.len() / 2], samples[samples.len() * 99 / 100]);
        eprintln!("{name}: median {median:?}, p99 {p99:?}");
        assert!(median < Duration::from_micros(200), "{name}: median {median:?}");
    }
}
