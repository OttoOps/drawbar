#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");

struct Sandbox {
    root: PathBuf,
    real_git: Option<PathBuf>,
}

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-gcd-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        Self { root, real_git: None }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn config(&self, body: &str) {
        let path = self.at("config/drawbar/config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn drawbar(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(DRAWBAR);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("XDG_CONFIG_HOME", self.at("config"))
            .arg("gc-daemons")
            .args(args)
            .stdin(Stdio::null());
        if let Some(git) = &self.real_git {
            cmd.env("DRAWBAR_REAL_GIT", git);
        }
        cmd.output().unwrap()
    }

    fn git(&self, repo: &Path, args: &[&str]) -> Output {
        let git = self.real_git.as_ref().unwrap();
        Command::new(git).args(args).current_dir(repo).env("HOME", self.at("home")).output().unwrap()
    }

    fn repo_with_daemon(&self, name: &str) -> PathBuf {
        let repo = self.at(name);
        fs::create_dir_all(&repo).unwrap();
        assert!(self.git(&repo, &["init", "-q"]).status.success());
        fs::write(repo.join("a.txt"), "a\n").unwrap();
        assert!(self.git(&repo, &["add", "a.txt"]).status.success());
        assert!(self.git(&repo, &["-c", "core.fsmonitor=true", "status", "--short"]).status.success());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.watching(&repo) {
            assert!(Instant::now() < deadline, "no fsmonitor--daemon started in {}", repo.display());
            std::thread::sleep(Duration::from_millis(50));
        }
        repo
    }

    fn watching(&self, repo: &Path) -> bool {
        String::from_utf8_lossy(&self.git(repo, &["fsmonitor--daemon", "status"]).stdout).contains("is watching")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if self.real_git.is_some() {
            for name in ["small", "big", "quiet", "busy"] {
                if self.at(name).is_dir() {
                    let _ = self.git(&self.at(name), &["fsmonitor--daemon", "stop"]);
                }
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn line_for<'a>(text: &'a str, path: &Path) -> &'a str {
    let needle = format!(" {}", path.display());
    let matches: Vec<&str> =
        text.lines().filter(|l| l.contains(&format!("{needle} ")) || l.contains(&format!("{needle}:"))).collect();
    assert_eq!(matches.len(), 1, "expected one line for {} in {text:?}", path.display());
    matches[0]
}

fn pid_of(line: &str) -> u32 {
    line.split(' ').next().unwrap().parse().unwrap()
}

fn is_daemon(pid: u32) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.windows(17).any(|w| w == b"fsmonitor--daemon"))
}

#[test]
fn help_and_bad_arguments() {
    let sb = Sandbox::new();
    let help = sb.drawbar(&["--help"]);
    assert!(help.status.success());
    assert!(stdout(&help).starts_with("Usage: drawbar gc-daemons [--dry-run] [<path>...]"), "{}", stdout(&help));
    let bad = sb.drawbar(&["--force"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown option '--force'"));
    let top = Command::new(DRAWBAR).arg("--help").output().unwrap();
    assert!(stdout(&top).contains("gc-daemons"));
}

#[test]
fn a_scope_with_no_daemons_lists_nothing() {
    let sb = Sandbox::new();
    let out = sb.drawbar(&[sb.root.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), "");
}

#[test]
fn an_ignored_config_file_stops_nothing_and_fails() {
    let sb = Sandbox::new();
    sb.config("[fsmonitor]\nmode = \"sometimes\"\n");
    let out = sb.drawbar(&[sb.root.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("drawbar: ignoring") && stderr.contains("stops nothing"), "{stderr}");
    assert_eq!(sb.drawbar(&["--dry-run", sb.root.to_str().unwrap()]).status.code(), Some(1));
}

/// Runs only with `DRAWBAR_TEST_REAL_GIT` set to a real git `>= 2.55` that supports
/// `fsmonitor--daemon`. Starts three daemons and checks that `gc-daemons` stops the orphaned and
/// below-threshold ones, by exact PID, and leaves the included one running.
#[test]
fn real_daemons_are_listed_then_stopped_by_verdict() {
    let Some(real) = std::env::var_os("DRAWBAR_TEST_REAL_GIT") else {
        eprintln!("skipped: DRAWBAR_TEST_REAL_GIT is unset");
        return;
    };
    let mut sb = Sandbox::new();
    sb.real_git = Some(PathBuf::from(real));
    let small = sb.repo_with_daemon("small");
    let big = sb.repo_with_daemon("big");
    let moved = sb.repo_with_daemon("moved");
    fs::rename(&moved, sb.at("moved-away")).unwrap();
    sb.config(&format!("[fsmonitor]\ninclude = [\"{}\"]\n", big.display()));
    let scope = sb.root.to_str().unwrap();

    let listed = sb.drawbar(&["--dry-run", scope]);
    assert!(listed.status.success(), "{}", String::from_utf8_lossy(&listed.stderr));
    let text = stdout(&listed);
    assert_eq!(text.lines().count(), 3, "{text}");
    let small_line = line_for(&text, &small);
    let expected = format!(" below-threshold {} (1 tracked files, under 3000): would stop", small.display());
    assert!(small_line.ends_with(&expected), "{small_line}");
    let gone = moved.join(".git");
    let orphan_line = line_for(&text, &gone);
    assert!(
        orphan_line.contains(" orphaned ") && orphan_line.ends_with("(git dir is gone): would stop"),
        "{orphan_line}"
    );
    let big_line = line_for(&text, &big);
    assert!(big_line.ends_with(&format!(" kept {}: left running", big.display())), "{big_line}");
    let (small_pid, orphan_pid, big_pid) = (pid_of(small_line), pid_of(orphan_line), pid_of(big_line));
    assert!(is_daemon(small_pid) && is_daemon(orphan_pid) && is_daemon(big_pid));

    let stopped = sb.drawbar(&[scope]);
    assert!(stopped.status.success(), "{}", String::from_utf8_lossy(&stopped.stderr));
    let text = stdout(&stopped);
    assert!(line_for(&text, &small).ends_with(": stopped"), "{text}");
    assert!(line_for(&text, &gone).ends_with(": stopped with SIGTERM"), "{text}");
    assert!(line_for(&text, &big).ends_with(": left running"), "{text}");
    assert!(!is_daemon(small_pid) && !is_daemon(orphan_pid), "{text}");
    assert!(is_daemon(big_pid) && sb.watching(&big));
    assert_eq!(sb.drawbar(&["--dry-run", scope]).stdout.len(), big_line.len() + 1);
}

const COOKIES: &str = "fsmonitor--daemon/cookies";

fn age(git_dir: &Path, by: Duration) {
    let then = SystemTime::now() - by;
    for path in [git_dir.to_path_buf(), git_dir.join("index"), git_dir.join("HEAD"), git_dir.join(COOKIES)] {
        fs::File::open(&path).unwrap().set_modified(then).unwrap();
    }
}

/// Runs only with `DRAWBAR_TEST_REAL_GIT` set to a real git `>= 2.55` that supports
/// `fsmonitor--daemon`. Ages two repositories' git dirs past `idle_hours`, then runs a read-only
/// `git --no-optional-locks status` in one of them. Checks that `gc-daemons` stops the other one's
/// daemon, keeps the daemon the read-only query reached, and that the next `git status` in the idle
/// repository starts a new daemon.
#[test]
fn an_idle_daemon_is_stopped_and_the_next_status_starts_another() {
    let Some(real) = std::env::var_os("DRAWBAR_TEST_REAL_GIT") else {
        eprintln!("skipped: DRAWBAR_TEST_REAL_GIT is unset");
        return;
    };
    let mut sb = Sandbox::new();
    sb.real_git = Some(PathBuf::from(real));
    let quiet = sb.repo_with_daemon("quiet");
    let busy = sb.repo_with_daemon("busy");
    sb.config("[fsmonitor]\nmode = \"always\"\nidle_hours = 2\n");
    age(&quiet.join(".git"), Duration::from_secs(3 * 3600 + 60));
    age(&busy.join(".git"), Duration::from_secs(3 * 3600 + 60));
    let read_only = ["--no-optional-locks", "-c", "core.fsmonitor=true", "status", "--short"];
    assert!(sb.git(&busy, &read_only).status.success());
    let scope = sb.root.to_str().unwrap();

    let stopped = sb.drawbar(&[scope]);
    assert!(stopped.status.success(), "{}", String::from_utf8_lossy(&stopped.stderr));
    let text = stdout(&stopped);
    assert_eq!(text.lines().count(), 2, "{text}");
    let quiet_line = line_for(&text, &quiet);
    let expected = format!(" idle {} (no git activity for 3h, idle_hours is 2): stopped", quiet.display());
    assert!(quiet_line.ends_with(&expected), "{quiet_line}");
    let busy_line = line_for(&text, &busy);
    assert!(busy_line.ends_with(&format!(" kept {}: left running", busy.display())), "{busy_line}");
    let (quiet_pid, busy_pid) = (pid_of(quiet_line), pid_of(busy_line));
    assert!(!is_daemon(quiet_pid) && !sb.watching(&quiet), "{text}");
    assert!(is_daemon(busy_pid) && sb.watching(&busy), "{text}");

    assert!(sb.git(&quiet, &["-c", "core.fsmonitor=true", "status", "--short"]).status.success());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !sb.watching(&quiet) {
        assert!(Instant::now() < deadline, "git status started no new daemon in {}", quiet.display());
        std::thread::sleep(Duration::from_millis(50));
    }
    let again = stdout(&sb.drawbar(&["--dry-run", scope]));
    let restarted = line_for(&again, &quiet);
    assert!(restarted.ends_with(&format!(" kept {}: left running", quiet.display())), "{again}");
    assert_ne!(pid_of(restarted), quiet_pid);
}
