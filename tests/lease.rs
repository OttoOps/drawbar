use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, flock};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const REAL_GIT: &str = "/usr/bin/git";
const LOCK: &str = "drawbar-lease.lock";
const TIMED_OUT: i32 = 75;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-lease-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        for sub in ["bin", "home", "common"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        symlink(DRAWBAR, dir.join("bin/git")).unwrap();
        Self(dir)
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn lock(&self) -> PathBuf {
        self.at("common").join(LOCK)
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.at("calls")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// A stand-in git that names `common/` as the common dir, logs every other call, then runs `body`.
    fn fake_git(&self, body: &str) -> PathBuf {
        let path = self.at("real/git");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo 'git version 2.56.0'; exit 0; fi\n\
             case \"$*\" in *--git-common-dir*) echo rev-parse >> '{calls}'; echo '{common}'; exit 0;; esac\n\
             echo \"$*\" >> '{calls}'\n{body}\n",
            calls = self.at("calls").display(),
            common = self.at("common").display(),
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn git(&self, real_git: &Path) -> Command {
        shim(&self.0, real_git)
    }

    fn config(&self, toml: &str) {
        let file = self.at("home/.config/drawbar/config.toml");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, toml).unwrap();
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn shim(root: &Path, real_git: &Path) -> Command {
    let mut cmd = Command::new(root.join("bin/git"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("DRAWBAR_REAL_GIT", real_git)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CEILING_DIRECTORIES", root)
        .current_dir(root)
        .stdin(Stdio::null());
    cmd
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn try_lock(path: &Path) -> Option<File> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).unwrap();
    flock(&file, FlockOperation::NonBlockingLockExclusive).ok().map(|()| file)
}

fn wait_for(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(found) = fs::read_to_string(path) {
            if found.ends_with('\n') {
                return found.trim().to_owned();
            }
        }
        assert!(Instant::now() < deadline, "{} never appeared", path.display());
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_with_timeout(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("shim did not exit");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn kill(name: &str, pid: &str) {
    assert!(Command::new("kill").args(["-s", name, pid]).status().unwrap().success());
}

fn alive(pid: &str) -> bool {
    Command::new("kill").args(["-0", pid]).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
}

#[test]
fn unleased_commands_never_resolve_the_common_dir_or_lock() {
    let sb = Sandbox::new();
    let real = sb.fake_git("");
    for args in [&["status"][..], &["diff"], &["rev-parse", "HEAD"], &["commit", "-m", "x"], &["add", "."]] {
        let _ = fs::remove_file(sb.at("calls"));
        let out = sb.git(&real).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(sb.log(), [format!("-c gc.auto=0 {}", args.join(" "))], "{args:?}");
    }
    assert!(!sb.lock().exists(), "an unleased command created the lock file");

    let _ = fs::remove_file(sb.at("calls"));
    assert!(sb.git(&real).args(["fetch", "--prune"]).status().unwrap().success());
    assert_eq!(
        sb.log(),
        ["rev-parse", "-c gc.autoDetach=false -c maintenance.autoDetach=false -c gc.auto=0 fetch --prune"]
    );
    assert!(sb.lock().exists());
}

#[test]
fn lease_timeout_exits_75_naming_the_lock_and_fuser() {
    let sb = Sandbox::new();
    let real = sb.fake_git("");
    let _held = try_lock(&sb.lock()).unwrap();
    let lock = sb.lock().display().to_string();

    let started = Instant::now();
    let out = sb.git(&real).arg("fetch").env("DRAWBAR_LEASE_WAIT", "1").output().unwrap();
    let elapsed = started.elapsed();
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(TIMED_OUT), "{out:?}");
    assert!(elapsed >= Duration::from_secs(1) && elapsed < Duration::from_secs(5), "took {elapsed:?}");
    assert_eq!(stderr.lines().count(), 1, "{stderr:?}");
    assert!(stderr.starts_with("drawbar: "), "{stderr:?}");
    assert!(stderr.contains(&format!("fuser -v {lock}")), "{stderr:?}");
    assert!(out.stdout.is_empty());
    assert_eq!(sb.log(), ["rev-parse"], "git ran without the lease");
}

#[test]
fn an_unreadable_lock_file_stops_git_with_exit_75() {
    let sb = Sandbox::new();
    let real = sb.fake_git("");
    fs::write(sb.lock(), "").unwrap();
    fs::set_permissions(sb.lock(), fs::Permissions::from_mode(0o000)).unwrap();
    let out = sb.git(&real).arg("fetch").output().unwrap();
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(TIMED_OUT), "{out:?}");
    assert_eq!(stderr.lines().count(), 1, "{stderr:?}");
    assert!(stderr.contains(&sb.lock().display().to_string()) && stderr.contains("git did not run"), "{stderr:?}");
    assert_eq!(sb.log(), ["rev-parse"], "git ran without the lease");
}

fn events(sb: &Sandbox) -> Vec<serde_json::Value> {
    let log = fs::read_to_string(sb.at("home/.local/state/drawbar/events.jsonl")).unwrap_or_default();
    log.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

#[test]
fn a_lease_wait_that_runs_out_is_logged_without_the_command_line() {
    let sb = Sandbox::new();
    let real = sb.fake_git("");
    let _held = try_lock(&sb.lock()).unwrap();
    let url = "https://acme:hunter2@example.com/acme/widgets.git";
    let out = sb.git(&real).args(["fetch", url]).env("DRAWBAR_LEASE_WAIT", "0").output().unwrap();
    assert_eq!(out.status.code(), Some(TIMED_OUT), "{out:?}");
    let log = sb.at("home/.local/state/drawbar/events.jsonl");
    let raw = fs::read_to_string(&log).unwrap();
    assert!(!raw.contains("hunter2") && !raw.contains("example.com"), "{raw}");
    assert_eq!(fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(log.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    let records = events(&sb);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record["src"], "shim");
    assert_eq!(record["event"], "lease");
    assert_eq!(record["repo"], sb.at("common").display().to_string());
    assert_eq!(record["cmd"], "fetch");
    assert_eq!(record["outcome"], "timed-out");
    assert_eq!(record["exit"], TIMED_OUT);
    assert_eq!(record["limit_secs"], 0);
    assert!(record.get("key").is_none(), "{record}");
}

#[test]
fn only_a_slow_lease_wait_is_logged() {
    let sb = Sandbox::new();
    let real = sb.fake_git("");
    assert!(sb.git(&real).arg("fetch").status().unwrap().success());
    assert!(events(&sb).is_empty());

    let held = try_lock(&sb.lock()).unwrap();
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        drop(held);
    });
    let out = sb.git(&real).args(["pull", "--rebase"]).env("XDG_STATE_HOME", sb.at("state")).output().unwrap();
    release.join().unwrap();
    assert!(out.status.success(), "{out:?}");
    let raw = fs::read_to_string(sb.at("state/drawbar/events.jsonl")).unwrap();
    let records: Vec<serde_json::Value> = raw.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!((records[0]["cmd"].as_str(), records[0]["outcome"].as_str()), (Some("pull"), Some("acquired")));
    assert!(records[0]["wait_ms"].as_u64().unwrap() >= 300, "{records:?}");
    assert!(records[0].get("exit").is_none());
}

#[test]
fn a_tight_umask_still_makes_a_usable_private_log() {
    let sb = Sandbox::new();
    let real = sb.fake_git("");
    let _held = try_lock(&sb.lock()).unwrap();
    let mut sh = Command::new("/bin/sh");
    sh.args(["-c", "umask 177; exec \"$0\" fetch"]).arg(sb.at("bin/git")).env_clear();
    for (name, value) in sb.git(&real).get_envs() {
        if let Some(value) = value {
            sh.env(name, value);
        }
    }
    let out = sh.env("DRAWBAR_LEASE_WAIT", "0").current_dir(&sb.0).output().unwrap();
    assert_eq!(out.status.code(), Some(TIMED_OUT), "{out:?}");
    let log = sb.at("home/.local/state/drawbar/events.jsonl");
    assert_eq!(fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(log.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    let registry = log.parent().unwrap().join("repositories");
    assert_eq!(fs::metadata(&registry).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::read_dir(&registry).unwrap().count(), 1);
    assert_eq!(events(&sb).len(), 1);
}

#[test]
fn a_log_that_cannot_be_written_changes_nothing_for_git() {
    let sb = Sandbox::new();
    let real = sb.fake_git("");
    fs::create_dir_all(sb.at("home/.local")).unwrap();
    fs::write(sb.at("home/.local/state"), "not a directory").unwrap();
    let _held = try_lock(&sb.lock()).unwrap();
    let out = sb.git(&real).arg("fetch").env("DRAWBAR_LEASE_WAIT", "0").output().unwrap();
    assert_eq!(out.status.code(), Some(TIMED_OUT), "{out:?}");
    assert_eq!(text(&out.stderr).lines().count(), 1, "{out:?}");
}

#[test]
fn lease_wait_comes_from_the_environment_then_the_config() {
    let sb = Sandbox::new();
    let real = sb.fake_git("");
    let _held = try_lock(&sb.lock()).unwrap();
    let timed = |cmd: &mut Command| {
        let started = Instant::now();
        let out = cmd.arg("pull").output().unwrap();
        assert_eq!(out.status.code(), Some(TIMED_OUT), "{out:?}");
        started.elapsed()
    };

    sb.config("[lease]\ntimeout_secs = 0\n");
    assert!(timed(&mut sb.git(&real)) < Duration::from_millis(900));
    sb.config("[lease]\ntimeout_secs = 100\n");
    assert!(timed(sb.git(&real).env("AGENT_GIT_LEASE_WAIT", "0")) < Duration::from_millis(900));
    assert!(
        timed(sb.git(&real).env("DRAWBAR_LEASE_WAIT", "0").env("AGENT_GIT_LEASE_WAIT", "100"))
            < Duration::from_millis(900)
    );
}

#[test]
#[cfg(target_os = "linux")]
fn git_and_its_children_never_inherit_the_lock() {
    let sb = Sandbox::new();
    let fds = sb.at("fds");
    let grandchild = sb.at("grandchild");
    let real = sb.fake_git(&format!(
        "ls -l /proc/$$/fd > '{fds}'\nsleep 30 </dev/null >/dev/null 2>&1 &\necho $! > '{gc}'",
        fds = fds.display(),
        gc = grandchild.display(),
    ));
    assert!(sb.git(&real).arg("fetch").status().unwrap().success());
    let pid = wait_for(&grandchild);
    assert!(alive(&pid));

    assert!(!fs::read_to_string(&fds).unwrap().contains(LOCK), "git inherited the lock fd");
    for fd in fs::read_dir(format!("/proc/{pid}/fd")).unwrap() {
        let target = fs::read_link(fd.unwrap().path()).unwrap_or_default();
        assert!(!target.ends_with(LOCK), "grandchild holds {}", target.display());
    }
    assert!(try_lock(&sb.lock()).is_some(), "the lease outlived the shim");
    kill("KILL", &pid);
}

#[test]
fn signals_sent_to_the_shim_reach_git_and_free_the_lease() {
    let sb = Sandbox::new();
    let flag = sb.at("flag");
    let real = sb.fake_git(&format!(
        "for s in TERM INT HUP QUIT; do trap \"echo $s > '{flag}.got'; exit 40\" $s; done\n\
         echo $$ > '{flag}.tmp' && mv '{flag}.tmp' '{flag}'\n\
         while :; do sleep 0.02; done",
        flag = flag.display(),
    ));
    for name in ["TERM", "INT", "HUP", "QUIT"] {
        let _ = fs::remove_file(&flag);
        let mut shim = sb.git(&real).arg("fetch").spawn().unwrap();
        let git = wait_for(&flag);
        assert_ne!(git, shim.id().to_string(), "a leased git must run as a child");
        assert!(try_lock(&sb.lock()).is_none(), "{name}: the shim does not hold the lease while git runs");

        kill(name, &shim.id().to_string());
        let status = wait_with_timeout(&mut shim);
        assert_eq!(status.code(), Some(40), "{name}: {status:?}");
        assert_eq!(wait_for(&flag.with_extension("got")), name);
        assert!(try_lock(&sb.lock()).is_some(), "{name}: the lease outlived the shim");
    }
}

#[test]
fn killing_the_shim_outright_frees_the_lease() {
    let sb = Sandbox::new();
    let flag = sb.at("flag");
    let real = sb.fake_git(&format!(
        "echo $$ > '{flag}.tmp' && mv '{flag}.tmp' '{flag}'\nwhile :; do sleep 0.02; done",
        flag = flag.display()
    ));
    let mut shim = sb.git(&real).arg("gc").spawn().unwrap();
    let git = wait_for(&flag);
    shim.kill().unwrap();
    assert_eq!(wait_with_timeout(&mut shim).signal(), Some(9));
    assert!(alive(&git));
    assert!(try_lock(&sb.lock()).is_some(), "orphaned git still holds the lease");
    kill("KILL", &git);
}

#[test]
fn leased_git_passes_exit_codes_and_signal_deaths_through() {
    let sb = Sandbox::new();
    let real = sb.fake_git(
        "for a; do last=$a; done\ncase \"$last\" in [0-9]*) exit \"$last\";; *) kill -s \"$last\" $$; sleep 5;; esac",
    );
    for code in [0, 1, 128, 200, 255] {
        let status = sb.git(&real).args(["fetch", "origin", &code.to_string()]).status().unwrap();
        assert_eq!(status.code(), Some(code));
    }
    for (name, signo) in [("TERM", 15), ("INT", 2), ("HUP", 1), ("QUIT", 3), ("KILL", 9), ("SEGV", 11)] {
        let status = sb.git(&real).args(["fetch", "origin", name]).status().unwrap();
        assert_eq!(status.signal(), Some(signo), "{name}: {status:?}");
        assert!(!status.core_dumped(), "{name}: the shim dumped core");
    }
    assert!(try_lock(&sb.lock()).is_some());
}

#[test]
fn git_before_2_31_still_takes_the_lease() {
    let sb = Sandbox::new();
    fs::create_dir_all(sb.at("widgets/sub")).unwrap();
    fs::create_dir_all(sb.at("widgets/.git")).unwrap();
    let flag = sb.at("flag");
    let real = sb.at("old/git");
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = --version ]; then echo 'git version 2.25.1'; exit 0; fi\n\
         case \"$*\" in *--path-format=absolute*) echo --path-format=absolute;; esac\n\
         case \"$*\" in *--git-common-dir*) echo ../.git; exit 0;; esac\n\
         echo $$ > '{flag}.tmp' && mv '{flag}.tmp' '{flag}'\nsleep 1",
        flag = flag.display()
    );
    fs::write(&real, script).unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();

    let mut shim = sb.git(&real).args(["-C", "widgets", "-C", "sub", "fetch"]).spawn().unwrap();
    wait_for(&flag);
    let lock = sb.at("widgets/.git").join(LOCK);
    assert!(try_lock(&lock).is_none(), "the shim does not hold {}", lock.display());
    assert!(wait_with_timeout(&mut shim).success());
}

#[test]
fn outside_a_repository_git_runs_unleased_and_reports_its_own_error() {
    let sb = Sandbox::new();
    let out: Output = sb.git(Path::new(REAL_GIT)).arg("fetch").output().unwrap();
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(128), "{out:?}");
    assert!(stderr.contains("not a git repository"), "{stderr:?}");
    assert!(!stderr.contains("drawbar:"), "{stderr:?}");
}

fn real_git(dir: &Path, args: &[&str]) {
    let out = Command::new(REAL_GIT)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Acme Bot")
        .env("GIT_AUTHOR_EMAIL", "bot@acme.example")
        .env("GIT_COMMITTER_NAME", "Acme Bot")
        .env("GIT_COMMITTER_EMAIL", "bot@acme.example")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
}

/// What git prints when two fetches in one clone race on the same ref or ref file. Without the
/// shim this workload fails about 40% of its fetches with hundreds of these.
const LOCAL_LOCK_RACES: [&str; 3] = ["cannot lock ref", "unable to update local ref", ".lock': File exists"];
/// The bare remote's own read race: `upload-pack` can advertise a branch the mover is deleting with
/// a null id. That happens inside the remote's process, so no client-side lease can prevent it.
const REMOTE_RACE: &str = "upload-pack: not our ref 0000000000000000000000000000000000000000";

/// Workers fetch, with and without `--prune`, across linked worktrees of one clone while another
/// clone keeps moving, deleting and recreating branches on the shared bare remote.
#[test]
fn concurrent_fetches_across_worktrees_never_lose_a_ref_lock() {
    const WORKERS: usize = 8;
    const ROUNDS: usize = 12;
    const BRANCHES: usize = 24;
    let sb = Sandbox::new();
    let root = &sb.0;
    real_git(root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    real_git(&sb.at("remote.git"), &["config", "receive.autogc", "false"]);
    real_git(root, &["clone", "-q", "remote.git", "pusher"]);
    let pusher = sb.at("pusher");
    real_git(&pusher, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    let all: Vec<String> = (0..BRANCHES).map(|b| format!("HEAD:refs/heads/b{b}")).collect();
    let mut push = vec!["push", "-q", "origin", "HEAD:refs/heads/main"];
    push.extend(all.iter().map(String::as_str));
    real_git(&pusher, &push);
    real_git(root, &["clone", "-q", "remote.git", "clone"]);
    let clone = sb.at("clone");
    for w in 0..WORKERS {
        real_git(&clone, &["worktree", "add", "-q", "-b", &format!("w{w}"), &format!("../wt{w}")]);
    }

    let stop = Arc::new(AtomicBool::new(false));
    let mover = {
        let stop = Arc::clone(&stop);
        let pusher = pusher.clone();
        thread::spawn(move || {
            let mut round = 0usize;
            while !stop.load(Ordering::Relaxed) {
                real_git(&pusher, &["commit", "-q", "--allow-empty", "-m", &format!("move {round}")]);
                let moved: Vec<String> =
                    (0..BRANCHES).filter(|b| (b + round) % 3 != 0).map(|b| format!("+HEAD:refs/heads/b{b}")).collect();
                let gone: Vec<String> =
                    (0..BRANCHES).filter(|b| (b + round) % 3 == 0).map(|b| format!(":refs/heads/b{b}")).collect();
                let mut push = vec!["push", "-q", "origin", "+HEAD:refs/heads/main"];
                push.extend(moved.iter().chain(&gone).map(String::as_str));
                real_git(&pusher, &push);
                round += 1;
            }
            round
        })
    };

    let start = Arc::new(Barrier::new(WORKERS));
    let workers: Vec<_> = (0..WORKERS)
        .map(|w| {
            let root = root.clone();
            let start = Arc::clone(&start);
            thread::spawn(move || {
                start.wait();
                (0..ROUNDS)
                    .map(|round| {
                        let mut args = vec!["-C".to_owned(), format!("wt{w}"), "fetch".into(), "-q".into()];
                        if (w + round) % 2 == 0 {
                            args.push("--prune".into());
                        }
                        args.push("origin".into());
                        let out = shim(&root, Path::new(REAL_GIT)).env("DRAWBAR_LEASE_WAIT", "60").args(&args).output();
                        (args, out.unwrap())
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().flat_map(|w| w.join().unwrap()).collect();
    stop.store(true, Ordering::Relaxed);
    let moves = mover.join().unwrap();

    let report = |(args, out): &(Vec<String>, Output)| format!("{args:?} -> {:?}: {}", out.status, text(&out.stderr));
    let lock_races: Vec<String> = results
        .iter()
        .filter(|(_, out)| LOCAL_LOCK_RACES.iter().any(|sig| text(&out.stderr).contains(sig)))
        .map(report)
        .collect();
    assert!(lock_races.is_empty(), "{} fetches lost a local lock race:\n{}", lock_races.len(), lock_races.join("\n"));
    let other: Vec<String> = results
        .iter()
        .filter(|(_, out)| !out.status.success() && !text(&out.stderr).contains(REMOTE_RACE))
        .map(report)
        .collect();
    assert!(other.is_empty(), "fetches failed:\n{}", other.join("\n"));
    let ok = results.iter().filter(|(_, out)| out.status.success()).count();
    assert!(ok * 10 >= results.len() * 9, "only {ok} of {} fetches succeeded", results.len());
    assert!(moves > 1, "the remote only moved {moves} times");
    assert!(clone.join(".git").join(LOCK).exists(), "the lease was not taken in the common dir");
}
