#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use rustix::fs::{FlockOperation, flock};
use serde_json::Value;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const SYSTEM_GIT: &str = "/usr/bin/git";

struct Sandbox {
    root: PathBuf,
    path: String,
}

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-dr-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("work")).unwrap();
        let path = format!("{}:/usr/bin:/bin", root.join("home/.local/bin").display());
        Self { root, path }
    }

    fn healthy() -> Self {
        let sb = Self::new();
        sb.install_layout();
        sb.gitconfig("[init]\n\tdefaultRefFormat = files\n");
        sb
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn home(&self, rel: &str) -> PathBuf {
        self.root.join("home").join(rel)
    }

    fn install_layout(&self) {
        let binary = self.home(".local/opt/drawbar/drawbar");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::create_dir_all(self.home(".local/bin")).unwrap();
        fs::copy(DRAWBAR, &binary).unwrap();
        for name in ["git", "drawbar"] {
            symlink(&binary, self.home(".local/bin").join(name)).unwrap();
        }
    }

    fn gitconfig(&self, body: &str) -> PathBuf {
        let path = self.home(".gitconfig");
        fs::write(&path, body).unwrap();
        path
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", &self.path)
            .env("HOME", self.at("home"))
            .env("XDG_CONFIG_HOME", self.home(".config"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("DRAWBAR_REAL_GIT", SYSTEM_GIT)
            .current_dir(self.at("work"))
            .stdin(Stdio::null());
        cmd
    }

    fn git(&self, args: &[&str]) {
        let out = self.command(SYSTEM_GIT).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn registered_repo(&self, rel: &str) -> PathBuf {
        let path = self.at(rel);
        self.git(&["init", "-q", path.to_str().unwrap()]);
        self.git(&["config", "--global", "--add", "maintenance.repo", path.to_str().unwrap()]);
        path
    }

    fn doctor(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut cmd = self.command(DRAWBAR);
        cmd.arg("doctor").args(args);
        for (key, value) in env {
            cmd.env(key, value);
        }
        cmd.output().unwrap()
    }

    fn report(&self, env: &[(&str, &str)]) -> (Option<i32>, Value, String) {
        let json = self.doctor(&["--json"], env);
        assert!(json.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&json.stderr));
        let report: Value = serde_json::from_slice(&json.stdout).expect("doctor --json prints one JSON object");
        let text = self.doctor(&[], env);
        assert_eq!(text.status.code(), json.status.code());
        (json.status.code(), report, String::from_utf8(text.stdout).unwrap())
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn checks<'a>(report: &'a Value, id: &str) -> Vec<&'a Value> {
    report["checks"].as_array().unwrap().iter().filter(|c| c["id"] == id).collect()
}

fn check<'a>(report: &'a Value, id: &str) -> &'a Value {
    let found = checks(report, id);
    assert_eq!(found.len(), 1, "expected one {id} check in {report:#}");
    found[0]
}

fn assert_problem(sb: &Sandbox, env: &[(&str, &str)], id: &str, level: &str, fix: &str) -> Value {
    let (code, report, text) = sb.report(env);
    assert_eq!(code, Some(1), "{text}");
    assert_eq!(report["healthy"], false);
    let found = checks(&report, id);
    let problem = found.iter().find(|c| c["level"] == level).unwrap_or_else(|| panic!("no {level} {id} in:\n{text}"));
    let fix_line = problem["fix"].as_str().unwrap();
    assert!(fix_line.contains(fix), "fix {fix_line:?} lacks {fix:?}");
    assert!(text.contains(&format!("\n      fix: {fix_line}\n")), "{text}");
    (*problem).clone()
}

#[test]
fn a_healthy_install_passes_every_check_and_exits_zero() {
    let sb = Sandbox::healthy();
    let repo = sb.registered_repo("src/widgets");
    fs::write(repo.join(".git/drawbar-lease.lock"), "").unwrap();

    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(report["healthy"], true);
    assert_eq!(report["counts"]["warn"], 0);
    assert_eq!(report["counts"]["fail"], 0);
    assert_eq!(report["counts"]["skip"], 0);
    for id in [
        "install.binary",
        "install.git",
        "install.drawbar",
        "install.real-git",
        "install.config",
        "path.order",
        "path.git",
        "gitconfig.ref-format",
        "gitconfig.fsmonitor",
        "repos.relative-worktrees",
        "repos.lease-lock",
    ] {
        assert_eq!(check(&report, id)["level"], "ok", "{id} in:\n{text}");
    }
    assert_eq!(check(&report, "repos.lease-lock")["message"], "the lease is free in 1 of 1 configured repositories");
    assert!(text.contains("\nhealthy: 11 checks passed\n"), "{text}");
    assert!(!text.contains("fix:"), "{text}");
}

#[test]
fn a_missing_install_fails_with_the_install_command() {
    let sb = Sandbox::new();
    sb.gitconfig("[init]\n\tdefaultRefFormat = files\n");
    assert_problem(&sb, &[], "install.git", "fail", "run `drawbar install`");
    assert_problem(&sb, &[], "install.binary", "fail", "run `drawbar install`");
    let path_git = assert_problem(&sb, &[], "path.git", "fail", "run `drawbar install`");
    assert!(path_git["message"].as_str().unwrap().contains("git on PATH is /usr/bin/git"));
}

#[test]
fn a_foreign_git_entry_fails_with_the_force_flag() {
    let sb = Sandbox::healthy();
    let git = sb.home(".local/bin/git");
    fs::remove_file(&git).unwrap();
    fs::write(&git, "#!/bin/sh\nexec /usr/bin/git \"$@\"\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    assert_problem(&sb, &[], "install.git", "fail", "drawbar install --force");
    assert_problem(&sb, &[], "path.git", "fail", "drawbar install --force");
}

#[test]
fn usr_bin_ahead_of_local_bin_fails_the_path_order() {
    let mut sb = Sandbox::healthy();
    sb.path = format!("/usr/bin:/bin:{}", sb.home(".local/bin").display());
    let order = assert_problem(&sb, &[], "path.order", "fail", "export PATH=\"$HOME/.local/bin:$PATH\"");
    assert!(order["message"].as_str().unwrap().starts_with("/usr/bin comes before"));
    let git = assert_problem(&sb, &[], "path.git", "fail", "ahead of /usr/bin on PATH");
    assert!(git["message"].as_str().unwrap().contains("/usr/bin/git, not the drawbar shim"));
}

#[test]
fn local_bin_missing_from_path_fails_the_path_order() {
    let mut sb = Sandbox::healthy();
    sb.path = "/usr/bin:/bin".to_owned();
    let order = assert_problem(&sb, &[], "path.order", "fail", "export PATH=");
    assert!(order["message"].as_str().unwrap().ends_with("is not on PATH"));
}

#[test]
fn an_unset_or_wrong_ref_format_is_reported() {
    let sb = Sandbox::healthy();
    sb.gitconfig("[user]\n\tname = Acme\n");
    let unset =
        assert_problem(&sb, &[], "gitconfig.ref-format", "warn", "git config --global init.defaultRefFormat files");
    assert!(unset["message"].as_str().unwrap().contains("not set"));

    let config = sb.gitconfig("[init]\n\tdefaultRefFormat = reftable\n");
    let fix = format!("git config --file {} init.defaultRefFormat files", config.display());
    let wrong = assert_problem(&sb, &[], "gitconfig.ref-format", "fail", &fix);
    assert!(wrong["message"].as_str().unwrap().contains(&format!("reftable in {}", config.display())));

    sb.gitconfig("[init]\n\tdefaultRefFormat = files\n");
    let env = assert_problem(
        &sb,
        &[("GIT_DEFAULT_REF_FORMAT", "reftable")],
        "gitconfig.ref-format",
        "fail",
        "unset GIT_DEFAULT_REF_FORMAT",
    );
    assert!(env["message"].as_str().unwrap().starts_with("GIT_DEFAULT_REF_FORMAT=reftable"));
}

#[test]
fn core_fsmonitor_in_shared_config_warns_with_the_file_to_fix() {
    let sb = Sandbox::healthy();
    let included = sb.home("shared.gitconfig");
    fs::write(&included, "[core]\n\tfsmonitor = true\n").unwrap();
    sb.gitconfig(&format!("[init]\n\tdefaultRefFormat = files\n[include]\n\tpath = {}\n", included.display()));
    let warn = assert_problem(
        &sb,
        &[],
        "gitconfig.fsmonitor",
        "warn",
        &format!("git config --file {} --unset-all core.fsmonitor", included.display()),
    );
    assert!(warn["message"].as_str().unwrap().starts_with("core.fsmonitor=true in "));

    fs::write(&included, "[core]\n\tfsmonitor\n").unwrap();
    let valueless = assert_problem(&sb, &[], "gitconfig.fsmonitor", "warn", "--unset-all core.fsmonitor");
    assert!(valueless["message"].as_str().unwrap().starts_with("core.fsmonitor=true in "));

    fs::write(&included, "[core]\n\tfsmonitor = false\n").unwrap();
    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(check(&report, "gitconfig.fsmonitor")["level"], "ok");
}

#[test]
fn a_malformed_git_config_fails() {
    let sb = Sandbox::healthy();
    sb.gitconfig("[init\n");
    let fail = assert_problem(&sb, &[], "install.real-git", "fail", "correct the git config file that the error names");
    let message = fail["message"].as_str().unwrap();
    assert!(message.starts_with("git cannot read its config"), "{message}");
    assert!(message.contains(&sb.home(".gitconfig").display().to_string()), "{message}");
}

#[test]
fn a_git_in_the_working_directory_through_an_empty_path_entry_fails() {
    let mut sb = Sandbox::healthy();
    sb.path = format!(":{}:/usr/bin:/bin", sb.home(".local/bin").display());
    let git = sb.at("work/git");
    fs::write(&git, "#!/bin/sh\nexec /usr/bin/git \"$@\"\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let fail = assert_problem(&sb, &[], "path.git", "fail", "ahead of . on PATH");
    assert!(fail["message"].as_str().unwrap().starts_with("git on PATH is ./git"), "{fail}");
}

#[test]
fn relative_worktrees_warn_when_an_older_git_is_on_path() {
    let mut sb = Sandbox::healthy();
    let repo = sb.registered_repo("src/widgets");
    let config = repo.join(".git/config");
    sb.git(&["config", "--file", config.to_str().unwrap(), "core.repositoryformatversion", "1"]);
    sb.git(&["config", "--file", config.to_str().unwrap(), "extensions.relativeWorktrees", "false"]);
    let old = sb.at("old/git");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "#!/bin/sh\necho 'git version 2.40.1'\n").unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
    sb.path = format!("{}:{}:/usr/bin:/bin", sb.home(".local/bin").display(), old.parent().unwrap().display());

    let warn = assert_problem(&sb, &[], "repos.relative-worktrees", "warn", "worktree repair --no-relative-paths");
    let message = warn["message"].as_str().unwrap();
    assert!(message.starts_with(&format!("{} sets extensions.relativeWorktrees", repo.display())), "{message}");
    assert!(message.contains(&format!("{} (git 2.40.1)", old.display())), "{message}");
}

#[test]
fn a_lease_held_past_the_wait_warns_and_one_within_it_passes() {
    let sb = Sandbox::healthy();
    let repo = sb.registered_repo("src/widgets");
    let lock = repo.join(".git/drawbar-lease.lock");
    let held = File::create(&lock).unwrap();
    flock(&held, FlockOperation::LockExclusive).unwrap();
    let pid = std::process::id();

    let (code, report, text) = sb.report(&[("DRAWBAR_LEASE_WAIT", "3600")]);
    assert_eq!(code, Some(0), "{text}");
    let ok = check(&report, "repos.lease-lock");
    assert_eq!(ok["level"], "ok");
    assert!(ok["message"].as_str().unwrap().contains(&format!("held by pid {pid}")), "{ok}");
    assert!(ok["message"].as_str().unwrap().ends_with("within the lease wait"), "{ok}");

    let warn = assert_problem(&sb, &[("DRAWBAR_LEASE_WAIT", "0")], "repos.lease-lock", "warn", "fuser -v");
    let message = warn["message"].as_str().unwrap();
    assert!(message.starts_with(&format!("{} has been held by pid {pid}", lock.display())), "{message}");
    assert!(message.contains("at least the 0s lease wait"), "{message}");

    held.set_modified(SystemTime::now() - Duration::from_secs(3600 * 24 * 365 * 30)).unwrap();
    let (code, report, text) = sb.report(&[("DRAWBAR_LEASE_WAIT", "0")]);
    assert_eq!(code, Some(0), "a stamp older than the holder cannot time the hold:\n{text}");
    assert!(check(&report, "repos.lease-lock")["message"].as_str().unwrap().ends_with("so the hold is not timed"));
    drop(held);
}

#[test]
fn the_shim_stamps_the_lease_when_it_takes_it() {
    let sb = Sandbox::healthy();
    let repo = sb.registered_repo("src/widgets");
    let lock = repo.join(".git/drawbar-lease.lock");
    let old = SystemTime::now() - Duration::from_secs(3600);
    File::create(&lock).unwrap().set_modified(old).unwrap();
    let out = sb.command(sb.home(".local/bin/git")).arg("-C").arg(&repo).args(["pack-refs", "--all"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stamped = fs::metadata(&lock).unwrap().modified().unwrap();
    assert!(stamped > old + Duration::from_secs(3000), "the shim left the lock file's mtime alone");
}

#[test]
fn an_unreadable_lease_lock_fails() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let sb = Sandbox::healthy();
    let repo = sb.registered_repo("src/widgets");
    let lock = repo.join(".git/drawbar-lease.lock");
    fs::write(&lock, "").unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o000)).unwrap();
    let fail = assert_problem(&sb, &[], "repos.lease-lock", "fail", &format!("chmod a+r {}", lock.display()));
    assert!(fail["message"].as_str().unwrap().contains("exits 75"));
}

#[test]
fn the_current_repository_counts_once_with_its_registration() {
    let sb = Sandbox::healthy();
    let repo = sb.registered_repo("src/widgets");
    let out = sb.command(DRAWBAR).current_dir(&repo).args(["doctor", "--json"]).output().unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{report:#}");
    assert_eq!(check(&report, "repos.lease-lock")["message"], "the lease is free in 1 of 1 configured repositories");
}

#[test]
fn an_ignored_config_file_fails() {
    let sb = Sandbox::healthy();
    let path = sb.home(".config/drawbar/config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "[fsmonitor]\nmode = \"sometimes\"\n").unwrap();
    let fail = assert_problem(&sb, &[], "install.config", "fail", &format!("correct or remove {}", path.display()));
    assert!(fail["message"].as_str().unwrap().contains("fsmonitor.mode"));
}

#[test]
fn prints_help_and_refuses_bad_arguments() {
    let sb = Sandbox::new();
    let help = sb.doctor(&["--help"], &[]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).starts_with("Usage: drawbar doctor [--json]"));

    let bad = sb.doctor(&["--fix"], &[]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown argument '--fix'"));

    let top = sb.command(DRAWBAR).arg("--help").output().unwrap();
    assert!(String::from_utf8_lossy(&top.stdout).contains("\n  doctor "));
}
