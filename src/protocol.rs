//! The wire format between the shim and `drawbard`, the fetch coalescer.
//!
//! A client connects to the daemon's Unix socket, writes one request frame, and reads one response
//! frame. A frame is a 4-byte big-endian payload length, then the payload. Payloads start with
//! [`VERSION`] and hold length-prefixed byte strings, so paths, arguments and environment values
//! that are not UTF-8 cross unchanged.
//!
//! Every failure on the client side, from a missing socket to a refusal, means the caller runs its
//! own fetch under the per-repo lease instead.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::{Errno, FdFlags, fcntl_setfd, ioctl_fionbio};
use rustix::net::sockopt::socket_error;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, socket_with};

/// Protocol version, the first byte of every payload. Version 2 added the request's lease wait and
/// working-directory identity.
pub const VERSION: u8 = 2;
/// The socket below `$XDG_RUNTIME_DIR`.
pub const SOCKET: &str = "drawbar/drawbard.sock";
/// Largest request payload the daemon reads.
pub const MAX_REQUEST: u32 = 1 << 20;
/// Largest response payload a client reads.
pub const MAX_RESPONSE: u32 = 64 << 20;

const DONE: u8 = 0;
const REFUSED: u8 = 1;
const EXITED: u8 = 0;
const SIGNALED: u8 = 1;

/// One fetch to run, exactly as the caller would run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Absolute path of the real git the caller resolved.
    pub git: PathBuf,
    /// The caller's absolute working directory.
    pub cwd: PathBuf,
    /// The caller's umask, which the fetch runs with.
    pub umask: u32,
    /// The arguments git runs with: global options, then `fetch` and its arguments.
    pub args: Vec<OsString>,
    /// The caller's whole environment.
    pub env: Vec<(OsString, OsString)>,
    /// How long the fetch waits for the lease, in seconds, as the caller resolved it. `None` leaves it
    /// to the environment and the daemon's config.
    pub wait_secs: Option<u64>,
    /// The device and inode of the working directory the caller runs in. The daemon runs no fetch in
    /// a `cwd` that names another directory.
    pub cwd_id: Option<(u64, u64)>,
}

/// How the fetch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Exited with this code.
    Exited(i32),
    /// Killed by this signal.
    Signaled(i32),
}

impl Status {
    /// Whether the fetch exited 0.
    #[must_use]
    pub fn success(self) -> bool {
        self == Self::Exited(0)
    }
}

/// The daemon's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    /// The fetch ran, for this caller or for an equivalent one it joined.
    Done {
        /// How the fetch ended.
        status: Status,
        /// Whether another caller's fetch served this one.
        joined: bool,
        /// The fetch's standard output.
        stdout: Vec<u8>,
        /// The fetch's standard error.
        stderr: Vec<u8>,
    },
    /// The daemon did not run the fetch for this caller, which runs its own under the lease.
    Refused {
        /// One line saying why.
        reason: String,
    },
}

/// A payload that does not decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub &'static str);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for DecodeError {}

impl From<DecodeError> for io::Error {
    fn from(err: DecodeError) -> Self {
        Self::new(io::ErrorKind::InvalidData, err)
    }
}

/// The socket path: [`SOCKET`] below `XDG_RUNTIME_DIR`, or `None` when that is unset or relative.
#[must_use]
pub fn socket_path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let dir = PathBuf::from(var("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?);
    dir.is_absolute().then(|| dir.join(SOCKET))
}

/// Checks that no other user can replace `dir`: walking from the root and following each symlink
/// as the kernel would, every directory and symlink on the way belongs to root or this user, and no
/// directory on the way that another user can write to lacks the sticky bit.
///
/// # Errors
///
/// A line naming the first path that fails, or that cannot be read.
pub fn trusted_dir(dir: &Path) -> Result<(), String> {
    trusted_dir_with_group(dir, None)
}

/// [`trusted_dir`], except that a directory on the way that only its group can write to also
/// passes when that group is `private`, a group no user but this one is in, and it has no access
/// ACL, which could let another user write through the group bits.
///
/// # Errors
///
/// A line naming the first path that fails, or that cannot be read.
pub fn trusted_dir_with_group(dir: &Path, private: Option<u32>) -> Result<(), String> {
    trusted_dir_asking(dir, || private)
}

/// [`trusted_dir_with_group`], asking `private` for the private group only on reaching a directory
/// only its group can write to, without the sticky bit.
///
/// # Errors
///
/// A line naming the first path that fails, or that cannot be read.
pub fn trusted_dir_asking(dir: &Path, private: impl FnOnce() -> Option<u32>) -> Result<(), String> {
    const MAX_LINKS: usize = 40;
    let mut ask = Some(private);
    let mut private = None;
    let me = rustix::process::geteuid().as_raw();
    if !dir.is_absolute() {
        return Err(format!("{} is not absolute", dir.display()));
    }
    let mut left: Vec<OsString> = dir.components().rev().map(|part| part.as_os_str().to_owned()).collect();
    let mut at = PathBuf::new();
    let mut links = 0;
    while let Some(part) = left.pop() {
        if part == "." {
            continue;
        }
        if part == ".." {
            at.pop();
            continue;
        }
        let next = at.join(&part);
        let meta = fs::symlink_metadata(&next).map_err(|err| format!("cannot inspect {}: {err}", next.display()))?;
        if meta.uid() != 0 && meta.uid() != me {
            return Err(format!("{} belongs to another user", next.display()));
        }
        if meta.file_type().is_symlink() {
            links += 1;
            if links > MAX_LINKS {
                return Err(format!("too many symlinks below {}", dir.display()));
            }
            let target = fs::read_link(&next).map_err(|err| format!("cannot read {}: {err}", next.display()))?;
            if target.is_absolute() {
                at = PathBuf::new();
            }
            left.extend(target.components().rev().map(|part| part.as_os_str().to_owned()));
            continue;
        }
        if !meta.is_dir() {
            return Err(format!("{} is not a directory", next.display()));
        }
        let group = if meta.mode() & 0o1022 == 0o020 {
            *private.get_or_insert_with(|| ask.take().and_then(|ask| ask()))
        } else {
            None
        };
        if others_can_write(&next, &meta, group)? && meta.mode() & 0o1000 == 0 {
            return Err(format!("other users can write to {}", next.display()));
        }
        at = next;
    }
    Ok(())
}

/// Whether a user other than this one and root can write to `path`, whose metadata, not
/// following a symlink, is `meta`: through its other bits, or through its group bits when its group
/// is not `private` or it has an access ACL. With an ACL the group bits are its mask, the most any
/// user or group the ACL names may do.
///
/// # Errors
///
/// When its ACL cannot be read.
pub fn others_can_write(path: &Path, meta: &fs::Metadata, private: Option<u32>) -> Result<bool, String> {
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    if meta.mode() & 0o002 != 0 {
        return Ok(true);
    }
    if meta.mode() & 0o020 == 0 {
        return Ok(false);
    }
    if Some(meta.gid()) != private {
        return Ok(true);
    }
    has_access_acl(path).map_err(|err| format!("cannot read the ACL of {}: {err}", path.display()))
}

/// Whether `path`, not following a symlink, has a POSIX access ACL.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn has_access_acl(path: &Path) -> io::Result<bool> {
    match rustix::fs::lgetxattr_query(path, "system.posix_acl_access") {
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// Whether `path` may have an ACL: on systems where drawbar does not read ACLs, always.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn has_access_acl(_path: &Path) -> io::Result<bool> {
    Ok(true)
}

/// Sends `request` to the daemon at `socket` and waits up to `timeout` in all for the connection,
/// the request and the whole response. The socket must be this user's, in a directory only this user can reach, below a [`trusted_dir`], so
/// the request, which carries the caller's environment, reaches no one else.
///
/// # Errors
///
/// An untrusted socket, or any connection, I/O or decoding failure, including a timeout.
pub fn send(socket: &Path, request: &Request, timeout: Duration) -> io::Result<Response> {
    let mut stream = open(socket, timeout)?;
    write_frame(&mut stream, &request.encode())?;
    Ok(Response::decode(&read_frame(&mut stream, MAX_RESPONSE)?)?)
}

/// Asks the daemon at `socket` for the protocol version it speaks, with the same checks and
/// `timeout` as [`send`]. The probe is a request every daemon refuses before it runs anything, and
/// the first byte of its answer is the daemon's version, which a daemon puts there even when it
/// cannot read the request.
///
/// # Errors
///
/// What [`send`] returns, or [`io::ErrorKind::InvalidData`] for an empty answer.
pub fn probe(socket: &Path, timeout: Duration) -> io::Result<u8> {
    let mut stream = open(socket, timeout)?;
    write_frame(&mut stream, &Request::probe().encode())?;
    let answer = read_frame(&mut stream, MAX_RESPONSE)?;
    let version = *answer.first().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "an empty answer"))?;
    if version == VERSION {
        Response::decode(&answer)?;
    }
    Ok(version)
}

/// Connects to the daemon at `socket` once it passes [`send`]'s checks.
fn open(socket: &Path, timeout: Duration) -> io::Result<Bounded> {
    let untrusted = |reason: String| io::Error::new(io::ErrorKind::PermissionDenied, reason);
    let dir = socket.parent().ok_or_else(|| untrusted("the socket path has no directory".to_owned()))?;
    trusted_dir(dir).map_err(untrusted)?;
    let me = rustix::process::geteuid().as_raw();
    let private = fs::symlink_metadata(dir)?;
    if !private.is_dir() || private.uid() != me || private.mode() & 0o077 != 0 {
        return Err(untrusted(format!("{} is not private to this user", dir.display())));
    }
    let entry = fs::symlink_metadata(socket)?;
    if !entry.file_type().is_socket() {
        return Err(untrusted(format!("{} is not a socket", socket.display())));
    }
    if entry.uid() != me {
        return Err(untrusted(format!("{} belongs to another user", socket.display())));
    }
    let deadline = Instant::now().checked_add(timeout);
    Ok(Bounded { stream: connect(socket, timeout)?, deadline })
}

/// A stream whose every read and write gives up at `deadline`, so a daemon that answers a little at
/// a time cannot hold the caller past it. `None` is a deadline too far off to name.
struct Bounded {
    stream: UnixStream,
    deadline: Option<Instant>,
}

impl Bounded {
    fn left(&self) -> io::Result<Option<Duration>> {
        let Some(deadline) = self.deadline else { return Ok(None) };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the daemon did not answer in time"));
        }
        Ok(Some(left))
    }
}

/// macOS refuses to set a timeout on a socket whose peer has hung up, with `EINVAL`. A read there
/// cannot block, since the answer and then the end of the stream are waiting, so it goes ahead.
fn timeout_set(set: io::Result<()>) -> io::Result<()> {
    match set {
        Err(err) if err.raw_os_error() == Some(Errno::INVAL.raw_os_error()) => Ok(()),
        other => other,
    }
}

impl Read for Bounded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        timeout_set(self.stream.set_read_timeout(self.left()?))?;
        self.stream.read(buf)
    }
}

impl Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        timeout_set(self.stream.set_write_timeout(self.left()?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Connects to `socket`, waiting at most `timeout`, so a daemon that stopped accepting cannot hold
/// the caller. A daemon whose backlog is full refuses at once.
fn connect(socket: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::empty(), None)?;
    fcntl_setfd(&fd, FdFlags::CLOEXEC)?;
    ioctl_fionbio(&fd, true)?;
    match rustix::net::connect(&fd, &SocketAddrUnix::new(socket)?) {
        Ok(()) => {}
        Err(Errno::INPROGRESS) => {
            let mut ready = [PollFd::new(&fd, PollFlags::OUT)];
            if poll(&mut ready, Timespec::try_from(timeout).ok().as_ref())? == 0 {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the daemon did not accept the connection"));
            }
            socket_error(&fd)??;
        }
        Err(err) => return Err(err.into()),
    }
    ioctl_fionbio(&fd, false)?;
    Ok(UnixStream::from(fd))
}

/// Writes one frame.
///
/// # Errors
///
/// A write error, or [`io::ErrorKind::InvalidInput`] for a payload longer than `u32::MAX`.
pub fn write_frame(out: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    let len =
        u32::try_from(payload.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too long"))?;
    out.write_all(&len.to_be_bytes())?;
    out.write_all(payload)?;
    out.flush()
}

/// Reads one frame of at most `max` bytes.
///
/// # Errors
///
/// A read error, or [`io::ErrorKind::InvalidData`] for a frame longer than `max`.
pub fn read_frame(input: &mut impl Read, max: u32) -> io::Result<Vec<u8>> {
    let mut len = [0; 4];
    input.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    if len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame of {len} bytes is over {max}")));
    }
    let mut payload = vec![0; len as usize];
    input.read_exact(&mut payload)?;
    Ok(payload)
}

impl Request {
    /// The request [`probe`] sends: no git, no directory and no arguments.
    #[must_use]
    pub fn probe() -> Self {
        Self {
            git: PathBuf::new(),
            cwd: PathBuf::new(),
            umask: 0o022,
            args: Vec::new(),
            env: Vec::new(),
            wait_secs: None,
            cwd_id: None,
        }
    }

    /// Whether this is a [`probe`]'s request, which asks for no fetch.
    #[must_use]
    pub fn is_probe(&self) -> bool {
        self.git.as_os_str().is_empty() && self.cwd.as_os_str().is_empty() && self.args.is_empty()
    }

    /// The request payload.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![VERSION];
        put(&mut out, self.git.as_os_str().as_bytes());
        put(&mut out, self.cwd.as_os_str().as_bytes());
        out.extend(self.umask.to_be_bytes());
        put_count(&mut out, self.args.len());
        for arg in &self.args {
            put(&mut out, arg.as_bytes());
        }
        put_count(&mut out, self.env.len());
        for (name, value) in &self.env {
            put(&mut out, name.as_bytes());
            put(&mut out, value.as_bytes());
        }
        put_option(&mut out, self.wait_secs.map(|secs| vec![secs]));
        put_option(&mut out, self.cwd_id.map(|(dev, ino)| vec![dev, ino]));
        out
    }

    /// Decodes a request payload.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] for another version, a truncated payload or trailing bytes.
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut input = Input::new(payload)?;
        let git = PathBuf::from(input.os()?);
        let cwd = PathBuf::from(input.os()?);
        let umask = input.u32()?;
        let args = (0..input.count()?).map(|_| input.os()).collect::<Result<_, _>>()?;
        let env = (0..input.count()?).map(|_| Ok((input.os()?, input.os()?))).collect::<Result<_, _>>()?;
        let wait_secs = input.option(1)?.map(|values| values[0]);
        let cwd_id = input.option(2)?.map(|values| (values[0], values[1]));
        input.end()?;
        Ok(Self { git, cwd, umask, args, env, wait_secs, cwd_id })
    }
}

impl Response {
    /// The response payload.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![VERSION];
        match self {
            Self::Done { status, joined, stdout, stderr } => {
                out.push(DONE);
                let (kind, value) = match *status {
                    Status::Exited(code) => (EXITED, code),
                    Status::Signaled(signo) => (SIGNALED, signo),
                };
                out.push(kind);
                out.extend(value.to_be_bytes());
                out.push(u8::from(*joined));
                put(&mut out, stdout);
                put(&mut out, stderr);
            }
            Self::Refused { reason } => {
                out.push(REFUSED);
                put(&mut out, reason.as_bytes());
            }
        }
        out
    }

    /// Decodes a response payload.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] for another version, an unknown tag, a truncated payload or trailing bytes.
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut input = Input::new(payload)?;
        let response = match input.byte()? {
            DONE => {
                let kind = input.byte()?;
                let value = i32::from_be_bytes(input.u32()?.to_be_bytes());
                let status = match kind {
                    EXITED => Status::Exited(value),
                    SIGNALED => Status::Signaled(value),
                    _ => return Err(DecodeError("unknown status kind")),
                };
                let joined = match input.byte()? {
                    0 => false,
                    1 => true,
                    _ => return Err(DecodeError("bad joined flag")),
                };
                Self::Done { status, joined, stdout: input.bytes()?.to_vec(), stderr: input.bytes()?.to_vec() }
            }
            REFUSED => {
                let reason = String::from_utf8_lossy(input.bytes()?).into_owned();
                Self::Refused { reason }
            }
            _ => return Err(DecodeError("unknown response tag")),
        };
        input.end()?;
        Ok(response)
    }
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    put_count(out, bytes.len());
    out.extend_from_slice(bytes);
}

/// An absent value as `0`, or `1` and each number as 8 big-endian bytes.
fn put_option(out: &mut Vec<u8>, values: Option<Vec<u64>>) {
    out.push(u8::from(values.is_some()));
    for value in values.unwrap_or_default() {
        out.extend(value.to_be_bytes());
    }
}

fn put_count(out: &mut Vec<u8>, count: usize) {
    out.extend(u32::try_from(count).unwrap_or(u32::MAX).to_be_bytes());
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn new(payload: &'a [u8]) -> Result<Self, DecodeError> {
        let mut input = Self(payload);
        match input.byte() {
            Ok(VERSION) => Ok(input),
            Ok(_) => Err(DecodeError("unsupported protocol version")),
            Err(err) => Err(err),
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError("truncated"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        let raw = self.take(4)?;
        Ok(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        let raw = self.take(8)?;
        Ok(u64::from_be_bytes(raw.try_into().map_err(|_| DecodeError("truncated"))?))
    }

    fn option(&mut self, len: usize) -> Result<Option<Vec<u64>>, DecodeError> {
        match self.byte()? {
            0 => Ok(None),
            1 => (0..len).map(|_| self.u64()).collect::<Result<_, _>>().map(Some),
            _ => Err(DecodeError("bad option flag")),
        }
    }

    fn count(&mut self) -> Result<usize, DecodeError> {
        let n = self.u32()? as usize;
        if n > self.0.len() {
            return Err(DecodeError("truncated"));
        }
        Ok(n)
    }

    fn bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let n = self.count()?;
        self.take(n)
    }

    fn os(&mut self) -> Result<OsString, DecodeError> {
        Ok(OsString::from_vec(self.bytes()?.to_vec()))
    }

    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() { Ok(()) } else { Err(DecodeError("trailing bytes")) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            git: PathBuf::from("/opt/acme/git"),
            cwd: PathBuf::from(OsString::from_vec(b"/srv/caf\xff/widgets".to_vec())),
            umask: 0o022,
            args: ["-c", "gc.auto=0", "fetch", "origin"].map(OsString::from).to_vec(),
            env: vec![
                (OsString::from("HOME"), OsString::from("/home/acme")),
                (OsString::from("EMPTY"), OsString::new()),
            ],
            wait_secs: Some(u64::MAX),
            cwd_id: Some((2049, 1 << 40)),
        }
    }

    #[test]
    fn request_round_trips_bytes_that_are_not_utf8() {
        let request = request();
        assert_eq!(Request::decode(&request.encode()), Ok(request.clone()));
        let bare = Request { wait_secs: None, cwd_id: None, ..request };
        assert_eq!(Request::decode(&bare.encode()), Ok(bare));
    }

    #[test]
    fn responses_round_trip() {
        let responses = [
            Response::Done { status: Status::Exited(0), joined: true, stdout: vec![], stderr: b"From x\n".to_vec() },
            Response::Done { status: Status::Exited(128), joined: false, stdout: b"\xff".to_vec(), stderr: vec![] },
            Response::Done { status: Status::Signaled(15), joined: false, stdout: vec![], stderr: vec![] },
            Response::Done { status: Status::Exited(-1), joined: false, stdout: vec![], stderr: vec![] },
            Response::Refused { reason: "not a fetch".to_owned() },
        ];
        for response in responses {
            assert_eq!(Response::decode(&response.encode()), Ok(response));
        }
    }

    #[test]
    fn decoding_rejects_damaged_payloads() {
        let payload = request().encode();
        for cut in [0, 1, 5, payload.len() - 1] {
            assert!(Request::decode(&payload[..cut]).is_err(), "cut at {cut}");
        }
        let mut long = payload.clone();
        long.push(0);
        assert_eq!(Request::decode(&long), Err(DecodeError("trailing bytes")));
        let mut other = payload;
        other[0] = VERSION + 1;
        assert_eq!(Request::decode(&other), Err(DecodeError("unsupported protocol version")));
        assert_eq!(Response::decode(&[VERSION, 9]), Err(DecodeError("unknown response tag")));
        assert_eq!(Request::decode(&[VERSION, 0xff, 0xff, 0xff, 0xff]), Err(DecodeError("truncated")));
    }

    #[test]
    fn frames_round_trip_and_refuse_oversized_lengths() {
        let mut wire = Vec::new();
        write_frame(&mut wire, b"payload").unwrap();
        assert_eq!(read_frame(&mut wire.as_slice(), 16).unwrap(), b"payload");
        let err = read_frame(&mut wire.as_slice(), 4).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(read_frame(&mut &wire[..6], 16).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn socket_lives_below_an_absolute_runtime_dir() {
        let path = |value: Option<&str>| socket_path(|name| (name == "XDG_RUNTIME_DIR").then_some(value?.into()));
        assert_eq!(path(Some("/run/user/1000")), Some(PathBuf::from("/run/user/1000/drawbar/drawbard.sock")));
        assert_eq!(path(Some("run/user")), None);
        assert_eq!(path(Some("")), None);
        assert_eq!(path(None), None);
    }

    #[test]
    fn a_trusted_dir_has_no_path_another_user_could_change() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let base = std::env::temp_dir().canonicalize().unwrap().join(format!("drawbar-trust-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let mode = |path: &Path, mode: u32| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        for dir in ["safe", "open/x", "shared/mine"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        mode(&base, 0o755);
        mode(&base.join("open"), 0o777);
        mode(&base.join("shared"), 0o1777);
        symlink("open/x/../../safe", base.join("through-open")).unwrap();
        symlink(base.join("safe"), base.join("direct")).unwrap();

        assert_eq!(trusted_dir(&base.join("safe")), Ok(()));
        assert_eq!(trusted_dir(&base.join("direct")), Ok(()));
        assert_eq!(trusted_dir(&base.join("shared/mine")), Ok(()));
        let err = trusted_dir(&base.join("through-open")).unwrap_err();
        assert!(err.contains("other users can write to") && err.ends_with("/open"), "{err}");
        assert!(trusted_dir(&base.join("open/x")).is_err());
        assert!(trusted_dir(Path::new("relative")).is_err());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_daemon_that_answers_a_little_at_a_time_cannot_outlast_the_timeout() {
        use std::os::unix::fs::DirBuilderExt;
        let base = std::env::temp_dir().canonicalize().unwrap();
        let dir = base.join(format!("drawbar-trickle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let path = dir.join("drawbard.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let trickle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_frame(&mut stream, MAX_REQUEST);
            let mut frame = Vec::new();
            write_frame(&mut frame, &Response::Refused { reason: "slow".to_owned() }.encode()).unwrap();
            for byte in frame {
                if stream.write_all(&[byte]).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(60));
            }
        });
        let started = std::time::Instant::now();
        let err = send(&path, &request(), Duration::from_millis(300)).unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(600), "{:?}", started.elapsed());
        assert!(matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock), "{err}");
        trickle.join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_connection_the_daemon_never_accepts_gives_up() {
        let dir = std::env::temp_dir().join(format!("drawbar-backlog-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("full.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let started = std::time::Instant::now();
        let mut held = Vec::new();
        let refused = loop {
            match connect(&path, Duration::from_millis(100)) {
                Ok(stream) => held.push(stream),
                Err(err) => break err,
            }
            assert!(held.len() < 10_000, "every connection was accepted");
        };
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        assert!(
            matches!(
                refused.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionRefused
            ),
            "{refused}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
