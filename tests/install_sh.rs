#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/deploy/install.sh");
const VERSION: &str = env!("CARGO_PKG_VERSION");

type Env<'a> = &'a [(&'a str, &'a str)];

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-sh-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("dist")).unwrap();
        let systemctl = root.join("systemctl");
        let script = format!(
            r#"#!/bin/sh
echo "$*" >> '{}'
if [ "$2" = show ]; then
  units=
  for arg; do
    [ -n "$units" ] && printf 'Id=%s

' "$arg"
    [ "$arg" = -- ] && units=1
  done
fi
exit 0
"#,
            root.join("systemctl.log").display()
        );
        fs::write(&systemctl, script).unwrap();
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755)).unwrap();
        Self { root }
    }

    fn home(&self, rel: &str) -> PathBuf {
        self.root.join("home").join(rel)
    }

    fn dist(&self, rel: &str) -> PathBuf {
        self.root.join("dist").join(rel)
    }

    fn archive(&self, target: &str) -> String {
        self.archive_of(target, Path::new(DRAWBAR))
    }

    fn archive_of(&self, target: &str, binary: &Path) -> String {
        let stem = format!("drawbar-{VERSION}-{target}");
        let dir = self.root.join("stage").join(&stem);
        fs::create_dir_all(&dir).unwrap();
        fs::copy(binary, dir.join("drawbar")).unwrap();
        for file in ["README.md", "LICENSE"] {
            fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(file), dir.join(file)).unwrap();
        }
        let name = format!("{stem}.tar.gz");
        run(Command::new("tar").arg("-czf").arg(self.dist(&name)).arg("-C").arg(self.root.join("stage")).arg(&stem));
        let digest = drawbar::build_git::sha256_file(&self.dist(&name)).unwrap();
        fs::write(self.dist("SHA256SUMS"), format!("{digest}  {name}\n")).unwrap();
        name
    }

    fn script(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        Command::new("bash")
            .arg(SCRIPT)
            .args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.home(".local/bin").display()))
            .env("HOME", self.home(""))
            .env("XDG_CONFIG_HOME", self.home(".config"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("DRAWBAR_SYSTEMCTL", self.root.join("systemctl"))
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let out = self.script(args, env);
        assert!(out.status.success(), "{args:?}: {}{}", text(&out.stdout), text(&out.stderr));
        text(&out.stdout)
    }

    fn refused(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let out = self.script(args, env);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}{}", text(&out.stdout), text(&out.stderr));
        text(&out.stderr)
    }

    fn assert_installed(&self) {
        let binary = self.home(".local/opt/drawbar/drawbar");
        for name in ["git", "drawbar"] {
            assert_eq!(fs::read_link(self.home(&format!(".local/bin/{name}"))).unwrap(), binary, "{name}");
        }
        let cargo = fs::read_link(self.home(".local/bin/cargo")).ok();
        assert_eq!(cargo, cfg!(target_os = "linux").then_some(binary), "the cargo lane installs on Linux only");
    }

    fn assert_untouched(&self) {
        for rel in [".local/bin/git", ".local/bin/drawbar", ".local/bin/cargo", ".local/opt/drawbar", ".gitconfig"] {
            assert!(!self.home(rel).exists(), "{rel} exists");
        }
        let units = fs::read_dir(self.home(".config/systemd/user")).map_or(0, Iterator::count);
        assert_eq!(units, 0, "a unit file is left");
    }

    fn systemctl_calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.join("systemctl.log")).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{cmd:?}: {}", text(&out.stderr));
    out
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn host_target() -> String {
    let os = if cfg!(target_os = "macos") { "apple-darwin" } else { "unknown-linux-musl" };
    format!("{}-{os}", std::env::consts::ARCH)
}

fn serve_releases(dist: PathBuf, tag: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            let mut parts = request.split_whitespace();
            let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let download = format!("/download/{tag}/");
            let (head, body) = if path == "/latest" {
                (format!("302 Found\r\nLocation: /tag/{tag}"), Vec::new())
            } else if path == format!("/tag/{tag}") {
                ("200 OK".to_owned(), Vec::new())
            } else if let Some(file) = path.strip_prefix(&download).and_then(|f| fs::read(dist.join(f)).ok()) {
                ("200 OK".to_owned(), file)
            } else {
                ("404 Not Found".to_owned(), Vec::new())
            };
            let reply = format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(reply.as_bytes());
            if method != "HEAD" {
                let _ = stream.write_all(&body);
            }
        }
    });
    base
}

#[test]
fn a_local_archive_installs_and_uninstall_reverses_it() {
    let sandbox = Sandbox::new();
    let name = sandbox.archive(&host_target());
    let archive = sandbox.dist(&name);
    let sums = sandbox.dist("SHA256SUMS");

    let out = sandbox.ok(&["--archive", archive.to_str().unwrap(), "--sums", sums.to_str().unwrap()], &[]);
    assert!(out.contains(&format!("Checksum OK: {name}")), "{out}");
    assert!(out.contains("drawbar: installed"), "{out}");
    assert!(out.contains(&format!("drawbar {VERSION} installed.")), "{out}");
    assert!(!out.contains("git on this PATH is not"), "{out}");
    sandbox.assert_installed();
    let calls = sandbox.systemctl_calls();
    assert!(!calls.iter().any(|call| call.starts_with("--user enable")), "{calls:?}");
    assert_eq!(calls.contains(&"--user daemon-reload".to_owned()), cfg!(target_os = "linux"), "{calls:?}");

    let out = sandbox.ok(&["--uninstall"], &[]);
    assert!(out.contains("drawbar removed."), "{out}");
    sandbox.assert_untouched();

    let out = sandbox.ok(&["--uninstall"], &[]);
    assert!(out.contains("drawbar is not installed"), "{out}");
}

#[test]
fn force_timers_drawbard_and_prune_worktrees_pass_through_to_drawbar_install() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.home(".local/bin")).unwrap();
    fs::write(sandbox.home(".local/bin/git"), "#!/bin/sh\n").unwrap();
    let name = sandbox.archive(&host_target());
    let archive = sandbox.dist(&name);
    let sums = sandbox.dist("SHA256SUMS");
    let args = ["--archive", archive.to_str().unwrap(), "--sums", sums.to_str().unwrap()];

    let err = sandbox.refused(&args, &[]);
    assert!(err.contains("--force"), "{err}");
    assert!(!sandbox.home(".local/opt").exists());

    let timers = cfg!(target_os = "linux");
    let extra: &[&str] =
        if timers { &["--force", "--timers", "--drawbard", "--prune-worktrees"] } else { &["--force"] };
    sandbox.ok(&[&args[..], extra].concat(), &[]);
    sandbox.assert_installed();
    assert_eq!(sandbox.home(".config/systemd/user/drawbar-maintenance.timer").is_file(), timers);
    assert_eq!(sandbox.home(".config/systemd/user/drawbard.service").is_file(), timers);
    assert_eq!(sandbox.home(".config/systemd/user/drawbar-worktree-prune.timer").is_file(), timers);
    let calls = sandbox.systemctl_calls();
    let enable = "--user enable --now drawbar-maintenance.timer drawbar-gc-daemons.timer".to_owned();
    assert_eq!(calls.contains(&enable), timers);
    assert_eq!(calls.contains(&"--user restart drawbard.service".to_owned()), timers);
    assert_eq!(calls.contains(&"--user enable --now drawbar-worktree-prune.timer".to_owned()), timers);

    sandbox.ok(&["--uninstall"], &[]);
    assert_eq!(fs::read(sandbox.home(".local/bin/git")).unwrap(), b"#!/bin/sh\n");
    assert!(!sandbox.home(".config/systemd/user/drawbar-maintenance.timer").exists());
    assert!(!sandbox.home(".config/systemd/user/drawbard.service").exists());
    assert!(!sandbox.home(".config/systemd/user/drawbar-worktree-prune.timer").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn systemd_flags_are_refused_on_macos() {
    let sandbox = Sandbox::new();
    for flag in ["--timers", "--drawbard", "--prune-worktrees"] {
        let err = sandbox.refused(&[flag], &[]);
        assert!(err.contains(&format!("{flag} installs systemd user units")), "{err}");
    }
    sandbox.assert_untouched();
}

#[test]
fn a_checksum_mismatch_aborts_before_anything_is_installed() {
    let sandbox = Sandbox::new();
    let name = sandbox.archive(&host_target());
    let archive = sandbox.dist(&name);
    let sums = sandbox.dist("SHA256SUMS");
    fs::write(&sums, format!("{}  {name}\n", "0".repeat(64))).unwrap();

    let err = sandbox.refused(&["--archive", archive.to_str().unwrap(), "--sums", sums.to_str().unwrap()], &[]);
    assert!(err.contains(&format!("checksum mismatch for {name}")), "{err}");
    assert!(!sandbox.home(".local").exists());
    sandbox.assert_untouched();

    fs::write(&sums, format!("{}  other.tar.gz\n", "0".repeat(64))).unwrap();
    let err = sandbox.refused(&["--archive", archive.to_str().unwrap(), "--sums", sums.to_str().unwrap()], &[]);
    assert!(err.contains(&format!("{name} is not listed in")), "{err}");
    sandbox.assert_untouched();
}

#[test]
fn the_latest_release_downloads_from_the_release_host() {
    let sandbox = Sandbox::new();
    let name = sandbox.archive(&host_target());
    let base = serve_releases(sandbox.root.join("dist"), format!("v{VERSION}"));

    let out = sandbox.ok(&[], &[("DRAWBAR_RELEASES_URL", &base)]);
    assert!(out.contains(&format!("Checksum OK: {name}")), "{out}");
    assert!(out.contains("skipped the provenance check"), "{out}");
    sandbox.assert_installed();
    sandbox.ok(&["--uninstall"], &[]);

    fs::write(sandbox.dist(&name), b"tampered").unwrap();
    let err = sandbox.refused(&["--version", VERSION], &[("DRAWBAR_RELEASES_URL", &base)]);
    assert!(err.contains(&format!("checksum mismatch for {name}")), "{err}");
    sandbox.assert_untouched();
}

#[test]
fn bad_arguments_and_insecure_hosts_are_refused() {
    let sandbox = Sandbox::new();
    let cases: [(&[&str], Env, &str); 5] = [
        (&["--archive", "a.tar.gz"], &[], "--archive and --sums go together"),
        (&["--uninstall", "--timers"], &[], "--uninstall takes no other option"),
        (&["--archive", "a", "--sums", "s", "--version", "1"], &[], "cannot be combined"),
        (&["--version"], &[], "--version needs a value"),
        (&[], &[("DRAWBAR_RELEASES_URL", "http://example.com/releases")], "must be https"),
    ];
    for (args, env, want) in cases {
        let err = sandbox.refused(args, env);
        assert!(err.contains(want), "{args:?}: {err}");
    }
    assert_eq!(sandbox.script(&["--bogus"], &[]).status.code(), Some(2));
    sandbox.assert_untouched();
}

#[test]
fn a_release_that_cannot_be_the_boat_shim_is_refused_while_the_shim_is_installed() {
    let sandbox = Sandbox::new();
    let name = sandbox.archive(&host_target());
    let sums = sandbox.dist("SHA256SUMS");
    let sums = sums.to_str().unwrap();
    let archive = sandbox.dist(&name);
    sandbox.ok(&["--archive", archive.to_str().unwrap(), "--sums", sums], &[]);
    let installed = sandbox.home(".local/opt/drawbar/drawbar");
    std::os::unix::fs::symlink(&installed, sandbox.home(".local/bin/boat")).unwrap();
    let before = fs::read(&installed).unwrap();

    let old = sandbox.root.join("drawbar-old");
    fs::write(
        &old,
        "#!/bin/sh\ncase \"$1\" in --version) echo 'drawbar 9.0.0' ;; install) echo 'drawbar install ~/.local/bin/cargo' ;; \
         esac\n",
    )
    .unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_dir_all(sandbox.root.join("stage")).unwrap();
    let archive = sandbox.dist(&sandbox.archive_of(&host_target(), &old));
    let args = ["--archive", archive.to_str().unwrap(), "--sums", sums];
    let err = sandbox.refused(&args, &[]);
    assert!(err.contains("cannot run as the boat shim"), "{err}");
    assert!(err.contains("set pool.enabled = false"), "{err}");
    assert_eq!(fs::read(&installed).unwrap(), before);

    fs::remove_file(sandbox.home(".local/bin/boat")).unwrap();
    let marker = sandbox.home(".local/opt/drawbar/boat-only");
    fs::write(&marker, "").unwrap();
    let err = sandbox.refused(&args, &[]);
    assert!(err.contains("cannot preserve Boat-only agent routing"), "{err}");
    assert_eq!(fs::read(&installed).unwrap(), before);
    fs::remove_file(marker).unwrap();
    sandbox.ok(&args, &[]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_release_that_cannot_be_the_cargo_lane_is_refused_while_the_lane_is_installed() {
    let sandbox = Sandbox::new();
    let name = sandbox.archive(&host_target());
    let sums = sandbox.dist("SHA256SUMS");
    let sums = sums.to_str().unwrap();
    let archive = sandbox.dist(&name);
    sandbox.ok(&["--archive", archive.to_str().unwrap(), "--sums", sums], &[]);
    let installed = sandbox.home(".local/opt/drawbar/drawbar");
    assert_eq!(fs::read_link(sandbox.home(".local/bin/cargo")).unwrap(), installed);
    let before = fs::read(&installed).unwrap();

    let old = sandbox.root.join("drawbar-old");
    let releases = [("0.28.0", "drawbar install"), ("0.30.0", "drawbar install ~/.local/bin/cargo")];
    for (version, help) in releases {
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 'drawbar {version}' ;; install) echo '{help}' ;; esac\n"
        );
        fs::write(&old, script).unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(sandbox.root.join("stage")).unwrap();
        let archive = sandbox.dist(&sandbox.archive_of(&host_target(), &old));
        let args = ["--archive", archive.to_str().unwrap(), "--sums", sums];
        let err = sandbox.refused(&args, &[]);
        assert!(err.contains("cannot run as the cargo lane"), "{version}: {err}");
        assert!(err.contains("set enabled = false under [lane]"), "{version}: {err}");
        assert_eq!(fs::read(&installed).unwrap(), before);
    }

    let displaced = sandbox.home(".local/opt/drawbar/displaced/units");
    fs::create_dir_all(&displaced).unwrap();
    fs::hard_link(sandbox.home(".config/systemd/user/cargo-lane.slice"), displaced.join("cargo-lane.slice")).unwrap();
    let legacy = sandbox.home(".local/opt/cargo-lane");
    fs::create_dir_all(legacy.join("bin")).unwrap();
    fs::write(legacy.join(".cargo-lane-install"), "dirty=0\n").unwrap();
    fs::write(legacy.join("bin/cargo"), "#!/bin/sh\n").unwrap();
    fs::hard_link(sandbox.home(".local/bin/cargo"), displaced.with_file_name("cargo")).unwrap();
    let script = "#!/bin/sh\ncase \"$1\" in --version) echo 'drawbar 9.0.0' ;; install) echo 'drawbar install \
                  ~/.local/bin/cargo' ;; esac\n";
    fs::write(&old, script).unwrap();
    fs::remove_dir_all(sandbox.root.join("stage")).unwrap();
    let archive = sandbox.dist(&sandbox.archive_of(&host_target(), &old));
    let args = ["--archive", archive.to_str().unwrap(), "--sums", sums];
    sandbox.ok(&args, &[]);

    for (kept, contents) in [("units/cargo-lane.slice", None), ("cargo", Some(legacy.join("bin/cargo")))] {
        let kept = displaced.with_file_name(kept);
        fs::remove_file(&kept).unwrap();
        match contents {
            None => fs::write(&kept, "[Slice]\n").unwrap(),
            Some(target) => std::os::unix::fs::symlink(target, &kept).unwrap(),
        }
        let err = sandbox.refused(&args, &[]);
        assert!(err.contains("cannot put back the cargo lane drawbar took over"), "{err}");
        fs::remove_file(&kept).unwrap();
    }
}
