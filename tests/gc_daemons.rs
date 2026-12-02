#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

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
            for name in ["small", "big"] {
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
