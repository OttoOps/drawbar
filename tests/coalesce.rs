use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const REAL_GIT: &str = "/usr/bin/git";
const SEATED: Duration = Duration::from_millis(2000);

/// A bare remote, a full clone and a shallow clone of it, and a shim on `bin/git`. Each clone
/// fetches through a stand-in upload-pack that logs `start`, holds the fetch until the `go` file
/// exists, then logs `end`, so the log counts real network fetches and shows whether two ran at
/// once. It lives under `/tmp`, whose short path keeps the socket path within the 104 bytes macOS
/// allows.
struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-coalesce-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = Path::new("/tmp").canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).unwrap();
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::DirBuilder::new().mode(0o700).create(dir.join("run")).unwrap();
        symlink(DRAWBAR, dir.join("bin/git")).unwrap();
        let sb = Self(dir);
        sb.real(&["init", "-q", "--bare", "-b", "main", "remote.git"], "");
        sb.real(&["clone", "-q", "remote.git", "seed"], "");
        for message in ["first", "second", "third"] {
            sb.real(&["commit", "-q", "--allow-empty", "-m", message], "seed");
        }
        sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
        sb.real(&["clone", "-q", "remote.git", "clone"], "");
        let url = format!("file://{}", sb.at("remote.git").display());
        sb.real(&["clone", "-q", "--depth=1", &url, "shallow"], "");
        sb.real(&["remote", "add", "broken", &sb.at("missing.git").display().to_string()], "clone");
        let script = format!(
            "#!/bin/sh\necho start >> '{log}'\nwhile [ ! -e '{go}' ]; do sleep 0.05; done\necho end >> '{log}'\n\
             exec {REAL_GIT} upload-pack \"$@\"\n",
            log = sb.at("fetches").display(),
            go = sb.at("go").display(),
        );
        fs::write(sb.at("upload-pack"), script).unwrap();
        fs::set_permissions(sb.at("upload-pack"), fs::Permissions::from_mode(0o755)).unwrap();
        for clone in ["clone", "shallow"] {
            sb.real(&["config", "remote.origin.uploadpack", &sb.at("upload-pack").display().to_string()], clone);
        }
        sb
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn env(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("PATH", "/usr/bin:/bin".into()),
            ("HOME", self.at("home")),
            ("XDG_CACHE_HOME", self.at("cache")),
            ("XDG_RUNTIME_DIR", self.at("run")),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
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

    /// `git <args>` through the shim in `dir`.
    fn git(&self, dir: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(self.at("bin/git"));
        cmd.args(args)
            .env_clear()
            .envs(self.env())
            .env("DRAWBAR_REAL_GIT", REAL_GIT)
            .current_dir(self.at(dir))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn fetches(&self) -> Vec<String> {
        fs::read_to_string(self.at("fetches")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn starts(&self) -> usize {
        self.fetches().iter().filter(|line| *line == "start").count()
    }

    fn go(&self) {
        fs::write(self.at("go"), "").unwrap();
    }

    fn socket(&self) -> PathBuf {
        self.at("run/drawbar/drawbard.sock")
    }

    fn daemon(&self) -> Daemon {
        let mut child = Command::new(DRAWBAR)
            .arg("daemon")
            .env_clear()
            .envs(self.env())
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(self.at("daemon.log")).unwrap())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(self.socket()).is_err() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("drawbard exited {status}: {}", fs::read_to_string(self.at("daemon.log")).unwrap());
            }
            assert!(Instant::now() < deadline, "drawbard never listened");
            thread::sleep(Duration::from_millis(10));
        }
        Daemon(child)
    }

    /// Starts every command, waits for them to be seated, and checks that only one real fetch has
    /// started; then opens the gate and returns their outputs in order.
    fn race(&self, commands: Vec<Command>) -> Vec<Output> {
        let children: Vec<Child> = commands.into_iter().map(|mut cmd| cmd.spawn().unwrap()).collect();
        thread::sleep(SEATED);
        assert_eq!(self.starts(), 1, "fetches ran at once or none ran: {:?}", self.fetches());
        self.go();
        children.into_iter().map(|child| child.wait_with_output().unwrap()).collect()
    }

    /// The commit a ref in `dir` names.
    fn rev(&self, dir: &str, name: &str) -> String {
        let out = Command::new(REAL_GIT)
            .args(["rev-parse", "--verify", "-q", name])
            .env_clear()
            .envs(self.env())
            .current_dir(self.at(dir))
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Daemon(Child);

impl Daemon {
    fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.0), signal).unwrap();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn assert_clean(outputs: &[Output]) {
    for out in outputs {
        let err = stderr(out);
        assert!(out.status.success(), "{:?}: {err}", out.status);
        assert!(!err.contains("cannot lock ref") && !err.contains("unable to update local ref"), "{err}");
    }
}

/// The log of a run where no two fetches overlapped: `start` and `end` alternate.
fn assert_serial(log: &[String]) {
    let expected: Vec<&str> = (0..log.len()).map(|i| if i % 2 == 0 { "start" } else { "end" }).collect();
    assert_eq!(log, expected.as_slice(), "fetches overlapped");
}

/// Commits to the remote's `main` every few milliseconds until dropped.
struct Mover<'a> {
    stop: &'a AtomicBool,
}

impl Drop for Mover<'_> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[test]
fn sixteen_identical_fetches_make_at_most_two_real_fetches_with_no_ref_lock_failures() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    let stop = AtomicBool::new(false);
    let outputs = thread::scope(|scope| {
        let mover = Mover { stop: &stop };
        let pushes = scope.spawn(|| {
            let mut pushes = 0;
            while !stop.load(Ordering::Relaxed) {
                sb.real(&["commit", "-q", "--allow-empty", "-m", "moving"], "seed");
                sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
                pushes += 1;
            }
            pushes
        });
        let children: Vec<Child> = (0..16).map(|_| sb.git("clone", &["fetch", "origin"]).spawn().unwrap()).collect();
        thread::sleep(SEATED);
        sb.go();
        let outputs: Vec<Output> = children.into_iter().map(|child| child.wait_with_output().unwrap()).collect();
        drop(mover);
        assert!(pushes.join().unwrap() > 1, "the remote branch never moved");
        outputs
    });
    assert_clean(&outputs);
    let log = sb.fetches();
    assert_serial(&log);
    assert!((1..=2).contains(&sb.starts()), "{log:?}");
    let fetched = sb.rev("clone", "refs/remotes/origin/main");
    assert!(!fetched.is_empty() && sb.rev("remote.git", &format!("{fetched}^{{commit}}")) == fetched);
}

#[test]
fn fetches_that_could_differ_each_fetch_under_the_lease_while_identical_ones_share() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    let fetch = |args: &[&str], var: Option<(&str, &str)>| {
        let mut cmd = sb.git("shallow", args);
        if let Some((name, value)) = var {
            cmd.env(name, value);
        }
        cmd
    };
    let outputs = sb.race(vec![
        fetch(&["fetch", "origin"], None),
        fetch(&["fetch", "origin"], None),
        fetch(&["fetch", "origin", "+refs/heads/main:refs/remotes/origin/custom"], None),
        fetch(&["fetch", "--depth=1", "origin"], None),
        fetch(&["fetch", "--unshallow", "origin"], None),
        fetch(&["fetch", "origin"], Some(("GIT_SSH_COMMAND", "ssh -i /nonexistent/acme-key"))),
        fetch(&["fetch", "origin"], Some(("GIT_ASKPASS", "/bin/true"))),
    ]);
    assert_clean(&outputs);
    let log = sb.fetches();
    assert_serial(&log);
    assert_eq!(sb.starts(), 6, "{log:?}");
    assert!(!sb.rev("shallow", "refs/remotes/origin/custom").is_empty());
}

#[test]
fn with_no_daemon_every_fetch_takes_the_lease() {
    let sb = Sandbox::new();
    let outputs = sb.race((0..4).map(|_| sb.git("clone", &["fetch", "origin"])).collect());
    assert_clean(&outputs);
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 4);
}

#[test]
fn a_killed_daemon_leaves_a_stale_socket_that_every_fetch_falls_back_from() {
    let sb = Sandbox::new();
    let mut daemon = sb.daemon();
    daemon.signal(Signal::KILL);
    daemon.0.wait().unwrap();
    assert!(sb.socket().exists());
    let outputs = sb.race((0..4).map(|_| sb.git("clone", &["fetch", "origin"])).collect());
    assert_clean(&outputs);
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 4);
}

#[test]
fn stopping_the_daemon_fails_no_fetch() {
    let sb = Sandbox::new();
    let mut daemon = sb.daemon();
    let held: Vec<Child> = (0..8).map(|_| sb.git("clone", &["fetch", "origin"]).spawn().unwrap()).collect();
    thread::sleep(SEATED);
    assert_eq!(sb.starts(), 1);
    daemon.signal(Signal::TERM);
    let deadline = Instant::now() + Duration::from_secs(10);
    while sb.socket().exists() {
        assert!(Instant::now() < deadline, "the stopping daemon kept its socket");
        thread::sleep(Duration::from_millis(10));
    }
    let after: Vec<Child> = (0..4).map(|_| sb.git("clone", &["fetch", "origin"]).spawn().unwrap()).collect();
    thread::sleep(Duration::from_millis(500));
    sb.go();
    let outputs: Vec<Output> = held.into_iter().chain(after).map(|child| child.wait_with_output().unwrap()).collect();
    assert_clean(&outputs);
    assert!(daemon.0.wait().unwrap().success());
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 5, "{:?}", sb.fetches());
}

#[test]
fn a_failed_fetch_reports_the_same_status_and_stderr_through_the_daemon() {
    let sb = Sandbox::new();
    sb.go();
    let alone = sb.git("clone", &["fetch", "broken"]).output().unwrap();
    let _daemon = sb.daemon();
    let shared = sb.git("clone", &["fetch", "broken"]).output().unwrap();
    assert_eq!(alone.status.code(), Some(128), "{}", stderr(&alone));
    assert_eq!(shared.status.code(), alone.status.code());
    assert_eq!(stderr(&shared), stderr(&alone));
    assert_eq!(shared.stdout, alone.stdout);
}

#[test]
fn a_fetch_the_daemon_refuses_runs_on_its_own() {
    use std::io::Write;
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    sb.go();
    let mut child = sb.git("clone", &["fetch", "--stdin", "origin"]).stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"+refs/heads/main:refs/remotes/origin/from-stdin\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(sb.starts(), 1);
    assert_eq!(sb.rev("clone", "refs/remotes/origin/from-stdin"), sb.rev("remote.git", "main"));
}

#[test]
fn an_answer_for_a_directory_that_was_replaced_is_not_used() {
    let sb = Sandbox::new();
    sb.go();
    let git = sb.at("pausing-git");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" rev-parse --git-common-dir \"*)\n\
         n=$(($(cat '{count}' 2>/dev/null || echo 0) + 1)); echo $n > '{count}'\n\
         if [ $n = 2 ]; then while [ ! -e '{resume}' ]; do sleep 0.05; done; fi;;\nesac\nexec {REAL_GIT} \"$@\"\n",
        count = sb.at("count").display(),
        resume = sb.at("resume").display(),
    );
    fs::write(&git, script).unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let _daemon = sb.daemon();
    let child = sb.git("clone", &["fetch", "origin"]).env("DRAWBAR_REAL_GIT", &git).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(sb.at("count")).unwrap_or_default().trim() != "2" {
        assert!(Instant::now() < deadline, "drawbard never asked for the common dir");
        thread::sleep(Duration::from_millis(10));
    }
    fs::rename(sb.at("clone"), sb.at("moved")).unwrap();
    sb.real(&["clone", "-q", "remote.git", "clone"], "");
    fs::write(sb.at("resume"), "").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(sb.at("moved/.git/FETCH_HEAD").exists(), "the caller's own repository was not fetched");
    assert!(!sb.at("clone/.git/FETCH_HEAD").exists(), "the repository put in its place was fetched");
}

#[test]
fn the_daemon_waits_for_the_lease_as_long_as_the_caller_would() {
    use rustix::fs::{FlockOperation, flock};
    let sb = Sandbox::new();
    sb.go();
    let _daemon = sb.daemon();
    let config = sb.at("caller-config/drawbar/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[lease]\ntimeout_secs = 1\n").unwrap();
    let held = File::create(sb.at("clone/.git/drawbar-lease.lock")).unwrap();
    flock(&held, FlockOperation::LockExclusive).unwrap();
    let started = Instant::now();
    let out = sb.git("clone", &["fetch", "origin"]).env("XDG_CONFIG_HOME", sb.at("caller-config")).output().unwrap();
    assert_eq!(out.status.code(), Some(75), "{}", stderr(&out));
    assert!(stderr(&out).contains("gave up after 1s"), "{}", stderr(&out));
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    let out = sb
        .git("clone", &["fetch", "origin"])
        .env("XDG_CONFIG_HOME", sb.at("caller-config"))
        .env("DRAWBAR_LEASE_WAIT", "soon")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(75), "{}", stderr(&out));
    assert!(stderr(&out).contains("gave up after 1s"), "{}", stderr(&out));
    assert_eq!(stderr(&out).matches("ignoring DRAWBAR_LEASE_WAIT=soon").count(), 1, "{}", stderr(&out));
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    assert_eq!(sb.starts(), 0);
}

#[test]
fn identical_fetches_that_append_or_deepen_do_not_share() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    let append = sb.race(vec![
        sb.git("clone", &["fetch", "--append", "origin"]),
        sb.git("clone", &["fetch", "--append", "origin"]),
    ]);
    assert_clean(&append);
    let fetch_head = fs::read_to_string(sb.at("clone/.git/FETCH_HEAD")).unwrap();
    assert_eq!(fetch_head.lines().count(), 2, "{fetch_head}");
    let deepen: Vec<Child> =
        (0..2).map(|_| sb.git("shallow", &["fetch", "--deepen=1", "origin"]).spawn().unwrap()).collect();
    assert_clean(&deepen.into_iter().map(|child| child.wait_with_output().unwrap()).collect::<Vec<_>>());
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 4, "{:?}", sb.fetches());
}

/// A stand-in real git whose fetch also writes a line to stdout and one to stderr, as any git whose
/// fetch reports something would, on every git version.
fn talking_git(sb: &Sandbox) -> PathBuf {
    let git = sb.at("talking-git");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" fetch \"*) echo fetched; echo talking >&2;; esac\nexec {REAL_GIT} \"$@\"\n"
    );
    fs::write(&git, script).unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    git
}

#[test]
fn a_replay_to_a_closed_pipe_dies_of_sigpipe_as_git_would() {
    use std::os::unix::process::ExitStatusExt;
    let sb = Sandbox::new();
    let git = talking_git(&sb);
    let _daemon = sb.daemon();
    let mut child = sb.git("clone", &["fetch", "origin"]).env("DRAWBAR_REAL_GIT", &git).spawn().unwrap();
    drop(child.stdout.take());
    sb.go();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.signal(), Some(Signal::PIPE.as_raw()), "{:?}: {}", out.status, stderr(&out));
    assert_eq!(sb.starts(), 1);
}

#[test]
fn the_fetch_sees_the_callers_environment_unchanged() {
    let sb = Sandbox::new();
    sb.go();
    let git = sb.at("recording-git");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" fetch \"*) printf '%s\\n' \"$DRAWBAR_LEASE_WAIT\" >> '{log}';; esac\n\
         exec {REAL_GIT} \"$@\"\n",
        log = sb.at("waits").display(),
    );
    fs::write(&git, script).unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let _daemon = sb.daemon();
    let out = sb
        .git("clone", &["fetch", "origin"])
        .env("DRAWBAR_REAL_GIT", &git)
        .env("DRAWBAR_LEASE_WAIT", "007")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read_to_string(sb.at("waits")).unwrap(), "007\n");
    assert_eq!(sb.starts(), 1);
}

#[test]
fn a_replay_that_cannot_be_written_fails_as_git_would() {
    if !Path::new("/dev/full").exists() {
        return;
    }
    let sb = Sandbox::new();
    let git = talking_git(&sb);
    let _daemon = sb.daemon();
    sb.go();
    let out = sb
        .git("clone", &["fetch", "origin"])
        .env("DRAWBAR_REAL_GIT", &git)
        .stdout(File::create("/dev/full").unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(128), "{}", stderr(&out));
    assert!(stderr(&out).contains("cannot write git's output"), "{}", stderr(&out));
    let out = sb
        .git("clone", &["fetch", "origin"])
        .env("DRAWBAR_REAL_GIT", &git)
        .stderr(File::create("/dev/full").unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(128));
    assert_eq!(sb.starts(), 2);
}

#[test]
fn a_fetch_the_daemon_gave_up_on_finds_its_lease_again() {
    use rustix::fs::{FlockOperation, flock};
    let sb = Sandbox::new();
    sb.go();
    sb.real(&["clone", "-q", "remote.git", "other"], "");
    fs::create_dir(sb.at("linked")).unwrap();
    let gitfile = |dir: &str| fs::write(sb.at("linked/.git"), format!("gitdir: {}\n", sb.at(dir).display())).unwrap();
    gitfile("clone/.git");
    let hold = |dir: &str| {
        let file = File::create(sb.at(&format!("{dir}/.git/drawbar-lease.lock"))).unwrap();
        flock(&file, FlockOperation::LockExclusive).unwrap();
        file
    };
    let first = hold("clone");
    let _other = hold("other");
    let _daemon = sb.daemon();
    let child = sb.git("linked", &["fetch", "origin"]).env("DRAWBAR_LEASE_WAIT", "4").spawn().unwrap();
    thread::sleep(Duration::from_millis(1500));
    gitfile("other/.git");
    drop(first);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(75), "{}", stderr(&out));
    assert!(stderr(&out).contains("other/.git/drawbar-lease.lock"), "{}", stderr(&out));
    assert_eq!(sb.starts(), 0);
}

/// A `systemctl` that runs `drawbard.service` from its unit file as systemd would: stopping it
/// sends `SIGTERM` to the main process alone under `KillMode=mixed`, else to its whole process
/// group as the default `control-group` does, and waits for it to exit; `restart` stops it, then
/// starts its `ExecStart` with its `Environment`; `disable --now` stops it.
#[cfg(target_os = "linux")]
fn service_manager(sb: &Sandbox) -> PathBuf {
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> '{log}'
[ "$1" = --user ] || exit 2
unit="$HOME/.config/systemd/user/drawbard.service"
field() {{ sed -n "s/^$1=//p" "$unit" | sed -e "s|%h|$HOME|g" -e "s|%t|$XDG_RUNTIME_DIR|g"; }}
stop() {{
  pid=$(cat '{pid}' 2> /dev/null) || return 0
  if grep -qx KillMode=mixed "$unit"; then kill -TERM "$pid"; else kill -TERM "-$pid"; fi
  while kill -0 "$pid" 2> /dev/null; do sleep 0.05; done
  rm '{pid}'
}}
case "$2" in
  show-environment | daemon-reload | enable) ;;
  show)
    units=
    for arg; do
      [ -n "$units" ] && printf 'Id=%s\n\n' "$arg"
      [ "$arg" = -- ] && units=1
    done
    true ;;
  restart)
    stop
    env -i HOME="$HOME" $(field Environment) $(field ExecStart) < /dev/null >> '{daemon_log}' 2>&1 &
    echo $! > '{pid}' ;;
  disable) stop ;;
  *) exit 1 ;;
esac
"#,
        log = sb.at("systemctl.log").display(),
        daemon_log = sb.at("daemon.log").display(),
        pid = sb.at("drawbard.pid").display(),
    );
    let path = sb.at("systemctl");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(target_os = "linux")]
impl Sandbox {
    fn drawbar(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(DRAWBAR);
        cmd.args(args)
            .env_clear()
            .envs(self.env())
            .env("DRAWBAR_SYSTEMCTL", service_manager(self))
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Installs drawbar with `--drawbard`, waits for drawbard to listen, then edits the unit file
    /// `install` wrote, which the stand-in `systemctl` reads again when it stops the service.
    fn install_service(&self, edit: impl Fn(&str) -> String) {
        let out = self.drawbar(&["install", "--drawbard"]).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        let unit = self.at("home/.config/systemd/user/drawbard.service");
        fs::write(&unit, edit(&fs::read_to_string(&unit).unwrap())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(self.socket()).is_err() {
            let log = fs::read_to_string(self.at("daemon.log")).unwrap_or_default();
            assert!(Instant::now() < deadline, "drawbard.service never listened: {log}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Holds eight fetches in drawbard's one real fetch, runs `drawbar uninstall`, which stops
    /// drawbard.service, starts four more fetches once the socket is gone, then lets them all finish.
    fn uninstall_mid_swarm(&self) -> (Vec<Output>, Output) {
        let held: Vec<Child> = (0..8).map(|_| self.git("clone", &["fetch", "origin"]).spawn().unwrap()).collect();
        thread::sleep(SEATED);
        assert_eq!(self.starts(), 1, "{:?}", self.fetches());
        let uninstall = self.drawbar(&["uninstall"]).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.socket().exists() {
            assert!(Instant::now() < deadline, "the stopping drawbard kept its socket");
            thread::sleep(Duration::from_millis(10));
        }
        let after: Vec<Child> = (0..4).map(|_| self.git("clone", &["fetch", "origin"]).spawn().unwrap()).collect();
        thread::sleep(Duration::from_millis(500));
        self.go();
        let outputs = held.into_iter().chain(after).map(|child| child.wait_with_output().unwrap()).collect();
        (outputs, uninstall.wait_with_output().unwrap())
    }
}

#[cfg(target_os = "linux")]
#[test]
fn stopping_drawbard_service_in_a_fetch_swarm_fails_no_fetch() {
    let sb = Sandbox::new();
    sb.install_service(str::to_owned);
    let (outputs, uninstall) = sb.uninstall_mid_swarm();
    assert!(uninstall.status.success(), "{}", stderr(&uninstall));
    assert_clean(&outputs);
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 5, "{:?}", sb.fetches());
    assert!(!sb.at("home/.config/systemd/user/drawbard.service").exists());
    assert!(sb.at("run/drawbar").symlink_metadata().is_err(), "uninstall left the socket directory");
    let calls = fs::read_to_string(sb.at("systemctl.log")).unwrap();
    assert!(calls.contains("--user disable --now drawbard.service\n"), "{calls}");
}

#[cfg(target_os = "linux")]
#[test]
fn without_kill_mode_mixed_stopping_drawbard_service_kills_its_fetch() {
    let sb = Sandbox::new();
    sb.install_service(|unit| unit.replace("KillMode=mixed\n", ""));
    let (outputs, uninstall) = sb.uninstall_mid_swarm();
    assert!(uninstall.status.success(), "{}", stderr(&uninstall));
    assert!(outputs[..8].iter().all(|out| !out.status.success()), "the held fetches survived SIGTERM");
    assert_clean(&outputs[8..]);
}
