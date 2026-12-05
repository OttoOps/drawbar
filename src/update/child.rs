//! The children `drawbar update` runs, and what `SIGINT`, `SIGTERM` and `SIGHUP` do to them.
//!
//! Every child runs in its own process group. Until install starts, a signal stops the group of the
//! child update is waiting on and makes update stop, and a signal caught before install would start
//! keeps it from starting. While install runs, a signal is held until install exits; a Ctrl-C at the
//! terminal does not reach install's group. The leader stays unreaped until the output pipes close,
//! so a signal still reaches a descendant holding them, and the group's ID can never belong to
//! other processes by then.

use std::io::{self, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, ChildStdin, Command, ExitCode, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use rustix::io::Errno;
use rustix::process::{
    Pid, Resource, Rlimit, Signal, WaitId, WaitIdOptions, getrlimit, kill_process_group, setrlimit, waitid,
};
use signal_hook::iterator::{Handle, Signals};

/// The signals that stop an update.
pub const STOPPING: [Signal; 3] = [Signal::INT, Signal::TERM, Signal::HUP];

/// Why a child's run ended without its output.
#[derive(Debug)]
pub enum Failed {
    /// The child could not start.
    Spawn(io::Error),
    /// A stopping signal arrived; update stops with it.
    Signal(i32),
}

#[derive(Default)]
struct Shared {
    child: Option<Pid>,
    signal: Option<i32>,
    hold: bool,
}

/// Runs children for update. A guarded runner catches the stopping signals; a plain one, for
/// `--check`, leaves them at their defaults.
pub struct Runner {
    shared: Option<(Arc<Mutex<Shared>>, Handle)>,
}

impl Runner {
    /// A runner that leaves signals alone.
    #[must_use]
    pub fn plain() -> Self {
        Self { shared: None }
    }

    /// A runner that catches [`STOPPING`] until it is dropped.
    ///
    /// # Errors
    ///
    /// When the signal handlers cannot be installed.
    pub fn guarded() -> io::Result<Self> {
        let mut signals = Signals::new(STOPPING.map(Signal::as_raw))?;
        let handle = signals.handle();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let watcher = Arc::clone(&shared);
        thread::spawn(move || {
            for signo in signals.forever() {
                let mut state = watcher.lock().unwrap_or_else(PoisonError::into_inner);
                state.signal.get_or_insert(signo);
                if let (false, Some(pid), Some(signal)) = (state.hold, state.child, Signal::from_named_raw(signo)) {
                    let _ = kill_process_group(pid, signal);
                }
            }
        });
        Ok(Self { shared: Some((shared, handle)) })
    }

    /// The first stopping signal caught so far.
    #[must_use]
    pub fn signal(&self) -> Option<i32> {
        self.shared.as_ref().and_then(|(shared, _)| shared.lock().unwrap_or_else(PoisonError::into_inner).signal)
    }

    /// Runs `cmd` to its end and returns its status and the output it was given pipes for. A
    /// stopping signal stops the child and returns [`Failed::Signal`].
    ///
    /// # Errors
    ///
    /// [`Failed::Spawn`] when the child cannot start, [`Failed::Signal`] when a signal stopped it.
    pub fn output(&self, cmd: &mut Command) -> Result<Output, Failed> {
        self.run(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()), false, None)
    }

    /// [`Runner::output`] with `input` written to the child's stdin, for what must stay out of its
    /// command line.
    ///
    /// # Errors
    ///
    /// As [`Runner::output`].
    pub fn output_with_input(&self, cmd: &mut Command, input: Vec<u8>) -> Result<Output, Failed> {
        self.run(cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()), false, Some(input))
    }

    /// Runs `cmd`, the install step, holding stopping signals until it exits. A signal caught
    /// before it starts keeps it from starting; one caught while it runs is left for
    /// [`Runner::signal`].
    ///
    /// # Errors
    ///
    /// [`Failed::Spawn`] when the child cannot start, [`Failed::Signal`] when a signal came first.
    pub fn install(&self, cmd: &mut Command) -> Result<ExitStatus, Failed> {
        self.run(cmd, true, None).map(|out| out.status)
    }

    fn run(&self, cmd: &mut Command, hold: bool, input: Option<Vec<u8>>) -> Result<Output, Failed> {
        let Some((shared, _)) = &self.shared else {
            let status = cmd.spawn().and_then(|mut child| {
                let feed = feed(child.stdin.take(), input);
                let (stdout, stderr) = (drain(child.stdout.take()), drain(child.stderr.take()));
                let status = child.wait();
                let _ = feed.map(thread::JoinHandle::join);
                status.map(|status| Output { status, stdout: join(stdout), stderr: join(stderr) })
            });
            return status.map_err(Failed::Spawn);
        };
        let lock = || shared.lock().unwrap_or_else(PoisonError::into_inner);
        let mut child = {
            let mut state = lock();
            if let Some(signo) = state.signal {
                return Err(Failed::Signal(signo));
            }
            let child = cmd.process_group(0).spawn().map_err(Failed::Spawn)?;
            state.child = Some(Pid::from_child(&child));
            state.hold = hold;
            child
        };
        let feed = feed(child.stdin.take(), input);
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let pid = Pid::from_child(&child);
        while let Err(Errno::INTR) = waitid(WaitId::Pid(pid), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT) {}
        let (stdout, stderr) = (join(stdout), join(stderr));
        let _ = feed.map(thread::JoinHandle::join);
        let signal = {
            let mut state = lock();
            state.child = None;
            state.hold = false;
            state.signal
        };
        let output = Output { status: reap(&mut child), stdout, stderr };
        match signal {
            Some(signo) if !hold => Err(Failed::Signal(signo)),
            _ => Ok(output),
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        if let Some((_, handle)) = &self.shared {
            handle.close();
        }
    }
}

fn reap(child: &mut Child) -> ExitStatus {
    child.wait().unwrap_or_else(|_| ExitStatus::from_raw(1 << 8))
}

fn feed(pipe: Option<ChildStdin>, input: Option<Vec<u8>>) -> Option<thread::JoinHandle<()>> {
    pipe.zip(input).map(|(mut pipe, input)| {
        thread::spawn(move || {
            let _ = pipe.write_all(&input);
        })
    })
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> Option<thread::JoinHandle<Vec<u8>>> {
    pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut out = Vec::new();
            let _ = pipe.read_to_end(&mut out);
            out
        })
    })
}

fn join(reader: Option<thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    reader.and_then(|reader| reader.join().ok()).unwrap_or_default()
}

/// Exits the way a process killed by `signo` does, with no core dump, after the caller has cleaned
/// up; falls back to `128 + signo`.
pub fn die_of(signo: i32) -> ExitCode {
    let maximum = getrlimit(Resource::Core).maximum;
    let _ = setrlimit(Resource::Core, Rlimit { current: Some(0), maximum });
    let _ = signal_hook::low_level::emulate_default_handler(signo);
    ExitCode::from(u8::try_from(128 + signo).unwrap_or(u8::MAX))
}
