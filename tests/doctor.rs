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
        let sb = Self { root, path };
        sb.fake_systemctl();
        sb.fake_proc();
        sb
    }

    fn fake_systemctl(&self) {
        fs::create_dir_all(self.at("systemd/units")).unwrap();
        fs::write(self.at("systemd/list-units"), "").unwrap();
        fs::write(self.at("systemd/environment"), "HOME=/nowhere\nPATH=/usr/local/bin:/usr/bin:/bin\n").unwrap();
        let script = format!(
            r#"#!/bin/sh
dir='{}'
[ "$1" = --user ] || exit 2
if [ -e "$dir/fail" ]; then cat "$dir/fail" >&2; exit 1; fi
case "$2" in
  list-units) cat "$dir/list-units" ;;
  is-enabled|is-active) [ -e "$dir/$2-$4" ] ;;
  show-environment) cat "$dir/environment" ;;
  show)
    shift 2
    while [ "$1" != -- ]; do shift; done
    shift
    for unit in "$@"; do
      if [ -f "$dir/units/$unit" ]; then cat "$dir/units/$unit"; else printf 'Id=%s\nLoadState=not-found\n' "$unit"; fi
      echo
    done ;;
  *) exit 1 ;;
esac
"#,
            self.at("systemd").display()
        );
        let path = self.at("systemctl");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn unit(&self, name: &str, active: bool, show: &str) {
        fs::write(self.at("systemd/units").join(name), format!("Id={name}\nLoadState=loaded\n{show}")).unwrap();
        if active {
            let mut list = fs::read_to_string(self.at("systemd/list-units")).unwrap();
            list.push_str(&format!("{name} loaded active running A made-up service\n"));
            fs::write(self.at("systemd/list-units"), list).unwrap();
        }
    }

    fn fake_proc(&self) {
        fs::create_dir_all(self.at("proc/self")).unwrap();
        fs::create_dir_all(self.at("proc/sys/fs/inotify")).unwrap();
        fs::write(self.at("proc/sys/fs/inotify/max_user_watches"), "8192\n").unwrap();
    }

    fn process(&self, pid: u32, uid: u32, cmdline: &str, rss_kib: u64) -> PathBuf {
        let dir = self.at(&format!("proc/{pid}"));
        fs::create_dir_all(dir.join("fd")).unwrap();
        fs::create_dir_all(dir.join("fdinfo")).unwrap();
        fs::create_dir_all(dir.join("net")).unwrap();
        fs::write(
            dir.join("status"),
            format!("Name:\tproc\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nVmRSS:\t {rss_kib} kB\n"),
        )
        .unwrap();
        fs::write(dir.join("cmdline"), cmdline.replace(' ', "\0") + "\0").unwrap();
        let fields = ["S"].into_iter().chain(["0"; 18]).chain(["4242", "0", "0"]).collect::<Vec<_>>().join(" ");
        fs::write(dir.join("stat"), format!("{pid} (proc) {fields}\n")).unwrap();
        fs::write(dir.join("net/unix"), "Num       RefCount Protocol Flags    Type St Inode Path\n").unwrap();
        dir
    }

    fn inotify(&self, dir: &std::path::Path, fd: u32, root: Option<&std::path::Path>, watches: u32) {
        symlink("anon_inode:inotify", dir.join("fd").join(fd.to_string())).unwrap();
        let mut info = "pos:\t0\nflags:\t02004000\nmnt_id:\t15\n".to_owned();
        for wd in 1..=watches {
            let (dev, ino) = match root {
                Some(root) if wd == 1 => {
                    let meta = fs::metadata(root).unwrap();
                    (kernel_dev(std::os::unix::fs::MetadataExt::dev(&meta)), std::os::unix::fs::MetadataExt::ino(&meta))
                }
                _ => (0x800001, 0x7f000 + u64::from(wd)),
            };
            info.push_str(&format!("inotify wd:{wd} ino:{ino:x} sdev:{dev:x} mask:fce ignored_mask:0\n"));
        }
        fs::write(dir.join("fdinfo").join(fd.to_string()), info).unwrap();
    }

    fn fsmonitor_daemon(&self, pid: u32, git_dir: &std::path::Path, root: Option<&std::path::Path>, watches: u32) {
        let dir = self.process(pid, uid(), "/usr/bin/git fsmonitor--daemon run --detach", 10240);
        let inode = 900_000 + u64::from(pid);
        symlink(format!("socket:[{inode}]"), dir.join("fd/3")).unwrap();
        let line = format!(
            "0000000000000000: 00000002 00000000 00010000 0001 01 {inode} {}/fsmonitor--daemon.ipc\n",
            git_dir.display()
        );
        let mut table = fs::read_to_string(dir.join("net/unix")).unwrap();
        table.push_str(&line);
        fs::write(dir.join("net/unix"), table).unwrap();
        self.inotify(&dir, 4, root, watches);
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
            .env("DRAWBAR_SYSTEMCTL", self.at("systemctl"))
            .env("DRAWBAR_PROC", self.at("proc"))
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

    /// A repository at `rel` that the installed shim has taken a lease in, with a linked worktree
    /// when `worktree` is set.
    fn leased_repo(&self, rel: &str, worktree: bool) -> PathBuf {
        for dir in [self.root.clone(), self.at("home")] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = self.at(rel);
        self.git(&["init", "-q", path.to_str().unwrap()]);
        if worktree {
            let dir = path.to_str().unwrap();
            self.git(&[
                "-C",
                dir,
                "-c",
                "user.name=Acme",
                "-c",
                "user.email=acme@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "start",
            ]);
            self.git(&["-C", dir, "worktree", "add", "-q", "-b", "side", &format!("{dir}-side")]);
        }
        let out = self.command(self.home(".local/bin/git")).arg("-C").arg(&path).arg("pack-refs").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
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

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

fn kernel_dev(dev: u64) -> u64 {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major << 20) | minor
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
        "repos.maintenance",
        "systemd.path",
        "daemons.fsmonitor",
        "daemons.inotify",
        "drawbard.daemon",
        "pool.shim",
    ] {
        assert_eq!(check(&report, id)["level"], "ok", "{id} in:\n{text}");
    }
    assert_eq!(check(&report, "repos.lease-lock")["message"], "the lease is free in 1 of 1 configured repositories");
    assert_eq!(check(&report, "daemons.fsmonitor")["message"], "no git fsmonitor--daemon is running");
    assert!(text.contains("\nhealthy: 17 checks passed\n"), "{text}");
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
fn a_leased_repository_maintenance_does_not_cover_fails_until_it_is_registered() {
    let sb = Sandbox::healthy();
    sb.leased_repo("src/widgets", true);
    let gadgets = sb.leased_repo("src/gadgets", false);

    let fix = format!("run `git -C {} maintenance register`", gadgets.display());
    let problem = assert_problem(&sb, &[], "repos.maintenance", "fail", &fix);
    assert_eq!(
        problem["message"],
        format!(
            "the shim holds back automatic GC in {}, and drawbar maintenance does not cover it, so nothing repacks it",
            gadgets.display()
        )
    );
    let (_, report, _) = sb.report(&[]);
    assert_eq!(checks(&report, "repos.maintenance").len(), 1, "{report:#}");

    let (_, report, text) = sb.report(&[("DRAWBAR_GC_AUTO_GUARD", "0")]);
    let guard_off = check(&report, "repos.maintenance");
    assert_eq!(guard_off["level"], "ok", "{text}");
    assert_eq!(guard_off["message"], "the shim does not hold back automatic GC, so git runs its own");

    sb.git(&["config", "--global", "--add", "maintenance.repo", gadgets.to_str().unwrap()]);
    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        check(&report, "repos.maintenance")["message"],
        "drawbar maintenance covers every repository the shim holds back automatic GC in"
    );
}

#[test]
fn a_leased_repository_registered_by_a_subdirectory_is_covered() {
    let sb = Sandbox::healthy();
    let gadgets = sb.leased_repo("src/gadgets", false);
    fs::create_dir_all(gadgets.join("docs")).unwrap();
    sb.git(&["config", "--global", "--add", "maintenance.repo", gadgets.join("docs").to_str().unwrap()]);

    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(check(&report, "repos.maintenance")["level"], "ok");

    sb.git(&["config", "--global", "--unset-all", "maintenance.repo"]);
    symlink(gadgets.join("docs"), sb.at("docs-alias")).unwrap();
    sb.git(&["config", "--global", "--add", "maintenance.repo", sb.at("docs-alias").to_str().unwrap()]);
    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(check(&report, "repos.maintenance")["level"], "ok");

    fs::write(gadgets.join("docs/.git"), "gitdir: missing\n").unwrap();
    assert_problem(&sb, &[], "repos.maintenance", "fail", "maintenance register");

    fs::remove_file(gadgets.join("docs/.git")).unwrap();
    fs::remove_dir(gadgets.join("docs")).unwrap();
    assert_problem(&sb, &[], "repos.maintenance", "fail", "maintenance register");
}

#[test]
fn a_relative_registry_entry_is_taken_from_home_by_every_repository_check() {
    let sb = Sandbox::healthy();
    sb.git(&["init", "-q", sb.home("widgets").to_str().unwrap()]);
    sb.git(&["config", "--global", "--add", "maintenance.repo", "widgets"]);

    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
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

#[test]
fn user_services_that_run_git_with_the_shim_first_pass() {
    let sb = Sandbox::healthy();
    let bin = sb.home(".local/bin");
    sb.unit(
        "widgets-sync.service",
        true,
        &format!(
            "ExecStart={{ path=/bin/sh ; argv[]=/bin/sh -c \"git -C /srv/widgets fetch\" ; ignore_errors=no ; pid=0 }}\n\
             Environment=LANG=C PATH={}:/usr/bin:/bin\n",
            bin.display()
        ),
    );
    sb.unit("acme-chat.service", true, "ExecStart={ path=/usr/bin/acme-chat ; argv[]=/usr/bin/acme-chat ; pid=0 }\n");
    sb.unit(
        "drawbar-maintenance.service",
        false,
        &format!(
            "ExecStart={{ path=/x ; argv[]={}/drawbar maintenance ; pid=0 }}\nEnvironment=PATH={}:/usr/bin\n",
            bin.display(),
            bin.display()
        ),
    );

    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    let ok = check(&report, "systemd.path");
    assert_eq!(ok["level"], "ok");
    let message = ok["message"].as_str().unwrap();
    assert!(message.starts_with("2 user services that run git"), "{message}");
    assert!(message.ends_with(": drawbar-maintenance.service, widgets-sync.service"), "{message}");
}

#[test]
fn user_services_that_run_git_without_the_shim_first_warn() {
    let sb = Sandbox::healthy();
    sb.unit(
        "acme-orchestrator.service",
        true,
        "ExecStart={ path=/opt/acme/bin/orchestrator ; argv[]=/opt/acme/bin/orchestrator --serve ; pid=0 }\n\
         Environment=GIT_TERMINAL_PROMPT=0\n",
    );
    sb.unit(
        "widgets-pull.service",
        true,
        &format!(
            "ExecStart={{ path=/bin/sh ; argv[]=/bin/sh -c \"cd /srv/widgets ; git pull\" ; ignore_errors=no ; pid=0 }}\n\
             Environment=\"PATH=/usr/bin:{}\"\n",
            sb.home(".local/bin").display()
        ),
    );
    let env_file = sb.at("gadgets.env");
    fs::write(&env_file, "# made up\nPATH=\"/usr/bin:/bin\"\n").unwrap();
    sb.unit(
        "gadgets-mirror.service",
        true,
        &format!(
            "ExecStart={{ path=/usr/bin/git-sync ; argv[]=/usr/bin/git-sync --repo gadgets ; pid=0 }}\n\
             Environment=PATH={}:/usr/bin\nEnvironmentFiles={} (ignore_errors=no)\n",
            sb.home(".local/bin").display(),
            env_file.display()
        ),
    );
    sb.unit(
        "widgets-fetch.service",
        true,
        &format!(
            "ExecStart={{ path=/usr/bin/git ; argv[]=git -C /srv/widgets fetch ; ignore_errors=no ; pid=0 }}\n\
             Environment=PATH={}:/usr/bin\n",
            sb.home(".local/bin").display()
        ),
    );
    sb.unit(
        "gadgets-fetch.service",
        true,
        &format!(
            "ExecStart={{ path=git ; argv[]=git -C /srv/gadgets fetch ; ignore_errors=no ; pid=0 }}\n\
             Environment=PATH={}:/usr/bin\n",
            sb.home(".local/bin").display()
        ),
    );
    sb.unit(
        "acme-audio.service",
        true,
        "ExecStart={ path=/usr/bin/acme-audio ; argv[]=/usr/bin/acme-audio ; pid=0 }\nEnvironment=PATH=/usr/bin\n",
    );

    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(1), "{text}");
    let warns = checks(&report, "systemd.path");
    assert_eq!(warns.len(), 4, "{text}");
    assert!(warns.iter().all(|c| c["level"] == "warn"), "{text}");
    let find = |unit: &str| warns.iter().find(|c| c["message"].as_str().unwrap().starts_with(unit)).unwrap();

    let inherited = find("acme-orchestrator.service");
    let message = inherited["message"].as_str().unwrap();
    assert!(message.contains("from the user manager without"), "{message}");
    assert!(message.ends_with("so git run by name in it skips the shim"), "{message}");
    assert_eq!(
        inherited["fix"],
        "run `systemctl --user edit acme-orchestrator.service`, add `Environment=\"PATH=%h/.local/bin:/usr/local/bin:\
         /usr/bin:/bin\"` under [Service], then run `systemctl --user restart acme-orchestrator.service`"
    );

    let own = find("widgets-pull.service");
    assert!(own["message"].as_str().unwrap().contains("from its Environment= with /usr/bin ahead of"), "{own}");
    assert!(own["fix"].as_str().unwrap().contains("Environment=\"PATH=%h/.local/bin:/usr/bin\"`"), "{own}");

    let file = find("gadgets-mirror.service");
    let message = file["message"].as_str().unwrap();
    assert!(message.contains(&format!("from its EnvironmentFile {} without", env_file.display())), "{message}");
    assert_eq!(
        file["fix"],
        format!(
            "edit {} so its PATH starts with {}, then run `systemctl --user restart gadgets-mirror.service`",
            env_file.display(),
            sb.home(".local/bin").display()
        )
    );
    assert!(text.contains("\n      fix: run `systemctl --user edit acme-orchestrator.service`"), "{text}");

    let direct = find("widgets-fetch.service");
    assert_eq!(
        direct["message"],
        "widgets-fetch.service runs /usr/bin/git directly, so that git skips the shim whatever its PATH"
    );
    assert!(
        direct["fix"].as_str().unwrap().contains("change /usr/bin/git in its Exec lines to %h/.local/bin/git"),
        "{direct}"
    );
    assert!(!text.contains("acme-audio"), "{text}");
}

#[test]
fn a_missing_or_unreachable_systemctl_skips_the_service_check() {
    let sb = Sandbox::healthy();
    let missing = sb.at("no-systemctl");
    let (code, report, text) = sb.report(&[("DRAWBAR_SYSTEMCTL", missing.to_str().unwrap())]);
    assert_eq!(code, Some(0), "{text}");
    let skip = check(&report, "systemd.path");
    assert_eq!(skip["level"], "skip");
    assert!(skip["message"].as_str().unwrap().ends_with(&format!("{} not found", missing.display())), "{skip}");

    fs::write(sb.at("systemd/fail"), "Failed to connect to bus: No medium found\n").unwrap();
    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    let skip = check(&report, "systemd.path");
    assert_eq!(skip["level"], "skip");
    assert!(skip["message"].as_str().unwrap().ends_with("failed: Failed to connect to bus: No medium found"), "{skip}");
}

#[test]
fn fsmonitor_daemons_are_counted_and_orphans_warn() {
    let sb = Sandbox::healthy();
    sb.git(&["init", "-q", sb.at("src/widgets").to_str().unwrap()]);
    let widgets = sb.at("src/widgets");
    sb.fsmonitor_daemon(4101, &widgets.join(".git"), Some(&widgets), 3);
    let editor = sb.process(4102, uid(), "/usr/bin/acme-editor", 2048);
    sb.inotify(&editor, 7, None, 5);
    if uid() != 0 {
        let other = sb.process(4103, 0, "/usr/bin/acme-indexer", 2048);
        sb.inotify(&other, 7, None, 50);
    }

    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        check(&report, "daemons.fsmonitor")["message"],
        "1 git fsmonitor--daemon processes use 10.0 MiB RSS and 3 inotify watches: 1 watching a repository that \
         qualifies"
    );
    assert_eq!(
        check(&report, "daemons.inotify")["message"],
        "8 of 8192 inotify watches (fs.inotify.max_user_watches) in use, 3 of them by fsmonitor daemons"
    );

    sb.fsmonitor_daemon(4104, &sb.at("src/gadgets/.git"), None, 2);
    let warn = assert_problem(&sb, &[], "daemons.fsmonitor", "warn", "run `drawbar gc-daemons`");
    assert_eq!(
        warn["message"],
        "2 git fsmonitor--daemon processes use 20.0 MiB RSS and 5 inotify watches: 1 watching a repository that \
         qualifies, 1 orphaned"
    );
}

#[test]
fn inotify_watches_near_the_limit_warn() {
    let sb = Sandbox::healthy();
    fs::write(sb.at("proc/sys/fs/inotify/max_user_watches"), "10\n").unwrap();
    let editor = sb.process(4201, uid(), "/usr/bin/acme-editor", 1024);
    sb.inotify(&editor, 5, None, 9);
    let warn = assert_problem(&sb, &[], "daemons.inotify", "warn", "fs.inotify.max_user_watches=65536");
    assert!(warn["message"].as_str().unwrap().starts_with("9 of 10 inotify watches"), "{warn}");

    fs::remove_file(sb.at("proc/sys/fs/inotify/max_user_watches")).unwrap();
    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(check(&report, "daemons.inotify")["level"], "skip");
}

#[test]
fn inotify_warns_at_seventy_percent() {
    let sb = Sandbox::healthy();
    fs::write(sb.at("proc/sys/fs/inotify/max_user_watches"), "100\n").unwrap();
    let editor = sb.process(4301, uid(), "/usr/bin/acme-editor", 1024);
    sb.inotify(&editor, 5, None, 69);
    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(check(&report, "daemons.inotify")["level"], "ok", "{text}");

    sb.inotify(&editor, 6, None, 1);
    let warn = assert_problem(&sb, &[], "daemons.inotify", "warn", "fs.inotify.max_user_watches=65536");
    assert!(warn["message"].as_str().unwrap().starts_with("70 of 100 inotify watches"), "{warn}");
}

#[test]
fn the_inotify_warning_names_the_daemons_holding_the_most_watches() {
    let sb = Sandbox::healthy();
    fs::write(sb.at("proc/sys/fs/inotify/max_user_watches"), "100\n").unwrap();
    for (pid, name, watches) in
        [(4401, "widgets", 10), (4402, "gadgets", 30), (4403, "sprockets", 20), (4404, "cogs", 5)]
    {
        let repo = sb.at(&format!("src/{name}"));
        sb.git(&["init", "-q", repo.to_str().unwrap()]);
        sb.fsmonitor_daemon(pid, &repo.join(".git"), Some(&repo), watches);
    }
    let editor = sb.process(4405, uid(), "/usr/bin/acme-editor", 1024);
    sb.inotify(&editor, 7, None, 6);

    let warn = assert_problem(&sb, &[], "daemons.inotify", "warn", "fs.inotify.max_user_watches=65536");
    let src = sb.at("src");
    assert_eq!(
        warn["message"],
        format!(
            "71 of 100 inotify watches (fs.inotify.max_user_watches) in use, 65 of them by fsmonitor daemons, near \
             the limit past which new fsmonitor daemons and file watchers fail; the fsmonitor daemons holding the \
             most watches serve {src}/gadgets (30 watches), {src}/sprockets (20 watches), {src}/widgets (10 \
             watches)",
            src = src.display()
        )
    );
}

#[test]
fn a_missing_proc_skips_the_daemon_checks() {
    let sb = Sandbox::healthy();
    let (code, report, text) = sb.report(&[("DRAWBAR_PROC", sb.at("no-proc").to_str().unwrap())]);
    assert_eq!(code, Some(0), "{text}");
    for id in ["daemons.fsmonitor", "daemons.inotify"] {
        let skip = check(&report, id);
        assert_eq!(skip["level"], "skip", "{text}");
        assert!(skip["message"].as_str().unwrap().starts_with("cannot read "), "{skip}");
    }
}

impl Sandbox {
    /// A private `run` directory for `XDG_RUNTIME_DIR`, with drawbard's private directory in it.
    fn runtime(&self) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(self.at("run/drawbar")).unwrap();
        self.at("run")
    }

    fn socket(&self) -> PathBuf {
        self.at("run/drawbar/drawbard.sock")
    }

    /// Installs drawbar's unit, and has the stand-in `systemctl` report that systemd loads it.
    fn drawbard_unit(&self) {
        let unit = self.home(".config/systemd/user/drawbard.service");
        fs::create_dir_all(unit.parent().unwrap()).unwrap();
        fs::write(&unit, drawbar::install::DRAWBARD_UNIT).unwrap();
        self.unit("drawbard.service", false, &format!("FragmentPath={}\n", unit.display()));
    }
}

/// Answers every connection on `socket` as a daemon that speaks only `version` answers a request
/// it cannot read: a refusal in its own version.
fn old_daemon(socket: &std::path::Path, version: u8) {
    use std::io::{Read, Write};
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            let mut len = [0; 4];
            stream.read_exact(&mut len).unwrap();
            stream.read_exact(&mut vec![0; u32::from_be_bytes(len) as usize]).unwrap();
            let reason = b"unsupported protocol version";
            let mut payload = vec![version, 1];
            payload.extend(u32::try_from(reason.len()).unwrap().to_be_bytes());
            payload.extend(reason);
            stream.write_all(&u32::try_from(payload.len()).unwrap().to_be_bytes()).unwrap();
            stream.write_all(&payload).unwrap();
        }
    });
}

#[test]
fn a_drawbard_on_an_older_protocol_warns_to_restart_it() {
    let sb = Sandbox::healthy();
    sb.drawbard_unit();
    let run = sb.runtime();
    old_daemon(&sb.socket(), 1);
    let env = [("XDG_RUNTIME_DIR", run.to_str().unwrap())];
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "systemctl --user restart drawbard.service");
    let message = problem["message"].as_str().unwrap();
    assert!(message.contains("speaks protocol 1, not this drawbar's 2"), "{message}");
}

#[test]
fn a_running_drawbard_passes() {
    let sb = Sandbox::healthy();
    let run = sb.runtime();
    let mut daemon =
        sb.command(DRAWBAR).arg("daemon").env("XDG_RUNTIME_DIR", &run).stderr(Stdio::null()).spawn().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(sb.socket()).is_err() {
        assert!(std::time::Instant::now() < deadline, "drawbard never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (code, report, text) = sb.report(&[("XDG_RUNTIME_DIR", run.to_str().unwrap())]);
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert_eq!(code, Some(0), "{text}");
    let found = check(&report, "drawbard.daemon");
    assert_eq!(found["level"], "ok", "{text}");
    assert!(found["message"].as_str().unwrap().contains("in protocol 2"), "{text}");
}

#[test]
fn an_installed_drawbard_that_does_not_listen_warns() {
    let sb = Sandbox::healthy();
    sb.drawbard_unit();
    let run = sb.runtime();
    let env = [("XDG_RUNTIME_DIR", run.to_str().unwrap())];
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "journalctl --user -u drawbard.service");
    assert!(problem["message"].as_str().unwrap().contains("nothing listens on"), "{problem}");

    drop(std::os::unix::net::UnixListener::bind(sb.socket()).unwrap());
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "systemctl --user restart drawbard.service");
    assert!(problem["message"].as_str().unwrap().contains("drawbard does not answer"), "{problem}");

    let problem = assert_problem(&sb, &[], "drawbard.daemon", "warn", "systemctl --user show-environment");
    assert!(problem["message"].as_str().unwrap().contains("XDG_RUNTIME_DIR is not set"), "{problem}");
}

#[test]
fn a_drawbard_socket_others_can_reach_warns() {
    let sb = Sandbox::healthy();
    let run = sb.runtime();
    old_daemon(&sb.socket(), 2);
    fs::set_permissions(sb.at("run/drawbar"), fs::Permissions::from_mode(0o750)).unwrap();
    let env = [("XDG_RUNTIME_DIR", run.to_str().unwrap())];
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "`chmod 0700`");
    assert!(problem["message"].as_str().unwrap().contains("is not private to this user"), "{problem}");
}

#[test]
fn a_drawbard_unit_drawbar_did_not_write_still_warns_when_nothing_listens() {
    let sb = Sandbox::healthy();
    fs::create_dir_all(sb.home(".config/systemd/user")).unwrap();
    let unit = sb.home(".config/systemd/user/drawbard.service");
    fs::write(&unit, "[Service]\nExecStart=/bin/true\n").unwrap();
    let run = sb.runtime();
    let env = [("XDG_RUNTIME_DIR", run.to_str().unwrap())];
    let problem =
        assert_problem(&sb, &env, "drawbard.daemon", "warn", "move it away and run `drawbar install --drawbard`");
    assert!(problem["message"].as_str().unwrap().contains("nothing listens on"), "{problem}");
    assert!(!problem["fix"].as_str().unwrap().contains("systemctl --user restart"), "{problem}");

    fs::set_permissions(&unit, fs::Permissions::from_mode(0o000)).unwrap();
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "readable, or remove it");
    assert!(problem["message"].as_str().unwrap().contains("cannot read"), "{problem}");
}

#[test]
fn a_restart_fix_names_a_drawbard_unit_systemd_loads_from_elsewhere() {
    let sb = Sandbox::healthy();
    sb.drawbard_unit();
    let run = sb.runtime();
    let env = [("XDG_RUNTIME_DIR", run.to_str().unwrap())];
    let problem =
        assert_problem(&sb, &env, "drawbard.daemon", "warn", "run `systemctl --user restart drawbard.service`");
    assert!(!problem["fix"].as_str().unwrap().contains("systemd loads"), "{problem}");

    sb.unit("drawbard.service", false, "FragmentPath=/home/acme/.config/systemd/user.control/drawbard.service\n");
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "run `systemctl --user daemon-reload`");
    let fix = problem["fix"].as_str().unwrap();
    assert!(fix.contains("systemd loads drawbard.service from /home/acme/.config/systemd/user.control"), "{fix}");
    assert!(fix.contains("run `drawbar doctor` again, and if that file still wins, move it away"), "{fix}");
    assert!(!fix.contains("run `systemctl --user restart"), "{fix}");

    sb.unit("drawbard.service", false, "");
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "run `drawbar doctor` again");
    let fix = problem["fix"].as_str().unwrap();
    assert!(fix.contains("systemd has not loaded"), "{fix}");
    assert!(!fix.contains("run `systemctl --user restart"), "{fix}");
}

#[test]
fn something_that_is_not_a_socket_at_the_socket_path_warns_to_remove_it() {
    let sb = Sandbox::healthy();
    let run = sb.runtime();
    fs::write(sb.socket(), "").unwrap();
    let env = [("XDG_RUNTIME_DIR", run.to_str().unwrap())];
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "and remove it");
    assert!(problem["message"].as_str().unwrap().contains("is not a socket"), "{problem}");
}

#[test]
fn a_restart_fix_for_a_drawbard_unit_with_drop_ins_says_to_inspect_it_first() {
    let sb = Sandbox::healthy();
    sb.drawbard_unit();
    let run = sb.runtime();
    let ours = sb.home(".config/systemd/user/drawbard.service");
    sb.unit(
        "drawbard.service",
        false,
        &format!(
            "FragmentPath={}\nDropInPaths=/home/acme/.config/systemd/user/drawbard.service.d/override.conf\n",
            ours.display()
        ),
    );
    let env = [("XDG_RUNTIME_DIR", run.to_str().unwrap())];
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "systemctl --user cat drawbard.service");
    assert!(problem["fix"].as_str().unwrap().contains("running `drawbar daemon`"), "{problem}");

    sb.unit(
        "drawbard.service",
        false,
        "FragmentPath=/home/acme/.config/systemd/user.control/drawbard.service\n\
         DropInPaths=/home/acme/.config/systemd/user/drawbard.service.d/override.conf\n",
    );
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "move it away");
    let fix = problem["fix"].as_str().unwrap();
    assert!(!fix.contains("run `systemctl --user restart"), "{fix}");
}

#[test]
fn something_that_is_not_a_socket_in_a_directory_others_can_reach_is_not_offered_for_removal() {
    let sb = Sandbox::healthy();
    let run = sb.runtime();
    fs::write(sb.socket(), "").unwrap();
    fs::set_permissions(sb.at("run/drawbar"), fs::Permissions::from_mode(0o750)).unwrap();
    let env = [("XDG_RUNTIME_DIR", run.to_str().unwrap())];
    let problem = assert_problem(&sb, &env, "drawbard.daemon", "warn", "`chmod 0700`");
    assert!(!problem["fix"].as_str().unwrap().contains("remove it"), "{problem}");
}

#[test]
fn the_boat_shim_fails_while_another_boat_comes_first_on_path_or_its_reaper_is_missing() {
    let sb = Sandbox::healthy();
    let real = sb.at("opt/boat/bin/boat");
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    fs::write(&real, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(sb.home(".config/drawbar")).unwrap();
    fs::write(sb.home(".config/drawbar/config.toml"), format!("[pool]\nboat = \"{}\"\n", real.display())).unwrap();

    let missing = assert_problem(&sb, &[], "pool.shim", "fail", "pool.enabled = false");
    assert!(missing["message"].as_str().unwrap().contains("boat is missing"), "{missing}");

    fs::copy(&real, sb.home(".local/bin/boat")).unwrap();
    assert_problem(&sb, &[], "pool.shim", "fail", "pool.enabled = false");
    fs::remove_file(sb.home(".local/bin/boat")).unwrap();

    symlink(sb.home(".local/opt/drawbar/drawbar"), sb.home(".local/bin/boat")).unwrap();
    let other = sb.at("other");
    fs::create_dir_all(&other).unwrap();
    fs::copy(&real, other.join("boat")).unwrap();
    let path = format!("{}:{}", other.display(), sb.path);
    assert_problem(&sb, &[("PATH", &path)], "pool.path", "fail", "ahead of");
    assert_problem(&sb, &[], "pool.reaper", "fail", "drawbar install");

    let units = sb.home(".config/systemd/user");
    fs::create_dir_all(&units).unwrap();
    fs::write(units.join("drawbar-pool-reap.timer"), "# drawbar unit: test\n").unwrap();
    let off = assert_problem(&sb, &[], "pool.reaper", "warn", "systemctl --user enable --now drawbar-pool-reap.timer");
    assert!(off["message"].as_str().unwrap().contains("not enabled"), "{off}");
    fs::write(sb.at("systemd/is-enabled-drawbar-pool-reap.timer"), "").unwrap();
    let stopped =
        assert_problem(&sb, &[], "pool.reaper", "warn", "systemctl --user enable --now drawbar-pool-reap.timer");
    assert!(stopped["message"].as_str().unwrap().contains("not active"), "{stopped}");
    fs::write(sb.at("systemd/is-active-drawbar-pool-reap.timer"), "").unwrap();
    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    for id in ["pool.shim", "pool.path", "pool.credential", "pool.reaper", "pool.state"] {
        assert_eq!(check(&report, id)["level"], "ok", "{id} in:\n{text}");
    }

    fs::write(sb.home(".config/drawbar/config.toml"), "").unwrap();
    let path = format!("{}:{}", sb.path, real.parent().unwrap().display());
    let lost = assert_problem(&sb, &[("PATH", &path)], "pool.reaper", "fail", "drawbar install");
    assert!(lost["message"].as_str().unwrap().contains("is installed, but its service"), "{lost}");
    symlink(&real, sb.home(".local/opt/drawbar/real-boat")).unwrap();
    let (code, _, text) = sb.report(&[("PATH", &path)]);
    assert_eq!(code, Some(0), "{text}");
}

#[test]
fn off_path_boat_and_foreign_shim_conflicts_report_accurately() {
    // 1. Clean absent state: no Boat at all passes ok.
    let sb = Sandbox::healthy();
    // Isolated PATH with no host /usr/local/bin or /usr/bin, so any host `boat` cannot interfere.
    let sys_bin = sb.at("sys-bin");
    fs::create_dir_all(&sys_bin).unwrap();
    let cat = ["/usr/bin/cat", "/bin/cat"].into_iter().find(|p| std::path::Path::new(p).exists()).unwrap();
    symlink(cat, sys_bin.join("cat")).unwrap();
    let isolated_path = format!("{}:{}", sb.home(".local/bin").display(), sys_bin.display());
    let env = [("PATH", isolated_path.as_str())];

    let (code, report, text) = sb.report(&env);
    assert_eq!(code, Some(0), "{text}");
    let clean = check(&report, "pool.shim");
    assert_eq!(clean["level"], "ok", "{clean}");
    assert!(clean["message"].as_str().unwrap().contains("no real boat CLI is installed"), "{clean}");

    // 2. Off-PATH ~/.ascii/bin/boat with missing shim fails pool.shim.
    let ascii_boat = sb.home(".ascii/bin/boat");
    fs::create_dir_all(ascii_boat.parent().unwrap()).unwrap();
    fs::write(&ascii_boat, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&ascii_boat, fs::Permissions::from_mode(0o755)).unwrap();
    let missing = assert_problem(&sb, &env, "pool.shim", "fail", "drawbar install");
    assert!(missing["message"].as_str().unwrap().contains("boat is missing"), "{missing}");

    // 3. Reproduce false green: ~/.ascii/bin/boat + foreign symlink ~/.local/bin/boat, off PATH.
    let legacy = sb.at("legacy-pool/boat");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    fs::write(&legacy, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&legacy, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&legacy, sb.home(".local/bin/boat")).unwrap();
    let conflict = assert_problem(&sb, &env, "pool.shim", "fail", "drawbar install --force");
    let msg = conflict["message"].as_str().unwrap();
    let fix = conflict["fix"].as_str().unwrap();
    assert!(msg.contains("not drawbar's boat shim") && msg.contains(".ascii/bin/boat"), "{conflict}");
    assert!(
        fix.contains("disable the other pool's reaper timer and stop its service first")
            && fix.contains("pool.enabled = false"),
        "{conflict}"
    );

    // 4. Disabled pool with foreign shim and off-PATH CLI passes ok; with drawbar's shim it warns.
    fs::create_dir_all(sb.home(".config/drawbar")).unwrap();
    fs::write(sb.home(".config/drawbar/config.toml"), "[pool]\nenabled = false\n").unwrap();
    let (code, report, text) = sb.report(&env);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(check(&report, "pool.shim")["level"], "ok", "{text}");
    assert!(check(&report, "pool.shim")["message"].as_str().unwrap().contains("pool.enabled is false"), "{text}");

    fs::remove_file(sb.home(".local/bin/boat")).unwrap();
    symlink(sb.home(".local/opt/drawbar/drawbar"), sb.home(".local/bin/boat")).unwrap();
    let stale = assert_problem(&sb, &env, "pool.shim", "warn", "drawbar install");
    assert!(stale["message"].as_str().unwrap().contains("still the boat shim"), "{stale}");
    fs::remove_file(sb.home(".local/bin/boat")).unwrap();
    symlink(&legacy, sb.home(".local/bin/boat")).unwrap();

    // 5. Invalid explicit pool.boat fails even when ~/.ascii/bin/boat exists (with foreign and missing shim).
    fs::write(
        sb.home(".config/drawbar/config.toml"),
        format!("[pool]\nboat = \"{}\"\n", sb.at("no-such-boat").display()),
    )
    .unwrap();
    let bad_with_foreign = assert_problem(&sb, &env, "pool.shim", "fail", "pool.boat");
    assert!(bad_with_foreign["message"].as_str().unwrap().contains("not an executable file"), "{bad_with_foreign}");
    fs::remove_file(sb.home(".local/bin/boat")).unwrap();
    let bad_missing_shim = assert_problem(&sb, &env, "pool.shim", "fail", "pool.boat");
    assert!(bad_missing_shim["message"].as_str().unwrap().contains("not an executable file"), "{bad_missing_shim}");

    // Invalid explicit pool.boat pointing to drawbar or an alias to ~/.local/bin/boat also fails.
    symlink(&legacy, sb.home(".local/bin/boat")).unwrap();
    let alias = sb.at("alias-boat");
    symlink(sb.home(".local/bin/boat"), &alias).unwrap();
    fs::write(sb.home(".config/drawbar/config.toml"), format!("[pool]\nboat = \"{}\"\n", alias.display())).unwrap();
    let bad_alias = assert_problem(&sb, &env, "pool.shim", "fail", "pool.boat");
    assert!(bad_alias["message"].as_str().unwrap().contains("boat shim's own place"), "{bad_alias}");
    fs::write(sb.home(".config/drawbar/config.toml"), format!("[pool]\nboat = \"{DRAWBAR}\"\n")).unwrap();
    let bad_drawbar = assert_problem(&sb, &env, "pool.shim", "fail", "pool.boat");
    assert!(bad_drawbar["message"].as_str().unwrap().contains("drawbar's boat shim"), "{bad_drawbar}");

    // 6. Unresolved foreign shim (no real CLI anywhere, pool.boat unset) fails and does not claim CLI is absent.
    fs::write(sb.home(".config/drawbar/config.toml"), "").unwrap();
    fs::remove_file(&ascii_boat).unwrap();
    let unresolved = assert_problem(&sb, &env, "pool.shim", "fail", "pool.boat");
    let umsg = unresolved["message"].as_str().unwrap();
    let ufix = unresolved["fix"].as_str().unwrap();
    assert!(umsg.contains("not drawbar's boat shim"), "{unresolved}");
    assert!(!umsg.contains("no real boat CLI is installed"), "{unresolved}");
    assert!(ufix.contains("absolute path") && ufix.contains("pool.enabled = false"), "{unresolved}");

    // 7. Unusable fallback (non-exec, alias to shim, copy of drawbar) never resolves.
    fs::write(&ascii_boat, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&ascii_boat, fs::Permissions::from_mode(0o644)).unwrap();
    let nonexec = assert_problem(&sb, &env, "pool.shim", "fail", "pool.boat");
    assert!(nonexec["message"].as_str().unwrap().contains("could not locate the real boat CLI"), "{nonexec}");

    fs::remove_file(&ascii_boat).unwrap();
    symlink(sb.home(".local/bin/boat"), &ascii_boat).unwrap();
    let looped = assert_problem(&sb, &env, "pool.shim", "fail", "pool.boat");
    assert!(looped["message"].as_str().unwrap().contains("could not locate the real boat CLI"), "{looped}");

    // With missing shim and unusable fallback (non-exec or drawbar copy), doctor stays clean ok.
    fs::remove_file(sb.home(".local/bin/boat")).unwrap();
    fs::remove_file(&ascii_boat).unwrap();
    fs::copy(DRAWBAR, &ascii_boat).unwrap();
    fs::set_permissions(&ascii_boat, fs::Permissions::from_mode(0o755)).unwrap();
    let (code, report, text) = sb.report(&env);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(check(&report, "pool.shim")["level"], "ok", "{text}");
}
