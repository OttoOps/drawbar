#![cfg(unix)]

use std::fs::{self, File, OpenOptions};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{FlockOperation, flock};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const LOCK: &str = ".git/drawbar-lease.lock";

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-mt-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).unwrap();
        Self(dir)
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_CONFIG_HOME", self.at("home/.config"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&self.0)
            .stdin(Stdio::null());
        cmd
    }

    fn repo(&self, rel: &str) -> PathBuf {
        let path = self.at(rel);
        let out = self.command("/usr/bin/git").arg("init").arg("-q").arg(&path).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        path
    }

    fn register(&self, value: &str) {
        let out = self
            .command("/usr/bin/git")
            .args(["config", "--global", "--add", "maintenance.repo", value])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    fn maintenance(&self, args: &[&str]) -> Output {
        self.command(DRAWBAR).arg("maintenance").args(args).output().unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hold(path: &PathBuf) -> File {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).unwrap();
    flock(&file, FlockOperation::NonBlockingLockExclusive).unwrap();
    file
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn runs_each_registered_repository_through_the_shim_lease() {
    let sandbox = Sandbox::new();
    let acme = sandbox.repo("acme");
    let widgets = sandbox.repo("home/widgets");
    sandbox.register(acme.to_str().unwrap());
    sandbox.register("~/widgets");
    sandbox.register(acme.to_str().unwrap());

    let out = sandbox.command(DRAWBAR).env("GIT_DIR", acme.join(".git")).arg("maintenance").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    assert_eq!(text.matches(&format!("maintained {}\n", acme.display())).count(), 1, "{text}");
    assert!(text.contains(&format!("maintained {}\n", widgets.display())), "{text}");
    for repo in [&acme, &widgets] {
        assert!(repo.join(LOCK).is_file(), "{} ran without the lease", repo.display());
    }
}

#[test]
fn a_held_lease_fails_that_repository_and_the_rest_still_run() {
    let sandbox = Sandbox::new();
    let acme = sandbox.repo("acme");
    let widgets = sandbox.repo("widgets");
    sandbox.register(acme.to_str().unwrap());
    sandbox.register(widgets.to_str().unwrap());
    let _held = hold(&acme.join(LOCK));

    let out = sandbox.command(DRAWBAR).env("DRAWBAR_LEASE_WAIT", "1").arg("maintenance").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(&format!("maintenance failed in {}", acme.display())), "{err}");
    assert!(err.contains("exit status: 75"), "{err}");
    assert!(stdout(&out).contains(&format!("maintained {}", widgets.display())), "{}", stdout(&out));
}

#[test]
fn paths_on_the_command_line_replace_the_registry() {
    let sandbox = Sandbox::new();
    let acme = sandbox.repo("acme");
    let widgets = sandbox.repo("widgets");
    sandbox.register(acme.to_str().unwrap());

    let out = sandbox.maintenance(&["--", "widgets"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), format!("drawbar: maintained {}\n", widgets.display()));
    assert!(!acme.join(LOCK).exists());
}

#[test]
fn a_missing_repository_is_skipped() {
    let sandbox = Sandbox::new();
    let gone = sandbox.at("gone");
    sandbox.register(gone.to_str().unwrap());
    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), format!("drawbar: skipped {}: not a directory\n", gone.display()));
}

#[test]
fn an_empty_registry_succeeds() {
    let sandbox = Sandbox::new();
    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), "drawbar: no repositories are registered for maintenance\n");
}

#[test]
fn bad_arguments_exit_two_and_help_exits_zero() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.maintenance(&["--frobnicate"]).status.code(), Some(2));
    let help = sandbox.maintenance(&["--help"]);
    assert!(help.status.success());
    assert!(stdout(&help).starts_with("Usage: drawbar maintenance"));
}
