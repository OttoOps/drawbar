use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use drawbar::protocol::{self, Request, Response, Status};
use rustix::fs::{FlockOperation, flock};
use rustix::process::Signal;

mod reap;

use reap::{Daemon, Group};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const REAL_GIT: &str = "/usr/bin/git";
const WAIT: Duration = Duration::from_secs(60);

/// A bare remote with `main` and `topic`, a clone of it with a linked worktree `wt`, and a stand-in
/// git that logs the arguments of each fetch and holds it until the `go` file exists. It lives under `/tmp`, whose
/// short path keeps the socket path within the 104 bytes macOS allows. Every process it starts
/// runs in its process group, which dropping it kills.
struct Sandbox {
    dir: PathBuf,
    group: Group,
}

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-daemon-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = Path::new("/tmp").canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).unwrap();
        fs::DirBuilder::new().mode(0o700).create(dir.join("run")).unwrap();
        let sb = Self { group: Group::new(&dir), dir };
        sb.real(&["init", "-q", "--bare", "-b", "main", "remote.git"], "");
        sb.real(&["clone", "-q", "remote.git", "seed"], "");
        sb.real(&["commit", "-q", "--allow-empty", "-m", "first"], "seed");
        sb.real(&["push", "-q", "origin", "HEAD:main"], "seed");
        sb.real(&["clone", "-q", "remote.git", "clone"], "");
        sb.real(&["branch", "--unset-upstream"], "clone");
        sb.real(&["worktree", "add", "-q", "--detach", "../wt"], "clone");
        sb.real(&["remote", "add", "broken", &sb.at("missing.git").display().to_string()], "clone");
        sb.real(&["commit", "-q", "--allow-empty", "-m", "topic"], "seed");
        sb.real(&["push", "-q", "origin", "HEAD:topic"], "seed");
        let script = format!(
            "#!/bin/sh\ncase \" $* \" in *\" fetch \"*) echo \"$*\" >> '{log}'\n{gate};; esac\nexec {REAL_GIT} \"$@\"\n",
            log = sb.at("fetches").display(),
            gate = sb.group.until(&format!("[ -e '{}' ]", sb.at("go").display())),
        );
        fs::write(sb.git(), script).unwrap();
        fs::set_permissions(sb.git(), fs::Permissions::from_mode(0o755)).unwrap();
        sb
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    fn git(&self) -> PathBuf {
        self.at("git")
    }

    fn env(&self) -> Vec<(OsString, OsString)> {
        [
            ("PATH", "/usr/bin:/bin".into()),
            ("HOME", self.at("home").display().to_string()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("LANG", "C".into()),
        ]
        .into_iter()
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect()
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

    fn request(&self, dir: &str, args: &[&str]) -> Request {
        Request {
            git: self.git(),
            cwd: self.at(dir),
            umask: 0o022,
            args: args.iter().map(OsString::from).collect(),
            env: self.env(),
            wait_secs: None,
            cwd_id: None,
        }
    }

    fn socket(&self) -> PathBuf {
        self.at("run/drawbar/drawbard.sock")
    }

    fn send(&self, request: &Request) -> Response {
        protocol::send(&self.socket(), request, WAIT).unwrap()
    }

    /// Whether an fsmonitor daemon watches the worktree `dir`.
    fn watched(&self, dir: &str) -> bool {
        self.fsmonitor(dir, "status").success()
    }

    fn fsmonitor(&self, dir: &str, command: &str) -> std::process::ExitStatus {
        Command::new(REAL_GIT)
            .args(["fsmonitor--daemon", command])
            .env_clear()
            .envs(self.env())
            .current_dir(self.at(dir))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
    }

    fn fetches(&self) -> usize {
        fs::read_to_string(self.at("fetches")).unwrap_or_default().lines().count()
    }

    fn go(&self) {
        fs::write(self.at("go"), "").unwrap();
    }

    /// The event log's records, once it holds `count`. drawbard appends each after its answer.
    fn events(&self, count: usize) -> Vec<serde_json::Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let log = fs::read_to_string(self.at("home/.local/state/drawbar/events.jsonl")).unwrap_or_default();
            if log.ends_with('\n') && log.lines().count() >= count {
                return log.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
            }
            assert!(Instant::now() < deadline, "the event log has {} records, not {count}: {log}", log.lines().count());
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn common_dir(&self) -> String {
        self.at("clone/.git").canonicalize().unwrap().display().to_string()
    }

    fn config(&self, toml: &str) {
        let file = self.at("home/.config/drawbar/config.toml");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, toml).unwrap();
    }

    fn daemon(&self) -> Daemon {
        let log = File::create(self.at("daemon.log")).unwrap();
        let mut daemon = Daemon::start(&self.group, &self.daemon_command(), log);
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

    fn daemon_command(&self) -> Command {
        let mut cmd = Command::new(DRAWBAR);
        cmd.arg("daemon").env_clear().envs(self.env()).env("XDG_RUNTIME_DIR", self.at("run")).current_dir(&self.dir);
        cmd
    }

    /// Runs `drawbard`, which should refuse to start, and returns its status and stderr.
    fn refused_daemon(&self, drawbard: &Command) -> Output {
        Daemon::start(&self.group, drawbard, Stdio::piped()).output_within(Duration::from_secs(10))
    }

    /// Sends every request at once from its own thread, opens the gate once they have all had time
    /// to be seated, and returns the responses in order.
    fn race(&self, requests: Vec<Request>) -> Vec<Response> {
        thread::scope(|scope| {
            let handles: Vec<_> = requests.iter().map(|request| scope.spawn(move || self.send(request))).collect();
            thread::sleep(Duration::from_millis(1500));
            self.go();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        })
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.group.kill();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn done(response: &Response) -> (Status, bool, &[u8]) {
    match response {
        Response::Done { status, joined, stderr, .. } => (*status, *joined, stderr),
        Response::Refused { reason } => panic!("refused: {reason}"),
    }
}

fn refused(response: &Response) -> &str {
    match response {
        Response::Refused { reason } => reason,
        Response::Done { .. } => panic!("expected a refusal, got {response:?}"),
    }
}

impl Sandbox {
    /// Starts drawbard with `NOTIFY_SOCKET` set to `target`, waits for the one datagram it sends on
    /// `notify`, and checks that its socket already answers then.
    fn ready_through(&self, notify: &UnixDatagram, target: &str) -> Daemon {
        notify.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let log = File::create(self.at("daemon.log")).unwrap();
        let mut drawbard = self.daemon_command();
        drawbard.env("NOTIFY_SOCKET", target);
        let daemon = Daemon::start(&self.group, &drawbard, log);
        let mut buf = [0; 64];
        let len = notify.recv(&mut buf).unwrap_or_else(|err| {
            panic!("no READY from drawbard ({err}): {}", fs::read_to_string(self.at("daemon.log")).unwrap())
        });
        assert_eq!(&buf[..len], drawbar::daemon::READY);
        assert_eq!(drawbar::daemon::READY, b"READY=1");
        UnixStream::connect(self.socket()).expect("drawbard said it was ready before it listened");
        daemon
    }
}

#[test]
fn drawbard_tells_systemd_it_is_ready_once_it_listens() {
    let sb = Sandbox::new();
    let path = sb.at("notify");
    let notify = UnixDatagram::bind(&path).unwrap();
    let _daemon = sb.ready_through(&notify, path.to_str().unwrap());
    sb.go();
    assert_eq!(done(&sb.send(&sb.request("clone", &["fetch", "origin"]))).0, Status::Exited(0));
}

#[cfg(target_os = "linux")]
#[test]
fn drawbard_tells_systemd_it_is_ready_on_an_abstract_socket() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::SocketAddr;
    let sb = Sandbox::new();
    let name = sb.dir.file_name().unwrap().to_str().unwrap().to_owned();
    let notify = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes()).unwrap()).unwrap();
    let _daemon = sb.ready_through(&notify, &format!("@{name}"));
}

#[test]
fn drawbard_starts_when_it_cannot_tell_systemd_it_is_ready() {
    let sb = Sandbox::new();
    let log = File::create(sb.at("daemon.log")).unwrap();
    let mut drawbard = sb.daemon_command();
    drawbard.env("NOTIFY_SOCKET", "relative/notify");
    let _daemon = Daemon::start(&sb.group, &drawbard, log);
    let deadline = Instant::now() + Duration::from_secs(10);
    while UnixStream::connect(sb.socket()).is_err() {
        assert!(Instant::now() < deadline, "drawbard never listened");
        thread::sleep(Duration::from_millis(10));
    }
    sb.go();
    assert_eq!(done(&sb.send(&sb.request("clone", &["fetch", "origin"]))).0, Status::Exited(0));
    let log = fs::read_to_string(sb.at("daemon.log")).unwrap();
    assert!(log.contains("cannot tell systemd it is ready"), "{log}");
}

#[test]
fn equivalent_fetches_share_one_fetch_per_directory() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    let dirs = ["clone", "wt"];
    let requests = (0..8).map(|i| sb.request(dirs[i % 2], &["fetch", "origin"])).collect();
    let responses = sb.race(requests);
    assert_eq!(sb.fetches(), 2);
    for (i, dir) in dirs.iter().enumerate() {
        let group: Vec<_> = responses.iter().skip(i).step_by(2).map(done).collect();
        assert!(group.iter().all(|(status, _, stderr)| *status == Status::Exited(0) && *stderr == group[0].2), "{dir}");
        assert_eq!(group.iter().filter(|(_, joined, _)| !joined).count(), 1, "{dir}");
    }
    let stderr: Vec<_> = responses[..2].iter().map(|r| String::from_utf8_lossy(done(r).2).into_owned()).collect();
    assert!(stderr.iter().any(|text| text.contains("topic")), "{stderr:?}");
    assert!(sb.at("clone/.git/refs/remotes/origin/topic").exists());
}

#[test]
fn each_answer_is_logged_once_and_a_fetch_counts_its_waiters() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    let requests = (0..4)
        .map(|_| {
            let mut request = sb.request("clone", &["fetch", "origin"]);
            request.env.push(("GIT_ASKPASS_TOKEN".into(), "hunter2".into()));
            request
        })
        .collect();
    sb.race(requests);
    let records = sb.events(4);
    assert_eq!(records.len(), 4, "{records:?}");
    let fetch: Vec<_> = records.iter().filter(|r| r["event"] == "fetch").collect();
    assert_eq!(fetch.len(), 1, "{records:?}");
    assert_eq!(records.iter().filter(|r| r["event"] == "joined").count(), 3, "{records:?}");
    for record in &records {
        assert_eq!((record["src"].as_str(), record["repo"].as_str()), (Some("drawbard"), Some(&*sb.common_dir())));
        assert_eq!(record["exit"], 0);
    }
    let key = fetch[0]["key"].as_str().unwrap();
    assert!(key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit()), "{key}");
    assert!(records.iter().all(|r| r["key"] == key), "{records:?}");
    assert_eq!(fetch[0]["waiters"], 4);
    assert!(fetch[0]["ms"].as_u64().unwrap() >= 1000, "{fetch:?}");
    assert!(fetch[0]["lease_wait_ms"].as_u64().unwrap() < 1000, "{fetch:?}");
    let raw = fs::read_to_string(sb.at("home/.local/state/drawbar/events.jsonl")).unwrap();
    assert!(!raw.contains("hunter2") && !raw.contains("origin"), "{raw}");
    let log = sb.at("home/.local/state/drawbar/events.jsonl");
    assert_eq!(fs::metadata(log).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_reused_result_is_logged_as_reused() {
    let sb = Sandbox::new();
    sb.go();
    sb.config("[drawbard]\ncoalesce_ttl_secs = 60\n");
    let _daemon = sb.daemon();
    let request = sb.request("clone", &["fetch", "origin"]);
    assert!(!done(&sb.send(&request)).1);
    assert!(done(&sb.send(&request)).1);
    let records = sb.events(2);
    let events: Vec<_> = records.iter().map(|r| (r["event"].clone(), r["repo"].clone())).collect();
    let repo = serde_json::Value::from(sb.common_dir());
    assert_eq!(events, [("fetch".into(), repo.clone()), ("reused".into(), repo)]);
    assert!(records[0]["key"].is_string() && records[0]["key"] == records[1]["key"], "{records:?}");
}

#[test]
fn a_key_id_matches_only_within_one_run_of_drawbard() {
    let sb = Sandbox::new();
    sb.go();
    let request = sb.request("clone", &["fetch", "origin"]);
    {
        let _daemon = sb.daemon();
        done(&sb.send(&request));
        sb.events(1);
    }
    let _daemon = sb.daemon();
    done(&sb.send(&request));
    let records = sb.events(2);
    assert!(records[0]["key"].is_string() && records[1]["key"].is_string(), "{records:?}");
    assert_ne!(records[0]["key"], records[1]["key"]);
}

#[test]
fn records_show_which_part_of_the_key_differs_without_its_value() {
    let sb = Sandbox::new();
    sb.go();
    let _daemon = sb.daemon();
    let identity = |dir: &str| {
        let meta = fs::metadata(sb.at(dir)).unwrap();
        Some((std::os::unix::fs::MetadataExt::dev(&meta), std::os::unix::fs::MetadataExt::ino(&meta)))
    };
    let mut clone = sb.request("clone", &["fetch", "origin"]);
    clone.env.push(("GIT_ASKPASS_TOKEN".into(), "hunter2".into()));
    clone.cwd_id = identity("clone");
    let wt = Request { cwd: sb.at("wt"), cwd_id: identity("wt"), ..clone.clone() };
    let mut other_token = clone.clone();
    other_token.env.last_mut().unwrap().1 = "hunter3".into();
    for request in [&clone, &wt, &other_token] {
        assert_eq!(done(&sb.send(request)).0, Status::Exited(0));
    }
    let records = sb.events(3);
    let repo = serde_json::Value::from(sb.common_dir());
    assert!(records.iter().all(|r| r["event"] == "fetch" && r["repo"] == repo), "{records:?}");
    let differ = |a: &serde_json::Value, b: &serde_json::Value, field: &str| -> Vec<String> {
        let (a, b) = (a[field].as_object().unwrap(), b[field].as_object().unwrap());
        assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
        a.iter().filter(|(name, id)| b[*name] != **id).map(|(name, _)| name.clone()).collect()
    };
    assert_eq!(differ(&records[0], &records[1], "parts"), ["cwd", "cwd_id"]);
    assert_eq!(differ(&records[0], &records[1], "env_vars"), Vec::<String>::new());
    assert_eq!(differ(&records[0], &records[2], "parts"), ["env"]);
    assert_eq!(differ(&records[0], &records[2], "env_vars"), ["GIT_ASKPASS_TOKEN"]);
    assert_eq!(records[0]["env_vars"].as_object().unwrap().len(), clone.env.len());
    let raw = fs::read_to_string(sb.at("home/.local/state/drawbar/events.jsonl")).unwrap();
    assert!(!raw.contains("hunter") && !raw.contains("origin") && !raw.contains("/wt"), "{raw}");
}

#[test]
fn a_failed_fetch_hands_its_status_and_stderr_to_every_caller() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    let responses = sb.race((0..4).map(|_| sb.request("wt", &["fetch", "broken"])).collect());
    assert_eq!(sb.fetches(), 1);
    let (status, _, first) = done(&responses[0]);
    assert_eq!(status, Status::Exited(128));
    assert!(String::from_utf8_lossy(first).contains("fatal:"), "{}", String::from_utf8_lossy(first));
    assert!(responses.iter().all(|r| done(r) == (Status::Exited(128), done(r).1, first)));
}

#[test]
fn requests_that_could_differ_fetch_separately() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    let mut ssh = sb.request("clone", &["fetch", "origin"]);
    ssh.env.push(("GIT_SSH_COMMAND".into(), "ssh -o BatchMode=yes".into()));
    let mut private = sb.request("clone", &["fetch", "origin"]);
    private.umask = 0o077;
    let mut token = sb.request("clone", &["fetch", "origin"]);
    token.env.push(("GIT_ASKPASS_TOKEN".into(), "hunter2".into()));
    let mut other_token = token.clone();
    other_token.env.last_mut().unwrap().1 = "hunter3".into();
    let requests = vec![
        sb.request("clone", &["fetch", "origin"]),
        sb.request("clone", &["fetch", "origin", "main"]),
        sb.request("clone", &["fetch", "--depth=1", "origin"]),
        sb.request("clone", &["-c", "fetch.prune=true", "fetch", "origin"]),
        ssh,
        private,
        sb.request("wt", &["fetch", "origin"]),
        token,
        other_token,
    ];
    let responses = sb.race(requests);
    assert_eq!(sb.fetches(), 9);
    for response in &responses {
        assert_eq!(done(response).0, Status::Exited(0), "{response:?}");
        assert!(!done(response).1);
    }
    let records = sb.events(9);
    let keys: std::collections::BTreeSet<_> = records.iter().map(|r| r["key"].as_str().unwrap()).collect();
    assert_eq!(keys.len(), 9, "{records:?}");
}

#[test]
fn finished_fetches_answer_later_requests_only_within_the_ttl() {
    let sb = Sandbox::new();
    sb.go();
    {
        let _daemon = sb.daemon();
        let request = sb.request("clone", &["fetch", "origin"]);
        assert!(!done(&sb.send(&request)).1);
        assert!(!done(&sb.send(&request)).1);
        assert_eq!(sb.fetches(), 2);
    }
    sb.config("[drawbard]\ncoalesce_ttl_secs = 60\n");
    let _daemon = sb.daemon();
    let request = sb.request("clone", &["fetch", "origin"]);
    assert!(!done(&sb.send(&request)).1);
    assert_eq!(done(&sb.send(&request)), (Status::Exited(0), true, &b""[..]));
    assert!(!done(&sb.send(&sb.request("wt", &["fetch", "origin"]))).1);
    assert_eq!(sb.fetches(), 4);

    sb.real(&["fetch", "-q", "origin", "main"], "clone");
    assert!(!done(&sb.send(&request)).1, "a FETCH_HEAD rewritten since must not be reused");
    sb.real(&["config", "fetch.prune", "true"], "clone");
    assert!(!done(&sb.send(&request)).1, "a changed config must not be reused");
    assert_eq!(sb.fetches(), 6);

    fs::create_dir(sb.at("clone/sub")).unwrap();
    let mut below = sb.request("clone/sub", &["fetch", "origin"]);
    below.env.push(("GIT_CONFIG".into(), sb.at("home/elsewhere").into_os_string()));
    fs::write(sb.at("home/elsewhere"), "").unwrap();
    assert!(!done(&sb.send(&below)).1);
    assert!(done(&sb.send(&below)).1);
    sb.real(&["config", "fetch.prune", "false"], "clone");
    sb.real(&["config", "fetch.prune", "true"], "clone");
    assert!(!done(&sb.send(&below)).1, "a rewritten repository config must not be reused");
    assert_eq!(sb.fetches(), 8);
}

#[test]
fn the_fetch_runs_under_the_per_repo_lease() {
    let sb = Sandbox::new();
    sb.go();
    let _daemon = sb.daemon();
    let lock = sb.at("clone/.git/drawbar-lease.lock");
    let held = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock).unwrap();
    flock(&held, FlockOperation::NonBlockingLockExclusive).unwrap();
    let mut request = sb.request("wt", &["fetch", "origin"]);
    request.env.push(("DRAWBAR_LEASE_WAIT".into(), "1".into()));
    let response = sb.send(&request);
    let (status, _, stderr) = done(&response);
    assert_eq!(status, Status::Exited(75));
    let stderr = String::from_utf8_lossy(stderr);
    assert!(stderr.contains("gave up after 1s") && stderr.contains(&lock.display().to_string()), "{stderr}");
    assert_eq!(sb.fetches(), 0);
    let lease = &sb.events(1)[0];
    assert_eq!((lease["event"].as_str(), lease["outcome"].as_str()), (Some("lease"), Some("timed-out")));
    assert_eq!(
        (lease["exit"].as_i64(), lease["limit_secs"].as_u64(), lease["waiters"].as_u64()),
        (Some(75), Some(1), Some(1))
    );
    assert!(lease.get("error").is_none() && lease.get("stderr").is_none(), "{lease}");
    assert!(lease["wait_ms"].as_u64().unwrap() >= 1000, "{lease}");
    drop(held);
    assert_eq!(done(&sb.send(&request)).0, Status::Exited(0));
    assert_eq!(sb.fetches(), 1);
    assert_eq!(sb.events(2)[1]["event"], "fetch");
}

#[test]
fn a_repository_that_changes_during_the_lease_wait_is_refused() {
    let sb = Sandbox::new();
    sb.go();
    let _daemon = sb.daemon();
    fs::create_dir(sb.at("alias")).unwrap();
    std::os::unix::fs::symlink(sb.at("clone/.git"), sb.at("alias/.git")).unwrap();
    let lock = sb.at("clone/.git/drawbar-lease.lock");
    let held = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock).unwrap();
    flock(&held, FlockOperation::NonBlockingLockExclusive).unwrap();
    let mut request = sb.request("alias", &["fetch", "origin"]);
    request.env.push(("DRAWBAR_LEASE_WAIT".into(), "30".into()));
    let response = thread::scope(|scope| {
        let pending = scope.spawn(|| sb.send(&request));
        thread::sleep(Duration::from_millis(500));
        fs::remove_file(sb.at("alias/.git")).unwrap();
        std::os::unix::fs::symlink(sb.at("seed/.git"), sb.at("alias/.git")).unwrap();
        drop(held);
        pending.join().unwrap()
    });
    assert!(refused(&response).contains("repository changed"), "{response:?}");
    assert_eq!(sb.fetches(), 0);
}

#[test]
fn the_socket_is_private_to_the_user() {
    let sb = Sandbox::new();
    fs::DirBuilder::new().mode(0o755).create(sb.at("run/drawbar")).unwrap();
    fs::set_permissions(sb.at("run/drawbar"), fs::Permissions::from_mode(0o755)).unwrap();
    let _daemon = sb.daemon();
    let mode = |path: &Path| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&sb.at("run/drawbar")), 0o700);
    assert!(fs::symlink_metadata(sb.socket()).unwrap().file_type().is_socket());
    assert_eq!(mode(&sb.socket()), 0o600);

    let second = sb.refused_daemon(&sb.daemon_command());
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("another drawbard"), "{second:?}");
    assert!(sb.socket().exists());

    fs::set_permissions(sb.at("run/drawbar"), fs::Permissions::from_mode(0o755)).unwrap();
    let err = protocol::send(&sb.socket(), &sb.request("clone", &["fetch"]), WAIT).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
}

#[test]
fn a_runtime_dir_other_users_can_write_to_is_refused() {
    let sb = Sandbox::new();
    fs::set_permissions(sb.at("run"), fs::Permissions::from_mode(0o777)).unwrap();
    let out = sb.refused_daemon(&sb.daemon_command());
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("other users can write to"), "{out:?}");
    assert!(!sb.at("run/drawbar").exists());
}

#[test]
fn a_caller_that_finds_the_config_changed_does_not_take_a_running_fetch() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    let request = sb.request("clone", &["fetch", "origin"]);
    thread::scope(|scope| {
        let first = scope.spawn(|| sb.send(&request));
        let deadline = Instant::now() + Duration::from_secs(10);
        while sb.fetches() == 0 {
            assert!(Instant::now() < deadline, "the fetch never started");
            thread::sleep(Duration::from_millis(10));
        }
        sb.real(&["config", "fetch.prune", "true"], "clone");
        let second = scope.spawn(|| sb.send(&request));
        thread::sleep(Duration::from_millis(500));
        sb.go();
        assert!(!done(&first.join().unwrap()).1);
        assert!(!done(&second.join().unwrap()).1, "the second caller joined a fetch made under the old config");
    });
    assert_eq!(sb.fetches(), 2);
}

#[test]
fn a_stale_socket_is_replaced_and_a_missing_runtime_dir_is_refused() {
    let sb = Sandbox::new();
    drop(sb.daemon());
    assert!(sb.socket().exists(), "a killed daemon leaves its socket behind");
    sb.go();
    let _daemon = sb.daemon();
    assert_eq!(done(&sb.send(&sb.request("clone", &["fetch", "origin"]))).0, Status::Exited(0));

    let mut drawbard = sb.daemon_command();
    drawbard.env_remove("XDG_RUNTIME_DIR");
    let out = sb.refused_daemon(&drawbard);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("XDG_RUNTIME_DIR"), "{out:?}");
}

#[test]
fn it_refuses_what_it_does_not_run() {
    let sb = Sandbox::new();
    sb.go();
    let _daemon = sb.daemon();
    assert!(refused(&sb.send(&sb.request("clone", &["status"]))).contains("not a git fetch"));
    assert!(refused(&sb.send(&sb.request("clone", &["-C"]))).contains("not a git fetch"));
    assert!(refused(&sb.send(&sb.request("clone", &["fetch", "--stdin"]))).contains("standard input"));
    let mut relative = sb.request("clone", &["fetch"]);
    relative.git = PathBuf::from("git");
    assert!(refused(&sb.send(&relative)).contains("not absolute"));
    let mut shim = sb.request("clone", &["fetch"]);
    shim.git = PathBuf::from(DRAWBAR);
    assert!(refused(&sb.send(&shim)).contains("drawbar shim"));
    assert!(refused(&sb.send(&sb.request("home", &["fetch"]))).contains("cannot name the repository"));
    let mut missing = sb.request("clone", &["fetch"]);
    missing.git = sb.at("missing/git");
    assert!(refused(&sb.send(&missing)).contains("cannot run git"));

    let mut stream = UnixStream::connect(sb.socket()).unwrap();
    protocol::write_frame(&mut stream, b"\x07junk").unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    let reason = match Response::decode(&reply[4..]).unwrap() {
        Response::Refused { reason } => reason,
        other => panic!("{other:?}"),
    };
    assert!(reason.contains("cannot read the request"), "{reason}");

    let mut stream = UnixStream::connect(sb.socket()).unwrap();
    stream.write_all(&u32::MAX.to_be_bytes()).unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    assert!(String::from_utf8_lossy(&reply).contains("over"), "{reply:?}");
    assert_eq!(sb.fetches(), 0);
    drop(UnixStream::connect(sb.socket()).unwrap());
    protocol::probe(&sb.socket(), WAIT).unwrap();
    let records = sb.events(9);
    for record in &records {
        let read = record["reason"] != "bad-request";
        assert_eq!(record["key"].is_string(), read, "{record}");
        assert_eq!(record["parts"].as_object().map(serde_json::Map::len), read.then_some(7), "{record}");
        assert_eq!(record["env_vars"].is_object(), read, "{record}");
    }
    let mut events: Vec<_> =
        records.iter().map(|r| format!("{} {}", r["event"].as_str().unwrap(), r["reason"].as_str().unwrap())).collect();
    events.sort();
    let expected = [
        "fallback git-failed",
        "fallback git-is-shim",
        "fallback no-repository",
        "refused bad-request",
        "refused bad-request",
        "refused git-not-absolute",
        "refused not-a-fetch",
        "refused not-a-fetch",
        "refused reads-stdin",
    ];
    assert_eq!(events, expected);
}

#[test]
fn a_stop_removes_the_socket_and_finishes_open_fetches() {
    let sb = Sandbox::new();
    let mut daemon = sb.daemon();
    let request = sb.request("clone", &["fetch", "origin"]);
    thread::scope(|scope| {
        let pending = scope.spawn(|| sb.send(&request));
        let deadline = Instant::now() + Duration::from_secs(10);
        while sb.fetches() == 0 {
            assert!(Instant::now() < deadline, "the fetch never started");
            thread::sleep(Duration::from_millis(10));
        }
        daemon.signal(Signal::TERM);
        let deadline = Instant::now() + Duration::from_secs(10);
        while sb.socket().exists() {
            assert!(Instant::now() < deadline, "the socket outlived the stop");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(daemon.try_wait().is_none(), "drawbard exited with a fetch open");
        sb.go();
        assert_eq!(done(&pending.join().unwrap()).0, Status::Exited(0));
    });
    let status = daemon.exit_within(Duration::from_secs(10));
    assert!(status.success(), "{status}");
}

#[test]
fn a_request_for_a_directory_that_was_replaced_is_refused_and_the_wait_comes_from_the_request() {
    use std::os::unix::fs::MetadataExt;
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    sb.go();
    let meta = fs::metadata(sb.at("wt")).unwrap();
    let elsewhere = Request { cwd_id: Some((meta.dev(), meta.ino())), ..sb.request("clone", &["fetch", "origin"]) };
    assert!(refused(&sb.send(&elsewhere)).contains("no longer the caller's"));
    assert_eq!(sb.fetches(), 0);

    let meta = fs::metadata(sb.at("clone")).unwrap();
    let mut held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(sb.at("clone/.git/drawbar-lease.lock"))
        .unwrap();
    flock(&held, FlockOperation::LockExclusive).unwrap();
    let mut request = sb.request("clone", &["fetch", "origin"]);
    request.cwd_id = Some((meta.dev(), meta.ino()));
    request.wait_secs = Some(1);
    request.env.push(("DRAWBAR_LEASE_WAIT".into(), "600".into()));
    let started = Instant::now();
    let response = sb.send(&request);
    let (status, _, stderr) = done(&response);
    assert_eq!(status, Status::Exited(75));
    assert!(String::from_utf8_lossy(stderr).contains("gave up after 1s"));
    assert!(started.elapsed() < Duration::from_secs(10));
    held.flush().unwrap();
    drop(held);
    assert_eq!(done(&sb.send(&request)).0, Status::Exited(0));
    assert_eq!(sb.fetches(), 1);
}

#[test]
fn a_directory_another_user_could_replace_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    let _daemon = sb.daemon();
    fs::create_dir_all(sb.at("open/repo")).unwrap();
    fs::set_permissions(sb.at("open"), fs::Permissions::from_mode(0o777)).unwrap();
    let reason = refused(&sb.send(&sb.request("open/repo", &["fetch", "origin"]))).to_owned();
    assert!(reason.contains("another user could replace the working directory"), "{reason}");
    fs::set_permissions(sb.at("open"), fs::Permissions::from_mode(0o1777)).unwrap();
    assert!(!refused(&sb.send(&sb.request("open/repo", &["fetch", "origin"]))).contains("another user"));
    assert_eq!(sb.fetches(), 0);
    let records = sb.events(2);
    assert_eq!(records[0]["reason"], "cwd-not-private");
    let raw = fs::read_to_string(sb.at("home/.local/state/drawbar/events.jsonl")).unwrap();
    assert!(!raw.contains(&sb.dir.display().to_string()), "{raw}");
}

#[test]
fn a_worktree_only_my_private_group_can_write_is_served() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Some(gid) = drawbar::worktree::trust::my_private_group() else {
        eprintln!("skipped: this user has no private group here");
        return;
    };
    let sb = Sandbox::new();
    if fs::metadata(sb.at("wt")).unwrap().gid() != gid {
        eprintln!("skipped: the sandbox is not in this user's private group");
        return;
    }
    fs::set_permissions(&sb.dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(sb.at("wt"), fs::Permissions::from_mode(0o775)).unwrap();
    let _daemon = sb.daemon();
    let unnamed = sb.request("wt", &["fetch", "origin"]);
    let meta = fs::metadata(sb.at("wt")).unwrap();
    let named = Request { cwd_id: Some((meta.dev(), meta.ino())), ..unnamed.clone() };
    let responses = sb.race(vec![named]);
    assert_eq!(done(&responses[0]).0, Status::Exited(0));
    assert_eq!(sb.fetches(), 1);
    assert!(refused(&sb.send(&unnamed)).contains("another user could replace the working directory"));
}

/// Stops the fsmonitor daemons a test may have started in its sandbox's worktrees, which leave the
/// sandbox's process group when they start.
struct Fsmonitors<'a>(&'a Sandbox);

impl Drop for Fsmonitors<'_> {
    fn drop(&mut self) {
        for dir in ["clone", "wt"] {
            self.0.fsmonitor(dir, "stop");
        }
    }
}

#[test]
fn a_fetch_leaves_no_fsmonitor_daemon_or_detached_maintenance_running() {
    let sb = Sandbox::new();
    let _stop = Fsmonitors(&sb);
    sb.go();
    let _daemon = sb.daemon();
    sb.real(&["-c", "core.fsmonitor=true", "fetch", "-q", "origin"], "wt");
    let spawns = sb.watched("wt");
    let caller = ["-c", "maintenance.autoDetach=true", "-c", "gc.autoDetach=true", "-c", "core.fsmonitor=true"];
    let args = [&caller[..], &["fetch", "origin"]].concat();
    assert_eq!(done(&sb.send(&sb.request("clone", &args))).0, Status::Exited(0));
    if spawns {
        assert!(!sb.watched("clone"), "drawbard's fetch left an fsmonitor daemon running");
    } else {
        eprintln!("skipped the fsmonitor daemon check: {REAL_GIT}'s own fetch starts no fsmonitor daemon");
    }
    let fetches = fs::read_to_string(sb.at("fetches")).unwrap();
    let ours = "-c maintenance.autoDetach=false -c gc.autoDetach=false -c core.fsmonitor= fetch origin";
    assert!(fetches.contains(&format!("{} {ours}", caller.join(" "))), "{fetches}");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn the_lease_is_taken_in_the_directory_drawbard_opened_after_a_swap() {
    use std::os::unix::fs::MetadataExt;
    let sb = Sandbox::new();
    let script = format!(
        "#!/bin/sh\nif [ ! -e '{swapped}' ]; then : > '{swapped}'; mv '{clone}' '{moved}'; \
         {REAL_GIT} init -q '{clone}'; fi\nexec {REAL_GIT} \"$@\"\n",
        swapped = sb.at("swapped").display(),
        clone = sb.at("clone").display(),
        moved = sb.at("moved").display(),
    );
    let swapping = sb.at("swapping-git");
    fs::write(&swapping, script).unwrap();
    fs::set_permissions(&swapping, fs::Permissions::from_mode(0o755)).unwrap();
    let _daemon = sb.daemon();
    let meta = fs::metadata(sb.at("clone")).unwrap();
    let request =
        Request { git: swapping, cwd_id: Some((meta.dev(), meta.ino())), ..sb.request("clone", &["fetch", "origin"]) };
    assert!(refused(&sb.send(&request)).contains("no longer the caller's"));
    assert!(sb.at("moved/.git/drawbar-lease.lock").exists());
    assert!(!sb.at("clone/.git/drawbar-lease.lock").exists());
    assert_eq!(sb.fetches(), 0);
}

#[test]
fn failed_fetches_log_error_class_and_redacted_stderr_without_leaking_credentials() {
    let sb = Sandbox::new();
    let _daemon = sb.daemon();

    // Concurrent failed fetch against `broken` remote logs error and stderr on leader and joiners.
    let responses = sb.race((0..3).map(|_| sb.request("wt", &["fetch", "broken"])).collect());
    assert!(responses.iter().all(|r| done(r).0 == Status::Exited(128)));
    let records = sb.events(3);
    let fetch = records.iter().find(|r| r["event"] == "fetch").unwrap();
    let joined: Vec<_> = records.iter().filter(|r| r["event"] == "joined").collect();
    assert_eq!(joined.len(), 2, "{records:?}");
    assert_eq!(fetch["error"], "not-found", "{fetch}");
    let leader_stderr = fetch["stderr"].as_str().unwrap();
    assert!(leader_stderr.starts_with("fatal:"), "{leader_stderr}");
    for record in joined {
        assert_eq!(record["exit"], 128, "{record}");
        assert_eq!(record["error"], "not-found", "{record}");
        assert_eq!(record["stderr"].as_str(), Some(leader_stderr), "{record}");
    }

    // Missing remote ref logs exit 128, error: missing-ref, and the fatal line.
    let missing = sb.send(&sb.request("clone", &["fetch", "origin", "no-such-branch"]));
    assert_eq!(done(&missing).0, Status::Exited(128));
    let records = sb.events(4);
    let missing_rec = &records[3];
    assert_eq!(missing_rec["event"], "fetch", "{missing_rec}");
    assert_eq!(missing_rec["exit"], 128, "{missing_rec}");
    assert_eq!(missing_rec["error"], "missing-ref", "{missing_rec}");
    assert!(
        missing_rec["stderr"].as_str().unwrap().contains("couldn't find remote ref no-such-branch"),
        "{missing_rec}"
    );

    // Fetch whose stderr carries URL userinfo and a token logs redacted stderr and no credentials.
    let auth_git = sb.at("auth-git");
    let auth_script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" fetch \"*) \
         printf \"%s\\n\" \"fatal: Authentication failed for 'https://user:token@host/acme/widgets.git/' (ghp_1234567890abcdef1234567890abcdef1234)\" >&2; \
         exit 128;; esac\nexec {REAL_GIT} \"$@\"\n"
    );
    fs::write(&auth_git, auth_script).unwrap();
    fs::set_permissions(&auth_git, fs::Permissions::from_mode(0o755)).unwrap();
    let auth_req = Request { git: auth_git, ..sb.request("clone", &["fetch", "origin"]) };
    assert_eq!(done(&sb.send(&auth_req)).0, Status::Exited(128));
    let records = sb.events(5);
    let auth_rec = &records[4];
    assert_eq!(auth_rec["error"], "auth", "{auth_rec}");
    assert_eq!(
        auth_rec["stderr"].as_str(),
        Some("fatal: Authentication failed for 'https://host/acme/widgets.git/' ([redacted])"),
        "{auth_rec}"
    );

    // Signaled fetch logs signal and error: other with no stderr when nothing was printed.
    let sig_git = sb.at("sig-git");
    let sig_script =
        format!("#!/bin/sh\ncase \" $* \" in *\" fetch \"*) kill -KILL $$;; esac\nexec {REAL_GIT} \"$@\"\n");
    fs::write(&sig_git, sig_script).unwrap();
    fs::set_permissions(&sig_git, fs::Permissions::from_mode(0o755)).unwrap();
    let sig_req = Request { git: sig_git, ..sb.request("clone", &["fetch", "origin"]) };
    assert_eq!(done(&sb.send(&sig_req)).0, Status::Signaled(9));
    let records = sb.events(6);
    let sig_rec = &records[5];
    assert_eq!(sig_rec["signal"], 9, "{sig_rec}");
    assert_eq!(sig_rec["error"], "other", "{sig_rec}");
    assert!(sig_rec.get("stderr").is_none(), "{sig_rec}");

    // Successful fetch logs neither error nor stderr.
    assert_eq!(done(&sb.send(&sb.request("clone", &["fetch", "origin"]))).0, Status::Exited(0));
    let records = sb.events(7);
    let ok_rec = &records[6];
    assert_eq!(ok_rec["exit"], 0, "{ok_rec}");
    assert!(ok_rec.get("error").is_none() && ok_rec.get("stderr").is_none(), "{ok_rec}");

    // The raw event log must never hold the credential or token.
    let raw = fs::read_to_string(sb.at("home/.local/state/drawbar/events.jsonl")).unwrap();
    assert!(!raw.contains("user:token") && !raw.contains("ghp_1234567890"), "{raw}");
}
