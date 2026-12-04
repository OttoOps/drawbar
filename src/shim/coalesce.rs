//! The shim's side of `drawbard`: a leased `git fetch` asks the daemon to run it, and replays the
//! daemon's answer as its own. Anything short of an answer means the caller runs its own fetch
//! under the lease, as it would with no daemon. The caller holds no lease while it waits. See
//! ADR 0014.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use rustix::process::Signal;

use crate::lease;
use crate::protocol::{self, Request, Response, Status};

/// How long the daemon may take to answer beyond the lease wait: the fetch itself, and one more
/// lease wait for a caller that joined a fetch and then needs its own. A daemon that takes longer
/// is treated as gone, and the caller runs its own fetch under the lease.
pub const ANSWER_ALLOWANCE: Duration = Duration::from_secs(600);

/// What became of a fetch the shim offered to the daemon.
#[derive(Debug)]
pub enum Delegated {
    /// The daemon's answer was replayed, and the shim exits with this.
    Answered(ExitCode),
    /// The caller runs its own fetch under the lease it already found: a fetch that is not
    /// [`shareable`], or no socket it may use.
    Declined,
    /// The daemon was asked and gave no answer this caller can use: a refusal, no answer within the
    /// lease wait plus [`ANSWER_ALLOWANCE`], an answer that does not decode, or a working directory
    /// whose path names another directory now. The repository the caller selects may have changed
    /// while it waited, so it finds its lease again before its own fetch.
    Relock,
}

/// Asks the daemon on `$XDG_RUNTIME_DIR` to run `args` with `git` as this process would, waiting for
/// the lease for `wait`, and replays its answer.
pub fn fetch(git: &Path, args: &[OsString], wait: Duration) -> Delegated {
    if !shareable(args) {
        return Delegated::Declined;
    }
    let (Some(socket), Some(here), Ok(cwd)) =
        (protocol::socket_path(|name| env::var_os(name)), identity(Path::new(".")), env::current_dir())
    else {
        return Delegated::Declined;
    };
    let request = Request {
        git: git.to_path_buf(),
        cwd,
        umask: lease::current_umask(),
        args: args.to_vec(),
        env: env::vars_os().collect(),
        wait_secs: Some(wait.as_secs()),
        cwd_id: Some(here),
    };
    let answer = ask(&socket, &request, wait.saturating_add(ANSWER_ALLOWANCE));
    match answer {
        Some(answer) if identity(&request.cwd) == Some(here) => Delegated::Answered(replay(answer)),
        _ => Delegated::Relock,
    }
}

/// Options a fetch cannot share a run with: each but `--stdin` does something different the second
/// time, deepening or reshaping a shallow clone or adding to `FETCH_HEAD`, and `--stdin` reads
/// refspecs the daemon cannot pass on.
pub const UNSHAREABLE: [&str; 7] =
    ["--append", "--depth", "--deepen", "--shallow-since", "--shallow-exclude", "--unshallow", "--stdin"];

/// Whether the fetch in `args` may share a run with an identical one: none of its arguments is in
/// [`UNSHAREABLE`], `-a` in a bundle of short options, or a prefix git could expand to one of them.
/// Arguments after `--` count too, because a `--` can be another option's value; a refspec that
/// looks like one of these options only costs that fetch its sharing.
#[must_use]
pub fn shareable(args: &[OsString]) -> bool {
    let Some((at, _)) = crate::args::parse(args).subcommand else { return false };
    let options = args[at + 1..].iter().map(|arg| arg.as_encoded_bytes());
    !options.into_iter().any(|arg| match arg.strip_prefix(b"--") {
        Some(long) => {
            let name = long.split(|b| *b == b'=').next().unwrap_or_default();
            name.len() >= 2 && UNSHAREABLE.iter().any(|option| option.as_bytes()[2..].starts_with(name))
        }
        None => arg
            .strip_prefix(b"-")
            .is_some_and(|short| short.iter().take_while(|flag| !b"jo".contains(flag)).any(|flag| *flag == b'a')),
    })
}

/// The directory's device and inode.
fn identity(dir: &Path) -> Option<(u64, u64)> {
    fs::metadata(dir).ok().map(|meta| (meta.dev(), meta.ino()))
}

/// What the caller replays: how the shared fetch ended, and what it wrote.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    status: Status,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// The daemon's answer to `request`, or `None` for every way of not getting one.
fn ask(socket: &Path, request: &Request, timeout: Duration) -> Option<Answer> {
    match protocol::send(socket, request, timeout) {
        Ok(Response::Done { status, stdout, stderr, .. }) => Some(Answer { status, stdout, stderr }),
        Ok(Response::Refused { .. }) | Err(_) => None,
    }
}

/// Writes the fetch's output to this process's stdout and stderr, then ends the way the fetch did.
/// A reader that closed either stream ends this process by `SIGPIPE`, as git would have died writing
/// to it, and any other write error exits `128` with one line, as git dies.
fn replay(answer: Answer) -> ExitCode {
    let out = io::stdout().lock().write_all(&answer.stdout).and_then(|()| io::stdout().flush());
    let err = io::stderr().lock().write_all(&answer.stderr);
    for written in [out, err] {
        match written {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                return super::exit_with(Status::Signaled(Signal::PIPE.as_raw()));
            }
            Err(e) => {
                let _ = writeln!(io::stderr(), "drawbar: cannot write git's output: {e}");
                return ExitCode::from(128);
            }
            Ok(()) => {}
        }
    }
    super::exit_with(answer.status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::thread;
    use std::time::Instant;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir().canonicalize().unwrap();
            let dir = base.join(format!("drawbar-client-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            DirBuilder::new().mode(0o700).create(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn request() -> Request {
        Request {
            git: PathBuf::from("/opt/acme/git"),
            cwd: PathBuf::from("/srv/widgets"),
            umask: 0o022,
            args: vec![OsString::from("fetch")],
            env: vec![],
            wait_secs: Some(120),
            cwd_id: Some((1, 2)),
        }
    }

    fn answering(dir: &Dir, response: Response) -> (PathBuf, thread::JoinHandle<Request>) {
        let socket = dir.0.join("drawbard.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = Request::decode(&protocol::read_frame(&mut stream, protocol::MAX_REQUEST).unwrap()).unwrap();
            protocol::write_frame(&mut stream, &response.encode()).unwrap();
            request
        });
        (socket, server)
    }

    #[test]
    fn only_fetches_that_do_the_same_thing_twice_are_shared() {
        let shared = |args: &[&str]| shareable(&args.iter().map(OsString::from).collect::<Vec<_>>());
        for args in [
            &["fetch", "origin"][..],
            &["-c", "gc.auto=0", "fetch", "--prune", "origin", "+refs/heads/main:refs/remotes/origin/custom"],
            &["fetch", "-qp", "origin"],
            &["fetch", "-j4", "origin"],
            &["fetch", "-oappend", "origin"],
            &["fetch", "--all"],
        ] {
            assert!(shared(args), "{args:?}");
        }
        for args in [
            &["fetch", "--unshallow", "origin"][..],
            &["fetch", "--depth=1", "origin"],
            &["fetch", "--depth", "1", "origin"],
            &["fetch", "--deepen=2"],
            &["fetch", "--shallow-since=2026-01-01"],
            &["fetch", "--shallow-exclude", "main"],
            &["fetch", "--append", "origin"],
            &["fetch", "-a", "origin"],
            &["fetch", "-qa", "origin"],
            &["-C", "widgets", "fetch", "--unsh", "origin"],
            &["fetch", "--app", "origin"],
            &["fetch", "-o", "--", "--depth=1", "origin"],
            &["fetch", "-o", "--", "--stdin", "origin"],
            &["fetch", "--std", "origin"],
        ] {
            assert!(!shared(args), "{args:?}");
        }
    }

    #[test]
    fn a_done_answer_is_replayed_and_a_refusal_is_not() {
        let dir = Dir::new("done");
        let done = Response::Done {
            status: Status::Exited(1),
            joined: true,
            stdout: b"out".to_vec(),
            stderr: b"fatal: acme\n".to_vec(),
        };
        let (socket, server) = answering(&dir, done);
        let answer = ask(&socket, &request(), Duration::from_secs(10));
        assert_eq!(server.join().unwrap(), request());
        assert_eq!(
            answer,
            Some(Answer { status: Status::Exited(1), stdout: b"out".to_vec(), stderr: b"fatal: acme\n".to_vec() })
        );
        fs::remove_file(&socket).unwrap();

        let (socket, server) =
            answering(&dir, Response::Refused { reason: "the fetch reads its standard input".into() });
        assert_eq!(ask(&socket, &request(), Duration::from_secs(10)), None);
        server.join().unwrap();
    }

    #[test]
    fn a_missing_socket_or_a_daemon_that_never_answers_falls_back() {
        let dir = Dir::new("silent");
        let socket = dir.0.join("drawbard.sock");
        assert_eq!(ask(&socket, &request(), Duration::from_secs(10)), None);

        let listener = UnixListener::bind(&socket).unwrap();
        let silent = thread::spawn(move || {
            let held = listener.accept().unwrap();
            thread::sleep(Duration::from_secs(2));
            drop(held);
        });
        let started = Instant::now();
        assert_eq!(ask(&socket, &request(), Duration::from_millis(200)), None);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        silent.join().unwrap();
    }

    #[test]
    fn a_daemon_that_hangs_up_or_answers_garbage_falls_back() {
        let dir = Dir::new("garbage");
        let socket = dir.0.join("drawbard.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            drop(listener.accept().unwrap());
            let (mut stream, _) = listener.accept().unwrap();
            let _ = protocol::read_frame(&mut stream, protocol::MAX_REQUEST);
            protocol::write_frame(&mut stream, &[protocol::VERSION, 9]).unwrap();
        });
        assert_eq!(ask(&socket, &request(), Duration::from_secs(10)), None);
        assert_eq!(ask(&socket, &request(), Duration::from_secs(10)), None);
        server.join().unwrap();
    }

    #[test]
    fn a_socket_in_a_shared_directory_is_not_used() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new("shared");
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).unwrap();
        let socket = dir.0.join("drawbard.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        assert_eq!(ask(&socket, &request(), Duration::from_secs(10)), None);
    }
}
