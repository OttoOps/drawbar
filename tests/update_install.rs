#![cfg(unix)]

mod fake_releases;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use fake_releases::{FakeReleases, fresh_dir, host_target, versioned};

#[cfg(target_os = "linux")]
use fake_releases::rebuilt;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const NEWER: &str = "99.0.0";
const UNIT_DIR: &str = ".config/systemd/user";
const MAINTENANCE: &str = "drawbar-maintenance.service";
const DRAWBARD: &str = "drawbard.service";

struct Sandbox {
    root: PathBuf,
    releases: FakeReleases,
}

impl Sandbox {
    fn new() -> Self {
        let root = fresh_dir("drawbar-update-install");
        fs::create_dir_all(root.join("home")).unwrap();
        script(
            &root.join("systemctl"),
            &format!(
                r#"echo "$*" >> '{root}/systemctl.log'
[ -e '{root}/fail-'"$2" ] && exit 1
if [ "$2" = is-active ]; then
  [ -e '{root}/active-'"$4" ] && exit 0
  exit 3
fi
if [ "$2" = show ]; then
  units=
  for arg; do
    if [ -n "$units" ]; then
      dropins=
      [ -e '{root}/dropin-'"$arg" ] && dropins=/etc/acme/override.conf
      printf 'Id=%s\nFragmentPath=%s\nDropInPaths=%s\n\n' "$arg" '{units}/'"$arg" "$dropins"
    fi
    [ "$arg" = -- ] && units=1
  done
fi
exit 0
"#,
                root = root.display(),
                units = root.join("home").join(UNIT_DIR).display(),
            ),
        );
        Self { root, releases: FakeReleases::start() }
    }

    fn home(&self, rel: &str) -> PathBuf {
        self.root.join("home").join(rel)
    }

    fn installed(&self) -> PathBuf {
        self.home(".local/opt/drawbar/drawbar")
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.home(".local/bin").display()))
            .env("HOME", self.home(""))
            .env("XDG_CONFIG_HOME", self.home(".config"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("DRAWBAR_SYSTEMCTL", self.root.join("systemctl"))
            .env("DRAWBAR_GH", self.root.join("no-gh"))
            .env("DRAWBAR_RELEASES_URL", self.releases.base())
            .stdin(Stdio::null());
        cmd
    }

    fn install(&self, flags: &[&str]) {
        let out = self.command(DRAWBAR).arg("install").args(flags).output().unwrap();
        assert!(out.status.success(), "install: {}", text(&out.stderr));
        let _ = fs::remove_file(self.root.join("systemctl.log"));
    }

    #[cfg(target_os = "linux")]
    fn install_from(&self, binary: &Path, flags: &[&str]) {
        let out = self.command(binary).arg("install").args(flags).output().unwrap();
        assert!(out.status.success(), "install: {}", text(&out.stderr));
        let _ = fs::remove_file(self.root.join("systemctl.log"));
    }

    #[cfg(target_os = "linux")]
    fn installed_version(&self) -> String {
        text(&self.command(self.installed()).arg("--version").output().unwrap().stdout)
    }

    fn update(&self, args: &[&str]) -> Output {
        self.command(self.installed()).arg("update").args(args).output().unwrap()
    }

    fn publish(&self, version: &str) {
        let binary = if version == VERSION {
            PathBuf::from(DRAWBAR)
        } else {
            versioned(&self.root, version, Path::new(DRAWBAR))
        };
        self.releases.release(version, &[&host_target()], &binary);
        self.releases.set_latest(&format!("v{version}"));
    }

    fn systemctl_calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.join("systemctl.log")).unwrap_or_default();
        let reads = ["--user show", "--user list-units"];
        log.lines().filter(|call| !reads.iter().any(|read| call.starts_with(read))).map(str::to_owned).collect()
    }

    fn flag(&self, name: &str) {
        fs::write(self.root.join(name), "").unwrap();
    }

    fn unflag(&self, name: &str) {
        fs::remove_file(self.root.join(name)).unwrap();
    }

    fn gh(&self, body: &str) {
        script(&self.root.join("gh"), body);
    }

    fn with_gh(&self, args: &[&str]) -> Output {
        self.command(self.installed())
            .env("DRAWBAR_GH", self.root.join("gh"))
            .arg("update")
            .args(args)
            .output()
            .unwrap()
    }

    fn unit(&self, name: &str) -> String {
        fs::read_to_string(self.home(UNIT_DIR).join(name)).unwrap()
    }

    fn pending(&self) -> PathBuf {
        self.home(".local/opt/drawbar/update.pending")
    }

    /// Everything under the home directory, except the update lock file.
    fn snapshot(&self) -> BTreeMap<PathBuf, (Vec<u8>, u64)> {
        let mut out = BTreeMap::new();
        walk(&self.home(""), &mut out);
        out.retain(|path, _| !path.ends_with("update.lock"));
        out
    }

    fn scratch_dirs(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.root.join("cache/drawbar")) else { return Vec::new() };
        entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("update-"))
            .collect()
    }

    fn downloads(&self) -> Vec<String> {
        self.releases.requests().into_iter().filter(|r| r.ends_with(".tar.gz")).collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, (Vec<u8>, u64)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = path.symlink_metadata().unwrap();
        if meta.is_dir() {
            walk(&path, out);
        } else if meta.file_type().is_symlink() {
            out.insert(path.clone(), (fs::read_link(&path).unwrap().into_os_string().into_encoded_bytes(), 0));
        } else {
            out.insert(path.clone(), (fs::read(&path).unwrap(), meta.ino()));
        }
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn expect(out: &Output, code: i32) -> (String, String) {
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(code), "stdout: {stdout}\nstderr: {stderr}");
    (stdout, stderr)
}

fn embedded(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("deploy").join(name)).unwrap()
}

#[test]
fn already_up_to_date_changes_nothing() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--timers", "--drawbard"]);
    sandbox.publish(VERSION);
    let before = sandbox.snapshot();
    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert_eq!(stdout, format!("drawbar: up to date ({VERSION})\n"));
    assert_eq!(sandbox.snapshot(), before);
    assert!(sandbox.systemctl_calls().is_empty(), "{:?}", sandbox.systemctl_calls());
    assert!(sandbox.downloads().is_empty(), "{:?}", sandbox.downloads());
}

#[test]
fn update_with_timers_and_drawbard_installed() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--timers", "--drawbard"]);
    sandbox.flag(&format!("active-{DRAWBARD}"));
    let old_unit = embedded(MAINTENANCE).replace(" --check-updates", "");
    fs::write(sandbox.home(UNIT_DIR).join(MAINTENANCE), &old_unit).unwrap();
    let old_copy = fs::metadata(sandbox.installed()).unwrap().ino();
    sandbox.publish(NEWER);

    let (stdout, stderr) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains("matches SHA256SUMS"), "{stdout}");
    assert!(stdout.contains("gh is not installed, so the build attestation was not checked"), "{stdout}");
    assert!(stdout.contains(&format!("drawbar: updated {VERSION} -> {NEWER}")), "{stdout}");
    assert!(stdout.contains(&format!("drawbar doctor {VERSION}")), "{stdout}");
    assert!(!stderr.contains("doctor reports"), "{stderr}");

    assert_ne!(fs::metadata(sandbox.installed()).unwrap().ino(), old_copy, "the copy was not swapped");
    assert_eq!(sandbox.unit(MAINTENANCE), embedded(MAINTENANCE));
    assert_eq!(
        sandbox.systemctl_calls(),
        [
            format!("--user is-active --quiet {DRAWBARD}"),
            "--user daemon-reload".to_owned(),
            format!("--user try-restart {DRAWBARD}"),
        ]
    );
    assert!(!sandbox.pending().exists());
    assert!(sandbox.scratch_dirs().is_empty(), "{:?}", sandbox.scratch_dirs());
    let cache = fs::read_to_string(sandbox.root.join("cache/drawbar/releases.json")).unwrap();
    assert!(cache.contains(&format!("\"latest\":\"{NEWER}\"")), "{cache}");
    assert!(!cache.contains("127.0.0.1"), "the cache names the release host: {cache}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_cache_directory_that_is_not_utf8_still_updates() {
    use std::os::unix::ffi::OsStrExt;
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    let cache = sandbox.root.join(std::ffi::OsStr::from_bytes(b"cache-\xff"));
    let out = sandbox.command(sandbox.installed()).env("XDG_CACHE_HOME", &cache).arg("update").output().unwrap();
    let (stdout, _) = expect(&out, 0);
    assert!(stdout.contains(&format!("drawbar: updated {VERSION} -> {NEWER}")), "{stdout}");
}

#[test]
fn curl_never_sees_the_release_url_in_its_arguments() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    let real = ["/usr/bin/curl", "/bin/curl"].into_iter().find(|p| Path::new(p).exists()).unwrap();
    let bin = sandbox.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    script(
        &bin.join("curl"),
        &format!("printf '%s\\n' \"$@\" >> '{}/curl.args'\nexec {real} \"$@\"\n", sandbox.root.display()),
    );
    let out = sandbox
        .command(sandbox.installed())
        .env("PATH", format!("{}:{}:/usr/bin:/bin", bin.display(), sandbox.home(".local/bin").display()))
        .arg("update")
        .output()
        .unwrap();
    expect(&out, 0);
    let args = fs::read_to_string(sandbox.root.join("curl.args")).unwrap();
    assert!(args.contains("--config"), "{args}");
    assert!(!args.contains(sandbox.releases.base()), "{args}");
}

#[test]
fn units_are_refreshed_without_flags_and_none_is_added() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--timers"]);
    fs::write(sandbox.home(UNIT_DIR).join(MAINTENANCE), embedded(MAINTENANCE).replace(" --check-updates", "")).unwrap();
    fs::remove_file(sandbox.home(UNIT_DIR).join("drawbar-gc-daemons.timer")).unwrap();
    let foreign = "[Service]\nExecStart=/bin/true\n";
    fs::write(sandbox.home(UNIT_DIR).join("drawbar-gc-daemons.service"), foreign).unwrap();
    sandbox.publish(VERSION);

    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains(&format!("{MAINTENANCE} differ from this drawbar's")), "{stdout}");
    assert!(stdout.ends_with(&format!("drawbar: up to date ({VERSION})\n")), "{stdout}");
    assert_eq!(sandbox.unit(MAINTENANCE), embedded(MAINTENANCE));
    assert_eq!(sandbox.unit("drawbar-gc-daemons.service"), foreign);
    assert!(!sandbox.home(UNIT_DIR).join("drawbar-gc-daemons.timer").exists());
    assert!(!sandbox.home(UNIT_DIR).join(DRAWBARD).exists());
    assert_eq!(sandbox.systemctl_calls(), ["--user daemon-reload"]);
    assert!(sandbox.downloads().is_empty(), "{:?}", sandbox.downloads());
}

#[test]
fn a_checksum_mismatch_leaves_the_install_unchanged() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--timers", "--drawbard"]);
    sandbox.publish(NEWER);
    let name = format!("drawbar-{NEWER}-{}.tar.gz", host_target());
    sandbox.releases.put(&format!("v{NEWER}"), &name, b"not the archive SHA256SUMS lists".to_vec());
    let before = sandbox.snapshot();

    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains(&format!("{name} does not match its SHA-256 in SHA256SUMS; nothing was changed")));
    assert_eq!(sandbox.snapshot(), before);
    assert!(sandbox.systemctl_calls().is_empty(), "{:?}", sandbox.systemctl_calls());
    assert!(sandbox.scratch_dirs().is_empty(), "{:?}", sandbox.scratch_dirs());
}

#[test]
fn a_version_downgrade_below_the_first_updatable_release_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish("0.0.1");
    let (_, stderr) = expect(&sandbox.update(&["--version", "v0.0.1"]), 1);
    assert_eq!(
        stderr,
        "drawbar: drawbar update installs v0.7.0 or later; run deploy/install.sh --version v0.0.1 for v0.0.1\n"
    );
    assert!(sandbox.releases.requests().is_empty(), "{:?}", sandbox.releases.requests());
}

#[test]
fn a_named_version_installs_the_release_it_names() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish("98.0.0");
    sandbox.publish(NEWER);
    let (stdout, _) = expect(&sandbox.update(&["--version", "v98.0.0"]), 0);
    assert!(stdout.contains(&format!("drawbar: updated {VERSION} -> 98.0.0")), "{stdout}");
    assert!(!sandbox.releases.requests().iter().any(|r| r.contains("/latest")), "{:?}", sandbox.releases.requests());
    assert!(!sandbox.root.join("cache/drawbar/releases.json").exists(), "--version wrote the cache");
}

#[test]
fn a_binary_reporting_another_version_is_never_installed() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.releases.release(NEWER, &[&host_target()], Path::new(DRAWBAR));
    sandbox.releases.set_latest(&format!("v{NEWER}"));
    let before = sandbox.snapshot();
    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains(&format!("does not run here as drawbar {NEWER} (it printed \"drawbar {VERSION}\"")));
    assert!(stderr.contains("nothing was changed"), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn only_the_installed_copy_updates() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    let out = sandbox.command(DRAWBAR).arg("update").output().unwrap();
    let (_, stderr) = expect(&out, 1);
    assert!(stderr.contains(&format!("not the installed copy {}", sandbox.installed().display())), "{stderr}");
    assert!(stderr.contains("run `drawbar install` from this build"), "{stderr}");
    assert!(sandbox.releases.requests().is_empty(), "{:?}", sandbox.releases.requests());
    expect(&sandbox.command(DRAWBAR).args(["update", "--check"]).output().unwrap(), 10);
}

#[test]
fn an_unwritable_install_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    let bin = sandbox.home(".local/bin");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o555)).unwrap();
    let out = sandbox.update(&[]);
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    if rustix::process::geteuid().is_root() {
        return;
    }
    let (_, stderr) = expect(&out, 1);
    assert!(stderr.contains(&format!("{} is not writable", bin.display())), "{stderr}");
    assert!(sandbox.releases.requests().is_empty(), "{:?}", sandbox.releases.requests());
}

#[test]
fn a_second_update_is_refused_while_one_holds_the_lock() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    let lock = sandbox.home(".local/opt/drawbar/update.lock");
    let file = fs::File::create(&lock).unwrap();
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains("another drawbar update is running"), "{stderr}");
    assert!(sandbox.releases.requests().is_empty(), "{:?}", sandbox.releases.requests());
    drop(file);
    expect(&sandbox.update(&[]), 0);
}

#[test]
fn an_interrupted_update_is_finished_offline() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--drawbard"]);
    fs::write(sandbox.pending(), format!("drawbar-update 1\nversion {VERSION}\ndrawbard active\n")).unwrap();

    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains(&format!("finishing the update to {VERSION}")), "{stdout}");
    assert!(stdout.contains(&format!("restarted {DRAWBARD}, which was running before the update")), "{stdout}");
    assert!(!sandbox.pending().exists());
    assert!(sandbox.releases.requests().is_empty(), "{:?}", sandbox.releases.requests());
    assert_eq!(
        sandbox.systemctl_calls(),
        [
            "--user daemon-reload".to_owned(),
            format!("--user try-restart {DRAWBARD}"),
            format!("--user is-active --quiet {DRAWBARD}"),
            format!("--user restart {DRAWBARD}"),
        ]
    );
}

#[test]
fn a_marker_for_another_version_is_dropped() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(VERSION);
    fs::write(sandbox.pending(), format!("drawbar-update 1\nversion {NEWER}\ndrawbard inactive\n")).unwrap();
    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains(&format!("removed the marker of an update to {NEWER}")), "{stdout}");
    assert!(stdout.ends_with(&format!("up to date ({VERSION})\n")), "{stdout}");
    assert!(!sandbox.pending().exists());
}

#[test]
fn an_install_refused_before_the_swap_changes_nothing() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--timers"]);
    sandbox.publish(NEWER);
    sandbox.flag("fail-show-environment");
    let before = sandbox.snapshot();
    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains("before it replaced anything; nothing was changed"), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);
    assert!(!sandbox.pending().exists());
}

#[test]
fn drawbard_with_drop_ins_is_left_running() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--drawbard"]);
    sandbox.flag(&format!("dropin-{DRAWBARD}"));
    sandbox.publish(NEWER);
    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(
        stdout.contains(&format!("left {DRAWBARD} running as it is; check that `systemctl --user cat")),
        "{stdout}"
    );
    assert!(!sandbox.systemctl_calls().iter().any(|c| c.contains("restart")), "{:?}", sandbox.systemctl_calls());
}

#[test]
fn a_signed_in_gh_must_verify_the_attestation() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    let log = sandbox.root.join("gh.log");
    let gh = |verify: u8| {
        format!(
            "echo \"GH_HOST=$GH_HOST $*\" >> '{}'\ncase \"$1 $2\" in\n  '--version ') echo 'gh version 2.63.0 (2024-11-27)';;\n  \
             'auth token') echo gho_s3cret;;\n  'attestation verify') exit {verify};;\nesac\n",
            log.display()
        )
    };
    sandbox.gh(&gh(1));
    let before = sandbox.snapshot();
    let (stdout, stderr) = expect(&sandbox.with_gh(&[]), 1);
    assert!(stderr.contains("`gh attestation verify` rejected"), "{stderr}");
    assert!(!stdout.contains("gho_s3cret") && !stderr.contains("gho_s3cret"));
    assert_eq!(sandbox.snapshot(), before);
    let calls = fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains(" -R OttoOps/drawbar\n") && calls.contains("GH_HOST=github.com attestation verify"),
        "{calls}"
    );
    assert!(
        !calls.contains("attestation verify --hostname") && !calls.contains("OttoOps/drawbar --hostname"),
        "{calls}"
    );

    sandbox.gh(&gh(0));
    let (stdout, _) = expect(&sandbox.with_gh(&[]), 0);
    assert!(stdout.contains("verified the build attestation with gh"), "{stdout}");
}

#[test]
fn gh_signed_out_skips_the_check_and_anything_else_stops() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    let gh = |config: &str| {
        format!(
            "case \"$1 $2\" in\n  '--version ') echo 'gh version 2.49.0 (2024-04-30)';;\n  'auth token') exit 1;;\n  \
             'config get') {config};;\n  *) exit 3;;\nesac\n"
        )
    };
    sandbox.gh(&gh("echo 'could not find key \"user\"' >&2; exit 1"));
    let before = sandbox.snapshot();
    let (_, stderr) = expect(
        &sandbox
            .command(sandbox.installed())
            .env("DRAWBAR_GH", sandbox.root.join("gh"))
            .env("GH_TOKEN", "x")
            .args(["update"])
            .output()
            .unwrap(),
        1,
    );
    assert!(stderr.contains("gh has a github.com account but cannot give its token"), "{stderr}");
    sandbox.gh(&gh("echo octocat"));
    let (_, stderr) = expect(&sandbox.with_gh(&[]), 1);
    assert!(stderr.contains("run `gh auth logout --hostname github.com`"), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);

    sandbox.gh(&gh("echo 'could not find key \"user\"' >&2; exit 1"));
    let (stdout, _) = expect(&sandbox.with_gh(&[]), 0);
    assert!(stdout.contains("gh is not signed in to github.com, so the build attestation was not checked"), "{stdout}");
}

#[test]
fn an_old_gh_stops_the_update() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    sandbox.gh("echo 'gh version 2.48.0 (2024-04-17)'\n");
    let (_, stderr) = expect(&sandbox.with_gh(&[]), 1);
    assert!(stderr.contains("gh is older than 2.49"), "{stderr}");
}

#[test]
fn a_signal_during_the_download_stops_the_update_and_cleans_up() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    sandbox.publish(NEWER);
    sandbox.releases.stall(&format!("/download/v{NEWER}/drawbar-{NEWER}-{}.tar.gz", host_target()));
    let before = sandbox.snapshot();
    let child =
        sandbox.command(sandbox.installed()).arg("update").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while sandbox.downloads().is_empty() {
        assert!(Instant::now() < deadline, "the download never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!sandbox.scratch_dirs().is_empty());
    let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.signal(), Some(libc::SIGTERM), "{:?}", out.status);
    assert!(sandbox.scratch_dirs().is_empty(), "{:?}", sandbox.scratch_dirs());
    assert_eq!(sandbox.snapshot(), before);
    assert!(!sandbox.pending().exists());
}

#[test]
fn a_failed_reload_during_a_unit_refresh_is_finished_by_the_next_update() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--timers"]);
    fs::write(sandbox.home(UNIT_DIR).join(MAINTENANCE), embedded(MAINTENANCE).replace(" --check-updates", "")).unwrap();
    sandbox.publish(VERSION);
    sandbox.flag("fail-daemon-reload");
    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains("run `drawbar update` again to finish it"), "{stderr}");
    assert!(sandbox.pending().exists());

    sandbox.unflag("fail-daemon-reload");
    let _ = fs::remove_file(sandbox.root.join("systemctl.log"));
    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains(&format!("finished the update to {VERSION}")), "{stdout}");
    assert_eq!(sandbox.systemctl_calls(), ["--user daemon-reload"]);
    assert!(!sandbox.pending().exists());
}

#[test]
fn a_resume_never_starts_a_drawbard_unit_drawbar_did_not_write() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
    fs::write(sandbox.home(UNIT_DIR).join(DRAWBARD), "[Service]\nExecStart=/bin/true\n").unwrap();
    fs::write(sandbox.pending(), format!("drawbar-update 1\nversion {VERSION}\ndrawbard active\n")).unwrap();
    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains(&format!("finished the update to {VERSION}")), "{stdout}");
    assert!(!sandbox.systemctl_calls().iter().any(|c| c.contains("restart")), "{:?}", sandbox.systemctl_calls());
}

#[test]
fn a_resume_needs_no_valid_release_host() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    fs::write(sandbox.pending(), format!("drawbar-update 1\nversion {VERSION}\ndrawbard inactive\n")).unwrap();
    let out = sandbox
        .command(sandbox.installed())
        .env("DRAWBAR_RELEASES_URL", "http://example.com/releases")
        .arg("update")
        .output()
        .unwrap();
    let (stdout, _) = expect(&out, 0);
    assert!(stdout.contains(&format!("finished the update to {VERSION}")), "{stdout}");
}

#[test]
fn an_unknown_drawbard_state_stops_the_update_before_the_swap() {
    let sandbox = Sandbox::new();
    sandbox.install(&["--drawbard"]);
    sandbox.publish(NEWER);
    sandbox.flag("fail-is-active");
    let before = sandbox.snapshot();
    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains(&format!("cannot tell whether {DRAWBARD} is running")), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);
}

#[cfg(target_os = "linux")]
fn versions() -> (String, String) {
    let with_major = |digit: char| format!("{digit}{}", &VERSION[1..]);
    (with_major('9'), with_major('8'))
}

#[cfg(target_os = "linux")]
#[test]
fn a_version_downgrade_installs_the_older_release() {
    let sandbox = Sandbox::new();
    let (high, low) = versions();
    sandbox.install_from(&rebuilt(&sandbox.root, Path::new(DRAWBAR), &high), &["--timers"]);
    let older = rebuilt(&sandbox.root, Path::new(DRAWBAR), &low);
    sandbox.releases.release(&low, &[&host_target()], &older);
    sandbox.releases.release(&high, &[&host_target()], &rebuilt(&sandbox.root, Path::new(DRAWBAR), &high));
    sandbox.releases.set_latest(&format!("v{high}"));
    assert_eq!(sandbox.installed_version(), format!("drawbar {high}\n"));

    let (stdout, _) = expect(&sandbox.update(&["--version", &format!("v{low}")]), 0);
    assert!(stdout.contains(&format!("drawbar: updated {high} -> {low}")), "{stdout}");
    assert_eq!(sandbox.installed_version(), format!("drawbar {low}\n"));
    assert_eq!(sandbox.systemctl_calls(), ["--user daemon-reload"]);
    assert!(!sandbox.pending().exists());

    let (stdout, _) = expect(&sandbox.update(&["--check"]), 10);
    assert!(stdout.contains(&format!("{low} -> {high} available")), "{stdout}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_failure_after_the_swap_is_finished_offline_from_the_marker_it_wrote() {
    let sandbox = Sandbox::new();
    let (high, low) = versions();
    sandbox.install_from(&rebuilt(&sandbox.root, Path::new(DRAWBAR), &low), &["--timers"]);
    sandbox.releases.release(&high, &[&host_target()], &rebuilt(&sandbox.root, Path::new(DRAWBAR), &high));
    sandbox.releases.set_latest(&format!("v{high}"));
    sandbox.flag("fail-daemon-reload");

    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains(&format!("drawbar {high} is installed, but its install stopped")), "{stderr}");
    assert!(stderr.contains("run `drawbar update` to finish it"), "{stderr}");
    assert_eq!(
        fs::read_to_string(sandbox.pending()).unwrap(),
        format!("drawbar-update 1\nversion {high}\ndrawbard inactive\n")
    );
    assert_eq!(sandbox.installed_version(), format!("drawbar {high}\n"));

    sandbox.unflag("fail-daemon-reload");
    let _ = fs::remove_file(sandbox.root.join("systemctl.log"));
    let requests = sandbox.releases.requests().len();
    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains(&format!("finished the update to {high}")), "{stdout}");
    assert_eq!(sandbox.systemctl_calls(), ["--user daemon-reload"]);
    assert!(!sandbox.pending().exists());
    assert_eq!(sandbox.releases.requests().len(), requests);
}

#[test]
fn update_cannot_silently_drop_boat_only_routing() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    fs::write(sandbox.home(".local/opt/drawbar/boat-only"), "").unwrap();
    let old = sandbox.root.join("drawbar-old");
    script(
        &old,
        &format!(
            "case \"$1\" in --version) echo 'drawbar {NEWER}' ;; install) echo 'drawbar install [--refresh-units] ~/.local/bin/cargo ~/.local/bin/boat' ;; esac\n"
        ),
    );
    sandbox.releases.release(NEWER, &[&host_target()], &old);
    sandbox.releases.set_latest(&format!("v{NEWER}"));
    let before = sandbox.snapshot();
    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains("cannot preserve Boat-only agent routing"), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn a_release_that_cannot_be_the_boat_shim_is_refused_while_the_shim_is_installed() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    std::os::unix::fs::symlink(sandbox.installed(), sandbox.home(".local/bin/boat")).unwrap();
    let old = sandbox.root.join("drawbar-old");
    script(
        &old,
        &format!(
            "case \"$1\" in --version) echo 'drawbar {NEWER}' ;; install) echo 'drawbar install [--refresh-units] ~/.local/bin/cargo' ;; \
             esac\n"
        ),
    );
    sandbox.releases.release(NEWER, &[&host_target()], &old);
    sandbox.releases.set_latest(&format!("v{NEWER}"));
    let before = sandbox.snapshot();

    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains(&format!("drawbar {NEWER} cannot run as the boat shim")), "{stderr}");
    assert!(stderr.contains("set pool.enabled = false"), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);
}

#[cfg(target_os = "linux")]
#[test]
fn update_preserves_foreign_boat_shim_and_units_while_doctor_reports_the_conflict() {
    let sandbox = Sandbox::new();
    // Isolated PATH with only the tools update needs (no host /usr/local/bin or /usr/bin), so a
    // host `boat` cannot interfere with off-PATH fallback discovery.
    let sys_bin = sandbox.root.join("sys-bin");
    fs::create_dir_all(&sys_bin).unwrap();
    for tool in ["curl", "tar", "gzip", "cat"] {
        if let Some(real) =
            [format!("/usr/bin/{tool}"), format!("/bin/{tool}")].into_iter().find(|p| Path::new(p).exists())
        {
            std::os::unix::fs::symlink(real, sys_bin.join(tool)).unwrap();
        }
    }
    let isolated_path = format!("{}:{}", sandbox.home(".local/bin").display(), sys_bin.display());

    let out = sandbox.command(DRAWBAR).env("PATH", &isolated_path).arg("install").output().unwrap();
    assert!(out.status.success(), "install: {}", text(&out.stderr));
    let _ = fs::remove_file(sandbox.root.join("systemctl.log"));

    fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
    fs::write(sandbox.home(".config/drawbar/config.toml"), "[lane]\nenabled = false\n").unwrap();

    // Off-PATH real boat CLI, foreign shim in ~/.local/bin/boat, and a foreign reaper unit.
    let ascii_boat = sandbox.home(".ascii/bin/boat");
    fs::create_dir_all(ascii_boat.parent().unwrap()).unwrap();
    script(&ascii_boat, "exit 0\n");
    let legacy = sandbox.root.join("legacy-pool/boat");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    script(&legacy, "echo legacy\n");
    std::os::unix::fs::symlink(&legacy, sandbox.home(".local/bin/boat")).unwrap();
    fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
    let foreign_unit = sandbox.home(UNIT_DIR).join("legacy-boat-pool.timer");
    let foreign_body = "[Unit]\nDescription=legacy pool reaper\n";
    fs::write(&foreign_unit, foreign_body).unwrap();

    let old_copy = fs::metadata(sandbox.installed()).unwrap().ino();
    sandbox.publish(NEWER);

    let out = sandbox.command(sandbox.installed()).env("PATH", &isolated_path).arg("update").output().unwrap();
    let (stdout, stderr) = expect(&out, 1);
    assert_ne!(fs::metadata(sandbox.installed()).unwrap().ino(), old_copy, "the binary was not updated");
    assert_eq!(fs::read_link(sandbox.home(".local/bin/boat")).unwrap(), legacy);
    assert_eq!(fs::read_to_string(&foreign_unit).unwrap(), foreign_body);
    assert!(sandbox.home(".local/opt/drawbar/real-boat").symlink_metadata().is_err());
    assert!(sandbox.home(UNIT_DIR).join("drawbar-pool-reap.timer").symlink_metadata().is_err());
    assert!(!sandbox.systemctl_calls().iter().any(|c| c.contains("legacy-boat-pool")));
    assert!(stdout.contains("fail  pool.shim:") && stdout.contains(".ascii/bin/boat"), "{stdout}");
    assert!(stdout.contains("drawbar install --force") && stdout.contains("pool.enabled = false"), "{stdout}");
    assert!(stderr.contains("doctor reports"), "{stderr}");

    // Disabling the pool retains the foreign shim and unit and lets update finish cleanly.
    fs::write(sandbox.home(".config/drawbar/config.toml"), "[lane]\nenabled = false\n[pool]\nenabled = false\n")
        .unwrap();
    sandbox.publish("99.1.0");
    let out = sandbox.command(sandbox.installed()).env("PATH", &isolated_path).arg("update").output().unwrap();
    let (stdout, stderr) = expect(&out, 0);
    assert!(stdout.contains("ok    pool.shim: pool.enabled is false"), "{stdout}");
    assert!(!stderr.contains("doctor reports"), "{stderr}");
    assert_eq!(fs::read_link(sandbox.home(".local/bin/boat")).unwrap(), legacy);
    assert_eq!(fs::read_to_string(&foreign_unit).unwrap(), foreign_body);
}

#[cfg(target_os = "linux")]
#[test]
fn a_release_that_cannot_be_the_cargo_lane_is_refused_while_the_lane_is_installed() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    assert_eq!(fs::read_link(sandbox.home(".local/bin/cargo")).unwrap(), sandbox.installed());
    let old = sandbox.root.join("drawbar-old");
    script(
        &old,
        &format!(
            "case \"$1\" in --version) echo 'drawbar {NEWER}' ;; install) echo 'drawbar install [--refresh-units] ~/.local/bin/boat' ;; \
             esac\n"
        ),
    );
    sandbox.releases.release(NEWER, &[&host_target()], &old);
    sandbox.releases.set_latest(&format!("v{NEWER}"));
    let before = sandbox.snapshot();

    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    let cargo = sandbox.home(".local/bin/cargo");
    assert!(
        stderr.contains(&format!("drawbar {NEWER} cannot run as the cargo lane that {}", cargo.display())),
        "{stderr}"
    );
    assert!(stderr.contains("set enabled = false under [lane]"), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);
}

#[cfg(target_os = "linux")]
#[test]
fn a_release_that_cannot_put_back_links_taken_from_install_sh_is_refused() {
    let sandbox = Sandbox::new();
    let legacy = sandbox.home(drawbar::install::LEGACY_DIR);
    fs::create_dir_all(legacy.join("bin")).unwrap();
    fs::write(legacy.join(drawbar::install::LEGACY_MARKER), "dirty=0\n").unwrap();
    fs::create_dir_all(sandbox.home(".local/bin")).unwrap();
    for name in ["cargo", "cargo-lane", "boat-cargo", "mutants-remote"] {
        script(&legacy.join("bin").join(name), "echo install.sh\n");
        std::os::unix::fs::symlink(legacy.join("bin").join(name), sandbox.home(&format!(".local/bin/{name}"))).unwrap();
    }
    sandbox.install(&[]);
    assert_eq!(fs::read_link(sandbox.home(".local/bin/cargo")).unwrap(), sandbox.installed());
    assert!(sandbox.home(".local/opt/drawbar/displaced/units").symlink_metadata().is_err());

    let older = sandbox.root.join("drawbar-older");
    script(
        &older,
        "case \"$1\" in --version) echo 'drawbar 99.2.0' ;; install) echo 'drawbar install [--refresh-units] \
         ~/.local/bin/cargo ~/.local/bin/boat' ;; esac\n",
    );
    sandbox.releases.release("99.2.0", &[&host_target()], &older);
    sandbox.releases.set_latest("v99.2.0");
    let before = sandbox.snapshot();
    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains("drawbar 99.2.0 cannot put back the cargo lane drawbar took over"), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);
}

#[cfg(target_os = "linux")]
#[test]
fn a_unit_an_install_that_stopped_set_aside_does_not_hold_back_a_release() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    let aside = sandbox.home(".local/opt/drawbar/displaced/units/cargo-lane.slice");
    fs::create_dir_all(aside.parent().unwrap()).unwrap();
    fs::hard_link(sandbox.home(UNIT_DIR).join("cargo-lane.slice"), &aside).unwrap();

    let older = sandbox.root.join("drawbar-older");
    script(
        &older,
        "case \"$1\" in --version) echo 'drawbar 99.2.0' ;; install) echo 'drawbar install [--refresh-units] \
         ~/.local/bin/cargo ~/.local/bin/boat' ;; esac\n",
    );
    sandbox.releases.release("99.2.0", &[&host_target()], &older);
    sandbox.releases.set_latest("v99.2.0");
    let (_, stderr) = expect(&sandbox.update(&[]), 0);
    assert!(!stderr.contains("cannot put back"), "{stderr}");
}

#[cfg(target_os = "linux")]
#[test]
fn an_update_to_the_running_release_refreshes_a_stale_lane_unit() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    let slice = sandbox.home(UNIT_DIR).join("cargo-lane.slice");
    let fresh = fs::read_to_string(&slice).unwrap();
    fs::write(&slice, format!("{fresh}CPUWeight=1\n")).unwrap();
    sandbox.publish(VERSION);

    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains("cargo-lane.slice differ from this drawbar's"), "{stdout}");
    assert_eq!(fs::read_to_string(&slice).unwrap(), fresh);
    assert!(sandbox.downloads().is_empty(), "{:?}", sandbox.downloads());
}

#[cfg(target_os = "linux")]
#[test]
fn a_version_older_than_the_lane_is_refused_while_the_lane_is_installed() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    let config = sandbox.home(".config/drawbar/config.toml");
    let (_, stderr) = expect(&sandbox.update(&["--version", "v0.28.0"]), 1);
    assert_eq!(
        stderr,
        format!(
            "drawbar: drawbar 0.28.0 cannot run as the cargo lane that {} is; set enabled = false under [lane] in {} \
             and run `drawbar install` first, nothing was changed\n",
            sandbox.home(".local/bin/cargo").display(),
            config.display()
        )
    );
    assert!(sandbox.releases.requests().is_empty(), "{:?}", sandbox.releases.requests());

    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[lane]\nenabled = false\n").unwrap();
    sandbox.install(&[]);
    assert!(sandbox.home(".local/bin/cargo").symlink_metadata().is_err());
    sandbox.publish("0.28.0");
    let (stdout, _) = expect(&sandbox.update(&["--version", "v0.28.0"]), 0);
    assert!(stdout.contains(&format!("drawbar: updated {VERSION} -> 0.28.0")), "{stdout}");
}

/// The first line `cargo-lane status` prints through the installed lane.
#[cfg(target_os = "linux")]
fn lane_release(sandbox: &Sandbox) -> String {
    let out = sandbox.command(sandbox.home(".local/bin/cargo-lane")).arg("status").output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    text(&out.stdout).lines().next().unwrap_or_default().to_owned()
}

#[cfg(target_os = "linux")]
#[test]
fn an_update_carries_the_lane_to_the_new_release() {
    let sandbox = Sandbox::new();
    let (high, _) = versions();
    sandbox.install(&[]);
    let lane = sandbox.home(".local/opt/drawbar/lane");
    assert!(lane_release(&sandbox).starts_with(&format!("release: drawbar {VERSION} ({}/{VERSION}-", lane.display())));
    sandbox.releases.release(&high, &[&host_target()], &rebuilt(&sandbox.root, Path::new(DRAWBAR), &high));
    sandbox.releases.set_latest(&format!("v{high}"));
    fs::remove_file(sandbox.home(".local/bin/browser-lane")).unwrap();

    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(stdout.contains(&format!("drawbar: wrote the cargo lane to {}/{high}-", lane.display())), "{stdout}");
    assert_eq!(sandbox.systemctl_calls(), Vec::<String>::new());
    for name in drawbar::lane::SCRIPTS {
        assert_eq!(fs::read_link(sandbox.home(&format!(".local/bin/{name}"))).unwrap(), sandbox.installed(), "{name}");
    }
    assert!(lane_release(&sandbox).starts_with(&format!("release: drawbar {high} ({}/{high}-", lane.display())));
    let dirs: Vec<String> =
        fs::read_dir(&lane).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(dirs.iter().all(|dir| dir.starts_with(&format!("{high}-"))), "{dirs:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn an_update_takes_over_a_lane_install_sh_installed() {
    let sandbox = Sandbox::new();
    let config = sandbox.home(".config/drawbar/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[lane]\nenabled = false\n").unwrap();
    sandbox.install(&[]);
    fs::remove_file(&config).unwrap();
    let legacy = sandbox.home(drawbar::install::LEGACY_DIR);
    fs::create_dir_all(legacy.join("bin")).unwrap();
    fs::write(legacy.join(drawbar::install::LEGACY_MARKER), "dirty=0\n").unwrap();
    for name in ["cargo", "cargo-lane", "boat-cargo", "mutants-remote"] {
        script(&legacy.join("bin").join(name), "echo install.sh\n");
        std::os::unix::fs::symlink(legacy.join("bin").join(name), sandbox.home(&format!(".local/bin/{name}"))).unwrap();
    }
    let units = sandbox.home(UNIT_DIR);
    fs::create_dir_all(units.join("cargo-lane.slice.d")).unwrap();
    fs::create_dir_all(legacy.join("systemd")).unwrap();
    for (name, template) in drawbar::install::LANE_UNITS {
        fs::write(legacy.join("systemd").join(name), template).unwrap();
        let unit = template.trim_end_matches('\n').replace("@PREFIX@", &legacy.display().to_string());
        fs::write(
            units.join(name),
            format!(
                "{}\n",
                unit.replace("@PATH@", "/opt/acme/bin:%h/.local/bin:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin")
            ),
        )
        .unwrap();
    }
    fs::write(units.join(drawbar::install::LANE_DROP_IN), "[Slice]\nCPUQuota=800%\n").unwrap();
    let old = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "local_slots=1\n").unwrap();
    sandbox.publish(NEWER);

    let (stdout, _) = expect(&sandbox.update(&[]), 0);
    assert!(
        stdout.contains(&format!(
            "drawbar: took over the cargo lane that contrib/cargo-lane/install.sh installed in {}",
            legacy.display()
        )),
        "{stdout}"
    );
    for name in ["cargo", "cargo-lane", "boat-cargo", "mutants-remote"] {
        assert_eq!(fs::read_link(sandbox.home(&format!(".local/bin/{name}"))).unwrap(), sandbox.installed(), "{name}");
    }
    assert_eq!(fs::read_to_string(&config).unwrap(), "[lane.cargo]\nlocal_slots = 1\n");
    assert!(old.with_file_name("config.moved-to-drawbar").is_file());
    assert!(legacy.join("bin/cargo").is_file());
    assert!(lane_release(&sandbox).starts_with(&format!("release: drawbar {VERSION} (")));

    let older = sandbox.root.join("drawbar-older");
    script(
        &older,
        "case \"$1\" in --version) echo 'drawbar 99.2.0' ;; install) echo 'drawbar install [--refresh-units] \
         ~/.local/bin/cargo ~/.local/bin/boat' ;; esac\n",
    );
    sandbox.releases.release("99.2.0", &[&host_target()], &older);
    sandbox.releases.set_latest("v99.2.0");
    let before = sandbox.snapshot();
    let (_, stderr) = expect(&sandbox.update(&[]), 1);
    assert!(stderr.contains("drawbar 99.2.0 cannot put back the cargo lane drawbar took over"), "{stderr}");
    assert_eq!(sandbox.snapshot(), before);

    let out = sandbox.command(sandbox.installed()).arg("uninstall").output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(fs::read_link(sandbox.home(".local/bin/cargo")).unwrap(), legacy.join("bin/cargo"));
    let (_, slice) = drawbar::install::LANE_UNITS[0];
    assert_eq!(fs::read_to_string(units.join("cargo-lane.slice")).unwrap(), slice);
    assert_eq!(fs::read_to_string(&old).unwrap(), "local_slots=1\n");
}

fn result_json(output: &Output, code: i32) -> serde_json::Value {
    let (stdout, stderr) = expect(output, code);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}\n{stderr}"));
    assert_eq!(value["schema"], 1);
    value
}

impl Sandbox {
    fn preview(&self) -> serde_json::Value {
        let output = self.command(DRAWBAR).args(["install", "--plan", "--json"]).output().unwrap();
        result_json(&output, 0)
    }

    fn approved(&self, plan: &serde_json::Value) -> Output {
        self.command(DRAWBAR)
            .args(["install", "--apply-plan", plan["id"].as_str().unwrap(), "--json"])
            .output()
            .unwrap()
    }

    #[cfg(target_os = "linux")]
    fn signed_release(&self) {
        let binary = rebuilt(&self.root, Path::new(DRAWBAR), NEWER);
        self.releases.release(NEWER, &[&host_target()], &binary);
        self.gh(r#"case "$1 $2" in
  '--version ') echo 'gh version 2.76.0';;
  'auth token') echo fixture;;
  'attestation verify') case "$*" in
    *"--source-ref refs/tags/v99.0.0 --signer-workflow OttoOps/drawbar/.github/workflows/release.yml") exit 0;;
    *) exit 1;;
  esac;;
  *) exit 1;;
esac
"#);
    }
}

const MANAGED: &[&str] = &["--version", NEWER, "--require-attestation", "--json"];

#[test]
fn managed_preview_is_read_only_and_apply_binds_the_configuration_and_binary() {
    let s = Sandbox::new();
    fs::write(s.home(".gitconfig"), "[user]\n  name = private-value\n").unwrap();
    let before = s.snapshot();
    let plan = s.preview();
    assert_eq!(plan["operation"], "install");
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["id"].as_str().unwrap().len(), 64);
    assert!(plan["installedSha256"].is_null());
    assert!(!plan.to_string().contains("private-value"));
    assert!(plan.to_string().contains("~/.local/bin/git"));
    assert!(plan.to_string().contains("init.defaultRefFormat"));
    #[cfg(target_os = "linux")]
    assert!(plan.to_string().contains("browser-lane"));
    assert_eq!(s.snapshot(), before);
    assert_eq!(plan, s.preview());
    fs::write(s.home(".gitconfig"), "[user]\n  name = changed\n").unwrap();
    let changed = s.snapshot();
    assert_eq!(result_json(&s.approved(&plan), 1)["status"], "blocked");
    assert_eq!(s.snapshot(), changed);
    let approved = s.preview();
    assert_ne!(approved["id"], plan["id"]);
    let applied = result_json(&s.approved(&approved), 0);
    assert_eq!(applied["id"], approved["id"]);
    assert_eq!(applied["status"], "installed");
    assert_eq!(fs::canonicalize(s.home(".local/bin/git")).unwrap(), s.installed());
    assert_eq!(drawbar::build_git::sha256_file(&s.installed()).unwrap(), applied["targetSha256"]);
    assert_eq!(result_json(&s.approved(&approved), 1)["status"], "blocked");
    expect(&s.command(s.installed()).arg("uninstall").output().unwrap(), 0);
    assert!(!s.installed().exists());
    assert_eq!(fs::read_to_string(s.home(".gitconfig")).unwrap(), "[user]\n  name = changed\n");
}

#[test]
fn managed_apply_creates_private_directories_even_with_a_group_writable_umask() {
    let s = Sandbox::new();
    let plan = s.preview();
    let result = s
        .command("/bin/sh")
        .args(["-c", r#"umask 002 && exec "$@""#, "test", DRAWBAR, "install", "--apply-plan"])
        .args([plan["id"].as_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(result_json(&result, 0)["status"], "installed");
    for name in [".local/opt", ".local/opt/drawbar", ".local/bin"] {
        assert_eq!(s.home(name).metadata().unwrap().mode() & 0o022, 0, "{name}");
    }
}

#[test]
fn managed_install_refuses_a_link_created_after_preview_and_all_takeover_flags() {
    let s = Sandbox::new();
    let plan = s.preview();
    fs::create_dir_all(s.home(".local/bin")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/false", s.home(".local/bin/git")).unwrap();
    let before = s.snapshot();
    assert_eq!(result_json(&s.approved(&plan), 1)["status"], "blocked");
    for arg in ["--force", "--adopt-legacy", "--drawbard", "--timers", "--prune-worktrees"] {
        expect(&s.command(DRAWBAR).args(["install", "--plan", "--json", arg]).output().unwrap(), 2);
    }
    assert_eq!(s.snapshot(), before);
}

#[test]
fn managed_update_fails_closed_before_the_swap() {
    let s = Sandbox::new();
    s.install(&[]);
    s.publish(NEWER);
    let before = s.snapshot();
    for out in [s.update(MANAGED), {
        s.gh("case \"$1 $2\" in '--version ') echo 'gh version 2.76.0';; *) exit 1;; esac");
        s.with_gh(MANAGED)
    }] {
        let report = result_json(&out, 1);
        assert_eq!(report["attestationVerified"], false);
        assert_eq!(report["installedVersion"], VERSION);
        assert_eq!(report["status"], "blocked");
        assert_eq!(s.snapshot(), before);
    }
    let missing = "0".repeat(64);
    let args = [MANAGED, &["--from-sha256", &missing]].concat();
    let out = s.with_gh(&args);
    assert_eq!(result_json(&out, 1)["status"], "blocked");
    assert!(text(&out.stderr).contains("changed since approval"));
    assert_eq!(s.snapshot(), before);
}

#[cfg(target_os = "linux")]
#[test]
fn managed_update_installs_the_approved_release_with_doctor_and_preserves_policy() {
    let s = Sandbox::new();
    fs::create_dir_all(s.home(".config/drawbar")).unwrap();
    let config = "[lane]\nenabled = false\n[pool]\nenabled = false\n";
    fs::write(s.home(".config/drawbar/config.toml"), config).unwrap();
    s.install(&[]);
    s.signed_release();
    let sha = drawbar::build_git::sha256_file(&s.installed()).unwrap();
    let args = [MANAGED, &["--from-sha256", &sha]].concat();
    let report = result_json(&s.with_gh(&args), 0);
    assert_eq!(report["status"], "installed");
    assert_eq!(report["attestationVerified"], true);
    assert_eq!(report["installedVersion"], NEWER);
    assert_eq!(s.installed_version(), format!("drawbar {NEWER}\n"));
    assert!(!s.home(".local/bin/cargo").is_symlink() && !s.home(".local/bin/boat").is_symlink());
    assert_eq!(fs::read_to_string(s.home(".config/drawbar/config.toml")).unwrap(), config);
    assert_eq!(result_json(&s.with_gh(MANAGED), 0)["status"], "unchanged");
}

#[cfg(target_os = "linux")]
#[test]
fn managed_update_reports_an_interrupted_refresh_and_finishes_offline() {
    let s = Sandbox::new();
    s.install(&["--timers"]);
    s.signed_release();
    s.flag("fail-daemon-reload");
    let report = result_json(&s.with_gh(MANAGED), 1);
    assert_eq!(report["status"], "pending");
    assert_eq!(report["installedVersion"], NEWER);
    assert!(s.pending().exists());
    s.unflag("fail-daemon-reload");
    expect(&s.update(&[]), 0);
    assert!(!s.pending().exists());
    assert_eq!(s.installed_version(), format!("drawbar {NEWER}\n"));
}

#[test]
fn managed_capabilities_are_read_only() {
    let s = Sandbox::new();
    let state = s.snapshot();
    let out = s.command(DRAWBAR).args(["components", "--json"]).output().unwrap();
    let report = result_json(&out, 0);
    assert_eq!(report["version"], VERSION);
    assert!(report["capabilities"].as_array().unwrap().contains(&serde_json::json!("strict-update")));
    assert_eq!(s.snapshot(), state);
    assert!(s.downloads().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn managed_update_keeps_a_distinct_post_swap_doctor_failure() {
    let s = Sandbox::new();
    s.install(&[]);
    s.signed_release();
    let out = s
        .command(s.installed())
        .env("DRAWBAR_GH", s.root.join("gh"))
        .env("PATH", format!("/usr/bin:/bin:{}", s.home(".local/bin").display()))
        .arg("update")
        .args(MANAGED)
        .output()
        .unwrap();
    let report = result_json(&out, 1);
    assert_eq!(report["status"], "unhealthy");
    assert_eq!(report["installedVersion"], NEWER);
    assert_eq!(s.installed_version(), format!("drawbar {NEWER}\n"));
    assert!(!s.pending().exists());
    assert!(text(&out.stderr).contains("doctor reports"));
}
