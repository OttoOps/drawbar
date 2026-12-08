//! A fake GitHub releases host on 127.0.0.1, reached through `DRAWBAR_RELEASES_URL`.
//!
//! It serves the paths drawbar and `deploy/install.sh` read: `/latest` redirects to
//! `/tag/<latest>`, `/tag/<tag>` answers for each published release, and
//! `/download/<tag>/<file>` serves that release's files, such as its archives and `SHA256SUMS`,
//! any path given a redirect answers `302` with that `Location`, and a stalled path never answers.
//! Every request is logged as `<METHOD> <path>`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    latest: Option<String>,
    tags: BTreeSet<String>,
    files: BTreeMap<(String, String), Vec<u8>>,
    redirects: BTreeMap<String, String>,
    stalled: BTreeSet<String>,
    requests: Vec<String>,
}

pub struct FakeReleases {
    base: String,
    state: Arc<Mutex<State>>,
}

impl FakeReleases {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || serve(stream, &shared));
            }
        });
        Self { base, state }
    }

    /// The value for `DRAWBAR_RELEASES_URL`.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Makes `/latest` redirect to `tag`.
    pub fn set_latest(&self, tag: &str) {
        self.state.lock().unwrap().latest = Some(tag.to_owned());
    }

    /// Publishes `tag` with no files yet.
    pub fn publish(&self, tag: &str) {
        self.state.lock().unwrap().tags.insert(tag.to_owned());
    }

    /// Adds or replaces a file in release `tag`, publishing the tag.
    pub fn put(&self, tag: &str, name: &str, bytes: impl Into<Vec<u8>>) {
        let mut state = self.state.lock().unwrap();
        state.tags.insert(tag.to_owned());
        state.files.insert((tag.to_owned(), name.to_owned()), bytes.into());
    }

    /// Makes `path` answer `302 Found` with `location`.
    pub fn redirect(&self, path: &str, location: &str) {
        self.state.lock().unwrap().redirects.insert(path.to_owned(), location.to_owned());
    }

    /// Makes `path` accept the request and never answer.
    pub fn stall(&self, path: &str) {
        self.state.lock().unwrap().stalled.insert(path.to_owned());
    }

    /// Publishes release `v<version>` holding a real archive of `binary` for each target, with a
    /// matching `SHA256SUMS`. Returns the archive names.
    pub fn release(&self, version: &str, targets: &[&str], binary: &Path) -> Vec<String> {
        let tag = format!("v{version}");
        let mut sums = String::new();
        let mut names = Vec::new();
        for target in targets {
            let (name, bytes) = archive(version, target, binary);
            sums.push_str(&format!("{}  {name}\n", sha256(&bytes)));
            self.put(&tag, &name, bytes);
            names.push(name);
        }
        self.put(&tag, "SHA256SUMS", sums);
        names
    }

    /// The requests served so far, as `<METHOD> <path>`.
    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }
}

fn serve(mut stream: TcpStream, state: &Mutex<State>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request = String::new();
    if reader.read_line(&mut request).is_err() {
        return;
    }
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
        line.clear();
    }
    let mut parts = request.split_whitespace();
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let (head, body) = {
        let mut state = state.lock().unwrap();
        state.requests.push(format!("{method} {path}"));
        if state.stalled.contains(path) {
            drop(state);
            std::thread::sleep(std::time::Duration::from_secs(120));
            return;
        }
        route(&state, path)
    };
    let reply = format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let _ = stream.write_all(reply.as_bytes());
    if method != "HEAD" {
        let _ = stream.write_all(&body);
    }
}

fn route(state: &State, path: &str) -> (String, Vec<u8>) {
    let found = |body| ("200 OK".to_owned(), body);
    let missing = ("404 Not Found".to_owned(), Vec::new());
    if let Some(location) = state.redirects.get(path) {
        return (format!("302 Found\r\nLocation: {location}"), Vec::new());
    }
    if path == "/latest" {
        return match &state.latest {
            Some(tag) => (format!("302 Found\r\nLocation: /tag/{tag}"), Vec::new()),
            None => missing,
        };
    }
    if let Some(tag) = path.strip_prefix("/tag/") {
        return if state.tags.contains(tag) { found(Vec::new()) } else { missing };
    }
    let Some((tag, file)) = path.strip_prefix("/download/").and_then(|rest| rest.split_once('/')) else {
        return missing;
    };
    state.files.get(&(tag.to_owned(), file.to_owned())).map_or(missing, |bytes| found(bytes.clone()))
}

/// The release target `drawbar update` and `install.sh` pick on this machine, the arm64 build for
/// an x86_64 test binary under Rosetta included.
pub fn host_target() -> String {
    let (arch, os) = (std::env::consts::ARCH, std::env::consts::OS);
    let translated = os == "macos"
        && Command::new("/usr/sbin/sysctl")
            .args(["-n", "sysctl.proc_translated"])
            .output()
            .is_ok_and(|out| out.stdout.trim_ascii() == b"1");
    drawbar::update::target_triple(arch, os, translated).unwrap()
}

/// A release archive, `drawbar-<version>-<target>.tar.gz`, laid out as the release workflow lays
/// it out, holding `binary` as `drawbar`.
pub fn archive(version: &str, target: &str, binary: &Path) -> (String, Vec<u8>) {
    let stage = fresh_dir("drawbar-releases");
    let stem = format!("drawbar-{version}-{target}");
    let dir = stage.join(&stem);
    fs::create_dir_all(&dir).unwrap();
    fs::copy(binary, dir.join("drawbar")).unwrap();
    for file in ["README.md", "LICENSE"] {
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(file), dir.join(file)).unwrap();
    }
    let name = format!("{stem}.tar.gz");
    let out = Command::new("tar").arg("-czf").arg(stage.join(&name)).arg("-C").arg(&stage).arg(&stem).output().unwrap();
    assert!(out.status.success(), "tar: {}", String::from_utf8_lossy(&out.stderr));
    let bytes = fs::read(stage.join(&name)).unwrap();
    let _ = fs::remove_dir_all(&stage);
    (name, bytes)
}

/// A release binary for `version` in `dir`: a script that prints `drawbar <version>` for
/// `--version` and runs `real` for everything else, so the binary `install` copies is `real`.
pub fn versioned(dir: &Path, version: &str, real: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(format!("drawbar-{version}"));
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'drawbar {version}'; exit 0; fi\nexec '{}' \"$@\"\n",
        real.display()
    );
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A copy of the drawbar binary `real` in `dir` that is `version` throughout, so its install copies
/// itself and the installed copy reports `version` too. The copy is `real` with every embedded
/// `CARGO_PKG_VERSION` string replaced, so `version` must be as long as it. Linux only: a patched
/// macOS binary fails its code signature.
pub fn rebuilt(dir: &Path, real: &Path, version: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let current = env!("CARGO_PKG_VERSION").as_bytes();
    assert_eq!(version.len(), current.len(), "{version} must be as long as {}", env!("CARGO_PKG_VERSION"));
    let mut bytes = fs::read(real).unwrap();
    let part = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_digit() || *b == b'.');
    let hits: Vec<usize> = (1..bytes.len().saturating_sub(current.len()))
        .filter(|&at| {
            bytes[at..].starts_with(current)
                && !part(bytes.get(at - 1))
                && !bytes.get(at + current.len()).is_some_and(u8::is_ascii_digit)
        })
        .collect();
    assert!(!hits.is_empty(), "{} embeds no {}", real.display(), env!("CARGO_PKG_VERSION"));
    for at in hits {
        bytes[at..at + current.len()].copy_from_slice(version.as_bytes());
    }
    let path = dir.join(format!("drawbar-{version}-build"));
    fs::write(&path, bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(&path).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), format!("drawbar {version}\n"));
    path
}

/// A new, empty directory under the temp directory that this call created, so removing it never
/// touches a path another process made.
pub fn fresh_dir(prefix: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = std::env::temp_dir().canonicalize().unwrap();
    loop {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        let dir = tmp.join(format!("{prefix}-{}-{}-{nanos}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        match fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => panic!("cannot create {}: {err}", dir.display()),
        }
    }
}

/// The lowercase hex SHA-256 of `bytes`, as `SHA256SUMS` lists it.
pub fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}
