#![cfg(unix)]

mod fake_releases;

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{FlockOperation, flock};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const LOCK: &str = ".git/drawbar-lease.lock";
const STAMP: &str = ".git/drawbar-maintenance.stamp";
const REGISTRY: &str = "home/.local/state/drawbar/repositories";

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-mt-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).unwrap();
        fs::create_dir_all(dir.join("bin")).unwrap();
        for sub in ["", "home"] {
            fs::set_permissions(dir.join(sub), fs::Permissions::from_mode(0o755)).unwrap();
        }
        symlink(DRAWBAR, dir.join("bin/git")).unwrap();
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
            .env("GIT_CEILING_DIRECTORIES", &self.0)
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

    fn git(&self, dir: &Path, args: &[&str]) -> Output {
        let out = self.command("/usr/bin/git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        out
    }

    /// A repository with one commit and a linked worktree at `worktree`.
    fn repo_with_worktree(&self, rel: &str, worktree: &str) -> PathBuf {
        let repo = self.repo(rel);
        let ident = ["-c", "user.name=Acme", "-c", "user.email=acme@example.com"];
        self.git(&repo, &[&ident[..], &["commit", "-q", "--allow-empty", "-m", "start"]].concat());
        self.git(&repo, &["worktree", "add", "-q", "-b", "side", self.at(worktree).to_str().unwrap()]);
        repo
    }

    /// `git` through the shim, from `dir`.
    fn shim(&self, dir: &Path, args: &[&str]) -> Output {
        let mut cmd = self.command(self.at("bin/git").to_str().unwrap());
        let out = cmd.env("DRAWBAR_REAL_GIT", "/usr/bin/git").current_dir(dir).args(args).output().unwrap();
        assert!(out.status.success(), "shim {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        out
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

#[test]
fn check_updates_caches_the_latest_release_at_most_once_a_day() {
    let sandbox = Sandbox::new();
    let releases = fake_releases::FakeReleases::start();
    releases.release("99.0.0", &[&fake_releases::host_target()], std::path::Path::new(DRAWBAR));
    releases.set_latest("v99.0.0");
    let run = || {
        let mut cmd = sandbox.command(DRAWBAR);
        cmd.env("DRAWBAR_RELEASES_URL", releases.base()).arg("maintenance");
        cmd
    };

    let out = run().arg("--check-updates").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout(&out).ends_with("drawbar: the latest drawbar release is 99.0.0\n"), "{}", stdout(&out));
    let cache = fs::read_to_string(sandbox.at("cache/drawbar/releases.json")).unwrap();
    assert!(cache.contains("\"latest\":\"99.0.0\""), "{cache}");
    let requests = releases.requests().len();

    let out = run().arg("--check-updates").output().unwrap();
    assert_eq!(stdout(&out), "drawbar: no repositories are registered for maintenance\n");
    run().output().unwrap();
    assert_eq!(releases.requests().len(), requests);
}

#[test]
fn a_failed_release_lookup_is_not_retried_within_the_day() {
    let sandbox = Sandbox::new();
    let releases = fake_releases::FakeReleases::start();
    for _ in 0..2 {
        let out = sandbox
            .command(DRAWBAR)
            .env("DRAWBAR_RELEASES_URL", releases.base())
            .args(["maintenance", "--check-updates"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    assert_eq!(releases.requests(), ["HEAD /latest"]);
}

#[test]
fn a_failed_release_lookup_does_not_fail_maintenance() {
    let sandbox = Sandbox::new();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let out = sandbox
        .command(DRAWBAR)
        .env("DRAWBAR_RELEASES_URL", format!("http://127.0.0.1:{port}"))
        .args(["maintenance", "--check-updates"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(
        stdout(&out).contains("drawbar: skipped the release lookup: cannot look up the latest release"),
        "{}",
        stdout(&out)
    );
    let cache = fs::read_to_string(sandbox.at("cache/drawbar/releases.json")).unwrap();
    assert!(!cache.contains("latest"), "{cache}");
}

fn maintained(repos: &[&PathBuf]) -> String {
    repos.iter().map(|repo| format!("drawbar: maintained {}\n", repo.display())).collect()
}

#[test]
fn a_leased_repository_with_worktrees_is_maintained_once_without_registering() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    fs::create_dir_all(sandbox.at("widgets-side/src")).unwrap();
    sandbox.shim(&sandbox.at("widgets-side/src"), &["pack-refs"]);
    sandbox.shim(&widgets, &["prune"]);

    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), maintained(&[&widgets]));
    let git_registry =
        sandbox.command("/usr/bin/git").args(["config", "--global", "--get-all", "maintenance.repo"]).output().unwrap();
    assert!(git_registry.stdout.is_empty());
}

#[test]
fn a_relative_registry_entry_is_taken_from_home_wherever_maintenance_runs() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo("home/widgets");
    sandbox.register("widgets");

    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), maintained(&[&widgets]));
}

#[test]
fn a_registered_subdirectory_stamps_its_enclosing_repository() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo("widgets");
    fs::create_dir_all(widgets.join("docs")).unwrap();
    sandbox.register(widgets.join("docs").to_str().unwrap());

    let out = sandbox.command(DRAWBAR).env("GIT_CEILING_DIRECTORIES", &widgets).arg("maintenance").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), maintained(&[&widgets.join("docs")]));
    assert!(widgets.join(STAMP).is_file());
}

#[test]
fn a_finished_run_stamps_the_repository_and_never_follows_a_link_at_the_stamp() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo("widgets");
    let gadgets = sandbox.repo("gadgets");
    let outside = sandbox.at("outside");
    fs::write(&outside, "keep").unwrap();
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    File::options().write(true).open(&outside).unwrap().set_modified(old).unwrap();
    symlink(&outside, gadgets.join(STAMP)).unwrap();
    let before = std::time::SystemTime::now() - std::time::Duration::from_secs(1);

    let out = sandbox.maintenance(&[widgets.to_str().unwrap(), gadgets.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stamped = fs::symlink_metadata(widgets.join(STAMP)).unwrap();
    assert!(stamped.is_file() && stamped.modified().unwrap() >= before);
    assert!(stdout(&out).starts_with(&format!(
        "drawbar: maintained {}\ndrawbar: maintained {}, but cannot record it in drawbar-maintenance.stamp: ",
        widgets.display(),
        gadgets.display()
    )));
    assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
    assert_eq!(fs::metadata(&outside).unwrap().modified().unwrap(), old);
}

#[test]
fn a_leased_bare_repository_with_worktrees_is_maintained_in_its_own_directory() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    let bare = sandbox.at("widgets.git");
    let out = sandbox.command("/usr/bin/git").args(["clone", "-q", "--bare"]).arg(&widgets).arg(&bare).output();
    assert!(out.unwrap().status.success());
    sandbox.git(&bare, &["worktree", "add", "-q", sandbox.at("bare-side").to_str().unwrap(), "side"]);
    sandbox.shim(&sandbox.at("bare-side"), &["pack-refs"]);

    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), maintained(&[&bare]));
}

#[test]
fn neither_a_repository_without_worktrees_nor_an_unleased_call_is_maintained() {
    let sandbox = Sandbox::new();
    let plain = sandbox.repo("plain");
    sandbox.shim(&plain, &["pack-refs"]);
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    sandbox.shim(&widgets, &["status", "--porcelain"]);

    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), "drawbar: no repositories are registered for maintenance\n");
}

#[test]
fn maintenance_prunes_stale_worktrees_and_skips_removed_repositories() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    let gadgets = sandbox.repo_with_worktree("gadgets", "gadgets-side");
    sandbox.shim(&widgets, &["pack-refs"]);
    sandbox.shim(&gadgets, &["pack-refs"]);
    fs::remove_dir_all(sandbox.at("widgets-side")).unwrap();
    fs::remove_dir_all(&gadgets).unwrap();
    assert!(widgets.join(".git/worktrees/widgets-side").is_dir());

    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), maintained(&[&widgets]));
    assert!(!widgets.join(".git/worktrees").exists());
}

#[test]
fn leased_repositories_are_maintained_with_worktree_roots_set_and_each_once() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    let gadgets = sandbox.repo("gadgets");
    let gizmos = sandbox.repo("home/gizmos");
    sandbox.shim(&widgets, &["pack-refs"]);
    sandbox.register(gadgets.to_str().unwrap());
    sandbox.register(gizmos.to_str().unwrap());
    let config = sandbox.at("home/.config/drawbar/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[worktree]\nroots = [\"~/gizmos\"]\n").unwrap();

    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), maintained(&[&gadgets, &gizmos, &widgets]));
}

#[test]
fn a_registry_other_users_could_change_fails_the_run_but_not_the_other_repositories() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    let gadgets = sandbox.repo("gadgets");
    sandbox.shim(&widgets, &["pack-refs"]);
    sandbox.register(gadgets.to_str().unwrap());
    fs::set_permissions(sandbox.at(REGISTRY), fs::Permissions::from_mode(0o777)).unwrap();

    let out = sandbox.maintenance(&[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("is not a directory only this user can open"), "{stderr}");
    assert_eq!(stdout(&out), maintained(&[&gadgets]));
}

#[test]
fn a_leased_repository_replaced_while_maintenance_waits_is_skipped() {
    let sandbox = Sandbox::new();
    let gadgets = sandbox.repo("gadgets");
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    sandbox.shim(&widgets, &["pack-refs"]);
    sandbox.register(gadgets.to_str().unwrap());
    let held = hold(&gadgets.join(LOCK));

    let run = sandbox
        .command(DRAWBAR)
        .env("DRAWBAR_LEASE_WAIT", "60")
        .arg("maintenance")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    fs::remove_dir_all(&widgets).unwrap();
    fs::remove_dir_all(sandbox.at("widgets-side")).unwrap();
    sandbox.repo_with_worktree("widgets", "widgets-other");
    drop(held);

    let out = run.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        stdout(&out),
        format!(
            "drawbar: maintained {}\ndrawbar: skipped {}: replaced since the shim leased in it\n",
            gadgets.display(),
            widgets.display()
        )
    );
    assert!(!widgets.join(LOCK).exists());
}

#[test]
fn an_unreadable_source_fails_the_run_but_not_the_others() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    sandbox.shim(&widgets, &["pack-refs"]);
    sandbox.register("~drawbar-no-such-user/gadgets");
    let config = sandbox.at("home/.config/drawbar/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[worktree\n").unwrap();

    let out = sandbox.maintenance(&[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("drawbar: cannot read maintenance.repo"), "{stderr}");
    assert!(stderr.contains(&format!("drawbar: ignoring {}", config.display())), "{stderr}");
    assert_eq!(stdout(&out), maintained(&[&widgets]));
}

#[test]
fn a_repository_named_through_a_link_and_leased_is_maintained_once() {
    let sandbox = Sandbox::new();
    let widgets = sandbox.repo_with_worktree("widgets", "widgets-side");
    sandbox.shim(&widgets, &["pack-refs"]);
    let link = sandbox.at("widgets-link");
    symlink(&widgets, &link).unwrap();
    sandbox.register(link.to_str().unwrap());

    let out = sandbox.maintenance(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), maintained(&[&link]));
}
