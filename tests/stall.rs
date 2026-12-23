#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, flock};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const REAL_GIT: &str = "/usr/bin/git";
const TEMPFAIL: i32 = 75;

/// A clone whose `origin` works and whose `hung` remote runs `ssh`, a stand-in that never answers.
/// It lives under `/tmp`, whose short path keeps drawbard's socket path within its limit.
struct Sandbox {
    dir: PathBuf,
    daemon: Option<Child>,
}

impl Sandbox {
    fn new(stall_secs: u64) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-stall-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = Path::new("/tmp").canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        for sub in ["bin", "home/.config/drawbar", "common"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        fs::DirBuilder::new().mode(0o700).create(dir.join("run")).unwrap();
        symlink(DRAWBAR, dir.join("bin/git")).unwrap();
        fs::write(dir.join("home/.config/drawbar/config.toml"), format!("[lease]\nfetch_stall_secs = {stall_secs}\n"))
            .unwrap();
        let sb = Self { dir, daemon: None };
        sb.script("ssh", "echo $$ >> ssh.pids\nexec sleep 300");
        sb
    }

    fn with_clone(self) -> Self {
        self.real(&["init", "-q", "--bare", "-b", "main", "remote.git"], "");
        self.real(&["clone", "-q", "remote.git", "clone"], "");
        self.real(&["commit", "-q", "--allow-empty", "-m", "first"], "clone");
        self.real(&["push", "-q", "origin", "HEAD:main"], "clone");
        self.real(&["remote", "add", "hung", "ssh://git@example.invalid/acme/widgets.git"], "clone");
        self
    }

    fn with_daemon(mut self) -> Self {
        let log = File::create(self.at("daemon.log")).unwrap();
        let child = Command::new(DRAWBAR)
            .arg("daemon")
            .env_clear()
            .envs(self.env())
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(self.at("run/drawbar/drawbard.sock")).is_err() {
            assert!(Instant::now() < deadline, "drawbard never listened");
            thread::sleep(Duration::from_millis(10));
        }
        self
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    fn script(&self, rel: &str, body: &str) -> PathBuf {
        let path = self.at(rel);
        fs::write(&path, format!("#!/bin/sh\ncd '{}' || exit 1\n{body}\n", self.dir.display())).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A stand-in git that names `common/` as the common dir and runs `body` for anything else.
    fn fake_git(&self, body: &str) -> PathBuf {
        self.script(
            "real-git",
            &format!(
                "if [ \"$1\" = --version ]; then echo 'git version 2.56.0'; exit 0; fi\n\
                 case \"$*\" in *--git-common-dir*) echo \"$PWD/common\"; exit 0;; esac\n{body}"
            ),
        )
    }

    fn env(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("PATH", "/usr/bin:/bin".into()),
            ("HOME", self.at("home")),
            ("XDG_CACHE_HOME", self.at("cache")),
            ("XDG_RUNTIME_DIR", self.at("run")),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_SSH", self.at("ssh")),
            ("LANG", "C".into()),
        ]
    }

    fn real(&self, args: &[&str], dir: &str) {
        let out = Command::new(REAL_GIT)
            .args(["-c", "user.name=Acme", "-c", "user.email=dev@example.com"])
            .args(args)
            .env_clear()
            .envs(self.env())
            .current_dir(self.at(dir))
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// `git <args>` through the shim in `dir`, in a session of its own, so it has no controlling
    /// terminal however the tests were started.
    fn git(&self, real: &Path, dir: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new("/usr/bin/setsid");
        cmd.arg("--wait")
            .arg(self.at("bin/git"))
            .args(args)
            .env_clear()
            .envs(self.env())
            .env("DRAWBAR_REAL_GIT", real)
            .env("DRAWBAR_LEASE_WAIT", "40")
            .current_dir(self.at(dir))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn ssh_pids(&self) -> Vec<String> {
        fs::read_to_string(self.at("ssh.pids")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn wait_for_ssh(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.ssh_pids().is_empty() {
            assert!(Instant::now() < deadline, "the fetch never started its ssh");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn lease_is_free(&self, common: &str) -> bool {
        let file = File::open(self.at(common).join("drawbar-lease.lock")).unwrap();
        flock(&file, FlockOperation::NonBlockingLockExclusive).is_ok()
    }

    /// The event log's `event` records, once it holds `count`. drawbard appends each after its answer.
    fn events(&self, event: &str, count: usize) -> Vec<serde_json::Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let log = fs::read_to_string(self.at("home/.local/state/drawbar/events.jsonl")).unwrap_or_default();
            let whole = log.split_inclusive('\n').filter(|line| line.ends_with('\n'));
            let records = whole.map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
            let records: Vec<_> = records.filter(|record| record["event"] == event).collect();
            if records.len() >= count {
                return records;
            }
            assert!(Instant::now() < deadline, "the event log has no {count} {event} records: {log}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        for pid in self.ssh_pids().iter().filter(|pid| alive(pid)) {
            let _ = Command::new("kill").args(["-9", pid]).status();
        }
        if let Some(daemon) = &mut self.daemon {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn alive(pid: &str) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z "))
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A fetch hangs on its ssh and holds the lease; one that starts after it must still succeed.
fn a_hung_fetch_is_ended(sb: &Sandbox, real: &Path) {
    let hung = sb.git(real, "clone", &["fetch", "hung"]).spawn().unwrap();
    sb.wait_for_ssh();
    assert!(!sb.lease_is_free("clone/.git"), "the hung fetch does not hold the lease");
    let started = Instant::now();
    let next = sb.git(real, "clone", &["fetch", "origin"]).output().unwrap();
    assert!(next.status.success(), "{:?}: {}", next.status, stderr(&next));
    assert!(started.elapsed() < Duration::from_secs(12), "waited {:?}", started.elapsed());
    assert!(sb.ssh_pids().iter().all(|pid| !alive(pid)), "the hung fetch's ssh outlived its lease");

    let out = hung.wait_with_output().unwrap();
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(TEMPFAIL), "{:?}: {err}", out.status);
    let ours: Vec<&str> = err.lines().filter(|line| line.starts_with("drawbar: ")).collect();
    assert_eq!(ours.len(), 1, "{err}");
    assert!(ours[0].contains("no progress") && ours[0].contains("lease.fetch_stall_secs"), "{err}");
}

#[test]
fn a_hung_fetch_is_ended_and_the_next_one_runs() {
    let sb = Sandbox::new(1).with_clone();
    a_hung_fetch_is_ended(&sb, Path::new(REAL_GIT));
    let stalls = sb.events("stalled", 1);
    assert_eq!(stalls.len(), 1, "{stalls:?}");
    let common = sb.at("clone/.git").display().to_string();
    assert_eq!((&stalls[0]["src"], &stalls[0]["repo"]), (&"shim".into(), &common.into()));
    assert_eq!((stalls[0]["limit_secs"].as_u64(), stalls[0]["exit"].as_i64()), (Some(1), Some(75)));
}

#[test]
fn drawbard_ends_a_hung_fetch_and_the_next_one_runs() {
    let sb = Sandbox::new(1).with_clone().with_daemon();
    a_hung_fetch_is_ended(&sb, Path::new(REAL_GIT));
    let mut fetches = sb.events("fetch", 2);
    fetches.sort_by_key(|record| record["exit"].as_i64());
    assert_eq!(fetches.len(), 2, "{fetches:?}");
    assert_eq!(fetches[0]["exit"].as_i64(), Some(0));
    assert_eq!((fetches[1]["exit"].as_i64(), fetches[1]["error"].as_str()), (Some(75), Some("timeout")));
}

#[test]
fn drawbard_ends_a_hung_fetch_whose_git_closed_its_output() {
    let sb = Sandbox::new(1).with_clone().with_daemon();
    let body = "cd \"$OLDPWD\"\ncase \"$*\" in *hung*) exec >/dev/null 2>&1;; esac\nexec";
    let wrapper = sb.script("wrapper", &format!("{body} {REAL_GIT} \"$@\""));
    a_hung_fetch_is_ended(&sb, &wrapper);
}

/// The ssh is a wrapper that survives `SIGTERM` and starts another one when the first is ended.
fn a_retry_is_ended_too(sb: &Sandbox) {
    sb.script("ssh", "trap : TERM\nwhile :; do sh -c 'echo $$ >> ssh.pids; exec sleep 300'; done");
    let mut hung = sb.git(Path::new(REAL_GIT), "clone", &["fetch", "hung"]);
    let status = hung.stderr(Stdio::null()).status().unwrap();
    assert_eq!(status.code(), Some(TEMPFAIL), "{status:?}");
    let pids = sb.ssh_pids();
    assert!(pids.len() > 1, "the wrapper never retried");
    assert!(pids.iter().all(|pid| !alive(pid)), "a process the fetch started outlived it");
}

#[test]
fn a_retry_started_while_a_fetch_is_ended_is_ended_too() {
    a_retry_is_ended_too(&Sandbox::new(1).with_clone());
}

#[test]
fn a_retry_started_while_drawbard_ends_a_fetch_is_ended_too() {
    a_retry_is_ended_too(&Sandbox::new(1).with_clone().with_daemon());
}

#[test]
fn a_fetch_that_makes_any_progress_is_left_alone() {
    let trickle = "i=0; while [ $i -lt 14 ]; do printf . >&2; sleep 0.25; i=$((i + 1)); done";
    let busy = "i=0; while [ $i -lt 9000000 ]; do i=$((i + 1)); done";
    for (name, body) in [("trickle", trickle), ("busy", busy)] {
        let sb = Sandbox::new(1);
        let real = sb.fake_git(body);
        let started = Instant::now();
        let out = sb.git(&real, "", &["fetch"]).output().unwrap();
        assert!(out.status.success(), "{name}: {:?}: {}", out.status, stderr(&out));
        assert!(started.elapsed() > Duration::from_secs(3), "{name} ran only {:?}", started.elapsed());
    }
}

/// Serves one HTTP connection at a time with `answer`, which gets the request's stream.
fn http(answer: fn(TcpStream)) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/acme/widgets.git", listener.local_addr().unwrap());
    thread::spawn(move || listener.incoming().flatten().for_each(answer));
    url
}

#[test]
fn a_fetch_whose_http_server_never_answers_is_ended() {
    let sb = Sandbox::new(1).with_clone();
    let url = http(|stream| {
        thread::sleep(Duration::from_secs(60));
        drop(stream);
    });
    let started = Instant::now();
    let out = sb.git(Path::new(REAL_GIT), "clone", &["fetch", &url]).output().unwrap();
    assert_eq!(out.status.code(), Some(TEMPFAIL), "{:?}: {}", out.status, stderr(&out));
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

#[test]
fn a_slow_list_of_refs_over_http_is_progress() {
    let sb = Sandbox::new(1).with_clone();
    let url = http(|mut stream| {
        let _ = stream.read(&mut [0; 4096]);
        let kind = "application/x-git-upload-pack-advertisement";
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n\r\n001e# service=git-upload-pack\n0000");
        for i in 0..160 {
            for j in 0..16 {
                let line = format!("{:040x} refs/heads/branch-{i:04}-{j:04}\n", i * 16 + j + 1);
                let _ = write!(stream, "{:04x}{line}", line.len() + 4);
            }
            thread::sleep(Duration::from_millis(25));
        }
    });
    let started = Instant::now();
    let out = sb.git(Path::new(REAL_GIT), "clone", &["-c", "protocol.version=0", "fetch", &url]).output().unwrap();
    assert!(started.elapsed() > Duration::from_secs(3), "{:?}: {}", started.elapsed(), stderr(&out));
    assert!(!stderr(&out).contains("drawbar:"), "{:?}: {}", out.status, stderr(&out));
}

#[test]
fn only_a_fetch_is_ended_and_zero_turns_it_off() {
    for (stall_secs, args) in [(1, &["gc"][..]), (1, &["pull"]), (0, &["fetch"])] {
        let sb = Sandbox::new(stall_secs);
        let real = sb.fake_git("sleep 4");
        let out = sb.git(&real, "", args).output().unwrap();
        assert!(out.status.success(), "{args:?} with {stall_secs}: {:?}: {}", out.status, stderr(&out));
    }
}

#[test]
fn the_lease_stays_held_until_every_process_of_the_fetch_is_gone() {
    let sb = Sandbox::new(1);
    let real = sb.fake_git("(trap '' TERM; echo $$ > parent; sh -c 'echo $PPID' > stubborn; sleep 300) & wait");
    let mut shim = sb.git(&real, "", &["fetch"]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let pid = loop {
        assert!(Instant::now() < deadline, "the fetch never started");
        match fs::read_to_string(sb.at("stubborn")) {
            Ok(pid) if pid.ends_with('\n') => break pid.trim().to_owned(),
            _ => thread::sleep(Duration::from_millis(5)),
        }
    };
    while shim.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the stalled fetch was never ended");
        if sb.lease_is_free("common") {
            assert!(!alive(&pid), "the lease was free while {pid} of the fetch was running");
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!alive(&pid));
    assert_eq!(shim.wait().unwrap().code(), Some(TEMPFAIL));
}
