use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const RESOLVE_FAILED: i32 = 78;
const GC_AUTO_GUARD: &str = "DRAWBAR_GC_AUTO_GUARD";
const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGPIPE: i32 = 13;
const SIGTERM: i32 = 15;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-shim-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("home")).unwrap();
        symlink(DRAWBAR, dir.join("bin/git")).unwrap();
        Self(dir)
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn shim(&self) -> PathBuf {
        self.at("bin/git")
    }

    fn fake_git(&self, body: &str) -> PathBuf {
        let path = self.at("real/git");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let tmp = self.at("real/git.tmp");
        let script =
            format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'git version 2.56.0'; exit 0; fi\n{body}\n");
        fs::write(&tmp, script).unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&tmp, &path).unwrap();
        path
    }

    fn git(&self, real_git: &Path) -> Command {
        let mut cmd = Command::new(self.shim());
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("DRAWBAR_REAL_GIT", real_git)
            .env(GC_AUTO_GUARD, "0")
            .current_dir(&self.0)
            .stdin(Stdio::null());
        cmd
    }

    fn guarded_git(&self, real_git: &Path) -> Command {
        let mut cmd = self.git(real_git);
        cmd.env_remove(GC_AUTO_GUARD);
        cmd
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn assert_refused(out: &Output, expect: &str) {
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(RESOLVE_FAILED), "stderr: {stderr}");
    assert!(stderr.starts_with("drawbar: ") && stderr.ends_with('\n'), "{stderr:?}");
    assert_eq!(stderr.lines().count(), 1, "{stderr:?}");
    assert!(stderr.contains(expect), "{stderr:?} lacks {expect:?}");
    assert!(stderr.contains("DRAWBAR_REAL_GIT"), "{stderr:?}");
    assert!(out.stdout.is_empty());
}

fn wait_for(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(found) = fs::read_to_string(path) {
            if found.ends_with('\n') {
                return found;
            }
        }
        assert!(Instant::now() < deadline, "{} never appeared", path.display());
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_with_timeout(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("shim did not exit");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn passes_args_stdin_stdout_and_stderr_through() {
    let sb = Sandbox::new();
    let real = sb.fake_git("printf '%s\\n' \"$@\"\necho to-stderr >&2\ncat\necho \"depth=$DRAWBAR_DEPTH\"");
    let raw = OsString::from_vec(b"caf\xff".to_vec());
    let mut child = sb
        .guarded_git(&real)
        .args([OsString::from("log"), OsString::from("--format=%H %s"), OsString::new(), raw])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"from-stdin\n\x00\xfe\n").unwrap();
    let out = child.wait_with_output().unwrap();

    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"-c\ngc.auto=0\nlog\n--format=%H %s\n\ncaf\xff\nfrom-stdin\n\x00\xfe\ndepth=1\n");
    assert_eq!(out.stderr, b"to-stderr\n");
}

#[test]
fn gc_auto_guard_reaches_git_on_every_command_but_gc_and_maintenance() {
    let sb = Sandbox::new();
    let real = sb.fake_git("printf '%s ' \"$@\"");
    let run = |mut cmd: Command, args: &[&str]| text(&cmd.args(args).output().unwrap().stdout).to_owned();

    for args in [&["status"][..], &["fetch", "--prune"], &["-C", "gc", "pull"], &["remote", "prune", "origin"]] {
        assert_eq!(run(sb.guarded_git(&real), args), format!("-c gc.auto=0 {} ", args.join(" ")), "{args:?}");
    }
    for args in
        [&["gc"][..], &["gc", "--auto"], &["maintenance", "run", "--auto"], &["-C", "widgets", "-c", "gc.auto=1", "gc"]]
    {
        assert_eq!(run(sb.guarded_git(&real), args), format!("{} ", args.join(" ")), "{args:?}");
    }
    for args in [&["status"][..], &["fetch"]] {
        assert_eq!(run(sb.git(&real), args), format!("{} ", args.join(" ")), "{args:?}");
    }
}

#[test]
fn real_git_sees_the_guard_and_the_callers_own_gc_auto_wins() {
    let sb = Sandbox::new();
    let get = |args: &[&str]| {
        let mut cmd = sb.guarded_git(Path::new(""));
        let out = cmd.env_remove("DRAWBAR_REAL_GIT").env("GIT_CONFIG_NOSYSTEM", "1").args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        text(&out.stdout).to_owned()
    };
    assert_eq!(get(&["config", "gc.auto"]), "0\n");
    assert_eq!(get(&["-c", "gc.auto=7", "config", "gc.auto"]), "7\n");
}

#[test]
fn hands_the_child_the_next_depth() {
    let sb = Sandbox::new();
    let real = sb.fake_git("echo \"$DRAWBAR_DEPTH\"");
    let out = sb.git(&real).env("DRAWBAR_DEPTH", "5").output().unwrap();
    assert_eq!(text(&out.stdout), "6\n");
}

#[test]
fn passes_exit_codes_through() {
    let sb = Sandbox::new();
    let real = sb.fake_git("exit \"$1\"");
    for code in [0, 1, 2, 42, 128, 129, 200, 255] {
        let status = sb.git(&real).arg(code.to_string()).status().unwrap();
        assert_eq!(status.code(), Some(code));
    }
}

#[test]
fn reports_death_by_signal_as_the_signal() {
    let sb = Sandbox::new();
    let real = sb.fake_git("kill -s \"$1\" $$\nsleep 5");
    for (name, signo) in [("TERM", SIGTERM), ("HUP", SIGHUP), ("INT", SIGINT)] {
        let status = sb.git(&real).arg(name).status().unwrap();
        assert_eq!(status.signal(), Some(signo), "{name}: {status:?}");
    }
}

#[test]
fn child_dies_of_sigpipe_when_its_reader_goes_away() {
    let sb = Sandbox::new();
    let real = sb.fake_git("while :; do echo y; done");
    let mut child = sb.git(&real).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut first = [0u8; 2];
    stdout.read_exact(&mut first).unwrap();
    drop(stdout);
    let status = wait_with_timeout(&mut child);
    assert_eq!(status.signal(), Some(SIGPIPE), "{status:?}");
}

#[test]
fn signals_sent_to_the_shim_reach_git() {
    let sb = Sandbox::new();
    let real = sb.fake_git(
        "for s in TERM INT HUP; do trap \"echo $s > '$1.got'; exit 40\" $s; done\n\
         echo $$ > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"\n\
         while :; do sleep 0.02; done",
    );
    for name in ["TERM", "INT", "HUP"] {
        let flag = sb.at(&format!("signal-{name}"));
        let mut child = sb.git(&real).arg(&flag).spawn().unwrap();
        let pid = wait_for(&flag);
        assert_eq!(pid.trim(), child.id().to_string(), "git must run in the shim's process");
        let sent = Command::new("kill").args(["-s", name, pid.trim()]).status().unwrap();
        assert!(sent.success());

        let status = wait_with_timeout(&mut child);
        assert_eq!(status.code(), Some(40), "{name}: {status:?}");
        assert_eq!(wait_for(&flag.with_extension("got")), format!("{name}\n"));
    }
}

#[test]
fn refuses_at_the_depth_limit_without_running_git() {
    let sb = Sandbox::new();
    let ran = sb.at("ran");
    let real = sb.fake_git(&format!("touch '{}'", ran.display()));
    for depth in ["16", "99"] {
        let out = sb.git(&real).arg("status").env("DRAWBAR_DEPTH", depth).output().unwrap();
        assert_refused(&out, &format!("DRAWBAR_DEPTH={depth}"));
    }
    assert!(!ran.exists());
}

#[test]
fn override_pointing_back_at_the_shim_fails_fast() {
    let sb = Sandbox::new();
    let copy = sb.at("copy/git");
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    fs::copy(DRAWBAR, &copy).unwrap();
    let cases = [
        (sb.shim(), "is the drawbar shim itself"),
        (PathBuf::from(DRAWBAR), "is the drawbar shim itself"),
        (copy, "is a copy of the drawbar shim"),
    ];
    for (target, expect) in cases {
        let started = Instant::now();
        let out = sb.git(&target).arg("status").output().unwrap();
        assert_refused(&out, expect);
        assert!(text(&out.stderr).contains(target.as_os_str().to_str().unwrap()));
        assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());

        let legacy = sb.git(Path::new("")).env_remove("DRAWBAR_REAL_GIT").env("AGENT_GIT_REAL", &target).output();
        assert_refused(&legacy.unwrap(), "AGENT_GIT_REAL=");
    }
}

#[test]
fn wrapper_looping_through_path_stops_at_the_depth_limit() {
    let sb = Sandbox::new();
    let log = sb.at("passes");
    let real = sb.fake_git(&format!("echo \"$DRAWBAR_DEPTH\" >> '{}'\nexec git \"$@\"", log.display()));
    let mut path = sb.at("bin").into_os_string();
    path.push(":/usr/bin:/bin");

    let started = Instant::now();
    let out = sb.git(&real).arg("status").env("PATH", path).output().unwrap();
    assert_refused(&out, "DRAWBAR_DEPTH=16");
    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
    let passes: Vec<String> = fs::read_to_string(&log).unwrap().lines().map(str::to_owned).collect();
    assert_eq!(passes, (1..=16).map(|d| d.to_string()).collect::<Vec<_>>());
}

#[test]
fn drawbar_name_still_runs_management_mode() {
    let out = Command::new(DRAWBAR).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert!(text(&out.stdout).starts_with("drawbar "));
    let odd = Command::new(DRAWBAR).arg(std::ffi::OsStr::from_bytes(b"\xff")).output().unwrap();
    assert_eq!(odd.status.code(), Some(2));
}

/// Warm-cache overhead of `git --version` through the shim against the real git directly.
///
/// `cargo test --release --test shim -- --ignored --nocapture overhead`. Set `DRAWBAR_BENCH_GIT`
/// to time a git other than `/usr/bin/git`, and `DRAWBAR_BENCH_ITERS` to change the sample count.
#[test]
#[ignore = "benchmark; run in release mode"]
fn overhead_on_git_version() {
    let sb = Sandbox::new();
    let real = std::env::var_os("DRAWBAR_BENCH_GIT").map_or_else(|| PathBuf::from("/usr/bin/git"), PathBuf::from);
    let iters: usize = std::env::var("DRAWBAR_BENCH_ITERS").ok().and_then(|n| n.parse().ok()).unwrap_or(2000);
    let mut direct = Command::new(&real);
    let mut shim = sb.git(&real);
    for cmd in [&mut direct, &mut shim] {
        cmd.arg("--version").stdout(Stdio::null());
    }
    shim.env_remove(GC_AUTO_GUARD);
    if std::env::var_os("DRAWBAR_BENCH_GIT").is_none() {
        shim.env_remove("DRAWBAR_REAL_GIT");
    }
    let time = |cmd: &mut Command| {
        let started = Instant::now();
        assert!(cmd.status().unwrap().success());
        started.elapsed()
    };
    for _ in 0..50 {
        time(&mut direct);
        time(&mut shim);
    }
    assert!(sb.at("cache/drawbar/real-git.cache").exists(), "cache was not warmed");

    let (mut d, mut s): (Vec<Duration>, Vec<Duration>) =
        (0..iters).map(|_| (time(&mut direct), time(&mut shim))).unzip();
    d.sort();
    s.sort();
    let pct = |v: &[Duration], p: usize| v[(v.len() - 1) * p / 100].as_secs_f64() * 1e3;
    let overhead = pct(&s, 50) - pct(&d, 50);
    println!(
        "git --version, {iters} interleaved runs each\n  direct: median {:.3} ms, p90 {:.3} ms\n  shim:   median {:.3} ms, \
         p90 {:.3} ms\n  median overhead: {overhead:.3} ms",
        pct(&d, 50),
        pct(&d, 90),
        pct(&s, 50),
        pct(&s, 90),
    );
    assert!(overhead <= 1.0, "median overhead {overhead:.3} ms exceeds 1.0 ms");
}
