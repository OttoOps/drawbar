#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use drawbar::build_git::sha256_file;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const VERSION: &str = "9.9.9";

const FAKE_MAKE: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_MAKE_LOG"
destdir= prefix= install=
for arg; do
  case $arg in
    DESTDIR=*) destdir=${arg#DESTDIR=} ;;
    prefix=*) prefix=${arg#prefix=} ;;
    install) install=1 ;;
  esac
done
test -f Makefile || exit 3
if [ -n "$install" ]; then
  mkdir -p "$destdir$prefix/bin" "$destdir$prefix/libexec/git-core"
  : > "$destdir$prefix/bin/git"
  for helper in $FAKE_HELPERS; do : > "$destdir$prefix/libexec/git-core/$helper"; done
fi
"#;

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-bg-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        let make = root.join("fake-make");
        fs::write(&make, FAKE_MAKE).unwrap();
        fs::set_permissions(&make, fs::Permissions::from_mode(0o755)).unwrap();
        Self { root }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn tarball(&self) -> (PathBuf, String) {
        let tree = self.at(&format!("fixture/git-{VERSION}"));
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("Makefile"), "all:\n").unwrap();
        let tarball = self.at(&format!("git-{VERSION}.tar.gz"));
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(self.at("fixture"))
            .arg(format!("git-{VERSION}"))
            .status()
            .unwrap();
        assert!(status.success());
        let digest = sha256_file(&tarball).unwrap();
        (tarball, digest)
    }

    fn build_git(&self, helpers: &str, args: &[&str]) -> Output {
        Command::new(DRAWBAR)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("DRAWBAR_MAKE", self.at("fake-make"))
            .env("FAKE_MAKE_LOG", self.at("make.log"))
            .env("FAKE_HELPERS", helpers)
            .arg("build-git")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn make_log(&self) -> Option<String> {
        fs::read_to_string(self.at("make.log")).ok()
    }

    fn dest(&self) -> PathBuf {
        self.at(&format!("home/.local/opt/git-{VERSION}"))
    }

    fn leftovers(&self) -> Vec<String> {
        let mut names = Vec::new();
        for dir in [self.at("home/.local/opt"), self.at("cache/drawbar")] {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names.retain(|name| name != &format!("git-{VERSION}"));
        names
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const BOTH: &str = "git-remote-https git-fsmonitor--daemon";

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn assert_refused(out: &Output, needle: &str) {
    let err = stderr(out);
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.starts_with("drawbar: "), "stderr: {err}");
    assert!(err.contains(needle), "stderr: {err}");
}

fn path_arg(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn builds_and_installs_with_the_requested_job_count() {
    let sb = Sandbox::new();
    let (tarball, digest) = sb.tarball();
    let out = sb
        .build_git(BOTH, &["--tarball", path_arg(&tarball), "--sha256", &digest, "--jobs", "7", "--min-free-ram", "0"]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let dest = sb.dest();
    assert!(dest.join("bin/git").is_file());
    assert!(dest.join("libexec/git-core/git-remote-https").is_file());
    assert!(dest.join("libexec/git-core/git-fsmonitor--daemon").is_file());

    let log = sb.make_log().unwrap();
    let calls: Vec<&str> = log.lines().collect();
    assert_eq!(calls.len(), 2, "{log}");
    let prefix = format!("prefix={}", dest.display());
    assert_eq!(calls[0], format!("-j7 {prefix} NO_TCLTK=YesPlease NO_GETTEXT=YesPlease all"));
    assert!(calls[1].starts_with(&format!("-j7 {prefix} DESTDIR=")), "{}", calls[1]);
    assert!(calls[1].ends_with(" install"), "{}", calls[1]);
    assert!(sb.leftovers().is_empty(), "{:?}", sb.leftovers());
}

#[test]
fn defaults_to_four_jobs() {
    let sb = Sandbox::new();
    let (tarball, digest) = sb.tarball();
    let out = sb.build_git(BOTH, &["--tarball", path_arg(&tarball), "--sha256", &digest, "--min-free-ram", "0"]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(sb.make_log().unwrap().starts_with("-j4 "));
}

#[test]
fn checksum_mismatch_stops_before_unpacking() {
    let sb = Sandbox::new();
    let (tarball, _) = sb.tarball();
    let wrong = "0".repeat(64);
    let out = sb.build_git(BOTH, &["--tarball", path_arg(&tarball), "--sha256", &wrong, "--min-free-ram", "0"]);
    assert_refused(&out, "SHA-256 mismatch");
    assert!(sb.make_log().is_none());
    assert!(!sb.dest().exists());
    assert!(sb.leftovers().is_empty(), "{:?}", sb.leftovers());
}

#[test]
#[cfg(target_os = "linux")]
fn ram_floor_above_available_memory_stops_before_building() {
    let sb = Sandbox::new();
    let (tarball, digest) = sb.tarball();
    let out = sb.build_git(BOTH, &["--tarball", path_arg(&tarball), "--sha256", &digest, "--min-free-ram", "1048576T"]);
    assert_refused(&out, "below the");
    assert!(sb.make_log().is_none());
    assert!(!sb.dest().exists());
}

#[test]
fn missing_helper_stops_the_install() {
    let sb = Sandbox::new();
    let (tarball, digest) = sb.tarball();
    let out = sb.build_git(
        "git-fsmonitor--daemon",
        &["--tarball", path_arg(&tarball), "--sha256", &digest, "--min-free-ram", "0"],
    );
    assert_refused(&out, "git-remote-https");
    assert_eq!(sb.make_log().unwrap().lines().count(), 2);
    assert!(!sb.dest().exists());
    assert!(sb.leftovers().is_empty(), "{:?}", sb.leftovers());

    let out = sb.build_git("", &["--tarball", path_arg(&tarball), "--sha256", &digest, "--min-free-ram", "0"]);
    assert_refused(&out, "git-remote-https or git-fsmonitor--daemon");
}

#[test]
fn unpinned_tarball_needs_a_digest() {
    let sb = Sandbox::new();
    let (tarball, _) = sb.tarball();
    let out = sb.build_git(BOTH, &["--tarball", path_arg(&tarball), "--min-free-ram", "0"]);
    assert_refused(&out, "--sha256");
    assert!(sb.make_log().is_none());
}

#[test]
fn refuses_to_overwrite_an_existing_build() {
    let sb = Sandbox::new();
    let (tarball, digest) = sb.tarball();
    fs::create_dir_all(sb.dest()).unwrap();
    let out = sb.build_git(BOTH, &["--tarball", path_arg(&tarball), "--sha256", &digest, "--min-free-ram", "0"]);
    assert_refused(&out, "already exists");
    assert!(sb.make_log().is_none());
}

#[test]
fn bad_arguments_exit_2() {
    let sb = Sandbox::new();
    for args in [&["--jobs", "0"][..], &["--version", "2.56.1", "--tarball", "git-2.56.1.tar.xz"], &["--nope"]] {
        let out = sb.build_git(BOTH, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
        assert!(stderr(&out).starts_with("drawbar: "));
    }
}

#[test]
fn help_prints_usage() {
    let sb = Sandbox::new();
    let out = sb.build_git(BOTH, &["--help"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Usage: drawbar build-git"));
}
