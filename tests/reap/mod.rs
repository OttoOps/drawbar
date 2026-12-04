use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, ExitStatus, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, kill_process_group, waitid};
use signal_hook::iterator::Signals;

/// How long a stand-in waits on its gate before it gives up, and how long after a sandbox is made
/// all of its stand-ins give up.
pub const DEADLINE_SECS: u64 = 60;

const ARGV: &str = "DRAWBAR_TEST_ARGV";
const CONTROL: &str = "DRAWBAR_TEST_CONTROL";
const SUPERVISOR: &str = "DRAWBAR_TEST_SUPERVISOR";
const SUPERVISORS: &str = "DRAWBAR_TEST_SUPERVISORS";
const PARENT: &str = "DRAWBAR_TEST_PARENT";
const SUPERVISOR_ARGS: [&str; 5] = ["reap::supervise", "--exact", "--ignored", "--test-threads=1", "--quiet"];

/// The process group a sandbox runs everything in. Its leader holds a pipe from the test process.
/// When the pipe closes, which it does even when the test process is killed and no `Drop` runs, the
/// leader marks the sandbox `torn-down`, which stops every stand-in, sends the group `SIGTERM`,
/// waits for the drawbard supervisors in it to finish, for about 10 s at most, then sends
/// `SIGKILL`.
pub struct Group {
    leader: Option<Child>,
    id: i32,
    dir: PathBuf,
    end: u64,
}

impl Group {
    pub fn new(dir: &Path) -> Self {
        fs::create_dir(dir.join("supervisors")).unwrap();
        let script = "trap '' HUP TERM; read line; : > torn-down; kill -s TERM 0; waited=0; end=$(($(date +%s) + 10))\n\
             while [ -n \"$(ls -A supervisors)\" ] && [ $waited -lt 200 ] && [ \"$(date +%s)\" -lt $end ]; do\n\
               sleep 0.05; waited=$((waited + 1))\n\
             done\n\
             kill -s KILL 0";
        let leader = Command::new("/bin/sh")
            .args(["-c", script])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let id = i32::try_from(leader.id()).unwrap();
        let end = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + DEADLINE_SECS;
        Self { leader: Some(leader), id, dir: dir.to_owned(), end }
    }

    /// Shell that loops until `condition` holds, and exits 1 once the sandbox is gone or being torn
    /// down, once it has waited [`DEADLINE_SECS`], or once that long has passed since the sandbox
    /// was made, so a stand-in whose sandbox was torn down, or whose test was killed, stops itself,
    /// whichever process group it runs in.
    pub fn until(&self, condition: &str) -> String {
        format!(
            "waited=0\nuntil {condition}; do\n  \
             [ -d '{dir}' ] && [ ! -e '{dir}/torn-down' ] && [ $waited -lt {polls} ] && [ \"$(date +%s)\" -lt {end} ] || exit 1\n  \
             waited=$((waited + 1))\n  sleep 0.05\ndone",
            dir = self.dir.display(),
            polls = DEADLINE_SECS * 20,
            end = self.end,
        )
    }

    /// The id to pass to [`CommandExt::process_group`].
    pub fn id(&self) -> i32 {
        self.id
    }

    /// The command that runs `drawbard`, a command with a cleared environment, under a supervisor
    /// in this group, which `control` steers. Its standard streams are the caller's to set.
    fn supervised(&self, drawbard: &Command, control: &Path) -> Command {
        let mut argv = drawbard.get_program().to_owned();
        for arg in drawbard.get_args() {
            argv.push("\n");
            argv.push(arg);
        }
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args(SUPERVISOR_ARGS)
            .env_clear()
            .envs(drawbard.get_envs().filter_map(|(name, value)| Some((name, value?))))
            .env(ARGV, argv)
            .env(CONTROL, control)
            .env(SUPERVISORS, self.dir.join("supervisors"))
            .process_group(self.id);
        if let Some(dir) = drawbard.get_current_dir() {
            cmd.current_dir(dir);
        }
        cmd
    }

    /// A shell command line that runs the words of `argv`, a shell word list, under a supervisor
    /// that `control` steers, as `supervise` describes. It runs the test binary from
    /// `$DRAWBAR_TEST_SUPERVISOR`, which [`Group::supervisor_env`] sets.
    #[allow(dead_code, reason = "only the Linux service tests start drawbard from a shell")]
    pub fn supervised_shell(&self, argv: &str, control: &Path) -> String {
        let args: Vec<String> = SUPERVISOR_ARGS.iter().map(|arg| format!("'{arg}'")).collect();
        format!(
            "{ARGV}=\"$(printf '%s\\n' {argv})\" {CONTROL}='{control}' {SUPERVISORS}='{supervisors}' \"${SUPERVISOR}\" {args}",
            control = control.display(),
            supervisors = self.dir.join("supervisors").display(),
            args = args.join(" "),
        )
    }

    /// The variable [`Group::supervised_shell`] reads the test binary's path from.
    #[allow(dead_code, reason = "only the Linux service tests start drawbard from a shell")]
    pub fn supervisor_env(&self) -> (&'static str, PathBuf) {
        (SUPERVISOR, env::current_exe().unwrap())
    }

    /// Closes the leader's pipe and waits while it takes the group down.
    pub fn kill(&mut self) {
        if let Some(mut leader) = self.leader.take() {
            drop(leader.stdin.take());
            let _ = leader.wait();
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Runs the command in `DRAWBAR_TEST_ARGV` and steers it through the directory
/// `DRAWBAR_TEST_CONTROL`, which it makes before it starts drawbard and removes once it has reaped
/// it. It writes drawbard's pid to `pid` there, and takes requests as files dropped there: `term`
/// sends drawbard `SIGTERM`, `term-group` sends its group `SIGTERM`, and `kill` sends drawbard
/// `SIGKILL`. drawbard calls `setsid`, so it leaves the sandbox's group, but this supervisor stays
/// in it. On `SIGTERM`, on the `SIGHUP` the kernel sends the members of an orphaned group that
/// holds a stopped process, or once drawbard exits, it kills drawbard's own group, then reaps
/// drawbard and exits as it did. It sends every signal from one thread, before it reaps drawbard, so no
/// signal can reach a process that reused drawbard's pid.
#[test]
#[ignore = "the supervisor tests run drawbard under"]
fn supervise() {
    #[cfg(target_os = "linux")]
    if let Some(parent) = env::var_os(PARENT) {
        exec_bound_to(&parent);
    }
    let Some(control) = env::var_os(CONTROL).map(PathBuf::from) else {
        return;
    };
    let registered = Registered(PathBuf::from(env::var_os(SUPERVISORS).unwrap()).join(process::id().to_string()));
    fs::write(&registered.0, "").unwrap();
    let mut signals = Signals::new([Signal::TERM.as_raw(), Signal::HUP.as_raw()]).unwrap();
    fs::create_dir(&control).unwrap();
    let code = match spawn_drawbard() {
        Ok(child) => steer(child, &control, &mut signals),
        Err(err) => {
            eprintln!("cannot start drawbard: {err}");
            127
        }
    };
    let _ = fs::remove_dir_all(&control);
    drop(registered);
    process::exit(code);
}

/// The command line in `DRAWBAR_TEST_ARGV`.
fn argv() -> Vec<OsString> {
    env::var_os(ARGV)
        .unwrap()
        .into_vec()
        .split(|byte| *byte == b'\n')
        .map(|arg| OsString::from_vec(arg.to_vec()))
        .collect()
}

/// The command line in `DRAWBAR_TEST_ARGV`, without the supervisor's variables.
fn drawbard() -> Command {
    let argv = argv();
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).env_remove(ARGV).env_remove(CONTROL).env_remove(SUPERVISORS).env_remove(PARENT);
    cmd
}

/// Starts drawbard. On Linux it starts through this test binary, which binds drawbard to this
/// supervisor with a parent-death signal before it runs it, so the kernel kills drawbard if the
/// supervisor dies before it can, even when the supervisor was stopped and then killed.
fn spawn_drawbard() -> std::io::Result<Child> {
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut cmd = Command::new(env::current_exe()?);
        cmd.args(SUPERVISOR_ARGS).env(PARENT, process::id().to_string());
        cmd
    };
    #[cfg(not(target_os = "linux"))]
    let mut cmd = drawbard();
    cmd.stdout(Stdio::null()).spawn()
}

/// Sets `SIGKILL` as this process's parent-death signal, checks that its parent is still the
/// supervisor whose pid is `parent`, then becomes drawbard. The signal survives the `exec` and
/// drawbard's `setsid`.
#[cfg(target_os = "linux")]
fn exec_bound_to(parent: &std::ffi::OsStr) -> ! {
    use rustix::process::{getppid, set_parent_process_death_signal};
    set_parent_process_death_signal(Some(Signal::KILL)).unwrap();
    if getppid().map(|pid| pid.as_raw_nonzero().get().to_string()) != parent.to_str().map(str::to_owned) {
        process::exit(1);
    }
    let err = drawbard().exec();
    eprintln!("cannot start drawbard: {err}");
    process::exit(127);
}

/// A supervisor's entry in the sandbox's `supervisors` directory, which the leader waits on;
/// removed on drop, so a supervisor that fails to set up does not hold the teardown back.
struct Registered(PathBuf);

impl Drop for Registered {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn steer(mut child: Child, control: &Path, signals: &mut Signals) -> i32 {
    let pid = Pid::from_child(&child);
    let exited = Arc::new(AtomicBool::new(false));
    let waiter = {
        let exited = Arc::clone(&exited);
        thread::Builder::new().spawn(move || {
            while let Err(Errno::INTR) = waitid(WaitId::Pid(pid), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT) {}
            exited.store(true, Ordering::SeqCst);
        })
    };
    let published = fs::write(control.join("pid"), format!("{}\n", pid.as_raw_nonzero()));
    let mut stop = waiter.is_err() || published.is_err();
    while !stop && !exited.load(Ordering::SeqCst) {
        stop = signals.pending().next().is_some();
        for (request, signal, group) in
            [("term", Signal::TERM, false), ("term-group", Signal::TERM, true), ("kill", Signal::KILL, false)]
        {
            if !stop && fs::remove_file(control.join(request)).is_ok() {
                let _ = if group { kill_process_group(pid, signal) } else { kill_process(pid, signal) };
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    if stop {
        let _ = kill_process(pid, Signal::KILL);
    }
    let _ = kill_process_group(pid, Signal::KILL);
    match child.wait() {
        Ok(status) => status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
        Err(_) => 1,
    }
}

/// A drawbard the test started under a supervisor. Dropping the guard has the supervisor kill
/// drawbard's whole process group.
pub struct Daemon {
    supervisor: Child,
    control: PathBuf,
    status: Option<ExitStatus>,
}

impl Daemon {
    /// Starts `drawbard` under a supervisor in `group`, with standard error to `stderr`.
    pub fn start(group: &Group, drawbard: &Command, stderr: impl Into<Stdio>) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let control = group.dir.join(format!("supervised-{}", SEQ.fetch_add(1, Ordering::Relaxed)));
        let supervisor = group
            .supervised(drawbard, &control)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .unwrap();
        Self { supervisor, control, status: None }
    }

    /// Has the supervisor send drawbard `SIGTERM` or `SIGKILL`.
    pub fn signal(&self, signal: Signal) {
        let request = match signal {
            Signal::TERM => "term",
            Signal::KILL => "kill",
            _ => panic!("the supervisor cannot send {signal:?}"),
        };
        fs::write(self.control.join(request), "").expect("drawbard is not running");
    }

    /// Stops the supervisor with `SIGSTOP`, as a supervisor that cannot run would be.
    #[allow(dead_code, reason = "only coalesce.rs stalls a supervisor")]
    pub fn stall(&self) {
        kill_process(Pid::from_child(&self.supervisor), Signal::STOP).unwrap();
    }

    pub fn try_wait(&mut self) -> Option<ExitStatus> {
        if self.status.is_none() {
            self.status = self.supervisor.try_wait().unwrap();
        }
        self.status
    }

    pub fn exit_within(&mut self, limit: Duration) -> ExitStatus {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.try_wait() {
                return status;
            }
            assert!(Instant::now() < deadline, "drawbard did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits up to `limit` for a drawbard started with its standard error piped to exit, and
    /// returns its status and standard error.
    #[allow(dead_code, reason = "only daemon.rs runs a drawbard it expects to refuse to start")]
    pub fn output_within(mut self, limit: Duration) -> Output {
        let mut stderr = self.supervisor.stderr.take().expect("drawbard's stderr is not piped");
        let reader = thread::spawn(move || {
            let mut text = Vec::new();
            stderr.read_to_end(&mut text).unwrap();
            text
        });
        let status = self.exit_within(limit);
        Output { status, stdout: Vec::new(), stderr: reader.join().unwrap() }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.status.is_some() {
            return;
        }
        let _ = kill_process(Pid::from_child(&self.supervisor), Signal::TERM);
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.supervisor.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.supervisor.kill();
        let _ = self.supervisor.wait();
    }
}
