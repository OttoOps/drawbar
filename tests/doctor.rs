#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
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
  daemon-reload) ;;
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

    /// A `PATH` of `~/.local/bin`, then stand-ins for the tools the cargo lane runs and the real
    /// cargo, and nothing else.
    fn lane_path(&self) -> String {
        let tools = self.at("tools");
        fs::create_dir_all(&tools).unwrap();
        for tool in ["bash", "jq", "flock", "systemd-run", "cargo"] {
            fs::write(tools.join(tool), "#!/bin/sh\n").unwrap();
            fs::set_permissions(tools.join(tool), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cat = ["/usr/bin/cat", "/bin/cat"].into_iter().find(|p| std::path::Path::new(p).exists()).unwrap();
        let _ = symlink(cat, tools.join("cat"));
        format!("{}:{}", self.home(".local/bin").display(), tools.display())
    }

    /// Runs `drawbar install` with [`Self::lane_path`], which installs the cargo lane, and has the
    /// fake systemd load each lane unit from where install wrote it.
    fn install_lane(&self) -> String {
        let path = self.lane_path();
        let out = self.command(DRAWBAR).env("PATH", &path).arg("install").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("installed the cargo lane"), "{stdout}");
        for (name, _) in drawbar::install::LANE_UNITS {
            self.lane_unit(name, &format!("LoadState=loaded\nFragmentPath={}", self.units().join(name).display()));
        }
        path
    }

    /// A runtime directory for `XDG_RUNTIME_DIR` whose `bus` socket tells the cargo lane that the
    /// systemd user manager listens.
    fn bus(&self) -> String {
        let run = self.at("run");
        fs::create_dir_all(&run).unwrap();
        if !run.join("bus").exists() {
            drop(std::os::unix::net::UnixListener::bind(run.join("bus")).unwrap());
        }
        run.display().to_string()
    }

    fn units(&self) -> PathBuf {
        self.home(".config/systemd/user")
    }

    /// What the fake systemd shows for the lane unit `name`.
    fn lane_unit(&self, name: &str, show: &str) {
        let memory = "ActiveState=active\nMemoryCurrent=1073741824\nMemoryMax=8589934592\n";
        fs::write(self.at("systemd/units").join(name), format!("Id={name}\n{show}\n{memory}")).unwrap();
    }

    fn lane_dir(&self) -> PathBuf {
        self.home(".local/opt/drawbar/lane").join(drawbar::lane::dir_name())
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
        "lane.install",
        "pool.shim",
    ] {
        assert_eq!(check(&report, id)["level"], "ok", "{id} in:\n{text}");
    }
    assert_eq!(check(&report, "repos.lease-lock")["message"], "the lease is free in 1 of 1 configured repositories");
    assert_eq!(check(&report, "daemons.fsmonitor")["message"], "no git fsmonitor--daemon is running");
    assert_eq!(
        check(&report, "lane.install")["message"],
        "the cargo lane is not installed; run `drawbar install` to add it"
    );
    assert!(text.contains("\nhealthy: 18 checks passed\n"), "{text}");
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

const LANE_CHECKS: [&str; 12] = [
    "lane.install",
    "lane.dir",
    "lane.tools",
    "lane.links",
    "lane.path",
    "lane.real-cargo",
    "lane.units",
    "lane.slice",
    "lane.config",
    "lane.state",
    "lane.runs",
    "install.config",
];

fn now_rfc3339(ago_secs: u64) -> String {
    let secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() - ago_secs;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

#[test]
fn an_installed_lane_passes_every_lane_check_and_reports_its_runs() {
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    let bus = sb.bus();
    let env = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str())];

    let (code, report, text) = sb.report(&env);
    assert_eq!(code, Some(0), "{text}");
    for id in LANE_CHECKS {
        assert_eq!(check(&report, id)["level"], "ok", "{id} in:\n{text}");
    }
    assert!(checks(&report, "lane.retired").is_empty(), "{text}");
    assert!(checks(&report, "lane.old-config").is_empty(), "{text}");
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        check(&report, "lane.dir")["message"],
        format!(
            "the cargo lane runs from {}, which holds the files drawbar {version} carries",
            sb.lane_dir().display()
        )
    );
    assert_eq!(
        check(&report, "lane.path")["message"],
        format!("cargo on PATH is {}, the cargo lane", sb.home(".local/bin/cargo").display())
    );
    assert_eq!(
        check(&report, "lane.real-cargo")["message"],
        format!("the cargo lane runs the real cargo {}", sb.at("tools/cargo").display())
    );
    assert_eq!(
        check(&report, "lane.slice")["message"],
        "cargo runs in cargo-lane.slice, which is active, using 1.0 GiB of its 8.0 GiB MemoryMax"
    );
    assert_eq!(check(&report, "lane.runs")["message"], "no cargo runs in the last day");

    let state = sb.home(".local/state/cargo-lane");
    fs::create_dir_all(&state).unwrap();
    let run = |ago: u64, outcome: &str| format!("{{\"t\":\"{}\",\"outcome\":\"{outcome}\"}}\n", now_rfc3339(ago));
    let runs = [run(90_000, "infra"), run(60, "ok"), "not json\n".to_owned(), run(30, "test-failure"), run(10, "ok")];
    fs::write(state.join("runs.jsonl"), runs.concat()).unwrap();
    let decision = |ago: u64, in_slice: bool| {
        format!("{{\"t\":\"{}\",\"decision\":\"bypass\",\"in_slice\":{in_slice}}}\n", now_rfc3339(ago))
    };
    let routed = format!("{{\"t\":\"{}\",\"decision\":\"local\"}}\n", now_rfc3339(5));
    fs::write(state.join("decisions.jsonl"), [decision(20, true), decision(15, false), routed].concat()).unwrap();
    let (code, report, text) = sb.report(&env);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        check(&report, "lane.runs")["message"],
        "3 cargo runs in the last day: 2 ok, 1 test-failure; 2 bypasses, 1 of them outside the lane's slice"
    );
    assert_eq!(
        check(&report, "lane.state")["message"],
        format!("the cargo lane records its runs in {}", state.display())
    );
}

#[test]
fn a_missing_or_changed_lane_directory_fails_until_install_writes_it_again() {
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    let bus = sb.bus();
    let env = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str())];
    let dir = sb.lane_dir();

    fs::write(dir.join("cargo-lane/bin/cargo"), "#!/bin/sh\n").unwrap();
    fs::remove_file(dir.join("cargo-lane/lib/pool.sh")).unwrap();
    fs::set_permissions(dir.join("cargo-lane/bin/cargo-lane"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(dir.join("cargo-lane/lib/extra.sh"), "").unwrap();
    fs::write(dir.join(".drawbar-lane"), "someone else's\n").unwrap();
    let changed = assert_problem(&sb, &env, "lane.dir", "fail", "then run `drawbar install`, which writes it again");
    assert_eq!(
        changed["message"],
        format!(
            "{} differs from the files drawbar {} carries: .drawbar-lane differs; cargo-lane/bin/cargo differs; \
             cargo-lane/bin/cargo-lane is not executable; cargo-lane/lib/pool.sh is missing; cargo-lane/lib/extra.sh \
             is not a file drawbar carries",
            dir.display(),
            env!("CARGO_PKG_VERSION")
        )
    );

    fs::remove_dir_all(&dir).unwrap();
    let missing = assert_problem(&sb, &env, "lane.dir", "fail", "run `drawbar install`, which writes it");
    assert!(missing["message"].as_str().unwrap().ends_with(", is missing"), "{missing}");

    let out = sb.command(DRAWBAR).env("PATH", &path).arg("install").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let (code, report, text) = sb.report(&env);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(check(&report, "lane.dir")["level"], "ok", "{text}");
}

#[test]
fn a_tool_the_lane_runs_missing_from_path_fails() {
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    fs::remove_file(sb.at("tools/jq")).unwrap();
    fs::remove_file(sb.at("tools/systemd-run")).unwrap();
    let missing = assert_problem(&sb, &[("PATH", &path)], "lane.tools", "fail", "install jq and systemd-run; or");
    assert!(missing["fix"].as_str().unwrap().contains("set enabled = false under [lane]"), "{missing}");
    assert_eq!(missing["message"], "PATH holds no jq and systemd-run, which the cargo lane runs, so cargo calls fail");
}

#[test]
fn lane_links_and_cargo_on_path_that_skip_the_lane_fail() {
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    let bus = sb.bus();
    let env = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str())];

    fs::remove_file(sb.home(".local/bin/mutants-remote")).unwrap();
    let missing = assert_problem(&sb, &env, "lane.links", "fail", "run `drawbar install`");
    assert!(missing["message"].as_str().unwrap().contains("mutants-remote is missing"), "{missing}");
    assert_eq!(missing["fix"], "run `drawbar install`");

    fs::remove_file(sb.home(".local/bin/cargo")).unwrap();
    fs::write(sb.home(".local/bin/cargo"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(sb.home(".local/bin/cargo"), fs::Permissions::from_mode(0o755)).unwrap();
    let foreign = assert_problem(&sb, &env, "lane.links", "fail", "drawbar install --force");
    assert!(foreign["message"].as_str().unwrap().contains("cargo is not drawbar's"), "{foreign}");
    let (_, report, _) = sb.report(&env);
    assert_eq!(check(&report, "lane.path")["level"], "skip");
    fs::remove_file(sb.home(".local/bin/cargo")).unwrap();
    symlink(sb.home(".local/opt/drawbar/drawbar"), sb.home(".local/bin/cargo")).unwrap();
    symlink(sb.home(".local/opt/drawbar/drawbar"), sb.home(".local/bin/mutants-remote")).unwrap();

    let other = sb.at("rust/bin");
    fs::create_dir_all(&other).unwrap();
    fs::copy(sb.at("tools/cargo"), other.join("cargo")).unwrap();
    let ahead = format!("{}:{path}", other.display());
    let wrong = assert_problem(&sb, &[("PATH", &ahead)], "lane.path", "fail", "ahead of");
    assert_eq!(
        wrong["message"],
        format!(
            "cargo on PATH is {}, not the cargo lane, so cargo runs outside its slice",
            other.join("cargo").display()
        )
    );
    let another = sb.at("another/bin");
    fs::create_dir_all(&another).unwrap();
    symlink(DRAWBAR, another.join("cargo")).unwrap();
    let elsewhere = format!("{}:{path}", another.display());
    let foreign = assert_problem(&sb, &[("PATH", &elsewhere)], "lane.path", "fail", "ahead of");
    assert_eq!(
        foreign["message"],
        format!(
            "cargo on PATH is {}, a drawbar other than {}, so cargo runs that drawbar's lane",
            another.join("cargo").display(),
            sb.home(".local/opt/drawbar/drawbar").display()
        )
    );

    fs::remove_file(sb.at("tools/cargo")).unwrap();
    let old_shim = sb.at("old/cargo");
    fs::create_dir_all(old_shim.parent().unwrap()).unwrap();
    fs::write(&old_shim, "#!/usr/bin/env bash\n# cargo-lane shim\ncargo_lane_shim=1\n").unwrap();
    fs::set_permissions(&old_shim, fs::Permissions::from_mode(0o755)).unwrap();
    let without = format!("{path}:{}", old_shim.parent().unwrap().display());
    let none = assert_problem(&sb, &[("PATH", &without)], "lane.real-cargo", "warn", "CARGO_LANE_REAL");
    assert!(none["fix"].as_str().unwrap().contains("set enabled = false under [lane]"), "{none}");
    let named = other.join("cargo");
    let real =
        [("PATH", without.as_str()), ("XDG_RUNTIME_DIR", bus.as_str()), ("CARGO_LANE_REAL", named.to_str().unwrap())];
    let (code, report, text) = sb.report(&real);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        check(&report, "lane.real-cargo")["message"],
        format!("the cargo lane runs the real cargo {}, which CARGO_LANE_REAL names", named.display())
    );
}

#[test]
fn lane_units_that_are_not_drawbars_or_not_loaded_from_drawbars_file_fail() {
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    let bus = sb.bus();
    let env = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str())];
    let slice = sb.units().join("cargo-lane.slice");
    let ours = fs::read_to_string(&slice).unwrap();

    sb.lane_unit("cargo-lane-sccache.service", "LoadState=loaded\nNeedDaemonReload=yes");
    sb.lane_unit("cargo-lane-golden.timer", "LoadState=not-found");
    let stale = assert_problem(&sb, &env, "lane.units", "warn", "run `systemctl --user daemon-reload`");
    assert_eq!(
        stale["message"],
        "cargo-lane-sccache.service changed since systemd last loaded it; systemd has not loaded \
         cargo-lane-golden.timer"
    );

    let elsewhere = sb.at("elsewhere/cargo-lane-golden.timer");
    sb.lane_unit("cargo-lane-golden.timer", &format!("LoadState=loaded\nFragmentPath={}", elsewhere.display()));
    let shadowed =
        assert_problem(&sb, &env, "lane.units", "fail", &format!("move {} out of the way", elsewhere.display()));
    assert!(
        shadowed["message"].as_str().unwrap().starts_with("systemd loads cargo-lane-golden.timer from"),
        "{shadowed}"
    );
    sb.lane_unit("cargo-lane-golden.timer", "LoadState=masked");
    assert_problem(&sb, &env, "lane.units", "fail", "systemctl --user unmask cargo-lane-golden.timer");
    fs::write(sb.at("systemd/units/cargo-lane-golden.timer"), "").unwrap();
    let unreported = assert_problem(&sb, &env, "lane.units", "fail", "run `systemctl --user daemon-reload`");
    let message = unreported["message"].as_str().unwrap();
    assert!(message.starts_with("`systemctl --user show` reports nothing for cargo-lane-golden.timer;"), "{message}");

    fs::write(&slice, "[Slice]\nMemoryMax=50%\n").unwrap();
    let foreign = assert_problem(&sb, &env, "lane.units", "fail", &format!("move {} out of the way", slice.display()));
    assert!(foreign["message"].as_str().unwrap().starts_with(&format!("{} is not drawbar's", slice.display())));
    fs::remove_file(&slice).unwrap();
    assert_problem(&sb, &env, "lane.units", "fail", "run `drawbar install`");
    fs::write(&slice, ours).unwrap();

    fs::write(sb.at("systemd/fail"), "Failed to connect to bus\n").unwrap();
    let (code, report, text) = sb.report(&env);
    assert_eq!(code, Some(1), "{text}");
    assert_eq!(check(&report, "lane.units")["level"], "skip", "{text}");
    let unscoped = check(&report, "lane.slice");
    assert_eq!(unscoped["level"], "warn", "{text}");
    assert!(unscoped["message"].as_str().unwrap().contains("so cargo runs unscoped"), "{unscoped}");
}

#[test]
fn a_lane_switched_off_or_left_by_install_sh_says_how_to_add_it() {
    let sb = Sandbox::healthy();
    let config = sb.home(".config/drawbar/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[lane]\nenabled = false\n").unwrap();
    let (code, report, text) = sb.report(&[]);
    assert_eq!(code, Some(0), "{text}");
    let off = check(&report, "lane.install");
    assert_eq!(off["level"], "ok");
    assert!(off["message"].as_str().unwrap().contains("so the cargo lane is off; to add it"), "{off}");
    assert_eq!(checks(&report, "lane.dir").len(), 0);

    fs::write(&config, "").unwrap();
    let path = sb.install_lane();
    fs::write(&config, "[lane]\nenabled = false\n").unwrap();
    assert_problem(&sb, &[("PATH", &path)], "lane.install", "warn", "run `drawbar install`, which removes it");

    let sb = Sandbox::healthy();
    let legacy = sb.home(".local/opt/cargo-lane");
    fs::create_dir_all(legacy.join("bin")).unwrap();
    fs::write(legacy.join(".cargo-lane-install"), "dirty=0\n").unwrap();
    for name in drawbar::lane::SCRIPTS {
        fs::write(legacy.join("bin").join(name), "#!/bin/sh\n").unwrap();
        fs::set_permissions(legacy.join("bin").join(name), fs::Permissions::from_mode(0o755)).unwrap();
        symlink(legacy.join("bin").join(name), sb.home(".local/bin").join(name)).unwrap();
    }
    let path = sb.lane_path();
    let left = assert_problem(&sb, &[("PATH", &path)], "lane.install", "warn", "which takes it over");
    assert!(left["message"].as_str().unwrap().contains(&legacy.display().to_string()), "{left}");
    let config = sb.home(".config/drawbar/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[lane]\nenabled = false\n").unwrap();
    let off = assert_problem(&sb, &[("PATH", &path)], "lane.install", "warn", "which takes it over");
    let message = off["message"].as_str().unwrap();
    assert!(message.contains("so drawbar's cargo lane is off, but the lane"), "{message}");
    assert!(message.contains(&legacy.display().to_string()), "{message}");
    fs::remove_file(&config).unwrap();

    let out = sb.command(DRAWBAR).env("PATH", &path).arg("install").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    for (name, _) in drawbar::install::LANE_UNITS {
        sb.lane_unit(name, &format!("LoadState=loaded\nFragmentPath={}", sb.units().join(name).display()));
    }
    let bus = sb.bus();
    let (code, report, text) = sb.report(&[("PATH", &path), ("XDG_RUNTIME_DIR", &bus)]);
    assert_eq!(code, Some(0), "{text}");
    assert!(check(&report, "lane.install")["message"].as_str().unwrap().contains("took over"), "{text}");
}

#[test]
fn the_lane_config_and_cargo_lanes_old_config_are_reported() {
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    let bus = sb.bus();
    let env = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str())];
    let config = sb.home(".config/drawbar/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();

    fs::write(&config, "[lane.cargo]\noffload = \"sometimes\"\n").unwrap();
    let ignored = assert_problem(&sb, &env, "lane.config", "warn", "fix or remove the file the message names");
    let message = ignored["message"].as_str().unwrap();
    assert!(message.starts_with(&format!("each cargo call prints: ignoring {}", config.display())), "{message}");

    let over = sb.at("override.toml");
    fs::write(&config, "").unwrap();
    fs::write(&over, "[lane.cargo]\nscope = \"off\"\n").unwrap();
    let agent = [
        ("PATH", path.as_str()),
        ("XDG_RUNTIME_DIR", bus.as_str()),
        ("CARGO_LANE_CONFIG", over.to_str().unwrap()),
        ("CLAUDECODE", "1"),
    ];
    assert_problem(&sb, &agent, "lane.config", "warn", "an agent session can only tighten");
    let (_, report, text) = sb.report(&agent);
    assert_eq!(check(&report, "lane.slice")["level"], "ok", "{text}");
    assert!(check(&report, "lane.slice")["message"].as_str().unwrap().starts_with("cargo runs in"), "{text}");
    let replaced =
        [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str()), ("CARGO_LANE_CONFIG", over.to_str().unwrap())];
    let (_, report, text) = sb.report(&replaced);
    assert_eq!(
        check(&report, "lane.slice")["message"],
        "scope = \"off\" under [lane.cargo], so cargo runs outside cargo-lane.slice",
        "{text}"
    );

    let old = sb.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "local_slots=1\n").unwrap();
    let unmoved = assert_problem(&sb, &env, "lane.old-config", "warn", "run `drawbar install`, which moves its keys");
    assert!(unmoved["message"].as_str().unwrap().starts_with(&format!("nothing reads {}", old.display())));
    let out = sb.command(DRAWBAR).env("PATH", &path).arg("install").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let (code, report, text) = sb.report(&env);
    assert_eq!(code, Some(0), "{text}");
    assert!(checks(&report, "lane.old-config").is_empty(), "{text}");
    assert_eq!(
        check(&report, "lane.config")["message"],
        format!("the cargo lane reads its settings from {}", config.display())
    );

    fs::write(&old, "local_slots=2\n").unwrap();
    assert_problem(&sb, &env, "lane.old-config", "warn", "by hand");
}

#[test]
fn a_pool_reaper_left_from_an_earlier_lane_is_named_with_how_to_take_it_away() {
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    let bus = sb.bus();
    let env = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str())];
    let (_, report, _) = sb.report(&env);
    assert!(checks(&report, "lane.retired").is_empty());

    let timer = sb.units().join("cargo-lane-pool.timer");
    fs::write(&timer, format!("{}[Timer]\nOnCalendar=minutely\n", drawbar::install::UNIT_HEADER)).unwrap();
    let left = assert_problem(&sb, &env, "lane.retired", "warn", "run `drawbar install`, which stops and removes them");
    assert_eq!(
        left["message"],
        "cargo-lane-pool.timer from an earlier cargo lane is still installed; drawbar-pool-reap.timer reaps the lane's \
         sandboxes now"
    );

    fs::write(sb.units().join("cargo-lane-pool.service"), "[Service]\nExecStart=/bin/true\n").unwrap();
    let theirs = assert_problem(
        &sb,
        &env,
        "lane.retired",
        "warn",
        "run `systemctl --user disable --now cargo-lane-pool.service cargo-lane-pool.timer`",
    );
    assert!(theirs["message"].as_str().unwrap().contains("are still installed"), "{theirs}");
}

#[test]
fn a_lane_state_directory_that_cannot_hold_runs_fails() {
    if uid() == 0 {
        return;
    }
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    let bus = sb.bus();
    let state = sb.at("state");
    let under = state.join("cargo-lane");
    let at = |dir: &Path| {
        [("PATH", path.clone()), ("XDG_RUNTIME_DIR", bus.clone()), ("CARGO_LANE_STATE", dir.display().to_string())]
    };
    let report = |dir: &Path| {
        let env = at(dir);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (_, report, _) = sb.report(&env);
        check(&report, "lane.state").clone()
    };

    fs::write(&state, "").unwrap();
    let file = report(&state);
    assert_eq!(
        (file["level"].as_str(), file["fix"].as_str()),
        (Some("fail"), Some(&*format!("move {} out of the way", state.display())))
    );
    let beneath = report(&under);
    assert_eq!(beneath["level"], "fail", "{beneath}");
    assert_eq!(
        beneath["message"],
        format!(
            "{} is missing, and the cargo lane cannot make it in {}, so it records no runs",
            under.display(),
            state.display()
        )
    );

    fs::remove_file(&state).unwrap();
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).unwrap();
    let locked = report(&state);
    assert_eq!(
        (locked["level"].as_str(), locked["fix"].as_str()),
        (Some("fail"), Some(&*format!("make {} writable by you", state.display())))
    );
    let beneath = report(&under);
    assert_eq!(beneath["level"], "fail", "{beneath}");
    assert!(
        beneath["fix"].as_str().unwrap().starts_with(&format!("make {} a directory writable by you", state.display()))
    );

    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let unset = report(Path::new(""));
    assert_eq!(
        unset["message"],
        format!("{} holds nothing yet; the first cargo run makes it", sb.home(".local/state/cargo-lane").display())
    );
    let fresh = report(&under);
    assert_eq!(fresh["level"], "ok", "{fresh}");
    assert_eq!(fresh["message"], format!("{} holds nothing yet; the first cargo run makes it", under.display()));
}

#[test]
fn a_lane_that_cannot_start_a_scope_warns_that_cargo_runs_unscoped() {
    let sb = Sandbox::healthy();
    let path = sb.install_lane();
    let empty = sb.at("empty-run");
    fs::create_dir_all(&empty).unwrap();
    let env = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", empty.to_str().unwrap())];
    let fix = "check `systemctl --user status`; cargo runs in the slice again once a scope starts";
    let busless = assert_problem(&sb, &env, "lane.slice", "warn", fix);
    assert_eq!(
        busless["message"],
        format!(
            "{} is not a socket, so cargo runs unscoped, outside cargo-lane.slice's cap",
            empty.join("bus").display()
        )
    );

    let bus = sb.bus();
    let env = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str())];
    fs::write(sb.at("tools/systemd-run"), "#!/bin/sh\nexit 1\n").unwrap();
    let refused = assert_problem(&sb, &env, "lane.slice", "warn", fix);
    assert_eq!(
        refused["message"],
        format!(
            "`{} --user --scope` starts no scope, so cargo runs unscoped, outside cargo-lane.slice's cap",
            sb.at("tools/systemd-run").display()
        )
    );

    let forced = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", empty.to_str().unwrap()), ("CARGO_LANE_SYSTEMD", "on")];
    let fails = assert_problem(&sb, &forced, "lane.slice", "warn", "unset CARGO_LANE_SYSTEMD");
    assert_eq!(
        fails["message"],
        format!(
            "{} is not a socket, so every cargo build, check, test and lint fails, since CARGO_LANE_SYSTEMD=on \
             forces a scope",
            empty.join("bus").display()
        )
    );

    fs::write(sb.at("tools/systemd-run"), "#!/bin/sh\n").unwrap();
    let on = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str()), ("CARGO_LANE_SYSTEMD", "on")];
    let (_, report, text) = sb.report(&on);
    assert_eq!(check(&report, "lane.slice")["level"], "ok", "{text}");
    let off = [("PATH", path.as_str()), ("XDG_RUNTIME_DIR", bus.as_str()), ("CARGO_LANE_SYSTEMD", "off")];
    let (_, report, text) = sb.report(&off);
    assert_eq!(
        check(&report, "lane.slice")["message"],
        "CARGO_LANE_SYSTEMD=off, so cargo runs outside cargo-lane.slice",
        "{text}"
    );
}
