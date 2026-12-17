use std::borrow::BorrowMut;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::Signal;

mod reap;

use reap::{Daemon, Group};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const REAL_GIT: &str = "/usr/bin/git";
const SEATED: Duration = Duration::from_millis(2000);

/// A bare remote, a full clone and a shallow clone of it, and a shim on `bin/git`. Each clone
/// fetches through a stand-in upload-pack that logs `start`, holds the fetch until the `go` file
/// exists, then logs `end`, so the log counts real network fetches and shows whether two ran at
/// once. It lives under `/tmp`, whose short path keeps the socket path within the 104 bytes macOS
/// allows. Every process it starts runs in its process group, which dropping it kills.
struct Sandbox {
    dir: PathBuf,
    group: Group,
}

impl Sandbox {
    fn new() -> Self {
        Self::under(&Path::new("/tmp").canonicalize().unwrap())
    }

    fn under(base: &Path) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-coalesce-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = base.join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home/.config/drawbar")).unwrap();
        fs::write(dir.join("home/.config/drawbar/config.toml"), "[lane]\nenabled = false\n").unwrap();
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::DirBuilder::new().mode(0o700).create(dir.join("run")).unwrap();
        symlink(DRAWBAR, dir.join("bin/git")).unwrap();
        let sb = Self { group: Group::new(&dir), dir };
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
            "#!/bin/sh\necho start >> '{log}'\n{gate}\necho end >> '{log}'\nexec {REAL_GIT} upload-pack \"$@\"\n",
            log = sb.at("fetches").display(),
            gate = sb.group.until(&format!("[ -e '{}' ]", sb.at("go").display())),
        );
        fs::write(sb.at("upload-pack"), script).unwrap();
        fs::set_permissions(sb.at("upload-pack"), fs::Permissions::from_mode(0o755)).unwrap();
        for clone in ["clone", "shallow"] {
            sb.real(&["config", "remote.origin.uploadpack", &sb.at("upload-pack").display().to_string()], clone);
        }
        sb
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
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
            .process_group(self.group.id())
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
            .process_group(self.group.id())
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
        let mut drawbard = Command::new(DRAWBAR);
        drawbard.env_clear().arg("daemon");
        self.start_daemon(drawbard)
    }

    fn observed_daemon(&self) -> Daemon {
        let mut drawbard = Command::new(std::env::current_exe().unwrap());
        drawbard.env_clear().env("DRAWBAR_TEST_FLIGHTS", "1").args([
            "observe_flights",
            "--exact",
            "--ignored",
            "--test-threads=1",
        ]);
        self.start_daemon(drawbard)
    }

    fn start_daemon(&self, mut drawbard: Command) -> Daemon {
        drawbard.envs(self.env()).current_dir(&self.dir);
        let mut daemon = Daemon::start(&self.group, &drawbard, File::create(self.at("daemon.log")).unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(self.socket()).is_err() {
            if let Some(status) = daemon.try_wait() {
                panic!("drawbard exited {status}: {}", fs::read_to_string(self.at("daemon.log")).unwrap());
            }
            assert!(Instant::now() < deadline, "drawbard never listened");
            thread::sleep(Duration::from_millis(10));
        }
        daemon
    }

    /// Starts every command, waits for them to be seated, and checks that only one real fetch has
    /// started; then opens the gate and returns their outputs in order.
    fn race(&self, commands: Vec<Command>) -> Vec<Output> {
        let clients = Clients::of(commands);
        thread::sleep(SEATED);
        assert_eq!(self.starts(), 1, "fetches ran at once or none ran: {:?}", self.fetches());
        self.go();
        clients.outputs()
    }

    /// The commit a ref in `dir` names.
    fn rev(&self, dir: &str, name: &str) -> String {
        let out = Command::new(REAL_GIT)
            .args(["rev-parse", "--verify", "-q", name])
            .env_clear()
            .envs(self.env())
            .current_dir(self.at(dir))
            .process_group(self.group.id())
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.group.kill();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Spawned clients, killed and reaped when dropped, so a failed assertion cannot orphan them.
#[derive(Default)]
struct Clients(Vec<Child>);

impl Clients {
    fn of(commands: impl IntoIterator<Item = impl BorrowMut<Command>>) -> Self {
        let mut clients = Self::default();
        clients.spawn(commands);
        clients
    }

    fn spawn(&mut self, commands: impl IntoIterator<Item = impl BorrowMut<Command>>) {
        for mut cmd in commands {
            self.0.push(cmd.borrow_mut().spawn().unwrap());
        }
    }

    fn outputs(mut self) -> Vec<Output> {
        let mut outputs = Vec::new();
        while !self.0.is_empty() {
            outputs.push(self.0.remove(0).wait_with_output().unwrap());
        }
        outputs
    }

    fn output(self) -> Output {
        self.outputs().remove(0)
    }
}

impl Drop for Clients {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
        }
        for child in &mut self.0 {
            let _ = child.wait();
        }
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
        let clients = Clients::of((0..16).map(|_| sb.git("clone", &["fetch", "origin"])));
        thread::sleep(SEATED);
        sb.go();
        let outputs = clients.outputs();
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
    daemon.exit_within(Duration::from_secs(10));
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
    let mut clients = Clients::of((0..8).map(|_| sb.git("clone", &["fetch", "origin"])));
    thread::sleep(SEATED);
    assert_eq!(sb.starts(), 1);
    daemon.signal(Signal::TERM);
    let deadline = Instant::now() + Duration::from_secs(10);
    while sb.socket().exists() {
        assert!(Instant::now() < deadline, "the stopping daemon kept its socket");
        thread::sleep(Duration::from_millis(10));
    }
    clients.spawn((0..4).map(|_| sb.git("clone", &["fetch", "origin"])));
    thread::sleep(Duration::from_millis(500));
    sb.go();
    let outputs = clients.outputs();
    assert_clean(&outputs);
    assert!(daemon.exit_within(Duration::from_secs(10)).success());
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
    let mut client = Clients::of([sb.git("clone", &["fetch", "--stdin", "origin"]).stdin(Stdio::piped())]);
    client.0[0].stdin.take().unwrap().write_all(b"+refs/heads/main:refs/remotes/origin/from-stdin\n").unwrap();
    let out = client.output();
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
         if [ $n = 2 ]; then\n{pause}\nfi;;\nesac\nexec {REAL_GIT} \"$@\"\n",
        count = sb.at("count").display(),
        pause = sb.group.until(&format!("[ -e '{}' ]", sb.at("resume").display())),
    );
    fs::write(&git, script).unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let _daemon = sb.daemon();
    let client = Clients::of([sb.git("clone", &["fetch", "origin"]).env("DRAWBAR_REAL_GIT", &git)]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(sb.at("count")).unwrap_or_default().trim() != "2" {
        assert!(Instant::now() < deadline, "drawbard never asked for the common dir");
        thread::sleep(Duration::from_millis(10));
    }
    fs::rename(sb.at("clone"), sb.at("moved")).unwrap();
    sb.real(&["clone", "-q", "remote.git", "clone"], "");
    fs::write(sb.at("resume"), "").unwrap();
    let out = client.output();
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
    let deepen = Clients::of((0..2).map(|_| sb.git("shallow", &["fetch", "--deepen=1", "origin"])));
    assert_clean(&deepen.outputs());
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
    let mut client = Clients::of([sb.git("clone", &["fetch", "origin"]).env("DRAWBAR_REAL_GIT", &git)]);
    drop(client.0[0].stdout.take());
    sb.go();
    let out = client.output();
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
    let client = Clients::of([sb.git("linked", &["fetch", "origin"]).env("DRAWBAR_LEASE_WAIT", "4")]);
    thread::sleep(Duration::from_millis(1500));
    gitfile("other/.git");
    drop(first);
    let out = client.output();
    assert_eq!(out.status.code(), Some(75), "{}", stderr(&out));
    assert!(stderr(&out).contains("other/.git/drawbar-lease.lock"), "{}", stderr(&out));
    assert_eq!(sb.starts(), 0);
}

/// A `systemctl` that runs `drawbard.service` from its unit file, under a supervisor, as systemd
/// would: stopping it has the supervisor send `SIGTERM` to the main process alone under `KillMode=mixed`, else to its whole process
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
  [ -d '{control}' ] || return 0
  if grep -qx KillMode=mixed "$unit"; then : > '{control}/term'; else : > '{control}/term-group'; fi
{wait}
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
    env -i HOME="$HOME" $(field Environment) {supervised} < /dev/null > /dev/null 2>> '{daemon_log}' &
{started} ;;
  disable) stop ;;
  *) exit 1 ;;
esac
"#,
        log = sb.at("systemctl.log").display(),
        daemon_log = sb.at("daemon.log").display(),
        control = sb.at("drawbard").display(),
        wait = sb.group.until(&format!("[ ! -d '{}' ]", sb.at("drawbard").display())),
        supervised = sb.group.supervised_shell("$(field ExecStart)", &sb.at("drawbard")),
        started = sb.group.until(&format!("[ -s '{}' ]", sb.at("drawbard/pid").display())),
    );
    let path = sb.at("systemctl");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(target_os = "linux")]
impl Sandbox {
    fn drawbar(&self, args: &[&str]) -> Command {
        let supervisor = self.group.supervisor_env();
        let mut cmd = Command::new(DRAWBAR);
        cmd.args(args)
            .env_clear()
            .envs(self.env())
            .env("DRAWBAR_SYSTEMCTL", service_manager(self))
            .env(supervisor.0, supervisor.1)
            .current_dir(&self.dir)
            .process_group(self.group.id())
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
        let mut clients = Clients::of((0..8).map(|_| self.git("clone", &["fetch", "origin"])));
        thread::sleep(SEATED);
        assert_eq!(self.starts(), 1, "{:?}", self.fetches());
        let uninstall = Clients::of([self.drawbar(&["uninstall"])]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.socket().exists() {
            assert!(Instant::now() < deadline, "the stopping drawbard kept its socket");
            thread::sleep(Duration::from_millis(10));
        }
        clients.spawn((0..4).map(|_| self.git("clone", &["fetch", "origin"])));
        thread::sleep(Duration::from_millis(500));
        self.go();
        (clients.outputs(), uninstall.output())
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

/// Whether `text` names `dir` or a path inside it, and not a sibling whose name only starts the same.
#[cfg(target_os = "linux")]
fn names(dir: &Path, text: &str) -> bool {
    let dir = dir.display().to_string();
    text.match_indices(&dir)
        .any(|(at, _)| !text[at + dir.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || "-_.".contains(c)))
}

/// Each live process whose command line or working directory names `dir`.
#[cfg(target_os = "linux")]
fn left_behind(dir: &Path) -> Vec<String> {
    let mut left = Vec::new();
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        if !entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let cmdline = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        let cwd = fs::read_link(entry.path().join("cwd")).map(|cwd| cwd.display().to_string()).unwrap_or_default();
        if names(dir, &cmdline) || names(dir, &cwd) {
            left.push(format!("{} in {cwd}: {cmdline}", entry.file_name().to_string_lossy()));
        }
    }
    left
}

#[cfg(target_os = "linux")]
fn assert_none_left(dir: &Path, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let left = left_behind(dir);
        if left.is_empty() {
            return;
        }
        assert!(Instant::now() < deadline, "processes outlived their sandbox: {left:#?}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_race_that_fails_leaves_no_process_of_its_sandbox() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let mut dir = PathBuf::new();
    let started = Instant::now();
    let failure = catch_unwind(AssertUnwindSafe(|| {
        let sb = Sandbox::new();
        dir.clone_from(&sb.dir);
        let _daemon = sb.daemon();
        fs::write(sb.at("fetches"), "start\nstart\n").unwrap();
        sb.race((0..4).map(|_| sb.git("clone", &["fetch", "origin"])).collect());
    }))
    .unwrap_err();
    let message = failure.downcast_ref::<String>().map_or("", String::as_str);
    assert!(message.contains("fetches ran at once"), "{message}");
    let deadline = Duration::from_secs(reap::DEADLINE_SECS);
    assert!(started.elapsed() < deadline / 2, "the teardown waited for the stand-ins' deadline");
    assert!(!dir.exists(), "{}", dir.display());
    assert_none_left(&dir, Duration::from_secs(10));
}

/// Starts drawbard and four fetches it runs one after another in a sandbox under the directory
/// `DRAWBAR_TEST_BASE` names, names the sandbox in that directory's `sandbox` file once the first
/// holds the gate, and waits to be killed; on its own it does nothing. With `DRAWBAR_TEST_STALL`
/// set, it first stops drawbard's supervisor with `SIGSTOP`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "the tests of a killed test binary run it"]
fn race_until_killed() {
    use std::os::unix::ffi::OsStrExt;
    let Some(base) = std::env::var_os("DRAWBAR_TEST_BASE").map(PathBuf::from) else {
        return;
    };
    let sb = Sandbox::under(&base);
    let _daemon = sb.daemon();
    let _clients = Clients::of(["a", "b", "c", "d"].map(|name| {
        let refspec = format!("+refs/heads/main:refs/remotes/origin/{name}");
        sb.git("clone", &["fetch", "origin", &refspec])
    }));
    let deadline = Instant::now() + Duration::from_secs(10);
    while sb.starts() == 0 {
        assert!(Instant::now() < deadline, "no fetch started");
        thread::sleep(Duration::from_millis(10));
    }
    if std::env::var_os("DRAWBAR_TEST_STALL").is_some() {
        _daemon.stall();
    }
    fs::write(base.join("sandbox.partial"), sb.dir.as_os_str().as_bytes()).unwrap();
    fs::rename(base.join("sandbox.partial"), base.join("sandbox")).unwrap();
    thread::sleep(Duration::from_secs(reap::DEADLINE_SECS * 2));
}

/// A directory removed on drop, even when an assertion fails first.
#[cfg(target_os = "linux")]
struct Leftover(PathBuf);

#[cfg(target_os = "linux")]
impl Drop for Leftover {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_killed_test_binary_leaves_no_fetch_or_stand_in() {
    kill_a_racing_test_binary(false, Duration::from_secs(10));
}

/// A supervisor that cannot act gets `SIGKILL` once the leader stops waiting for it, and the kernel
/// then kills its drawbard, which it bound to itself with a parent-death signal. The race runs
/// under `stall_under_a_subreaper`, so the orphaned sandbox group does not get the `SIGHUP` and
/// `SIGCONT` that would let the supervisor clean up after all.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_test_binary_with_a_stalled_supervisor_leaves_no_drawbard() {
    let mut subreaper = Command::new(std::env::current_exe().unwrap());
    subreaper
        .args(["stall_under_a_subreaper", "--exact", "--ignored", "--nocapture"])
        .env("DRAWBAR_TEST_SUBREAPER", "1");
    let out = Clients::of([subreaper]).output();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
}

/// Makes this process a child subreaper, so the processes of a test binary it kills stay in a
/// group that is not orphaned, then runs a stalled race and kills it; on its own it does nothing.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "a_killed_test_binary_with_a_stalled_supervisor_leaves_no_drawbard runs it"]
fn stall_under_a_subreaper() {
    use rustix::process::{getpid, set_child_subreaper};
    if std::env::var_os("DRAWBAR_TEST_SUBREAPER").is_none() {
        return;
    }
    set_child_subreaper(Some(getpid())).unwrap();
    kill_a_racing_test_binary(true, Duration::from_secs(30));
}

/// Runs `race_until_killed` in a test binary of its own, SIGKILLs that binary mid-race, and checks
/// that no process of its sandbox is left within `within`.
#[cfg(target_os = "linux")]
fn kill_a_racing_test_binary(stall: bool, within: Duration) {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::process::ExitStatusExt;
    let name = format!("drawbar-coalesce-{}-killed-{}", std::process::id(), if stall { "stalled" } else { "racing" });
    let base = Leftover(Path::new("/tmp").join(name));
    let _ = fs::remove_dir_all(&base.0);
    fs::DirBuilder::new().mode(0o700).create(&base.0).unwrap();
    let report = base.0.join("sandbox");
    let mut racer = Command::new(std::env::current_exe().unwrap());
    racer
        .args(["race_until_killed", "--exact", "--ignored"])
        .env("DRAWBAR_TEST_BASE", &base.0)
        .envs(stall.then_some(("DRAWBAR_TEST_STALL", "1")))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut racer = Clients::of([racer]);
    let deadline = Instant::now() + Duration::from_secs(60);
    let sandbox = loop {
        if let Ok(dir) = fs::read(&report) {
            break PathBuf::from(std::ffi::OsString::from_vec(dir));
        }
        if let Some(status) = racer.0[0].try_wait().unwrap() {
            panic!("the racing test binary exited {status}");
        }
        assert!(Instant::now() < deadline, "the racing test binary never started a fetch");
        thread::sleep(Duration::from_millis(50));
    };
    let racing = left_behind(&sandbox);
    assert!(racing.iter().any(|process| process.ends_with("/drawbar daemon ")), "{racing:#?}");
    racer.0[0].kill().unwrap();
    assert_eq!(racer.0[0].wait().unwrap().signal(), Some(Signal::KILL.as_raw()));
    if stall {
        thread::sleep(Duration::from_secs(1));
        assert!(stopped_supervisor(&sandbox), "the supervisor did not stay stopped: {:#?}", left_behind(&sandbox));
    }
    assert_none_left(&sandbox, within);
}

/// Whether a drawbard supervisor working in `dir` is stopped.
#[cfg(target_os = "linux")]
fn stopped_supervisor(dir: &Path) -> bool {
    fs::read_dir("/proc").unwrap().flatten().any(|entry| {
        let cmdline =
            String::from_utf8_lossy(&fs::read(entry.path().join("cmdline")).unwrap_or_default()).replace('\0', " ");
        let cwd = fs::read_link(entry.path().join("cwd")).map(|cwd| cwd.display().to_string()).unwrap_or_default();
        let stat = fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        let state = stat.rsplit_once(") ").map(|(_, rest)| rest.starts_with('T'));
        cmdline.contains("reap::supervise") && names(dir, &cwd) && state == Some(true)
    })
}

/// A clone of the remote, `shared`, with linked worktrees `wt-a` and `wt-b` on branches that track
/// `origin/main`, and drawbard's config file holding `settings`. Returns a stand-in real git that
/// logs and holds each fetch at the gate as the sandbox's upload-pack does, since a remote with its
/// own upload-pack never shares across worktrees.
fn linked(sb: &Sandbox, settings: &str) -> PathBuf {
    let url = format!("file://{}", sb.at("remote.git").display());
    sb.real(&["clone", "-q", &url, "shared"], "");
    for name in ["a", "b"] {
        let dir = format!("../wt-{name}");
        sb.real(&["worktree", "add", "-q", "--track", "-b", name, &dir, "origin/main"], "shared");
    }
    let config = sb.at("home/.config/drawbar");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), settings).unwrap();
    let git = sb.at("gated-git");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" fetch \"*)\necho start >> '{log}'\n{gate}\necho end >> '{log}';;\nesac\n\
         exec {REAL_GIT} \"$@\"\n",
        log = sb.at("fetches").display(),
        gate = sb.group.until(&format!("[ -e '{}' ]", sb.at("go").display())),
    );
    fs::write(&git, script).unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    git
}

const SHARING: &str = "[drawbard]\nshare_worktrees = true\n";

/// `git fetch` through the shim from the worktree `dir`, with the stand-in real git.
fn fetch_from(sb: &Sandbox, git: &Path, dir: &str, args: &[&str]) -> Command {
    let mut cmd = sb.git(dir, &[&["fetch"][..], args].concat());
    cmd.env("DRAWBAR_REAL_GIT", git);
    cmd
}

/// The `FETCH_HEAD` of the worktree `dir`, as git names it.
fn fetch_head(sb: &Sandbox, dir: &str) -> String {
    let out = Command::new(REAL_GIT)
        .args(["rev-parse", "--git-path", "FETCH_HEAD"])
        .env_clear()
        .envs(sb.env())
        .current_dir(sb.at(dir))
        .output()
        .unwrap();
    let path = sb.at(dir).join(String::from_utf8(out.stdout).unwrap().trim());
    fs::read_to_string(path).unwrap_or_default()
}

/// The `FETCH_HEAD` the real git writes in `dir` for `args`, without drawbar, with the remote as it
/// is. The worktree's own file is put back afterwards.
fn own_fetch_head(sb: &Sandbox, dir: &str, args: &[&str]) -> String {
    let kept = fetch_head(sb, dir);
    sb.real(&[&["fetch", "-q"][..], args].concat(), dir);
    let own = fetch_head(sb, dir);
    let out = Command::new(REAL_GIT).args(["rev-parse", "--git-path", "FETCH_HEAD"]).current_dir(sb.at(dir)).output();
    let path = sb.at(dir).join(String::from_utf8(out.unwrap().stdout).unwrap().trim());
    fs::write(path, kept).unwrap();
    own
}

/// drawbard's event-log records, once there are `count` of them.
fn drawbard_records(sb: &Sandbox, count: usize) -> Vec<serde_json::Value> {
    let log = sb.at("home/.local/state/drawbar/events.jsonl");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let records: Vec<serde_json::Value> = fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|record: &serde_json::Value| record["src"] == "drawbard")
            .collect();
        if records.len() >= count || Instant::now() > deadline {
            return records;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn field<'a>(records: &'a [serde_json::Value], name: &str) -> Vec<&'a str> {
    let mut values: Vec<&str> = records.iter().map(|record| record[name].as_str().unwrap_or("-")).collect();
    values.sort_unstable();
    values
}

#[test]
fn two_worktrees_share_one_fetch_and_each_ends_with_its_own_fetch_head() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    sb.real(&["commit", "-q", "--allow-empty", "-m", "fourth"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    let _daemon = sb.daemon();
    let outputs = sb.race(vec![
        fetch_from(&sb, &git, "wt-a", &["origin"]),
        fetch_from(&sb, &git, "wt-b", &["origin"]),
        fetch_from(&sb, &git, "shared", &["origin"]),
    ]);
    assert_clean(&outputs);
    assert_eq!(sb.starts(), 1, "{:?}", sb.fetches());
    let records = drawbard_records(&sb, 3);
    assert_eq!(field(&records, "event"), ["fetch", "joined", "joined"], "{records:#?}");
    assert_eq!(field(&records, "scope"), ["repository"; 3], "{records:#?}");
    assert_eq!(field(&records, "fetch_head"), ["-", "written", "written"], "{records:#?}");
    assert_eq!(field(&records, "key").iter().collect::<BTreeSet<_>>().len(), 1, "{records:#?}");
    assert_eq!(field(&records, "narrow"), ["-"; 3], "{records:#?}");
    let fetched = sb.rev("shared", "refs/remotes/origin/main");
    for dir in ["wt-a", "wt-b", "shared"] {
        let written = fetch_head(&sb, dir);
        assert!(written.starts_with(&format!("{fetched}\t\tbranch 'main' of ")), "{dir}: {written}");
        assert_eq!(written, own_fetch_head(&sb, dir, &["origin"]), "{dir}");
    }
}

#[test]
fn with_sharing_off_each_worktree_fetches_on_its_own() {
    let sb = Sandbox::new();
    let git = linked(&sb, "");
    let _daemon = sb.daemon();
    let outputs = sb.race(vec![fetch_from(&sb, &git, "wt-a", &["origin"]), fetch_from(&sb, &git, "wt-b", &["origin"])]);
    assert_clean(&outputs);
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 2);
    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "event"), ["fetch", "fetch"], "{records:#?}");
    assert_eq!(field(&records, "scope"), ["worktree"; 2], "{records:#?}");
    assert_eq!(field(&records, "narrow"), ["disabled"; 2], "{records:#?}");
}

#[test]
fn a_worktree_that_would_write_another_fetch_head_does_not_share() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    sb.real(&["switch", "-q", "--detach"], "wt-b");
    let _daemon = sb.daemon();
    let outputs = sb.race(vec![fetch_from(&sb, &git, "wt-a", &["origin"]), fetch_from(&sb, &git, "wt-b", &["origin"])]);
    assert_clean(&outputs);
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 2);
    let detached = fetch_head(&sb, "wt-b");
    assert!(!detached.is_empty() && detached.lines().all(|line| line.contains("not-for-merge")), "{detached}");
    assert!(fetch_head(&sb, "wt-a").lines().any(|line| !line.contains("not-for-merge")));
    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "scope"), ["repository"; 2], "{records:#?}");
    assert_eq!(field(&records, "key").iter().collect::<BTreeSet<_>>().len(), 2, "{records:#?}");
}

#[test]
fn worktrees_whose_config_differs_do_not_share() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    sb.real(&["config", "extensions.worktreeConfig", "true"], "shared");
    sb.real(&["config", "--worktree", "http.lowSpeedLimit", "1"], "wt-b");
    let _daemon = sb.daemon();
    let outputs = sb.race(vec![fetch_from(&sb, &git, "wt-a", &["origin"]), fetch_from(&sb, &git, "wt-b", &["origin"])]);
    assert_clean(&outputs);
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 2);
    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "scope"), ["repository"; 2], "{records:#?}");
    assert_eq!(field(&records, "key").iter().collect::<BTreeSet<_>>().len(), 2, "{records:#?}");
}

#[test]
fn a_credential_variable_splits_the_key_and_an_ignored_one_leaves_the_fetch() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\nkey_ignore_env = [\"ACME_SESSION*\"]\n");
    let recorded = sb.at("recording-git");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" fetch \"*) printf '%s|%s\\n' \"$ACME_SESSION_ID\" \"$GIT_ASKPASS\" >> '{log}';; esac\n\
         exec '{git}' \"$@\"\n",
        log = sb.at("seen").display(),
        git = git.display(),
    );
    fs::write(&recorded, script).unwrap();
    fs::set_permissions(&recorded, fs::Permissions::from_mode(0o755)).unwrap();
    let _daemon = sb.daemon();
    let with = |dir: &str, session: &str, askpass: Option<&str>| {
        let mut cmd = fetch_from(&sb, &recorded, dir, &["origin"]);
        cmd.env("ACME_SESSION_ID", session);
        if let Some(askpass) = askpass {
            cmd.env("GIT_ASKPASS", askpass);
        }
        cmd
    };
    let clients =
        Clients::of([with("wt-a", "one", None), with("wt-b", "two", None), with("wt-b", "three", Some("/bin/true"))]);
    thread::sleep(SEATED);
    sb.go();
    assert_clean(&clients.outputs());
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 2, "{:?}", sb.fetches());
    let seen = fs::read_to_string(sb.at("seen")).unwrap();
    let mut seen: Vec<&str> = seen.lines().collect();
    seen.sort_unstable();
    assert_eq!(seen, ["|", "|/bin/true"]);
    let records = drawbard_records(&sb, 3);
    assert_eq!(field(&records, "event"), ["fetch", "fetch", "joined"], "{records:#?}");
    assert!(records.iter().all(|record| record["env_vars"]["ACME_SESSION_ID"].is_string()), "{records:#?}");
}

#[test]
fn a_failed_head_query_cannot_reuse_a_detached_fetch_after_switching_branches() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\ncoalesce_ttl_secs = 600\n");
    let wrapper = fs::read_to_string(&git).unwrap();
    fs::write(
        &git,
        format!(
            "#!/bin/sh\ncase \" $* \" in *' symbolic-ref -q HEAD '*) if rm '{}' 2>/dev/null; then exit 128; fi;; esac\n{wrapper}",
            sb.at("fail-once").display()
        ),
    )
    .unwrap();
    sb.real(&["switch", "-q", "--detach"], "wt-b");
    sb.go();
    let _daemon = sb.daemon();
    let fetch = || fetch_from(&sb, &git, "wt-b", &["origin"]).output().unwrap();
    assert_clean(&[fetch(), fetch()]);
    assert_eq!(sb.starts(), 1);
    let detached = fetch_head(&sb, "wt-b");
    sb.real(&["switch", "-q", "b"], "wt-b");
    fs::write(sb.at("fail-once"), "").unwrap();
    assert_clean(&[fetch()]);
    assert!(!sb.at("fail-once").exists());
    let actual = fetch_head(&sb, "wt-b");
    let expected = own_fetch_head(&sb, "wt-b", &["origin"]);
    assert_ne!(expected, detached);
    assert_eq!(actual, expected);
    assert_eq!(sb.starts(), 2);
}

#[test]
fn a_reused_result_answers_another_worktree_until_a_ref_moves() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    sb.go();
    sb.real(&["commit", "-q", "--allow-empty", "-m", "fourth"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    let _daemon = sb.daemon();
    let run = |dir: &str| fetch_from(&sb, &git, dir, &["origin"]).output().unwrap();
    assert_clean(&[run("wt-a"), run("wt-b")]);
    assert_eq!(sb.starts(), 1, "{:?}", sb.fetches());
    assert_eq!(fetch_head(&sb, "wt-b"), own_fetch_head(&sb, "wt-b", &["origin"]));
    sb.real(&["commit", "-q", "--allow-empty", "-m", "fifth"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    sb.real(&["fetch", "-q", "origin"], "shared");
    assert_clean(&[run("wt-b")]);
    assert_eq!(sb.starts(), 2, "{:?}", sb.fetches());
    let records = drawbard_records(&sb, 3);
    let events: Vec<_> = records.iter().map(|record| record["event"].as_str().unwrap()).collect();
    assert_eq!(events, ["fetch", "reused", "fetch"], "{records:#?}");
    assert_eq!(records[1]["fetch_head"], "written");
}

#[test]
fn a_failed_fetch_answers_only_its_own_worktree_and_reseats_the_others() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    let missing = format!("file://{}", sb.at("missing.git").display());
    sb.real(&["remote", "add", "gone", &missing], "shared");
    let _daemon = sb.daemon();
    let clients = Clients::of([fetch_from(&sb, &git, "wt-a", &["gone"]), fetch_from(&sb, &git, "wt-b", &["gone"])]);
    thread::sleep(SEATED);
    assert_eq!(sb.starts(), 1, "{:?}", sb.fetches());
    sb.go();
    let outputs = clients.outputs();
    assert!(outputs.iter().all(|out| out.status.code() == Some(128)), "{outputs:?}");
    assert_serial(&sb.fetches());
    assert_eq!(sb.starts(), 2);
    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "scope"), ["repository", "worktree"], "{records:#?}");
    assert_eq!(field(&records, "narrow"), ["-", "reseated"], "{records:#?}");
}

#[test]
fn a_repository_with_a_fetch_hook_keeps_each_worktree_to_itself() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    let hook = sb.at("shared/.git/hooks/reference-transaction");
    fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let _daemon = sb.daemon();
    let outputs = sb.race(vec![fetch_from(&sb, &git, "wt-a", &["origin"]), fetch_from(&sb, &git, "wt-b", &["origin"])]);
    assert_clean(&outputs);
    assert_eq!(sb.starts(), 2);
    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "narrow"), ["hook"; 2], "{records:#?}");
}

#[test]
fn a_bare_fetch_checks_the_remote_its_branch_tracks() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    for branch in ["a", "b"] {
        sb.real(&["config", &format!("branch.{branch}.remote"), "../remote.git"], "shared");
    }
    let _daemon = sb.daemon();
    let outputs = sb.race(vec![fetch_from(&sb, &git, "wt-a", &[]), fetch_from(&sb, &git, "wt-b", &[])]);
    assert_clean(&outputs);
    assert_eq!(sb.starts(), 2);
    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "narrow"), ["transport"; 2], "{records:#?}");
}

#[test]
fn a_hook_added_during_the_lease_wait_keeps_the_result_to_its_worktree() {
    use rustix::fs::{FlockOperation, flock};
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    sb.real(&["commit", "-q", "--allow-empty", "-m", "fourth"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    let _daemon = sb.daemon();
    let held = File::create(sb.at("shared/.git/drawbar-lease.lock")).unwrap();
    flock(&held, FlockOperation::LockExclusive).unwrap();
    let clients = Clients::of([fetch_from(&sb, &git, "wt-a", &["origin"]), fetch_from(&sb, &git, "wt-b", &["origin"])]);
    thread::sleep(SEATED);
    let hook = sb.at("shared/.git/hooks/reference-transaction");
    fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    drop(held);
    sb.go();
    let outputs = clients.outputs();
    assert_clean(&outputs);
    assert_eq!(sb.starts(), 2, "{:?}", sb.fetches());
    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "event"), ["fetch", "fetch"], "{records:#?}");
    assert_eq!(field(&records, "fetch_head"), ["-", "-"], "{records:#?}");
    for dir in ["wt-a", "wt-b"] {
        assert_eq!(fetch_head(&sb, dir), own_fetch_head(&sb, dir, &["origin"]), "{dir}");
    }
}

#[test]
fn a_remote_defined_in_a_legacy_file_keeps_each_worktree_to_itself() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    fs::create_dir_all(sb.at("shared/.git/remotes")).unwrap();
    fs::write(sb.at("shared/.git/remotes/legacy"), "URL: ../remote.git\n").unwrap();
    let _daemon = sb.daemon();
    let outputs = sb.race(vec![fetch_from(&sb, &git, "wt-a", &["origin"]), fetch_from(&sb, &git, "wt-b", &["origin"])]);
    assert_clean(&outputs);
    assert_eq!(sb.starts(), 2);
    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "narrow"), ["transport"; 2], "{records:#?}");
}

#[test]
fn an_unlistable_legacy_directory_keeps_each_worktree_to_itself() {
    for legacy in ["remotes", "branches"] {
        let sb = Sandbox::new();
        let git = linked(&sb, SHARING);
        let dir = sb.at(&format!("shared/.git/{legacy}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("legacy"), "URL: ../remote.git\n").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
        assert!(fs::read_dir(&dir).is_err(), "{legacy}/ is still listable");
        let _daemon = sb.daemon();
        let outputs =
            sb.race(vec![fetch_from(&sb, &git, "wt-a", &["origin"]), fetch_from(&sb, &git, "wt-b", &["origin"])]);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_clean(&outputs);
        assert_eq!(sb.starts(), 2, "{legacy}");
        let records = drawbard_records(&sb, 2);
        assert_eq!(field(&records, "narrow"), ["transport"; 2], "{legacy}: {records:#?}");
    }
}

#[test]
#[ignore = "runs the daemon for tests that wait for a specific number of callers"]
fn observe_flights() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    if std::env::var_os("DRAWBAR_TEST_FLIGHTS").is_none() {
        return;
    }
    let listener = UnixListener::bind("run/flights").unwrap();
    let code = drawbar::daemon::run_observed([], |daemon| {
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut expected = [0];
                stream.read_exact(&mut expected).unwrap();
                while daemon.largest_flight() < usize::from(expected[0]) {
                    thread::sleep(Duration::from_millis(1));
                }
                stream.write_all(&expected).unwrap();
            }
        });
    });
    assert_eq!(code, std::process::ExitCode::SUCCESS);
}

fn wait_for_flight(sb: &Sandbox, count: usize) {
    use std::io::{Read, Write};

    let mut stream = UnixStream::connect(sb.at("run/flights")).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let expected = [u8::try_from(count).unwrap()];
    stream.write_all(&expected).unwrap();
    let mut ready = [0];
    stream.read_exact(&mut ready).expect("callers did not join one fetch");
    assert_eq!(ready, expected);
}

fn timed_burst(sb: &Sandbox, dirs: &[String], trace: &Path) -> (Vec<u128>, Vec<Output>) {
    use rustix::fs::{FlockOperation, flock};

    let gate = (dirs.len() > 1).then(|| {
        let held = File::create(sb.at("shared/.git/drawbar-lease.lock")).unwrap();
        flock(&held, FlockOperation::LockExclusive).unwrap();
        held
    });
    let mut start = Instant::now();
    let mut clients = Clients::of(dirs.iter().map(|dir| {
        let mut cmd = sb.git(dir, &["fetch", "origin"]);
        cmd.env("GIT_TRACE", trace);
        cmd
    }));
    if let Some(held) = gate {
        thread::sleep(Duration::from_millis(600));
        wait_for_flight(sb, dirs.len());
        assert!(clients.0.iter_mut().all(|p| p.try_wait().unwrap().is_none()));
        start = Instant::now();
        drop(held);
    }
    let mut elapsed = Vec::new();
    let mut outputs = Vec::new();
    while !clients.0.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30), "fetch burst stalled");
        for i in (0..clients.0.len()).rev() {
            if clients.0[i].try_wait().unwrap().is_some() {
                elapsed.push(start.elapsed().as_micros());
                outputs.push(clients.0.swap_remove(i).wait_with_output().unwrap());
            }
        }
        thread::sleep(Duration::from_micros(250));
    }
    (elapsed, outputs)
}

#[test]
#[ignore = "measure a real local fetch burst in isolation with --release --nocapture"]
fn parallel_fetch_scaling() {
    for count in [1usize, 8, 32, 64] {
        let sb = Sandbox::new();
        fs::set_permissions(&sb.dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(sb.at("home"), fs::Permissions::from_mode(0o700)).unwrap();
        linked(&sb, SHARING);
        let dirs: Vec<_> = (0..count).map(|i| format!("agent-{i}")).collect();
        for dir in &dirs {
            sb.real(&["worktree", "add", "-q", "--track", "-b", dir, &format!("../{dir}"), "origin/main"], "shared");
            fs::set_permissions(sb.at(dir), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let _daemon = if count == 1 { sb.daemon() } else { sb.observed_daemon() };
        let mut samples = Vec::new();
        let rounds = if count == 1 { 21 } else { 5 };
        for round in 0..rounds {
            sb.real(&["commit", "-q", "--allow-empty", "-m", &format!("change {round}")], "seed");
            sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
            let tip = sb.rev("seed", "HEAD");
            assert_ne!(sb.rev("shared", "refs/remotes/origin/main"), tip);
            let trace = sb.at("trace");
            fs::write(&trace, "").unwrap();
            let (elapsed, outputs) = timed_burst(&sb, &dirs, &trace);
            let p95 = elapsed[(count * 95).div_ceil(100) - 1];
            samples.push(p95);
            println!(
                "agents={count} round={} first_us={} p95_us={p95} last_us={}",
                round + 1,
                elapsed[0],
                elapsed[count - 1]
            );
            assert_clean(&outputs);
            assert!(outputs.iter().all(|out| out == &outputs[0]));
            assert!(stderr(&outputs[0]).contains("origin/main"));
            let git = fs::read_to_string(&trace).unwrap();
            assert_eq!(git.matches("built-in: git fetch origin").count(), 1);
            assert_eq!(git.matches("built-in: git upload-pack ").count(), 1);
            assert_eq!(sb.rev("shared", "refs/remotes/origin/main"), tip);
            let records = drawbard_records(&sb, (round + 1) * count);
            let burst = &records[round * count..];
            assert_eq!(burst.len(), count);
            assert_eq!(burst.iter().filter(|r| r["event"] == "fetch" && r["waiters"] == count).count(), 1);
            assert_eq!(
                burst.iter().filter(|r| r["event"] == "joined" && r["fetch_head"] == "written").count(),
                count - 1
            );
            for dir in &dirs {
                let head = fetch_head(&sb, dir);
                assert!(head.starts_with(&tip), "{dir}: {head}");
                assert_eq!(head, own_fetch_head(&sb, dir, &["origin"]), "{dir}");
            }
        }
        samples.sort_unstable();
        println!("agents={count} median_round_p95_us={}", samples[rounds / 2]);
    }
}

fn wait_for_file(sb: &Sandbox, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !sb.at(name).exists() {
        assert!(Instant::now() < deadline, "timed out waiting for {name}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn joiners_recheck_in_parallel_under_one_lease_and_retry_after_a_ref_moves() {
    use rustix::fs::{FlockOperation, flock};
    use rustix::io::Errno;

    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    pause_joiners(
        &sb,
        &git,
        &[
            ("wt-a", "config --list -z", "checking-wt-a", "resume-wt-a"),
            ("wt-b", "config --list -z", "checking-wt-b", "resume-wt-b"),
        ],
    );
    let _daemon = sb.daemon();
    let fetch = |dir| {
        let mut cmd = fetch_from(&sb, &git, dir, &["origin"]);
        cmd.env("DRAWBAR_LEASE_WAIT", "3");
        cmd
    };
    let leader = Clients::of([fetch("shared")]);
    wait_for_file(&sb, "fetches");
    let first = Clients::of([fetch("wt-a")]);
    let second = Clients::of([fetch("wt-b")]);
    thread::sleep(SEATED);
    sb.go();
    assert_clean(&leader.outputs());
    wait_for_file(&sb, "checking-wt-a");
    wait_for_file(&sb, "checking-wt-b");
    let lease = File::open(sb.at("shared/.git/drawbar-lease.lock")).unwrap();
    assert_eq!(flock(&lease, FlockOperation::NonBlockingLockExclusive), Err(Errno::WOULDBLOCK));
    fs::write(sb.at("resume-wt-a"), "").unwrap();
    assert_clean(&first.outputs());
    assert_eq!(flock(&lease, FlockOperation::NonBlockingLockExclusive), Err(Errno::WOULDBLOCK));
    assert_eq!(fetch_head(&sb, "wt-a"), own_fetch_head(&sb, "wt-a", &["origin"]));

    sb.real(&["commit", "-q", "--allow-empty", "-m", "new tip"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    sb.real(&["update-ref", "refs/remotes/origin/other", "HEAD"], "shared");
    fs::write(sb.at("resume-wt-b"), "").unwrap();
    assert_clean(&second.outputs());
    flock(&lease, FlockOperation::NonBlockingLockExclusive).unwrap();
    assert_eq!(sb.starts(), 2);
    assert_eq!(field(&drawbard_records(&sb, 3), "event"), ["fetch", "fetch", "joined"]);
    assert!(fetch_head(&sb, "wt-b").starts_with(&sb.rev("seed", "HEAD")));
}

#[test]
fn a_cached_fetch_has_to_acquire_the_lease_again() {
    use rustix::fs::{FlockOperation, flock};

    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    sb.go();
    let _daemon = sb.daemon();
    let fetch = |dir| fetch_from(&sb, &git, dir, &["origin"]).env("DRAWBAR_LEASE_WAIT", "0").output().unwrap();
    assert_clean(&[fetch("wt-a")]);
    let lease = File::open(sb.at("shared/.git/drawbar-lease.lock")).unwrap();
    flock(&lease, FlockOperation::NonBlockingLockExclusive).unwrap();
    let before = fetch_head(&sb, "wt-b");
    let blocked = fetch("wt-b");
    assert_eq!(blocked.status.code(), Some(75), "{}", stderr(&blocked));
    assert_eq!(fetch_head(&sb, "wt-b"), before);
    assert_eq!(sb.starts(), 1);
    drop(lease);
    assert_clean(&[fetch("wt-b")]);
    assert_eq!(fetch_head(&sb, "wt-b"), own_fetch_head(&sb, "wt-b", &["origin"]));
}

#[test]
fn a_newline_in_the_hooks_path_preserves_sharing_and_hook_detection() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    let hooks = sb.at("custom\nhooks");
    fs::create_dir(&hooks).unwrap();
    sb.real(&["config", "core.hooksPath", hooks.to_str().unwrap()], "shared");
    sb.go();
    let _daemon = sb.daemon();
    let fetch = |dir| fetch_from(&sb, &git, dir, &["origin"]).output().unwrap();
    assert_clean(&[fetch("wt-a"), fetch("wt-b")]);
    assert_eq!(sb.starts(), 1);
    assert_eq!(fetch_head(&sb, "wt-b"), own_fetch_head(&sb, "wt-b", &["origin"]));
    let hook = hooks.join("reference-transaction");
    fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    assert_clean(&[fetch("wt-b")]);
    assert_eq!(sb.starts(), 2);
    assert_eq!(field(&drawbard_records(&sb, 3), "narrow"), ["-", "-", "hook"]);
}

#[test]
fn a_shared_fetch_without_a_fetch_head_leaves_each_callers_file_alone() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    sb.real(&["fetch", "-q", "origin"], "wt-a");
    let kept = fetch_head(&sb, "wt-a");
    assert!(!kept.is_empty());
    assert_eq!(fetch_head(&sb, "wt-b"), "");
    sb.real(&["commit", "-q", "--allow-empty", "-m", "fourth"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    let _daemon = sb.daemon();
    let fetch = |dir| fetch_from(&sb, &git, dir, &["--no-write-fetch-head", "origin"]);
    assert_clean(&sb.race(vec![fetch("wt-a"), fetch("wt-b")]));
    assert_eq!(sb.starts(), 1);
    assert_eq!(sb.rev("shared", "refs/remotes/origin/main"), sb.rev("seed", "HEAD"));
    assert_eq!(fetch_head(&sb, "wt-a"), kept);
    assert_eq!(fetch_head(&sb, "wt-b"), "");
    assert_eq!(field(&drawbard_records(&sb, 2), "fetch_head"), ["-", "-"]);
}

#[test]
fn a_failed_joiner_write_releases_the_lease_before_retrying() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    fs::create_dir(sb.at("shared/.git/worktrees/wt-b/FETCH_HEAD")).unwrap();
    let _daemon = sb.daemon();
    let fetch = |dir| {
        let mut cmd = fetch_from(&sb, &git, dir, &["origin"]);
        cmd.env("DRAWBAR_LEASE_WAIT", "3");
        cmd
    };
    let leader = Clients::of([fetch("wt-a")]);
    wait_for_file(&sb, "fetches");
    let other = Clients::of([fetch("wt-b")]);
    thread::sleep(SEATED);
    sb.go();
    assert_clean(&leader.outputs());
    let failed = other.output();
    let direct = Command::new(REAL_GIT)
        .args(["fetch", "origin"])
        .env_clear()
        .envs(sb.env())
        .current_dir(sb.at("wt-b"))
        .process_group(sb.group.id())
        .output()
        .unwrap();
    assert!(!direct.status.success() && stderr(&direct).contains("FETCH_HEAD"));
    assert_eq!(failed, direct);
    assert_eq!(sb.starts(), 2);
    assert_eq!(field(&drawbard_records(&sb, 2), "narrow"), ["-", "reseated"]);
}

fn pause_joiners(sb: &Sandbox, git: &Path, gates: &[(&str, &str, &str, &str)]) {
    pause_after(sb, git, "go", gates);
}

fn pause_after(sb: &Sandbox, git: &Path, trigger: &str, gates: &[(&str, &str, &str, &str)]) {
    let original = fs::read_to_string(git).unwrap();
    let mut wrapper = format!("#!/bin/sh\nif [ -f '{}' ]; then\n", sb.at(trigger).display());
    for (dir, command, marker, resume) in gates {
        wrapper.push_str(&format!(
            "if [ \"$PWD\" = '{}' ]; then\ncase \" $* \" in *' {command} '*)\ntouch '{}'\n{}\n;; esac\nfi\n",
            sb.at(dir).display(),
            sb.at(marker).display(),
            sb.group.until(&format!("[ -e '{}' ]", sb.at(resume).display()))
        ));
    }
    fs::write(git, format!("{wrapper}fi\n{original}")).unwrap();
}

#[test]
fn a_ref_change_during_the_final_index_scan_invalidates_the_fetch() {
    move_ref_during("ls-files");
}

#[test]
fn a_ref_change_during_config_confirmation_invalidates_the_fetch() {
    move_ref_during("config --list -z");
}

#[test]
fn a_ref_change_during_upstream_confirmation_invalidates_the_fetch() {
    move_ref_during("symbolic-ref -q HEAD");
}

#[test]
fn a_ref_change_during_the_final_path_lookup_invalidates_the_fetch() {
    move_ref_during("rev-parse --git-dir --git-common-dir");
}

fn move_ref_during(command: &str) {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    pause_joiners(&sb, &git, &[("wt-b", "ls-remote --get-url", "transport", "go")]);
    pause_after(&sb, &git, "transport", &[("wt-b", command, "scanning", "resume")]);
    let _daemon = sb.observed_daemon();
    let fetch = |dir| fetch_from(&sb, &git, dir, &["origin"]);
    let leader = Clients::of([fetch("wt-a")]);
    wait_for_file(&sb, "fetches");
    let other = Clients::of([fetch("wt-b")]);
    wait_for_flight(&sb, 2);
    sb.go();
    wait_for_file(&sb, "scanning");
    sb.real(&["commit", "-q", "--allow-empty", "-m", "advance main"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    sb.real(&["fetch", "-q", "origin"], "shared");
    fs::write(sb.at("resume"), "").unwrap();
    assert_clean(&leader.outputs());
    assert_clean(&other.outputs());
    assert_eq!(fetch_head(&sb, "wt-b"), own_fetch_head(&sb, "wt-b", &["origin"]));
    assert_eq!(sb.starts(), 2);
}

#[test]
fn a_modules_directory_disqualifies_sharing_before_git_scans_the_index() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    fs::create_dir_all(sb.at("shared/.git/modules")).unwrap();
    pause_joiners(&sb, &git, &[("wt-b", "ls-files", "scanned", "go")]);
    sb.go();
    let _daemon = sb.daemon();
    assert_clean(&[fetch_from(&sb, &git, "wt-b", &["origin"]).output().unwrap()]);
    assert_eq!(field(&drawbard_records(&sb, 1), "narrow"), ["submodules"]);
    assert!(!sb.at("scanned").exists());
}

#[test]
fn switching_upstreams_while_queued_never_replays_the_old_merge_target() {
    queued_upstream_change(&["switch", "-q", "other"], 2);
}

#[test]
fn rewriting_branch_config_while_queued_never_replays_the_old_merge_target() {
    queued_upstream_change(&["config", "branch.b.merge", "refs/heads/topic"], 3);
}

fn linked_with_topic(sb: &Sandbox) -> PathBuf {
    sb.real(&["push", "-q", "origin", "HEAD:topic"], "seed");
    sb.real(&["commit", "-q", "--allow-empty", "-m", "advance main"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    let git = linked(sb, SHARING);
    sb.real(&["branch", "--track", "other", "origin/topic"], "shared");
    git
}

fn assert_topic(sb: &Sandbox) {
    let actual = fetch_head(sb, "wt-b");
    let direct = own_fetch_head(sb, "wt-b", &[]);
    assert!(direct.starts_with(&format!("{}\t\tbranch 'topic'", sb.rev("remote.git", "refs/heads/topic"))), "{direct}");
    assert_eq!(actual, direct);
}

fn queued_upstream_change(change: &[&str], expected_fetches: usize) {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    pause_joiners(
        &sb,
        &git,
        &[
            ("wt-a", "for-each-ref", "writing", "resume"),
            ("wt-b", "config --list -z", "reading", "writing"),
            ("wt-b", "ls-remote --get-url", "read-upstream", "go"),
        ],
    );
    let _daemon = sb.observed_daemon();
    let fetch = |dir| fetch_from(&sb, &git, dir, &[]);
    let leader = Clients::of([fetch("shared")]);
    wait_for_file(&sb, "fetches");
    let joiners = Clients::of([fetch("wt-a"), fetch("wt-b")]);
    wait_for_flight(&sb, 3);
    sb.go();
    wait_for_file(&sb, "read-upstream");
    sb.real(change, "wt-b");
    fs::write(sb.at("resume"), "").unwrap();
    assert_clean(&leader.outputs());
    assert_clean(&joiners.outputs());
    assert_topic(&sb);
    assert_eq!(fetch_head(&sb, "wt-a"), own_fetch_head(&sb, "wt-a", &[]));
    assert_eq!(sb.starts(), expected_fetches);
}

#[test]
fn switching_branches_during_the_last_ref_scan_invalidates_the_fetch() {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    change_during_last_scan(&sb, &git, &["switch", "-q", "other"]);
}

#[test]
fn switching_branches_during_the_last_path_check_invalidates_the_fetch() {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    change_during_confirmation(&sb, &git, "rev-parse --git-dir --git-common-dir", &["switch", "-q", "other"]);
    assert_topic(&sb);
    assert_eq!(sb.starts(), 2);
}

#[test]
fn retargeting_a_symbolic_branch_during_the_last_ref_scan_invalidates_the_fetch() {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    sb.real(&["symbolic-ref", "refs/heads/current", "refs/heads/b"], "wt-b");
    sb.real(&["symbolic-ref", "HEAD", "refs/heads/current"], "wt-b");
    change_during_last_scan(&sb, &git, &["symbolic-ref", "refs/heads/current", "refs/heads/other"]);
}

#[test]
fn switching_reftable_branches_during_the_last_ref_scan_invalidates_the_fetch() {
    let sb = Sandbox::new();
    fs::write(sb.at("home/.gitconfig"), "[init]\n  defaultRefFormat = reftable\n").unwrap();
    let git = linked_with_topic(&sb);
    if !sb.at("shared/.git/reftable").is_dir() {
        eprintln!("skipped: this git has no reftable support");
        return;
    }
    change_during_last_scan(&sb, &git, &["switch", "-q", "other"]);
}

#[test]
fn rewriting_the_upstream_during_the_last_ref_scan_invalidates_the_fetch() {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    change_during_last_scan(&sb, &git, &["config", "branch.b.merge", "refs/heads/topic"]);
}

#[test]
fn rewriting_an_include_during_the_last_ref_scan_invalidates_the_fetch() {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    let file = sb.at("upstream.inc");
    let file = file.to_str().unwrap();
    sb.real(&["config", "--unset", "branch.b.merge"], "shared");
    sb.real(&["config", "--file", file, "branch.b.merge", "refs/heads/main"], "shared");
    sb.real(&["config", "include.path", file], "shared");
    change_during_last_scan(&sb, &git, &["config", "--file", file, "branch.b.merge", "refs/heads/topic"]);
}

#[test]
fn creating_a_missing_include_during_the_last_ref_scan_invalidates_the_fetch() {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    sb.real(&["config", "include.path", "later.inc"], "shared");
    create_merge_config(&sb, &git, "shared/.git/later.inc");
}

#[test]
fn rewriting_system_config_during_the_last_ref_scan_invalidates_the_fetch() {
    rewrite_system_config("");
}

const LEGACY_GIT: &str = "case \" $* \" in *' var GIT_CONFIG_SYSTEM '*) exit 129;; esac\n";

#[test]
fn older_git_detects_a_rewritten_system_config_without_any_initial_settings() {
    rewrite_system_config(LEGACY_GIT);
}

fn rewrite_system_config(probe: &str) {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    for key in ["branch.a.merge", "branch.b.merge"] {
        sb.real(&["config", "--unset", key], "shared");
    }
    let system = sb.at("system.config");
    fs::write(&system, "# no settings yet\n").unwrap();
    let wrapper = fs::read_to_string(&git).unwrap();
    fs::write(
        &git,
        format!(
            "#!/bin/sh\n{probe}unset GIT_CONFIG_NOSYSTEM\nexport GIT_CONFIG_SYSTEM='{}'\n{wrapper}",
            system.display()
        ),
    )
    .unwrap();
    change_during_confirmation(
        &sb,
        &git,
        "for-each-ref",
        &["config", "--file", system.to_str().unwrap(), "branch.b.merge", "refs/heads/topic"],
    );
    let actual = fetch_head(&sb, "wt-b");
    let direct = Command::new(REAL_GIT)
        .args(["fetch", "-q"])
        .env_clear()
        .envs(sb.env())
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .env("GIT_CONFIG_SYSTEM", system)
        .current_dir(sb.at("wt-b"))
        .process_group(sb.group.id())
        .output()
        .unwrap();
    assert_clean(&[direct]);
    let expected = fetch_head(&sb, "wt-b");
    assert!(expected.starts_with(&format!("{}\t\tbranch 'topic'", sb.rev("remote.git", "refs/heads/topic"))));
    assert_eq!(actual, expected);
    assert_eq!(sb.starts(), 2);
}

#[test]
fn older_git_shares_when_system_config_is_disabled() {
    legacy_fetches(None, 1);
}

#[test]
fn older_git_shares_when_the_system_config_has_an_origin() {
    legacy_fetches(Some("[fetch]\n\tprune = false\n"), 1);
}

#[test]
fn older_git_retries_when_the_default_system_path_is_unknown() {
    legacy_fetches(Some("# no settings yet\n"), 2);
}

fn legacy_fetches(default_config: Option<&str>, expected: usize) {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    let wrapper = fs::read_to_string(&git).unwrap();
    let mut script = format!("#!/bin/sh\n{LEGACY_GIT}");
    if let Some(config) = default_config {
        let file = sb.at("system.config");
        fs::write(&file, config).unwrap();
        script.push_str(&format!(
            "unset GIT_CONFIG_NOSYSTEM\ncase \" $* \" in *'=GIT_CONFIG_SYSTEM '*) exit 128;; esac\nexport GIT_CONFIG_SYSTEM='{}'\n",
            file.display()
        ));
    }
    fs::write(&git, script + &wrapper).unwrap();
    let _daemon = sb.observed_daemon();
    let clients = Clients::of(["wt-a", "wt-b"].map(|dir| fetch_from(&sb, &git, dir, &["origin"])));
    wait_for_flight(&sb, 2);
    sb.go();
    assert_clean(&clients.outputs());
    assert_eq!(sb.starts(), expected);
    for dir in ["wt-a", "wt-b"] {
        assert_eq!(fetch_head(&sb, dir), own_fetch_head(&sb, dir, &["origin"]));
    }
}

#[test]
fn creating_global_config_during_the_last_ref_scan_invalidates_the_fetch() {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    create_merge_config(&sb, &git, "home/.gitconfig");
}

fn create_merge_config(sb: &Sandbox, git: &Path, file: &str) {
    for key in ["branch.a.merge", "branch.b.merge"] {
        sb.real(&["config", "--unset", key], "shared");
    }
    let file = sb.at(file);
    change_during_last_scan(
        sb,
        git,
        &["config", "--file", file.to_str().unwrap(), "branch.b.merge", "refs/heads/topic"],
    );
}

#[test]
fn an_unchanged_missing_include_still_allows_sharing() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    sb.real(&["config", "include.path", "later.inc"], "shared");
    sb.real(&["config", "includeIf.onbranch:*.path", "~/missing.inc"], "shared");
    let _daemon = sb.observed_daemon();
    let fetch = |dir| fetch_from(&sb, &git, dir, &[]);
    let clients = Clients::of([fetch("wt-a"), fetch("wt-b")]);
    wait_for_flight(&sb, 2);
    sb.go();
    assert_clean(&clients.outputs());
    assert_eq!(sb.starts(), 1);
    for dir in ["wt-a", "wt-b"] {
        assert_eq!(fetch_head(&sb, dir), own_fetch_head(&sb, dir, &[]));
    }
}

#[test]
fn an_inactive_command_line_include_still_allows_sharing() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    let args = ["-c", "includeIf.onbranch:release.path=release.inc", "fetch"];
    let _daemon = sb.observed_daemon();
    let fetch = |dir| {
        let mut cmd = sb.git(dir, &args);
        cmd.env("DRAWBAR_REAL_GIT", &git);
        cmd
    };
    let clients = Clients::of([fetch("wt-a"), fetch("wt-b")]);
    wait_for_flight(&sb, 2);
    sb.go();
    assert_clean(&clients.outputs());
    for dir in ["wt-a", "wt-b"] {
        let actual = fetch_head(&sb, dir);
        sb.real(&args, dir);
        assert_eq!(actual, fetch_head(&sb, dir));
    }
    assert_eq!(sb.starts(), 1);
}

fn change_during_last_scan(sb: &Sandbox, git: &Path, change: &[&str]) {
    change_during_confirmation(sb, git, "for-each-ref", change);
    assert_topic(sb);
    assert_eq!(sb.starts(), 2);
}

fn change_during_confirmation(sb: &Sandbox, git: &Path, check: &str, change: &[&str]) {
    pause_joiners(sb, git, &[("wt-b", "ls-remote --get-url", "transport", "go")]);
    pause_after(sb, git, "transport", &[("wt-b", "symbolic-ref -q HEAD", "confirmed", "go")]);
    pause_after(sb, git, "confirmed", &[("wt-b", check, "scanning", "resume")]);
    let _daemon = sb.observed_daemon();
    let fetch = |dir| fetch_from(sb, git, dir, &[]);
    let leader = Clients::of([fetch("wt-a")]);
    wait_for_file(sb, "fetches");
    let other = Clients::of([fetch("wt-b")]);
    wait_for_flight(sb, 2);
    sb.go();
    wait_for_file(sb, "scanning");
    sb.real(change, "wt-b");
    fs::write(sb.at("resume"), "").unwrap();
    assert_clean(&leader.outputs());
    assert_clean(&other.outputs());
}

#[test]
fn a_changed_common_directory_requires_the_new_repository_lease_even_with_identical_refs() {
    replace_lease(Replacement::CommonFile);
}

#[test]
fn a_retargeted_git_common_dir_requires_the_new_repository_lease() {
    replace_lease(Replacement::CommonLink);
}

#[test]
fn a_replaced_lock_file_cannot_authorize_a_joiner_write() {
    replace_lease(Replacement::Lock);
}

#[test]
fn unchanged_gitfile_and_commondir_aliases_below_a_skipped_marker_share_one_fetch() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    fs::create_dir_all(sb.at("wt-b/sub/.git")).unwrap();
    symlink(sb.at("shared/.git/worktrees/wt-b"), sb.at("admin")).unwrap();
    fs::write(sb.at("wt-b/.git"), "gitdir: ../admin\n").unwrap();
    symlink(sb.at("shared/.git"), sb.at("common")).unwrap();
    fs::write(sb.at("admin/commondir"), "../../../../common\n").unwrap();
    let _daemon = sb.observed_daemon();
    let leader = Clients::of([fetch_from(&sb, &git, "wt-a", &["origin"])]);
    wait_for_file(&sb, "fetches");
    let joiner = Clients::of([fetch_from(&sb, &git, "wt-b/sub", &["origin"])]);
    wait_for_flight(&sb, 2);
    sb.go();
    assert_clean(&leader.outputs());
    assert_clean(&joiner.outputs());
    assert_eq!(sb.starts(), 1);
    assert_eq!(fetch_head(&sb, "wt-b/sub"), own_fetch_head(&sb, "wt-b/sub", &["origin"]));
}

#[test]
fn a_skipped_dot_git_directory_cannot_hide_a_redirected_worktree() {
    redirect_joiner(false);
}

#[test]
fn a_retargeted_gitfile_alias_cannot_write_the_old_worktree() {
    redirect_joiner(true);
}

fn redirect_joiner(alias: bool) {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    sb.real(&["worktree", "add", "-q", "--track", "-b", "c", "../wt-c", "origin/main"], "shared");
    let old = sb.at("shared/.git/worktrees/wt-b");
    let new = sb.at("shared/.git/worktrees/wt-c");
    let marker = sb.at("wt-b/.git");
    if alias {
        fs::create_dir(sb.at("wt-b/sub")).unwrap();
        symlink(&old, sb.at("admin")).unwrap();
        fs::write(&marker, "gitdir: ../admin\n").unwrap();
    } else {
        fs::create_dir_all(sb.at("wt-b/sub/.git")).unwrap();
    }
    let joiner = "wt-b/sub";
    pause_joiners(&sb, &git, &[(joiner, "ls-remote --get-url", "transport", "go")]);
    pause_after(&sb, &git, "transport", &[(joiner, "symbolic-ref -q HEAD", "confirmed", "go")]);
    pause_after(&sb, &git, "confirmed", &[(joiner, "for-each-ref", "scanning", "resume")]);
    let _daemon = sb.observed_daemon();
    let leader = Clients::of([fetch_from(&sb, &git, "wt-a", &["origin"])]);
    wait_for_file(&sb, "fetches");
    let other = Clients::of([fetch_from(&sb, &git, joiner, &["origin"])]);
    wait_for_flight(&sb, 2);
    sb.go();
    wait_for_file(&sb, "scanning");
    if alias {
        symlink(&new, sb.at("redirect")).unwrap();
        fs::rename(sb.at("redirect"), sb.at("admin")).unwrap();
    } else {
        fs::copy(sb.at("wt-c/.git"), marker).unwrap();
    }
    fs::write(sb.at("resume"), "").unwrap();
    assert_clean(&leader.outputs());
    assert_clean(&other.outputs());
    assert!(!old.join("FETCH_HEAD").exists());
    let actual = fs::read_to_string(new.join("FETCH_HEAD")).unwrap();
    assert_eq!(actual, own_fetch_head(&sb, joiner, &["origin"]));
    assert_eq!(sb.starts(), 2);
}

#[test]
fn a_redirected_worktree_during_the_last_ref_scan_requires_the_new_lease() {
    replace_during_scan(Replacement::GitFile, true);
}

#[test]
fn a_changed_common_directory_during_the_last_ref_scan_requires_the_new_lease() {
    replace_during_scan(Replacement::CommonFile, true);
}

#[test]
fn a_retargeted_git_common_dir_during_the_last_ref_scan_requires_the_new_lease() {
    replace_during_scan(Replacement::CommonLink, true);
}

#[test]
fn a_retargeted_commondir_alias_during_the_last_ref_scan_requires_the_new_lease() {
    replace_during_scan(Replacement::CommonAlias, true);
}

enum Replacement {
    GitFile,
    CommonFile,
    CommonLink,
    CommonAlias,
    Lock,
}

fn replace_lease(replacement: Replacement) {
    replace_during_scan(replacement, false);
}

fn replace_during_scan(replacement: Replacement, last: bool) {
    use rustix::fs::{FlockOperation, flock};
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    symlink(sb.at("shared/.git"), sb.at("common")).unwrap();
    if matches!(replacement, Replacement::CommonAlias) {
        fs::write(sb.at("shared/.git/worktrees/wt-b/commondir"), "../../../../common\n").unwrap();
    }
    sb.real(&["clone", "-q", &format!("file://{}", sb.at("remote.git").display()), "other"], "");
    fs::copy(sb.at("shared/.git/config"), sb.at("other/.git/config")).unwrap();
    let other_lock = File::create(sb.at("other/.git/drawbar-lease.lock")).unwrap();
    flock(&other_lock, FlockOperation::LockExclusive).unwrap();
    let joiner = if matches!(replacement, Replacement::GitFile) {
        fs::create_dir(sb.at("wt-b/sub")).unwrap();
        "wt-b/sub"
    } else {
        "wt-b"
    };
    let trigger = if last {
        pause_joiners(&sb, &git, &[(joiner, "ls-remote --get-url", "transport", "go")]);
        pause_after(&sb, &git, "transport", &[(joiner, "symbolic-ref -q HEAD", "confirmed", "go")]);
        "confirmed"
    } else {
        "go"
    };
    pause_after(&sb, &git, trigger, &[(joiner, "for-each-ref", "checking-refs", "resume")]);
    let _daemon = sb.observed_daemon();
    let fetch = |dir| {
        let mut cmd = fetch_from(&sb, &git, dir, &["origin"]);
        if matches!(replacement, Replacement::CommonLink) {
            cmd.env("GIT_COMMON_DIR", sb.at("common"));
        }
        cmd.env("DRAWBAR_LEASE_WAIT", "0");
        cmd
    };
    let leader = Clients::of([fetch("wt-a")]);
    wait_for_file(&sb, "fetches");
    let other = Clients::of([fetch(joiner)]);
    wait_for_flight(&sb, 2);
    sb.go();
    wait_for_file(&sb, "checking-refs");
    let admin = sb.at("shared/.git/worktrees/wt-b");
    let expected_lock = match replacement {
        Replacement::GitFile => {
            fs::write(sb.at("wt-b/.git"), format!("gitdir: {}\n", sb.at("other/.git").display())).unwrap();
            "other/.git/drawbar-lease.lock"
        }
        Replacement::CommonFile => {
            fs::write(admin.join("commondir"), format!("{}\n", sb.at("other/.git").display())).unwrap();
            "other/.git/drawbar-lease.lock"
        }
        Replacement::CommonLink | Replacement::CommonAlias => {
            symlink(sb.at("other/.git"), sb.at("new-common")).unwrap();
            fs::rename(sb.at("new-common"), sb.at("common")).unwrap();
            "other/.git/drawbar-lease.lock"
        }
        Replacement::Lock => {
            let lock = "shared/.git/drawbar-lease.lock";
            fs::rename(sb.at("other/.git/drawbar-lease.lock"), sb.at(lock)).unwrap();
            lock
        }
    };
    fs::write(sb.at("resume"), "").unwrap();
    assert_clean(&leader.outputs());
    let out = other.output();
    assert_eq!(out.status.code(), Some(75), "{}", stderr(&out));
    assert!(stderr(&out).contains(expected_lock), "{}", stderr(&out));
    assert!(!admin.join("FETCH_HEAD").exists());
    assert_eq!(sb.starts(), 1);
}

#[test]
fn eight_joiners_check_concurrently_and_the_ninth_waits_for_a_permit() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    let dirs: Vec<_> = (0..9).map(|n| format!("joiner-{n}")).collect();
    for dir in &dirs {
        sb.real(&["worktree", "add", "-q", "--track", "-b", dir, &format!("../{dir}"), "origin/main"], "shared");
    }
    fs::create_dir(sb.at("checking")).unwrap();
    let markers: Vec<_> = dirs.iter().map(|dir| format!("checking/{dir}")).collect();
    let gates: Vec<_> = dirs
        .iter()
        .zip(&markers)
        .map(|(dir, marker)| (dir.as_str(), "config --list -z", marker.as_str(), "resume"))
        .collect();
    pause_joiners(&sb, &git, &gates);
    let _daemon = sb.observed_daemon();
    let fetch = |dir: &str| fetch_from(&sb, &git, dir, &["origin"]);
    let leader = Clients::of([fetch("shared")]);
    wait_for_file(&sb, "fetches");
    let others = Clients::of(dirs.iter().map(|dir| fetch(dir)));
    wait_for_flight(&sb, 10);
    sb.go();
    assert_clean(&leader.outputs());
    let entered = || fs::read_dir(sb.at("checking")).unwrap().count();
    let deadline = Instant::now() + Duration::from_secs(10);
    while entered() < 8 {
        assert!(Instant::now() < deadline, "only {} joiners checking", entered());
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(200));
    assert_eq!(entered(), 8);
    fs::write(sb.at("resume"), "").unwrap();
    assert_clean(&others.outputs());
    assert_eq!(entered(), 9);
    assert_eq!(sb.starts(), 1);
}

#[test]
fn repository_records_carry_config_and_upstream_part_ids_that_tell_splits_apart() {
    let sb = Sandbox::new();
    let git = linked(&sb, SHARING);
    sb.real(&["config", "extensions.worktreeConfig", "true"], "shared");
    sb.real(&["config", "--worktree", "http.lowSpeedLimit", "1"], "wt-a");
    sb.real(&["switch", "-q", "--detach"], "wt-b");
    sb.go();
    let _daemon = sb.daemon();
    let run = |dir: &str, args: &[&str]| fetch_from(&sb, &git, dir, args).output().unwrap();
    // shared: baseline (tracks origin/main, default config)
    // wt-a: same upstream as shared, different config
    // wt-b: same config as shared, different upstream (detached HEAD)
    // shared with -C .: worktree-scoped record (carries no config/upstream part ids)
    assert_clean(&[run("shared", &["origin"]), run("wt-a", &["origin"]), run("wt-b", &["origin"])]);
    let mut narrowed = sb.git("shared", &["-C", ".", "fetch", "origin"]);
    narrowed.env("DRAWBAR_REAL_GIT", &git);
    assert_clean(&[narrowed.output().unwrap()]);

    let records = drawbard_records(&sb, 4);
    assert_eq!(records.len(), 4, "{records:#?}");
    for record in &records[..3] {
        assert_eq!(record["scope"], "repository", "{record:#?}");
        for part in ["config", "upstream"] {
            let id = record["parts"][part].as_str().unwrap_or("");
            assert_eq!(id.len(), 16, "{part}: {record:#?}");
            assert!(id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{part}: {id}");
        }
    }
    // shared vs wt-a: config differs, upstream matches.
    assert_ne!(records[0]["parts"]["config"], records[1]["parts"]["config"], "{records:#?}");
    assert_eq!(records[0]["parts"]["upstream"], records[1]["parts"]["upstream"], "{records:#?}");
    // shared vs wt-b: config matches, upstream differs.
    assert_eq!(records[0]["parts"]["config"], records[2]["parts"]["config"], "{records:#?}");
    assert_ne!(records[0]["parts"]["upstream"], records[2]["parts"]["upstream"], "{records:#?}");
    // Worktree-scoped record carries only the ADR 0035 parts.
    assert_eq!(records[3]["scope"], "worktree", "{records:#?}");
    assert!(records[3]["parts"].get("config").is_none(), "{records:#?}");
    assert!(records[3]["parts"].get("upstream").is_none(), "{records:#?}");
}

#[test]
fn other_branches_config_does_not_split_the_repository_key() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    sb.go();
    sb.real(&["commit", "-q", "--allow-empty", "-m", "fourth"], "seed");
    sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
    let _daemon = sb.daemon();
    let run = |dir: &str| fetch_from(&sb, &git, dir, &["origin"]).output().unwrap();

    assert_clean(&[run("wt-a")]);
    assert_eq!(sb.starts(), 1);

    // Rewrite another branch's config (including a valueless boolean) and add ignored settings on
    // the current branch.
    sb.real(&["config", "branch.other.remote", "origin"], "shared");
    sb.real(&["config", "branch.other.merge", "refs/heads/other"], "shared");
    sb.real(&["config", "branch.other.description", "wip"], "shared");
    sb.real(&["config", "branch.other.custom", "1"], "shared");
    sb.real(&["config", "branch.b.rebase", "true"], "shared");
    let mut cfg = fs::read_to_string(sb.at("shared/.git/config")).unwrap();
    cfg.push_str("\n[branch \"other\"]\n\tdeleteMerged\n[branch \"b\"]\n\tdeleteMerged\n");
    fs::write(sb.at("shared/.git/config"), cfg).unwrap();

    assert_clean(&[run("wt-b")]);
    assert_eq!(sb.starts(), 1, "{:?}", sb.fetches());
    assert_eq!(fetch_head(&sb, "wt-b"), own_fetch_head(&sb, "wt-b", &["origin"]));

    // Deleting that other branch's section also leaves the repository key unchanged.
    sb.real(&["config", "--remove-section", "branch.other"], "shared");
    assert_clean(&[run("shared")]);
    assert_eq!(sb.starts(), 1, "{:?}", sb.fetches());
    assert_eq!(fetch_head(&sb, "shared"), own_fetch_head(&sb, "shared", &["origin"]));

    let records = drawbard_records(&sb, 3);
    assert_eq!(field(&records, "event"), ["fetch", "reused", "reused"], "{records:#?}");
    assert_eq!(field(&records, "scope"), ["repository"; 3], "{records:#?}");
    assert_eq!(field(&records, "key").iter().collect::<BTreeSet<_>>().len(), 1, "{records:#?}");
    assert_eq!(records[0]["parts"]["config"], records[1]["parts"]["config"], "{records:#?}");
    assert_eq!(records[0]["parts"]["config"], records[2]["parts"]["config"], "{records:#?}");
    assert_eq!(records[0]["parts"]["upstream"], records[1]["parts"]["upstream"], "{records:#?}");
    assert_eq!(records[0]["parts"]["upstream"], records[2]["parts"]["upstream"], "{records:#?}");
}

#[test]
fn fetches_naming_a_remote_and_refspec_share_across_different_upstreams() {
    let sb = Sandbox::new();
    let git = linked_with_topic(&sb);
    sb.real(&["config", "branch.b.merge", "refs/heads/topic"], "shared");
    sb.real(&["switch", "-q", "--detach"], "shared");
    let _daemon = sb.daemon();

    let outputs = sb.race(vec![
        fetch_from(&sb, &git, "wt-a", &["origin", "main"]),
        fetch_from(&sb, &git, "wt-b", &["origin", "main"]),
        fetch_from(&sb, &git, "shared", &["origin", "main"]),
    ]);
    assert_clean(&outputs);
    assert_eq!(sb.starts(), 1, "{:?}", sb.fetches());
    let records = drawbard_records(&sb, 3);
    assert_eq!(field(&records, "event"), ["fetch", "joined", "joined"], "{records:#?}");
    assert_eq!(field(&records, "scope"), ["repository"; 3], "{records:#?}");
    assert_eq!(field(&records, "key").iter().collect::<BTreeSet<_>>().len(), 1, "{records:#?}");
    assert_eq!(records[0]["parts"]["config"], records[1]["parts"]["config"], "{records:#?}");
    assert_eq!(records[0]["parts"]["upstream"], records[1]["parts"]["upstream"], "{records:#?}");
    assert_eq!(records[0]["parts"]["upstream"], records[2]["parts"]["upstream"], "{records:#?}");
    for dir in ["wt-a", "wt-b", "shared"] {
        let written = fetch_head(&sb, dir);
        assert_eq!(written, own_fetch_head(&sb, dir, &["origin", "main"]), "{dir}");
    }
}

#[test]
fn a_malformed_branch_setting_does_not_reuse_a_healthy_fetch() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    sb.real(&["config", "extensions.worktreeConfig", "true"], "shared");
    let wt_b_config = sb.at("shared/.git/worktrees/wt-b/config.worktree");
    fs::write(&wt_b_config, "[branch \"broken\"]\n\tremote\n").unwrap();
    sb.go();
    let _daemon = sb.daemon();

    let ok = fetch_from(&sb, &git, "wt-a", &["origin"]).output().unwrap();
    assert!(ok.status.success(), "{}", stderr(&ok));
    let bad = fetch_from(&sb, &git, "wt-b", &["origin"]).output().unwrap();
    assert_eq!(bad.status.code(), Some(128), "{}", stderr(&bad));
    assert_eq!(sb.starts(), 2);

    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "event"), ["fetch", "fetch"], "{records:#?}");
    assert_eq!(records[0]["scope"], "repository", "{records:#?}");
    assert_eq!(records[1]["scope"], "worktree", "{records:#?}");
    assert_eq!(records[1]["narrow"], "transport", "{records:#?}");
}

#[test]
fn an_unknown_setting_on_the_current_branch_splits_the_repository_key() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    sb.real(&["config", "branch.b.futurefetch", "1"], "shared");
    sb.go();
    let _daemon = sb.daemon();

    let run = |dir: &str| fetch_from(&sb, &git, dir, &["origin"]).output().unwrap();
    assert_clean(&[run("wt-a"), run("wt-b")]);
    assert_eq!(sb.starts(), 2);

    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "scope"), ["repository"; 2], "{records:#?}");
    assert_ne!(records[0]["parts"]["config"], records[1]["parts"]["config"], "{records:#?}");
    assert_eq!(records[0]["parts"]["upstream"], records[1]["parts"]["upstream"], "{records:#?}");
}

#[test]
fn matching_unknown_branch_settings_share_even_when_interleaved_in_config() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    sb.real(&["config", "branch.a.futurefetch", "1"], "shared");
    sb.real(&["config", "http.lowSpeedLimit", "1"], "shared");
    sb.real(&["config", "branch.b.futurefetch", "1"], "shared");
    sb.go();
    let _daemon = sb.daemon();

    let run = |dir: &str| fetch_from(&sb, &git, dir, &["origin"]).output().unwrap();
    assert_clean(&[run("wt-a"), run("wt-b")]);
    assert_eq!(sb.starts(), 1, "{:?}", sb.fetches());

    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "event"), ["fetch", "reused"], "{records:#?}");
    assert_eq!(field(&records, "scope"), ["repository"; 2], "{records:#?}");
    assert_eq!(records[0]["parts"]["config"], records[1]["parts"]["config"], "{records:#?}");
    assert_eq!(records[0]["parts"]["upstream"], records[1]["parts"]["upstream"], "{records:#?}");
}

#[test]
fn negotiation_tip_keeps_upstream_and_branch_config_in_the_repository_key() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    sb.real(&["branch", "--unset-upstream", "b"], "shared");
    sb.go();
    let _daemon = sb.daemon();

    let ok = fetch_from(&sb, &git, "wt-a", &["--negotiation-tip=@{upstream}", "origin", "main"]).output().unwrap();
    assert!(ok.status.success(), "{}", stderr(&ok));
    let bad = fetch_from(&sb, &git, "wt-b", &["--negotiation-tip=@{upstream}", "origin", "main"]).output().unwrap();
    assert_eq!(bad.status.code(), Some(128), "{}", stderr(&bad));
    assert_eq!(sb.starts(), 2);

    // A named tip such as a@{upstream} also keeps other branches' config in config_digest.
    let named_ok =
        fetch_from(&sb, &git, "wt-b", &["--negotiation-tip=a@{upstream}", "origin", "main"]).output().unwrap();
    assert!(named_ok.status.success(), "{}", stderr(&named_ok));
    sb.real(&["branch", "--unset-upstream", "a"], "shared");
    let named_bad =
        fetch_from(&sb, &git, "wt-b", &["--negotiation-tip=a@{upstream}", "origin", "main"]).output().unwrap();
    assert_eq!(named_bad.status.code(), Some(128), "{}", stderr(&named_bad));
    assert_eq!(sb.starts(), 4);

    let records = drawbard_records(&sb, 4);
    assert_eq!(field(&records, "scope"), ["repository"; 4], "{records:#?}");
    assert_ne!(records[0]["parts"]["upstream"], records[1]["parts"]["upstream"], "{records:#?}");
    assert_ne!(records[2]["parts"]["config"], records[3]["parts"]["config"], "{records:#?}");
}

#[test]
fn trace2_config_params_keeps_branch_config_in_the_repository_key() {
    let sb = Sandbox::new();
    let git = linked(&sb, "[drawbard]\nshare_worktrees = true\ncoalesce_ttl_secs = 600\n");
    sb.real(&["config", "branch.other.description", "first"], "shared");
    sb.go();
    let _daemon = sb.daemon();

    let run = |dir: &str| {
        let mut cmd = fetch_from(&sb, &git, dir, &["origin"]);
        cmd.env("GIT_TRACE2_EVENT", "2").env("GIT_TRACE2_CONFIG_PARAMS", "branch.*.description");
        cmd.output().unwrap()
    };
    let first = run("wt-a");
    assert!(first.status.success(), "{}", stderr(&first));
    assert!(stderr(&first).contains("\"first\""), "{}", stderr(&first));

    sb.real(&["config", "branch.other.description", "second"], "shared");
    let second = run("wt-b");
    assert!(second.status.success(), "{}", stderr(&second));
    assert!(stderr(&second).contains("\"second\""), "{}", stderr(&second));
    assert!(!stderr(&second).contains("\"first\""), "{}", stderr(&second));
    assert_eq!(sb.starts(), 2);

    let records = drawbard_records(&sb, 2);
    assert_eq!(field(&records, "event"), ["fetch", "fetch"], "{records:#?}");
    assert_eq!(field(&records, "scope"), ["repository"; 2], "{records:#?}");
    assert_ne!(records[0]["parts"]["config"], records[1]["parts"]["config"], "{records:#?}");
}
