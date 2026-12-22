#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const BLOCK: &str = "[init]\n\tdefaultRefFormat = files\n";
const UNIT_DIR: &str = ".config/systemd/user";
const ENABLE: &str = "--user enable --now drawbar-maintenance.timer drawbar-gc-daemons.timer";
const DISABLE: &str = "--user disable --now drawbar-maintenance.timer drawbar-gc-daemons.timer";
const PRUNE_ENABLE: &str = "--user enable --now drawbar-worktree-prune.timer";
const PRUNE_FILES: [&str; 2] = ["drawbar-worktree-prune.service", "drawbar-worktree-prune.timer"];
const CONFIG: &str = ".config/drawbar/config.toml";
const LANE_FILES: [&str; 5] = [
    "cargo-lane-golden.service",
    "cargo-lane-golden.timer",
    "cargo-lane-sccache.service",
    "cargo-lane.slice",
    "cargo-lane.slice.d",
];
#[cfg(target_os = "linux")]
const LANE_STOP: [&str; 3] = [
    "--user disable --now cargo-lane-golden.timer",
    "--user stop cargo-lane-golden.service cargo-lane-sccache.service",
    "--user daemon-reload",
];
const LANE_OFF: &str = "[lane]\nenabled = false\n";
/// The cargo-lane pool reaper's units as earlier releases shipped them, which install now retires.
#[cfg(target_os = "linux")]
const OLD_POOL_UNITS: [(&str, &str); 2] = [
    (
        "cargo-lane-pool.service",
        "[Unit]\nDescription=Stop idle cargo-lane pool sandboxes and retire old ones\nAfter=network-online.target\n\n\
         [Service]\nType=oneshot\nEnvironment=\"PATH=@PATH@\"\nExecStart=\"@PREFIX@/bin/cargo-lane\" pool reap\n\
         TimeoutStartSec=15min\n",
    ),
    (
        "cargo-lane-pool.timer",
        "[Unit]\nDescription=Run the cargo-lane pool reaper every minute\n\n[Timer]\nOnCalendar=minutely\n\
         AccuracySec=5s\n\n[Install]\nWantedBy=timers.target\n",
    ),
];

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Dir,
    File(Vec<u8>, u32),
    Link(PathBuf),
}

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    /// A sandbox whose config switches the cargo lane off, so install and uninstall touch only git's
    /// part, as they did before the lane.
    fn new() -> Self {
        let sandbox = Self::with_lane();
        fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
        fs::write(sandbox.home(CONFIG), LANE_OFF).unwrap();
        sandbox
    }

    /// A sandbox with no config file, so install puts the cargo lane in place.
    fn with_lane() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-in-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        let systemctl = root.join("systemctl");
        let script = format!(
            r#"#!/bin/sh
echo "$*" >> '{log}'
if [ -e '{root}/fail-'"$2" ]; then
  [ -e '{root}/stderr' ] && cat '{root}/stderr' >&2
  exit 1
fi
if [ "$2" = show ] && [ ! -e '{root}/silent-show' ]; then
  units=
  for arg; do
    if [ -n "$units" ]; then
      fragment=
      [ -e '{root}/fragment-'"$arg" ] && fragment=$(cat '{root}/fragment-'"$arg")
      printf 'Id=%s
FragmentPath=%s
DropInPaths=

' "$arg" "$fragment"
      [ -e '{root}/need-reload' ] && printf 'NeedDaemonReload=yes\n\n'
    fi
    [ "$arg" = -- ] && units=1
  done
fi
exit 0
"#,
            log = root.join("systemctl.log").display(),
            root = root.display(),
        );
        fs::write(&systemctl, script).unwrap();
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755)).unwrap();
        Self { root }
    }

    /// The `systemctl` calls, leaving out the `show` calls that ask which unit file systemd loads.
    fn systemctl_calls(&self) -> Vec<String> {
        self.all_systemctl_calls().into_iter().filter(|call| !call.starts_with("--user show -p")).collect()
    }

    fn all_systemctl_calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.join("systemctl.log")).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }

    /// Makes systemd load `unit` from `path`, as when a file in a directory ahead of drawbar's
    /// unit directory, such as `~/.config/systemd/user.control`, defines it.
    fn shadow(&self, unit: &str, path: &str) {
        fs::write(self.root.join(format!("fragment-{unit}")), path).unwrap();
    }

    fn fail_systemctl(&self, verb: &str, fail: bool) {
        let flag = self.root.join(format!("fail-{verb}"));
        if fail {
            fs::write(flag, "").unwrap();
        } else {
            fs::remove_file(flag).unwrap();
        }
    }

    fn unit_files(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.home(UNIT_DIR)) else { return Vec::new() };
        let mut names: Vec<String> = entries.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn with_local_dirs() -> Self {
        let sandbox = Self::new();
        fs::create_dir_all(sandbox.home(".local/bin")).unwrap();
        fs::create_dir_all(sandbox.home(".local/opt")).unwrap();
        sandbox
    }

    fn home(&self, rel: &str) -> PathBuf {
        self.root.join("home").join(rel)
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.home(""))
            .env("XDG_CONFIG_HOME", self.home(".config"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("DRAWBAR_SYSTEMCTL", self.root.join("systemctl"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .stdin(Stdio::null());
        cmd
    }

    fn drawbar(&self, args: &[&str]) -> Output {
        self.command(DRAWBAR).args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.drawbar(args);
        assert!(out.status.success(), "{args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn refused(&self, args: &[&str]) -> String {
        let out = self.drawbar(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", String::from_utf8_lossy(&out.stdout));
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn git_config(&self, file: &str, args: &[&str]) -> Output {
        Command::new("/usr/bin/git")
            .env_clear()
            .arg("config")
            .arg("--file")
            .arg(self.home(file))
            .args(args)
            .output()
            .unwrap()
    }

    fn snapshot(&self) -> BTreeMap<PathBuf, Entry> {
        let mut out = BTreeMap::new();
        walk(&self.home(""), Path::new(""), &mut out);
        out
    }

    fn write_script(&self, rel: &str, body: &str) {
        let path = self.home(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
    }

    fn assert_installed(&self) {
        let binary = self.home(".local/opt/drawbar/drawbar");
        assert_eq!(fs::metadata(&binary).unwrap().permissions().mode() & 0o777, 0o755);
        for name in ["git", "drawbar"] {
            assert_eq!(fs::read_link(self.home(&format!(".local/bin/{name}"))).unwrap(), binary, "{name}");
        }
        let out = self.command(self.home(".local/bin/git")).arg("--version").output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("git version"), "{out:?}");
        let out = self.command(self.home(".local/bin/drawbar")).arg("--version").output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("drawbar "), "{out:?}");
    }

    fn lane_dir(&self) -> PathBuf {
        self.home(".local/opt/drawbar/lane").join(drawbar::lane::dir_name())
    }

    /// Checks that the cargo lane is installed, or that no part of it is.
    fn assert_lane(&self, on: bool) {
        let binary = self.home(".local/opt/drawbar/drawbar");
        for name in drawbar::lane::SCRIPTS {
            let link = fs::read_link(self.home(&format!(".local/bin/{name}"))).ok();
            assert_eq!(link, on.then(|| binary.clone()), "{name}");
        }
        assert_eq!(self.lane_dir().join("cargo-lane/bin/cargo").is_file(), on);
        let lane_units: Vec<String> =
            self.unit_files().into_iter().filter(|name| name.starts_with("cargo-lane")).collect();
        assert_eq!(lane_units, if on { LANE_FILES.map(str::to_owned).to_vec() } else { Vec::new() });
        assert_eq!(self.home(UNIT_DIR).join(drawbar::install::LANE_DROP_IN).is_file(), on);
    }

    /// Writes a `cargo` on `PATH` after `~/.local/bin` that prints its arguments, and returns a
    /// command that runs `program` with that `PATH`.
    #[cfg(target_os = "linux")]
    fn with_real_cargo(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let fake = self.root.join("fake");
        fs::create_dir_all(&fake).unwrap();
        fs::write(fake.join("cargo"), "#!/bin/sh\necho \"real cargo $*\"\n").unwrap();
        fs::set_permissions(fake.join("cargo"), fs::Permissions::from_mode(0o755)).unwrap();
        let mut cmd = self.command(program);
        cmd.env("PATH", format!("{}:{}:/usr/bin:/bin", self.home(".local/bin").display(), fake.display()));
        cmd
    }

    fn assert_no_dangling_links(&self) {
        for (path, entry) in self.snapshot() {
            if let Entry::Link(_) = entry {
                assert!(self.home("").join(&path).metadata().is_ok(), "dangling {}", path.display());
            }
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn walk(dir: &Path, rel: &Path, out: &mut BTreeMap<PathBuf, Entry>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let rel = rel.join(entry.file_name());
        let meta = path.symlink_metadata().unwrap();
        if meta.file_type().is_symlink() {
            out.insert(rel, Entry::Link(fs::read_link(&path).unwrap()));
        } else if meta.is_dir() {
            walk(&path, &rel, out);
            out.insert(rel, Entry::Dir);
        } else {
            out.insert(rel, Entry::File(fs::read(&path).unwrap(), meta.permissions().mode() & 0o7777));
        }
    }
}

#[test]
fn round_trip_restores_the_home_directory_byte_for_byte() {
    let sandbox = Sandbox::with_local_dirs();
    let original = "# acme settings\n[user]\n\tname = Acme Widgets";
    fs::write(sandbox.home(".gitconfig"), original).unwrap();
    fs::set_permissions(sandbox.home(".gitconfig"), fs::Permissions::from_mode(0o600)).unwrap();
    sandbox.write_script(".local/bin/widgets", "#!/bin/sh\n");
    let before = sandbox.snapshot();

    let out = sandbox.ok(&["install"]);
    assert!(out.contains("set init.defaultRefFormat=files"), "{out}");
    sandbox.assert_installed();
    assert_eq!(fs::read_to_string(sandbox.home(".gitconfig")).unwrap(), format!("{original}\n{BLOCK}"));
    assert_eq!(fs::metadata(sandbox.home(".gitconfig")).unwrap().permissions().mode() & 0o777, 0o600);
    let got = sandbox.git_config(".gitconfig", &["--get", "init.defaultRefFormat"]);
    assert_eq!(String::from_utf8_lossy(&got.stdout), "files\n");
    assert!(!fs::read_to_string(sandbox.home(".gitconfig")).unwrap().contains("useRelativePaths"));

    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn round_trip_in_an_empty_home_leaves_only_empty_directories() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    sandbox.assert_installed();
    sandbox.assert_lane(cfg!(target_os = "linux"));
    assert_eq!(fs::read_to_string(sandbox.home(".gitconfig")).unwrap(), BLOCK);

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("which install created"), "{out}");
    let left: Vec<_> = sandbox.snapshot().into_iter().collect();
    let mut want = vec![
        (PathBuf::from(".local"), Entry::Dir),
        (PathBuf::from(".local/bin"), Entry::Dir),
        (PathBuf::from(".local/opt"), Entry::Dir),
    ];
    if cfg!(target_os = "linux") {
        want.splice(
            0..0,
            [".config", ".config/systemd", ".config/systemd/user"].map(|d| (PathBuf::from(d), Entry::Dir)),
        );
    }
    assert_eq!(left, want);
}

#[test]
fn install_twice_then_uninstall_still_round_trips() {
    let sandbox = Sandbox::with_local_dirs();
    fs::write(sandbox.home(".gitconfig"), "[user]\n\tname = Acme\n").unwrap();
    let before = sandbox.snapshot();

    sandbox.ok(&["install"]);
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("already links to"), "{out}");
    assert!(out.contains("already drawbar's"), "{out}");
    assert_eq!(fs::read_to_string(sandbox.home(".gitconfig")).unwrap().matches("defaultRefFormat").count(), 1);
    sandbox.assert_installed();

    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn installed_copy_can_reinstall_and_uninstall_itself() {
    let sandbox = Sandbox::with_local_dirs();
    let before = sandbox.snapshot();
    sandbox.ok(&["install"]);
    let installed = sandbox.home(".local/bin/drawbar");
    let out = sandbox.command(&installed).arg("install").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    sandbox.assert_installed();
    let out = sandbox.command(&installed).arg("uninstall").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn refuses_a_foreign_git_without_force() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.write_script(".local/bin/git", "#!/bin/sh\nexec /usr/bin/git \"$@\"\n");
    let before = sandbox.snapshot();

    for args in [&["install"][..], &["install", "--adopt-legacy"]] {
        let err = sandbox.refused(args);
        assert!(err.contains("pass --force"), "{err}");
        assert!(err.contains("nothing was changed"), "{err}");
        assert_eq!(sandbox.snapshot(), before, "{args:?}");
    }

    let out = sandbox.ok(&["install", "--force"]);
    assert!(out.contains("moved the old one"), "{out}");
    sandbox.assert_installed();

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("put back"), "{out}");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn refuses_a_foreign_drawbar_link_without_force() {
    let sandbox = Sandbox::with_local_dirs();
    symlink("/opt/acme/drawbar", sandbox.home(".local/bin/drawbar")).unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install", "--adopt-legacy"]);
    assert!(err.contains("drawbar is not drawbar's; pass --force"), "{err}");
    assert_eq!(sandbox.snapshot(), before);

    sandbox.ok(&["install", "--force"]);
    sandbox.assert_installed();
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("its target is gone"), "{out}");
    assert!(sandbox.home(".local/bin/drawbar").symlink_metadata().is_err());
    sandbox.assert_no_dangling_links();
}

#[test]
fn refuses_a_directory_even_with_force() {
    let sandbox = Sandbox::with_local_dirs();
    fs::create_dir(sandbox.home(".local/bin/git")).unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install", "--force"]);
    assert!(err.contains("is a directory"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn adopt_legacy_replaces_the_agent_git_link_and_uninstall_restores_it() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.write_script(".local/opt/agent-git/git", "#!/bin/sh\nexec /usr/bin/git \"$@\"\n");
    symlink(sandbox.home(".local/opt/agent-git/git"), sandbox.home(".local/bin/git")).unwrap();
    let before = sandbox.snapshot();

    let err = sandbox.refused(&["install"]);
    assert!(err.contains("pass --adopt-legacy"), "{err}");
    assert_eq!(sandbox.snapshot(), before);

    sandbox.ok(&["install", "--adopt-legacy"]);
    sandbox.assert_installed();
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn adopt_legacy_accepts_a_relative_link() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.write_script(".local/opt/agent-git/git", "#!/bin/sh\n");
    symlink("../opt/agent-git/git", sandbox.home(".local/bin/git")).unwrap();
    let before = sandbox.snapshot();
    sandbox.ok(&["install", "--adopt-legacy"]);
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn adopt_legacy_resolves_a_relative_link_from_the_real_bin_directory() {
    let sandbox = Sandbox::new();
    sandbox.write_script(".local/opt/agent-git/git", "#!/bin/sh\n");
    sandbox.write_script("dotfiles/opt/agent-git/git", "#!/bin/sh\n");
    fs::create_dir_all(sandbox.home("dotfiles/bin")).unwrap();
    symlink("../dotfiles/bin", sandbox.home(".local/bin")).unwrap();
    symlink("../opt/agent-git/git", sandbox.home("dotfiles/bin/git")).unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install", "--adopt-legacy"]);
    assert!(err.contains("pass --force"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn uninstall_drops_a_replaced_link_whose_target_is_gone() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.write_script(".local/opt/agent-git/git", "#!/bin/sh\n");
    symlink(sandbox.home(".local/opt/agent-git/git"), sandbox.home(".local/bin/git")).unwrap();

    sandbox.ok(&["install", "--adopt-legacy"]);
    fs::remove_dir_all(sandbox.home(".local/opt/agent-git")).unwrap();
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("dropped the replaced"), "{out}");
    assert!(sandbox.home(".local/bin/git").symlink_metadata().is_err());
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
    sandbox.assert_no_dangling_links();
}

#[test]
fn uninstall_leaves_a_git_that_replaced_drawbars_link() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install"]);
    fs::remove_file(sandbox.home(".local/bin/git")).unwrap();
    sandbox.write_script(".local/bin/git", "#!/bin/sh\n");
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("left"), "{out}");
    assert_eq!(fs::read_to_string(sandbox.home(".local/bin/git")).unwrap(), "#!/bin/sh\n");
    assert!(sandbox.home(".local/bin/drawbar").symlink_metadata().is_err());
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
}

#[test]
fn a_value_the_user_set_is_left_alone() {
    for value in ["files", "reftable"] {
        let sandbox = Sandbox::with_local_dirs();
        fs::write(sandbox.home(".gitconfig"), format!("[init]\n\tdefaultRefFormat = {value}\n")).unwrap();
        let before = sandbox.snapshot();
        let out = sandbox.ok(&["install"]);
        assert!(!out.contains("set init.defaultRefFormat"), "{out}");
        assert!(sandbox.home(".local/opt/drawbar/gitconfig.marker").symlink_metadata().is_err());
        sandbox.ok(&["uninstall"]);
        assert_eq!(sandbox.snapshot(), before, "{value}");
    }
}

#[test]
fn a_value_set_through_an_include_is_left_alone() {
    let sandbox = Sandbox::with_local_dirs();
    fs::write(sandbox.home(".gitconfig.d"), "[init]\n\tdefaultRefFormat = files\n").unwrap();
    fs::write(sandbox.home(".gitconfig"), "[include]\n\tpath = ~/.gitconfig.d\n").unwrap();
    let before = sandbox.snapshot();
    sandbox.ok(&["install"]);
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn uninstall_unsets_an_edited_block_with_git() {
    let sandbox = Sandbox::with_local_dirs();
    fs::write(sandbox.home(".gitconfig"), "[user]\n\tname = Acme\n").unwrap();
    sandbox.ok(&["install"]);
    assert!(sandbox.git_config(".gitconfig", &["init.defaultBranch", "main"]).status.success());

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("with git config"), "{out}");
    assert!(!sandbox.git_config(".gitconfig", &["--get", "init.defaultRefFormat"]).status.success());
    let kept = sandbox.git_config(".gitconfig", &["--get", "init.defaultBranch"]);
    assert_eq!(String::from_utf8_lossy(&kept.stdout), "main\n");
}

#[test]
fn uninstall_keeps_its_marker_when_files_appears_twice() {
    let sandbox = Sandbox::with_local_dirs();
    fs::write(sandbox.home(".gitconfig"), "[user]\n\tname = Acme\n").unwrap();
    sandbox.ok(&["install"]);
    assert!(sandbox.git_config(".gitconfig", &["--add", "init.defaultRefFormat", "files"]).status.success());
    assert!(sandbox.git_config(".gitconfig", &["init.defaultBranch", "main"]).status.success());

    let err = sandbox.refused(&["uninstall"]);
    assert!(err.contains("likely more than once"), "{err}");
    assert!(sandbox.home(".local/opt/drawbar/gitconfig.marker").is_file());
}

#[test]
fn writes_the_xdg_config_when_only_it_exists() {
    let sandbox = Sandbox::with_local_dirs();
    fs::create_dir_all(sandbox.home(".config/git")).unwrap();
    fs::write(sandbox.home(".config/git/config"), "[user]\n\tname = Acme\n").unwrap();
    let before = sandbox.snapshot();
    sandbox.ok(&["install"]);
    assert!(sandbox.home(".gitconfig").symlink_metadata().is_err());
    assert!(fs::read_to_string(sandbox.home(".config/git/config")).unwrap().ends_with(BLOCK));
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn edits_the_target_of_a_symlinked_gitconfig() {
    let sandbox = Sandbox::with_local_dirs();
    fs::write(sandbox.home("dotfiles-gitconfig"), "[user]\n\tname = Acme\n").unwrap();
    symlink("dotfiles-gitconfig", sandbox.home(".gitconfig")).unwrap();
    let before = sandbox.snapshot();
    sandbox.ok(&["install"]);
    assert!(sandbox.home(".gitconfig").symlink_metadata().unwrap().file_type().is_symlink());
    assert!(fs::read_to_string(sandbox.home("dotfiles-gitconfig")).unwrap().ends_with(BLOCK));
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn uninstall_with_nothing_installed_succeeds() {
    let sandbox = Sandbox::with_local_dirs();
    let before = sandbox.snapshot();
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

/// The shim's registry of leased repositories, made private under a home only this user can change.
fn leased_registry(sandbox: &Sandbox) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let registry = sandbox.home(".local/state/drawbar/repositories");
    fs::create_dir_all(sandbox.home(".local/state")).unwrap();
    for dir in [sandbox.root.clone(), sandbox.home(""), sandbox.home(".local"), sandbox.home(".local/state")] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::DirBuilder::new().mode(0o700).recursive(true).create(&registry).unwrap();
    symlink("/srv/acme/gadgets/.git", registry.join("0123456789abcdef-1-2-3")).unwrap();
    registry
}

#[test]
fn uninstall_removes_the_leased_repositories_and_keeps_gits_maintenance_repo() {
    let sandbox = Sandbox::with_local_dirs();
    let registry = leased_registry(&sandbox);
    sandbox.ok(&["install"]);
    let added = sandbox.git_config(".gitconfig", &["--add", "maintenance.repo", "/srv/acme/widgets"]);
    assert!(added.status.success());

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains(&format!("drawbar: removed {}\n", registry.display())), "{out}");
    assert!(registry.symlink_metadata().is_err());
    assert!(registry.parent().unwrap().is_dir());
    let kept = sandbox.git_config(".gitconfig", &["--get-all", "maintenance.repo"]);
    assert_eq!(String::from_utf8_lossy(&kept.stdout), "/srv/acme/widgets\n");
}

#[test]
fn uninstall_keeps_a_leased_registry_that_holds_other_files() {
    let sandbox = Sandbox::with_local_dirs();
    let registry = leased_registry(&sandbox);
    fs::write(registry.join("notes"), "mine").unwrap();
    sandbox.ok(&["install"]);

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains(&format!("drawbar: kept {}: it still holds other entries\n", registry.display())), "{out}");
    let left: Vec<_> = fs::read_dir(&registry).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(left, ["notes"]);
}

#[test]
fn uninstall_leaves_a_leased_registry_other_users_could_change() {
    let sandbox = Sandbox::with_local_dirs();
    let registry = leased_registry(&sandbox);
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o777)).unwrap();
    sandbox.ok(&["install"]);

    let err = sandbox.refused(&["uninstall"]);
    assert!(err.contains("is not a directory only this user can open"), "{err}");
    assert_eq!(fs::read_dir(&registry).unwrap().count(), 1);
}

#[test]
fn bad_arguments_exit_two_and_help_exits_zero() {
    let sandbox = Sandbox::new();
    for args in [&["install", "--frobnicate"][..], &["uninstall", "--force"]] {
        assert_eq!(sandbox.drawbar(args).status.code(), Some(2), "{args:?}");
    }
    assert!(sandbox.ok(&["install", "--help"]).contains("--adopt-legacy"));
    assert!(sandbox.ok(&["install", "--help"]).contains("--timers"));
    assert!(sandbox.ok(&["install", "--help"]).contains("--drawbard"));
    assert!(sandbox.ok(&["install", "--help"]).contains("--prune-worktrees"));
    assert!(sandbox.ok(&["uninstall", "-h"]).starts_with("Usage: drawbar uninstall"));
    assert!(sandbox.home(".local").symlink_metadata().is_err());
}

#[test]
fn every_service_unit_raises_the_fd_limit_and_puts_the_shim_first_on_path() {
    let names: Vec<&str> = drawbar::install::UNITS.iter().map(|(name, _)| *name).collect();
    for timer in drawbar::install::TIMERS {
        assert!(names.contains(&timer), "{timer}");
        assert!(names.contains(&timer.replace(".timer", ".service").as_str()), "{timer}");
    }
    let prune: Vec<&str> = drawbar::install::PRUNE_UNITS.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        prune,
        [drawbar::install::PRUNE_TIMER.replace(".timer", ".service").as_str(), drawbar::install::PRUNE_TIMER]
    );
    for (name, unit) in drawbar::install::ALL_UNITS {
        assert!(unit.starts_with(drawbar::install::UNIT_HEADER), "{name}");
        let lines: Vec<&str> = unit.lines().collect();
        if name.ends_with(".service") {
            assert!(lines.contains(&"LimitNOFILE=1048576"), "{name}");
            let path = lines.iter().find_map(|l| l.strip_prefix("Environment=PATH=")).expect(name);
            assert_eq!(path.split(':').next(), Some("%h/.local/bin"), "{name}");
            let exec = lines.iter().find_map(|l| l.strip_prefix("ExecStart=")).expect(name);
            assert!(exec.starts_with("%h/.local/bin/drawbar "), "{name}");
        } else {
            assert!(lines.contains(&"WantedBy=timers.target"), "{name}");
            assert!(lines.contains(&"Persistent=true"), "{name}");
        }
    }
}

#[test]
fn the_drawbard_unit_runs_the_daemon_waits_for_it_to_listen_and_stops_it_without_killing_its_fetches() {
    let lines: Vec<&str> = drawbar::install::DRAWBARD_UNIT.lines().collect();
    for want in [
        "Type=notify",
        "ExecStart=%h/.local/bin/drawbar daemon",
        "Environment=XDG_RUNTIME_DIR=%t",
        "KillMode=mixed",
        "Restart=on-failure",
        "WantedBy=default.target",
    ] {
        assert!(lines.contains(&want), "{want}");
    }
    assert_eq!(drawbar::install::ALL_UNITS[4], (drawbar::install::DRAWBARD, drawbar::install::DRAWBARD_UNIT));
}

#[test]
fn the_prune_unit_runs_merged_prune_with_branches_and_no_override() {
    let service = drawbar::install::PRUNE_UNITS[0].1;
    let lines: Vec<&str> = service.lines().collect();
    let exec: Vec<&str> = lines.iter().filter_map(|l| l.strip_prefix("ExecStart=")).collect();
    assert_eq!(exec, ["%h/.local/bin/drawbar worktree prune --merged --branches --apply"]);
    for want in ["Type=oneshot", "Nice=10", "IOSchedulingClass=idle"] {
        assert!(lines.contains(&want), "{want}");
    }
    assert!(!service.contains("--allow"));
    let timer: Vec<&str> = drawbar::install::PRUNE_UNITS[1].1.lines().collect();
    assert!(timer.contains(&"OnCalendar=daily"), "{timer:?}");
}

/// Leaves what a stopped drawbard leaves: its private directory, its lock file, and with `socket`,
/// a socket nothing listens on.
fn leave_daemon_files(sandbox: &Sandbox, socket: bool) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let dir = sandbox.root.join("run/drawbar");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).unwrap();
    fs::write(dir.join("drawbard.lock"), "").unwrap();
    if socket {
        drop(std::os::unix::net::UnixListener::bind(dir.join("drawbard.sock")).unwrap());
    }
    dir
}

#[test]
fn drawbard_round_trip_leaves_no_unit_and_no_socket_directory() {
    let sandbox = Sandbox::with_local_dirs();
    let out = sandbox.ok(&["install", "--drawbard"]);
    assert!(out.contains("enabled and started drawbard.service"), "{out}");
    sandbox.assert_installed();
    assert_eq!(sandbox.unit_files(), ["drawbard.service"]);
    let unit = fs::read_to_string(sandbox.home(UNIT_DIR).join("drawbard.service")).unwrap();
    assert_eq!(unit, drawbar::install::DRAWBARD_UNIT);
    assert_eq!(
        sandbox.systemctl_calls(),
        [
            "--user show-environment",
            "--user daemon-reload",
            "--user enable drawbard.service",
            "--user restart drawbard.service"
        ]
    );
    let dir = leave_daemon_files(&sandbox, true);

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("stopped and disabled drawbard.service"), "{out}");
    assert_eq!(sandbox.systemctl_calls()[4..], ["--user disable --now drawbard.service", "--user daemon-reload"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert!(dir.symlink_metadata().is_err(), "the socket directory is still there");
    assert!(sandbox.root.join("run").is_dir());
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
    sandbox.assert_no_dangling_links();
}

#[test]
fn timers_and_drawbard_install_and_uninstall_together() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install", "--timers", "--drawbard"]);
    assert_eq!(sandbox.unit_files().len(), 5);
    assert_eq!(
        sandbox.systemctl_calls(),
        [
            "--user show-environment",
            "--user daemon-reload",
            ENABLE,
            "--user enable drawbard.service",
            "--user restart drawbard.service"
        ]
    );
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert_eq!(
        sandbox.systemctl_calls()[5..],
        [format!("{DISABLE} drawbard.service"), "--user daemon-reload".to_owned()]
    );
}

#[test]
fn uninstall_leaves_the_socket_directory_while_a_drawbard_holds_its_lock() {
    use rustix::fs::{FlockOperation, flock};
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install"]);
    let dir = leave_daemon_files(&sandbox, false);
    let held = fs::File::open(dir.join("drawbard.lock")).unwrap();
    flock(&held, FlockOperation::LockExclusive).unwrap();

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("a drawbard is still running"), "{out}");
    assert!(dir.join("drawbard.lock").is_file());

    drop(held);
    sandbox.ok(&["uninstall"]);
    assert!(dir.symlink_metadata().is_err(), "the socket directory is still there");
}

#[test]
fn uninstall_leaves_a_socket_directory_with_other_files() {
    let sandbox = Sandbox::with_local_dirs();
    let dir = leave_daemon_files(&sandbox, true);
    fs::write(dir.join("notes"), "acme").unwrap();
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("still holds files drawbar did not remove"), "{out}");
    let mut left: Vec<String> =
        fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, ["notes"]);
}

#[test]
fn uninstall_leaves_a_socket_directory_others_can_reach_or_a_lock_that_is_not_a_file() {
    let sandbox = Sandbox::with_local_dirs();
    let dir = leave_daemon_files(&sandbox, true);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("not a directory private to this user"), "{out}");
    assert!(dir.join("drawbard.lock").is_file() && dir.join("drawbard.sock").exists());

    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(dir.join("drawbard.lock")).unwrap();
    let fifo = Command::new("mkfifo").arg(dir.join("drawbard.lock")).status().unwrap();
    assert!(fifo.success());
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("is not drawbard's lock file"), "{out}");
    assert!(dir.join("drawbard.sock").exists());
}

#[test]
fn install_and_uninstall_leave_a_drawbard_unit_systemd_loads_from_elsewhere() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.shadow("drawbard.service", "/home/acme/.config/systemd/user.control/drawbard.service");
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install", "--drawbard"]);
    assert!(err.contains("systemd loads drawbard.service from /home/acme/.config/systemd/user.control"), "{err}");
    assert!(err.contains("nothing was changed"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
    assert_eq!(
        sandbox.all_systemctl_calls(),
        ["--user show-environment", "--user show -p Id -p FragmentPath -p DropInPaths -- drawbard.service"]
    );

    fs::remove_file(sandbox.root.join("fragment-drawbard.service")).unwrap();
    sandbox.ok(&["install", "--drawbard"]);
    sandbox.shadow("drawbard.service", "/home/acme/.config/systemd/user.control/drawbard.service");
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("left drawbard.service running: systemd loads it from"), "{out}");
    assert!(!sandbox.systemctl_calls().iter().any(|call| call.contains("disable")), "{:?}", sandbox.systemctl_calls());
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
}

#[test]
fn install_refuses_when_systemctl_names_no_unit_or_fails_and_says_why() {
    let sandbox = Sandbox::with_local_dirs();
    let before = sandbox.snapshot();
    fs::write(sandbox.root.join("silent-show"), "").unwrap();
    let err = sandbox.refused(&["install", "--drawbard"]);
    assert!(err.contains("reported nothing for drawbard.service"), "{err}");
    assert_eq!(sandbox.snapshot(), before);

    fs::remove_file(sandbox.root.join("silent-show")).unwrap();
    sandbox.fail_systemctl("show", true);
    fs::write(sandbox.root.join("stderr"), "Failed to connect to bus: acme bus is down\n").unwrap();
    let err = sandbox.refused(&["install", "--drawbard"]);
    assert!(err.contains("Failed to connect to bus: acme bus is down"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn install_accepts_the_unit_systemd_loads_from_drawbars_directory() {
    let sandbox = Sandbox::with_local_dirs();
    let ours = sandbox.home(UNIT_DIR).join("drawbard.service");
    sandbox.shadow("drawbard.service", ours.to_str().unwrap());
    sandbox.ok(&["install", "--drawbard"]);
    sandbox.ok(&["uninstall"]);
    assert!(sandbox.systemctl_calls().contains(&"--user disable --now drawbard.service".to_owned()));
}

#[test]
fn uninstall_removes_a_socket_directory_with_no_lock_file() {
    let sandbox = Sandbox::with_local_dirs();
    let dir = leave_daemon_files(&sandbox, true);
    fs::remove_file(dir.join("drawbard.lock")).unwrap();
    sandbox.ok(&["uninstall"]);
    assert!(dir.symlink_metadata().is_err(), "the socket directory is still there");
}

#[test]
fn reinstalling_without_the_flag_restarts_an_installed_drawbard() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install", "--drawbard"]);
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("restarted drawbard.service if it was running"), "{out}");
    assert_eq!(sandbox.systemctl_calls()[4..], ["--user try-restart drawbard.service"]);

    sandbox.fail_systemctl("try-restart", true);
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("run `systemctl --user restart drawbard.service`"), "{out}");
    sandbox.fail_systemctl("try-restart", false);
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
}

#[test]
fn install_drawbard_refuses_a_unit_drawbar_did_not_write() {
    let sandbox = Sandbox::with_local_dirs();
    fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
    fs::write(sandbox.home(UNIT_DIR).join("drawbard.service"), "[Service]\nExecStart=/bin/true\n").unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install", "--drawbard"]);
    assert!(err.contains("drawbard.service is not drawbar's"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
    assert_eq!(sandbox.systemctl_calls(), Vec::<String>::new());

    let out = sandbox.ok(&["install"]);
    assert!(!out.contains("drawbard"), "{out}");
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
    assert_eq!(sandbox.systemctl_calls(), Vec::<String>::new());
}

#[test]
fn uninstall_keeps_the_binary_until_systemctl_stops_drawbard() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install", "--drawbard"]);
    sandbox.fail_systemctl("disable", true);
    let err = sandbox.refused(&["uninstall"]);
    assert!(err.contains("kept the units"), "{err}");
    assert_eq!(sandbox.unit_files(), ["drawbard.service"]);
    sandbox.assert_installed();
    sandbox.fail_systemctl("disable", false);
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
}

#[test]
fn timers_round_trip_leaves_no_unit_files_behind() {
    let sandbox = Sandbox::new();
    let out = sandbox.ok(&["install", "--timers"]);
    assert!(out.contains("enabled drawbar-maintenance.timer and drawbar-gc-daemons.timer"), "{out}");
    sandbox.assert_installed();
    for (name, contents) in drawbar::install::UNITS {
        assert_eq!(fs::read_to_string(sandbox.home(UNIT_DIR).join(name)).unwrap(), contents, "{name}");
    }
    assert_eq!(sandbox.systemctl_calls(), ["--user show-environment", "--user daemon-reload", ENABLE]);

    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert_eq!(sandbox.systemctl_calls()[3..], [DISABLE, "--user daemon-reload"]);
    sandbox.assert_no_dangling_links();
}

#[test]
fn timers_round_trip_restores_the_home_directory_byte_for_byte() {
    let sandbox = Sandbox::with_local_dirs();
    fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
    fs::write(sandbox.home(UNIT_DIR).join("acme-widgets.service"), "[Service]\nExecStart=/bin/true\n").unwrap();
    fs::write(sandbox.home(".gitconfig"), "[user]\n\tname = Acme\n").unwrap();
    let before = sandbox.snapshot();

    sandbox.ok(&["install", "--timers"]);
    sandbox.ok(&["install", "--timers"]);
    assert_eq!(sandbox.unit_files().len(), 5);
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn prune_worktrees_round_trip_installs_and_removes_only_its_own_units() {
    let sandbox = Sandbox::new();
    sandbox.ok(&["install", "--timers"]);
    assert!(PRUNE_FILES.iter().all(|name| !sandbox.home(UNIT_DIR).join(name).exists()), "--timers alone");
    assert!(!sandbox.systemctl_calls().contains(&PRUNE_ENABLE.to_owned()));
    sandbox.ok(&["uninstall"]);

    let sandbox = Sandbox::new();
    let out = sandbox.ok(&["install", "--prune-worktrees"]);
    assert!(out.contains("enabled drawbar-worktree-prune.timer"), "{out}");
    sandbox.assert_installed();
    assert_eq!(sandbox.unit_files(), PRUNE_FILES);
    for (name, contents) in drawbar::install::PRUNE_UNITS {
        assert_eq!(fs::read_to_string(sandbox.home(UNIT_DIR).join(name)).unwrap(), contents, "{name}");
    }
    assert_eq!(sandbox.systemctl_calls(), ["--user show-environment", "--user daemon-reload", PRUNE_ENABLE]);

    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert_eq!(
        sandbox.systemctl_calls()[3..],
        [
            "--user disable --now drawbar-worktree-prune.timer",
            "--user stop drawbar-worktree-prune.service",
            "--user daemon-reload"
        ]
    );
    sandbox.assert_no_dangling_links();
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
}

#[test]
fn uninstall_disables_every_timer_and_drawbard_in_one_call() {
    let sandbox = Sandbox::new();
    sandbox.ok(&["install", "--timers", "--drawbard", "--prune-worktrees"]);
    assert_eq!(sandbox.unit_files().len(), 7);
    let calls = sandbox.systemctl_calls().len();
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert_eq!(
        sandbox.systemctl_calls()[calls..],
        [
            "--user disable --now drawbar-maintenance.timer drawbar-gc-daemons.timer drawbard.service \
             drawbar-worktree-prune.timer",
            "--user stop drawbar-worktree-prune.service",
            "--user daemon-reload"
        ]
    );
}

#[test]
fn uninstall_keeps_the_binary_until_systemctl_disables_the_prune_timer_and_stops_its_run() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install", "--prune-worktrees"]);
    for verb in ["disable", "stop"] {
        sandbox.fail_systemctl(verb, true);
        let err = sandbox.refused(&["uninstall"]);
        assert!(err.contains("kept the units"), "{verb}: {err}");
        assert_eq!(sandbox.unit_files(), PRUNE_FILES);
        sandbox.assert_installed();
        sandbox.fail_systemctl(verb, false);
    }
    fs::remove_file(sandbox.home(UNIT_DIR).join(PRUNE_FILES[1])).unwrap();
    sandbox.fail_systemctl("stop", true);
    let err = sandbox.refused(&["uninstall"]);
    assert!(err.contains("kept the units"), "{err}");
    assert_eq!(sandbox.unit_files(), [PRUNE_FILES[0]]);
    sandbox.assert_installed();
    sandbox.fail_systemctl("stop", false);
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
}

#[test]
fn install_prune_worktrees_refuses_a_unit_drawbar_did_not_write() {
    let sandbox = Sandbox::with_local_dirs();
    fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
    fs::write(sandbox.home(UNIT_DIR).join(PRUNE_FILES[0]), "[Service]\nExecStart=/bin/true\n").unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install", "--prune-worktrees"]);
    assert!(err.contains("drawbar-worktree-prune.service is not drawbar's"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
    assert_eq!(sandbox.systemctl_calls(), Vec::<String>::new());
}

#[test]
fn refresh_units_rewrites_the_prune_units_only_when_installed() {
    let sandbox = Sandbox::new();
    sandbox.ok(&["install", "--timers"]);
    sandbox.ok(&["install", "--refresh-units"]);
    assert!(PRUNE_FILES.iter().all(|name| !sandbox.home(UNIT_DIR).join(name).exists()), "refresh adds no unit");

    sandbox.ok(&["install", "--prune-worktrees"]);
    let service = sandbox.home(UNIT_DIR).join(PRUNE_FILES[0]);
    fs::write(&service, "# drawbar unit: an older release wrote this\n[Service]\nExecStart=/bin/true\n").unwrap();
    let calls = sandbox.systemctl_calls().len();
    sandbox.ok(&["install", "--refresh-units"]);
    assert_eq!(fs::read_to_string(&service).unwrap(), drawbar::install::PRUNE_UNITS[0].1);
    assert!(!sandbox.systemctl_calls()[calls..].contains(&PRUNE_ENABLE.to_owned()), "refresh enables nothing");
}

#[test]
fn install_without_timers_never_runs_systemctl() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install"]);
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.systemctl_calls(), Vec::<String>::new());
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
}

#[test]
fn install_timers_refuses_a_unit_drawbar_did_not_write() {
    let sandbox = Sandbox::with_local_dirs();
    fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
    fs::write(sandbox.home(UNIT_DIR).join("drawbar-gc-daemons.timer"), "[Timer]\nOnCalendar=weekly\n").unwrap();
    let before = sandbox.snapshot();

    let err = sandbox.refused(&["install", "--timers"]);
    assert!(err.contains("drawbar-gc-daemons.timer is not drawbar's"), "{err}");
    assert!(err.contains("nothing was changed"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
    assert_eq!(sandbox.systemctl_calls(), Vec::<String>::new());

    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn install_timers_refuses_without_a_user_manager() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.fail_systemctl("show-environment", true);
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install", "--timers"]);
    assert!(err.contains("systemd user manager is not reachable"), "{err}");
    assert!(err.contains("nothing was changed"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn uninstall_keeps_the_units_until_systemctl_disables_the_timers() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install", "--timers"]);
    sandbox.fail_systemctl("disable", true);

    let err = sandbox.refused(&["uninstall"]);
    assert!(err.contains("kept the units"), "{err}");
    assert_eq!(sandbox.unit_files().len(), 4);
    sandbox.assert_installed();

    sandbox.fail_systemctl("disable", false);
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert!(sandbox.home(".local/bin/git").symlink_metadata().is_err());
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
}

#[test]
fn install_timers_reports_a_failed_enable() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.fail_systemctl("enable", true);
    let err = sandbox.refused(&["install", "--timers"]);
    assert!(err.contains(ENABLE), "{err}");
    assert!(err.contains("drawbar uninstall removes them"), "{err}");
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
}

#[test]
fn refresh_units_rewrites_only_the_installed_drawbar_units() {
    let sandbox = Sandbox::new();
    sandbox.ok(&["install", "--timers"]);
    let units = sandbox.home(UNIT_DIR);
    let maintenance = units.join("drawbar-maintenance.service");
    fs::write(&maintenance, "# drawbar unit: an older release wrote this\n[Service]\nExecStart=/bin/true\n").unwrap();
    fs::remove_file(units.join("drawbar-gc-daemons.timer")).unwrap();
    let foreign = "[Service]\nExecStart=/bin/true\n";
    fs::write(units.join("drawbard.service"), foreign).unwrap();
    let calls = sandbox.systemctl_calls().len();

    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(out.contains(&format!("wrote {}", maintenance.display())), "{out}");
    assert_eq!(fs::read_to_string(&maintenance).unwrap(), drawbar::install::UNITS[0].1);
    assert!(!units.join("drawbar-gc-daemons.timer").exists());
    assert_eq!(fs::read_to_string(units.join("drawbard.service")).unwrap(), foreign);
    assert_eq!(sandbox.systemctl_calls()[calls..], ["--user show-environment", "--user daemon-reload"]);
}

#[test]
fn refresh_units_restarts_drawbard_only_when_systemd_loads_drawbars_file_alone() {
    let sandbox = Sandbox::new();
    sandbox.ok(&["install", "--drawbard"]);
    let unit = sandbox.home(UNIT_DIR).join("drawbard.service");
    let calls = sandbox.systemctl_calls().len();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(out.contains("left drawbard.service running as it is; systemd has not loaded"), "{out}");
    assert_eq!(sandbox.systemctl_calls()[calls..], ["--user show-environment", "--user daemon-reload"]);

    sandbox.shadow("drawbard.service", unit.to_str().unwrap());
    let calls = sandbox.systemctl_calls().len();
    sandbox.ok(&["install", "--refresh-units"]);
    assert_eq!(
        sandbox.systemctl_calls()[calls..],
        ["--user show-environment", "--user daemon-reload", "--user try-restart drawbard.service"]
    );

    sandbox.shadow("drawbard.service", "/etc/xdg/systemd/user/drawbard.service");
    let calls = sandbox.systemctl_calls().len();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(
        out.contains("left drawbard.service running as it is; systemd loads drawbard.service from /etc/xdg"),
        "{out}"
    );
    assert_eq!(sandbox.systemctl_calls()[calls..], ["--user show-environment", "--user daemon-reload"]);
    let out = sandbox.refused(&["install", "--drawbard"]);
    assert!(out.contains("systemd loads drawbard.service from /etc/xdg/systemd/user/drawbard.service"), "{out}");
}

#[test]
fn uninstall_waits_for_nothing_and_changes_nothing_while_an_update_runs() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install"]);
    let lock = fs::File::create(sandbox.home(".local/opt/drawbar/update.lock")).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["uninstall"]);
    assert!(err.contains("a drawbar update holds"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
    drop(lock);
    fs::write(sandbox.home(".local/opt/drawbar/update.pending"), "drawbar-update 1\n").unwrap();
    sandbox.ok(&["uninstall"]);
    assert!(!sandbox.home(".local/opt/drawbar").exists());
}

#[test]
fn refresh_units_with_no_units_installed_never_runs_systemctl() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install", "--refresh-units"]);
    assert_eq!(sandbox.systemctl_calls(), Vec::<String>::new());
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
}

#[test]
fn a_marker_whose_block_never_reached_the_config_is_replaced() {
    let sandbox = Sandbox::with_local_dirs();
    fs::write(sandbox.home(".gitconfig"), "[user]\n\tname = Acme\n").unwrap();
    let before = sandbox.snapshot();
    sandbox.ok(&["install"]);
    fs::write(sandbox.home(".gitconfig"), "[user]\n\tname = Acme\n").unwrap();

    let out = sandbox.ok(&["install"]);
    assert!(out.contains("whose block never reached the config"), "{out}");
    assert_eq!(fs::read_to_string(sandbox.home(".gitconfig")).unwrap(), format!("[user]\n\tname = Acme\n{BLOCK}"));
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn a_marker_left_with_gits_config_lock_stops_install() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install"]);
    fs::write(sandbox.home(".gitconfig"), "").unwrap();
    fs::write(sandbox.home(".gitconfig.lock"), BLOCK).unwrap();
    fs::write(sandbox.home(".local/opt/drawbar/update.lock"), "").unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install"]);
    assert!(err.contains(&format!("{} is left from an install", sandbox.home(".gitconfig.lock").display())), "{err}");
    assert!(err.contains("delete it once no git is running"), "{err}");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn a_marker_for_an_edited_config_stays_drawbars() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install"]);
    fs::write(sandbox.home(".gitconfig"), "[init]\n\tdefaultRefFormat = files\n\tdefaultBranch = main\n").unwrap();
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("init.defaultRefFormat is already drawbar's"), "{out}");
    assert!(sandbox.home(".local/opt/drawbar/gitconfig.marker").exists());
}

#[test]
fn install_refuses_while_an_update_runs_unless_that_update_runs_it() {
    let sandbox = Sandbox::with_local_dirs();
    sandbox.ok(&["install"]);
    let lock = fs::File::create(sandbox.home(".local/opt/drawbar/update.lock")).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install"]);
    assert!(err.contains("a drawbar update holds") && err.contains("run install once it has finished"), "{err}");
    assert_eq!(sandbox.snapshot(), before);

    let me = std::process::id().to_string();
    for (holder, held) in [("1", me.as_str()), (me.as_str(), "1"), (me.as_str(), "")] {
        fs::write(sandbox.home(".local/opt/drawbar/update.lock"), held).unwrap();
        let out = sandbox.command(DRAWBAR).env("DRAWBAR_UPDATE_HOLDS_LOCK", holder).arg("install").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "holder {holder}, lock names {held:?}");
    }
    assert_eq!(sandbox.snapshot(), before);
    fs::write(sandbox.home(".local/opt/drawbar/update.lock"), format!("{me}\n")).unwrap();
    let out = sandbox.command(DRAWBAR).env("DRAWBAR_UPDATE_HOLDS_LOCK", &me).arg("install").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    drop(lock);
    let out = sandbox.command(DRAWBAR).env("DRAWBAR_UPDATE_HOLDS_LOCK", "1").arg("install").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[cfg(target_os = "linux")]
#[test]
fn one_install_gives_git_and_cargo_shims_and_uninstall_leaves_the_real_cargo() {
    let sandbox = Sandbox::with_lane();
    let out = sandbox.ok(&["install"]);
    assert!(out.contains(&format!("wrote the cargo lane to {}", sandbox.lane_dir().display())), "{out}");
    assert!(out.contains("installed the cargo lane"), "{out}");
    assert!(out.contains(&format!("set enabled = false under [lane] in {}", sandbox.home(CONFIG).display())), "{out}");
    sandbox.assert_installed();
    sandbox.assert_lane(true);
    assert_eq!(sandbox.systemctl_calls(), ["--user show-environment", "--user daemon-reload"]);

    let out =
        sandbox.with_real_cargo(sandbox.home(".local/bin/cargo")).args(["metadata", "--offline"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "real cargo metadata --offline\n");

    sandbox.ok(&["uninstall"]);
    sandbox.assert_lane(false);
    assert_eq!(sandbox.systemctl_calls()[2..], LANE_STOP);
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
    let out = sandbox.with_real_cargo("/bin/sh").args(["-c", "command -v cargo"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), sandbox.root.join("fake/cargo").display().to_string());
}

#[cfg(target_os = "linux")]
#[test]
fn the_lane_units_run_the_linked_cargo_lane_under_drawbars_header() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    let units = sandbox.home(UNIT_DIR);
    for (name, _) in drawbar::install::LANE_UNITS {
        let unit = fs::read_to_string(units.join(name)).unwrap();
        assert!(unit.starts_with(drawbar::install::UNIT_HEADER), "{name}");
        assert!(!unit.contains('@'), "{name}: {unit}");
        let lines: Vec<&str> = unit.lines().collect();
        if let Some(path) = lines.iter().find_map(|l| l.strip_prefix("Environment=\"PATH=")) {
            assert!(path.starts_with("%h/.local/bin:"), "{name}: {path}");
        }
    }
    let exec = |name: &str| {
        let unit = fs::read_to_string(units.join(name)).unwrap();
        unit.lines().find_map(|l| l.strip_prefix("ExecStart=")).unwrap().to_owned()
    };
    assert_eq!(exec("cargo-lane-golden.service"), "%h/.local/bin/cargo-lane golden");
    let drop_in = fs::read_to_string(units.join(drawbar::install::LANE_DROP_IN)).unwrap();
    let cpus = rustix::thread::sched_getaffinity(None).unwrap().count();
    assert!(drop_in.starts_with(drawbar::install::UNIT_HEADER), "{drop_in}");
    assert!(drop_in.ends_with(&format!("\n[Slice]\nCPUQuota={}%\n", cpus * 50)), "{drop_in}");
}

#[cfg(target_os = "linux")]
#[test]
fn switching_the_lane_off_removes_it_and_keeps_it_off() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
    fs::write(sandbox.home(CONFIG), LANE_OFF).unwrap();

    let out = sandbox.ok(&["install"]);
    assert!(out.contains("removing the cargo lane: enabled = false under [lane]"), "{out}");
    sandbox.assert_installed();
    sandbox.assert_lane(false);
    assert!(sandbox.home(".local/opt/drawbar/lane").symlink_metadata().is_err());

    let calls = sandbox.systemctl_calls().len();
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("left the cargo lane off: enabled = false under [lane]"), "{out}");
    assert_eq!(sandbox.systemctl_calls().len(), calls, "a lane that is off needs no systemctl");
    sandbox.assert_lane(false);
}

#[cfg(target_os = "linux")]
#[test]
fn a_cargo_drawbar_did_not_make_leaves_the_lane_off_unless_forced() {
    let sandbox = Sandbox::with_lane();
    fs::create_dir_all(sandbox.home(".local/opt")).unwrap();
    sandbox.write_script(".local/bin/cargo", "#!/bin/sh\nexec /usr/bin/cargo \"$@\"\n");
    let before = sandbox.snapshot();

    let out = sandbox.ok(&["install"]);
    assert!(out.contains("left the cargo lane off"), "{out}");
    assert!(out.contains("cargo is not drawbar's; pass --force"), "{out}");
    sandbox.assert_installed();
    assert_eq!(sandbox.unit_files(), Vec::<String>::new());
    assert!(sandbox.home(".local/opt/drawbar/lane").symlink_metadata().is_err());
    assert!(sandbox.home(".local/bin/cargo-lane").symlink_metadata().is_err());
    assert_eq!(sandbox.systemctl_calls(), Vec::<String>::new());
    sandbox.ok(&["uninstall"]);
    assert_eq!(sandbox.snapshot(), before);

    let out = sandbox.ok(&["install", "--force"]);
    assert!(out.contains("cargo and moved the old one"), "{out}");
    sandbox.assert_lane(true);
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("put back"), "{out}");
    assert_eq!(
        fs::read_to_string(sandbox.home(".local/bin/cargo")).unwrap(),
        "#!/bin/sh\nexec /usr/bin/cargo \"$@\"\n"
    );
    sandbox.assert_no_dangling_links();
}

#[cfg(target_os = "linux")]
#[test]
fn a_lane_unit_drawbar_did_not_write_leaves_the_lane_off_and_alone() {
    let sandbox = Sandbox::with_lane();
    fs::create_dir_all(sandbox.home(".local/bin")).unwrap();
    fs::create_dir_all(sandbox.home(".local/opt")).unwrap();
    fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
    fs::write(sandbox.home(UNIT_DIR).join("cargo-lane.slice"), "[Slice]\nMemoryMax=50%\n").unwrap();
    let before = sandbox.snapshot();

    let out = sandbox.ok(&["install"]);
    assert!(out.contains("left the cargo lane off"), "{out}");
    assert!(out.contains("cargo-lane.slice is not drawbar's"), "{out}");
    assert!(sandbox.home(".local/bin/cargo").symlink_metadata().is_err());
    assert_eq!(sandbox.unit_files(), ["cargo-lane.slice"]);

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("cargo-lane.slice alone"), "{out}");
    assert_eq!(sandbox.snapshot(), before);
}

#[cfg(target_os = "linux")]
#[test]
fn the_lane_stays_off_without_a_user_manager_or_with_a_unit_loaded_from_elsewhere() {
    let sandbox = Sandbox::with_lane();
    sandbox.fail_systemctl("show-environment", true);
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("left the cargo lane off: the systemd user manager is not reachable"), "{out}");
    sandbox.assert_installed();
    sandbox.assert_lane(false);
    sandbox.fail_systemctl("show-environment", false);

    sandbox.shadow("cargo-lane-golden.timer", "/etc/systemd/user/cargo-lane-golden.timer");
    let out = sandbox.ok(&["install"]);
    assert!(
        out.contains("systemd loads cargo-lane-golden.timer from /etc/systemd/user/cargo-lane-golden.timer"),
        "{out}"
    );
    sandbox.assert_lane(false);
    sandbox.ok(&["uninstall"]);
}

#[cfg(target_os = "linux")]
#[test]
fn refresh_units_carries_the_lane_and_adds_none() {
    let sandbox = Sandbox::with_lane();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(
        out.contains(
            "drawbar: the cargo lane is not installed, and an update adds none; run drawbar install to add it"
        ),
        "{out}"
    );
    sandbox.assert_lane(false);
    sandbox.ok(&["uninstall"]);

    sandbox.ok(&["install"]);
    let reloads = || sandbox.systemctl_calls().iter().filter(|call| call.ends_with("daemon-reload")).count();
    let before = reloads();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(!out.contains("cargo lane"), "{out}");
    assert_eq!(reloads(), before);

    let link = sandbox.home(".local/bin/browser-lane");
    fs::remove_file(&link).unwrap();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(out.contains(&format!("drawbar: linked {}", link.display())), "{out}");
    assert_eq!(reloads(), before);
    sandbox.assert_lane(true);
    fs::remove_file(&link).unwrap();
    fs::write(&link, "mine").unwrap();
    sandbox.ok(&["install", "--refresh-units"]);
    assert_eq!(fs::read_to_string(&link).unwrap(), "mine");
    fs::remove_file(&link).unwrap();
    sandbox.ok(&["install", "--refresh-units"]);

    let slice = sandbox.home(UNIT_DIR).join("cargo-lane.slice");
    let current = fs::read_to_string(&slice).unwrap();
    fs::write(&slice, "# drawbar unit: an older release wrote this\n[Slice]\n").unwrap();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(out.contains(&format!("drawbar: wrote {}", slice.display())), "{out}");
    assert!(out.contains("drawbar: refreshed the cargo lane's units"), "{out}");
    assert_eq!(fs::read_to_string(&slice).unwrap(), current);
    assert_eq!(reloads(), before + 1);
    sandbox.assert_lane(true);

    fs::write(sandbox.root.join("need-reload"), "").unwrap();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(out.contains("drawbar: refreshed the cargo lane's units"), "{out}");
    assert!(!out.contains("drawbar: wrote"), "{out}");
    assert_eq!(reloads(), before + 2);
    fs::remove_file(sandbox.root.join("need-reload")).unwrap();
    sandbox.ok(&["uninstall"]);
}

/// Lays out a cargo lane the way `contrib/cargo-lane/install.sh` installed one, with a drop-in of
/// the user's own and a config, and returns the directory it installed to.
#[cfg(target_os = "linux")]
fn legacy_lane(sandbox: &Sandbox) -> PathBuf {
    let dir = sandbox.home(drawbar::install::LEGACY_DIR);
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join(drawbar::install::LEGACY_MARKER), "dirty=0\n").unwrap();
    fs::create_dir_all(sandbox.home(".local/bin")).unwrap();
    for name in drawbar::lane::SCRIPTS {
        sandbox.write_script(&format!("{}/bin/{name}", drawbar::install::LEGACY_DIR), "#!/bin/sh\necho install.sh\n");
        symlink(dir.join("bin").join(name), sandbox.home(&format!(".local/bin/{name}"))).unwrap();
    }
    let units = sandbox.home(UNIT_DIR);
    fs::create_dir_all(units.join("cargo-lane.slice.d")).unwrap();
    fs::create_dir_all(dir.join("systemd")).unwrap();
    for (name, template) in drawbar::install::LANE_UNITS.into_iter().chain(OLD_POOL_UNITS) {
        fs::write(dir.join("systemd").join(name), template).unwrap();
        fs::write(units.join(name), legacy_unit(&dir, name)).unwrap();
    }
    fs::write(units.join(drawbar::install::LANE_DROP_IN), "[Slice]\nCPUQuota=800%\n").unwrap();
    fs::write(units.join("cargo-lane.slice.d/60-mine.conf"), "[Slice]\nMemoryMax=10G\n").unwrap();
    let config = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "local_slots=1\n").unwrap();
    dir
}

/// The unit `name` as `contrib/cargo-lane/install.sh` wrote it, installing to `dir`.
#[cfg(target_os = "linux")]
fn legacy_unit(dir: &Path, name: &str) -> String {
    let (_, template) =
        drawbar::install::LANE_UNITS.into_iter().chain(OLD_POOL_UNITS).find(|(unit, _)| *unit == name).unwrap();
    if !name.ends_with(".service") {
        return template.to_owned();
    }
    let service = template.trim_end_matches('\n').replace("@PREFIX@", &dir.display().to_string());
    format!(
        "{}\n",
        service.replace(
            "@PATH@",
            "/opt/acme/bin://opt/acme/boat:%h/.local/bin:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/opt/acme/sccache"
        )
    )
}

/// Checks that the lane [`legacy_lane`] laid out in `legacy` is back as it was.
#[cfg(target_os = "linux")]
fn assert_legacy_lane(sandbox: &Sandbox, legacy: &Path) {
    for name in drawbar::lane::SCRIPTS {
        assert_eq!(fs::read_link(sandbox.home(&format!(".local/bin/{name}"))).unwrap(), legacy.join("bin").join(name));
    }
    let units = sandbox.home(UNIT_DIR);
    for (name, _) in drawbar::install::LANE_UNITS.into_iter().chain(OLD_POOL_UNITS) {
        assert_eq!(fs::read_to_string(units.join(name)).unwrap(), legacy_unit(legacy, name), "{name}");
    }
    assert_eq!(fs::read_to_string(units.join(drawbar::install::LANE_DROP_IN)).unwrap(), "[Slice]\nCPUQuota=800%\n");
    assert_eq!(fs::read_to_string(units.join("cargo-lane.slice.d/60-mine.conf")).unwrap(), "[Slice]\nMemoryMax=10G\n");
    assert_eq!(fs::read_to_string(sandbox.home(".config/cargo-lane/config")).unwrap(), "local_slots=1\n");
    assert!(sandbox.home(".config/cargo-lane/config.moved-to-drawbar").symlink_metadata().is_err());
    assert!(sandbox.home(".local/opt/drawbar/displaced/units").symlink_metadata().is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn install_takes_over_an_install_sh_lane_and_uninstall_puts_it_back() {
    let sandbox = Sandbox::with_lane();
    let legacy = legacy_lane(&sandbox);
    let wants = sandbox.home(UNIT_DIR).join("timers.target.wants");
    fs::create_dir_all(&wants).unwrap();
    symlink("../cargo-lane-pool.timer", wants.join("cargo-lane-pool.timer")).unwrap();
    let before = sandbox.snapshot();
    let out = sandbox.ok(&["install"]);
    assert!(
        out.contains(&format!(
            "drawbar: took over the cargo lane that contrib/cargo-lane/install.sh installed in {}",
            legacy.display()
        )),
        "{out}"
    );
    let mine = sandbox.home(UNIT_DIR).join("cargo-lane.slice.d/60-mine.conf");
    assert!(out.contains(&mine.display().to_string()), "{out}");
    sandbox.assert_installed();
    sandbox.assert_lane(true);
    let displaced = sandbox.home(".local/opt/drawbar/displaced");
    for name in drawbar::lane::SCRIPTS {
        assert_eq!(fs::read_link(displaced.join(name)).unwrap(), legacy.join("bin").join(name), "{name}");
    }
    let aside = displaced.join(drawbar::install::DISPLACED_UNITS);
    for (name, _) in drawbar::install::LANE_UNITS.into_iter().chain(OLD_POOL_UNITS) {
        assert_eq!(fs::read_to_string(aside.join(name)).unwrap(), legacy_unit(&legacy, name), "{name}");
    }
    for name in drawbar::install::LANE_RETIRED {
        assert!(sandbox.home(UNIT_DIR).join(name).symlink_metadata().is_err(), "{name}");
    }
    assert!(out.contains("took away the cargo lane's own pool reaper"), "{out}");
    let calls = sandbox.systemctl_calls();
    assert!(calls.contains(&"--user stop cargo-lane-pool.service cargo-lane-pool.timer".to_owned()), "{calls:?}");
    assert!(!calls.iter().any(|call| call.contains("disable")), "{calls:?}");
    assert_eq!(fs::read_to_string(aside.join(drawbar::install::LANE_DROP_IN)).unwrap(), "[Slice]\nCPUQuota=800%\n");
    assert_eq!(fs::read_to_string(&mine).unwrap(), "[Slice]\nMemoryMax=10G\n");
    assert!(legacy.join(drawbar::install::LEGACY_MARKER).is_file());
    assert!(legacy.join("bin/cargo").is_file());
    assert_eq!(fs::read_to_string(sandbox.home(CONFIG)).unwrap(), "[lane.cargo]\nlocal_slots = 1\n");
    assert!(sandbox.home(".config/cargo-lane/config").symlink_metadata().is_err());

    let out = sandbox.ok(&["install"]);
    assert!(!out.contains("took over"), "{out}");
    sandbox.assert_lane(true);
    let calls = sandbox.systemctl_calls().len();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(!out.contains("cargo lane"), "{out}");
    assert_eq!(sandbox.systemctl_calls()[calls..], [] as [String; 0]);

    for (name, _) in drawbar::install::LANE_UNITS {
        fs::remove_file(sandbox.home(UNIT_DIR).join(name)).unwrap();
    }
    fs::remove_file(sandbox.home(UNIT_DIR).join(drawbar::install::LANE_DROP_IN)).unwrap();
    fs::write(sandbox.home(UNIT_DIR).join("cargo-lane.slice"), legacy_unit(&legacy, "cargo-lane.slice")).unwrap();
    fs::remove_file(displaced.join(drawbar::install::DISPLACED_UNITS).join("cargo-lane.slice")).unwrap();
    for name in drawbar::lane::SCRIPTS {
        fs::remove_file(sandbox.home(&format!(".local/bin/{name}"))).unwrap();
    }
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(out.contains("drawbar: took over the cargo lane"), "{out}");
    assert_eq!(fs::read_to_string(aside.join("cargo-lane.slice")).unwrap(), legacy_unit(&legacy, "cargo-lane.slice"));
    sandbox.assert_lane(true);

    let calls = sandbox.systemctl_calls().len();
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("drawbar: started cargo-lane-pool.timer again"), "{out}");
    let calls = &sandbox.systemctl_calls()[calls..];
    assert!(!calls.iter().any(|call| call.contains("disable") && call.contains("cargo-lane")), "{calls:?}");
    let reload = calls.iter().rposition(|call| call == "--user daemon-reload").unwrap();
    assert_eq!(calls[reload + 1..], ["--user start cargo-lane-pool.timer".to_owned()], "{calls:?}");
    assert_legacy_lane(&sandbox, &legacy);
    let mut after = sandbox.snapshot();
    after.remove(Path::new(CONFIG));
    after.remove(Path::new(".config/drawbar"));
    assert_eq!(after, before);
}

#[cfg(target_os = "linux")]
#[test]
fn uninstall_leaves_a_pool_timer_it_puts_back_stopped_when_it_is_not_enabled() {
    let sandbox = Sandbox::with_lane();
    legacy_lane(&sandbox);
    sandbox.ok(&["install"]);
    let calls = sandbox.systemctl_calls().len();
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("cargo-lane-pool.timer that install took away"), "{out}");
    assert!(!out.contains("started"), "{out}");
    let calls = &sandbox.systemctl_calls()[calls..];
    assert!(!calls.iter().any(|call| call.starts_with("--user start")), "{calls:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn install_and_update_stop_and_remove_the_pool_reaper_an_earlier_drawbar_wrote() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    let units = sandbox.home(UNIT_DIR);
    let write_old = || {
        for (name, template) in OLD_POOL_UNITS {
            let body = template.replace("\"@PREFIX@/bin/cargo-lane\"", "%h/.local/bin/cargo-lane");
            fs::write(units.join(name), format!("{}{body}", drawbar::install::UNIT_HEADER)).unwrap();
        }
    };
    for args in [&["install", "--refresh-units"][..], &["install"]] {
        write_old();
        let calls = sandbox.systemctl_calls().len();
        let out = sandbox.ok(args);
        for name in drawbar::install::LANE_RETIRED {
            assert!(out.contains(&format!("drawbar: removed {}", units.join(name).display())), "{args:?}: {out}");
            assert!(units.join(name).symlink_metadata().is_err(), "{args:?}: {name}");
        }
        assert!(out.contains("drawbar-pool-reap.timer reaps its sandboxes now"), "{out}");
        assert_eq!(
            sandbox.systemctl_calls()[calls..]
                .iter()
                .filter(|call| !call.contains("show-environment"))
                .collect::<Vec<_>>(),
            [
                "--user disable --now cargo-lane-pool.timer",
                "--user stop cargo-lane-pool.service",
                "--user daemon-reload"
            ],
            "{args:?}"
        );
        sandbox.assert_lane(true);
    }

    fs::write(units.join("cargo-lane-pool.timer"), OLD_POOL_UNITS[1].1).unwrap();
    let out = sandbox.ok(&["install", "--refresh-units"]);
    assert!(out.contains("cargo-lane-pool.timer where it is: drawbar did not write it"), "{out}");
    assert!(units.join("cargo-lane-pool.timer").is_file());
    sandbox.ok(&["uninstall"]);
    assert_eq!(fs::read_to_string(units.join("cargo-lane-pool.timer")).unwrap(), OLD_POOL_UNITS[1].1);
}

#[cfg(target_os = "linux")]
#[test]
fn a_pool_reaper_that_will_not_stop_stays_for_the_next_install() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    let timer = sandbox.home(UNIT_DIR).join("cargo-lane-pool.timer");
    fs::write(&timer, format!("{}{}", drawbar::install::UNIT_HEADER, OLD_POOL_UNITS[1].1)).unwrap();
    sandbox.fail_systemctl("disable", true);
    let err = sandbox.refused(&["install", "--refresh-units"]);
    assert!(err.contains("left the cargo lane's retired units in place, so run drawbar install again"), "{err}");
    assert!(timer.is_file());
    sandbox.fail_systemctl("disable", false);
    sandbox.ok(&["uninstall"]);
    assert!(timer.symlink_metadata().is_err());
    sandbox.assert_lane(false);
}

#[cfg(target_os = "linux")]
#[test]
fn switching_the_lane_off_puts_an_install_sh_lane_back() {
    let sandbox = Sandbox::with_lane();
    let legacy = legacy_lane(&sandbox);
    sandbox.ok(&["install"]);
    fs::write(sandbox.home(CONFIG), "[lane]\nenabled = false\n\n[lane.cargo]\nlocal_slots = 1\n").unwrap();
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("drawbar: removing the cargo lane"), "{out}");
    assert_legacy_lane(&sandbox, &legacy);
    sandbox.assert_installed();
    sandbox.ok(&["uninstall"]);
    assert_legacy_lane(&sandbox, &legacy);
}

#[cfg(target_os = "linux")]
#[test]
fn only_what_resolves_into_a_marked_install_sh_lane_is_taken_over() {
    let sandbox = Sandbox::with_lane();
    let legacy = legacy_lane(&sandbox);
    fs::remove_file(legacy.join(drawbar::install::LEGACY_MARKER)).unwrap();
    let before = sandbox.snapshot();
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("drawbar: left the cargo lane off:"), "{out}");
    let lane = |snapshot: &BTreeMap<PathBuf, Entry>| -> Vec<(PathBuf, String)> {
        snapshot
            .iter()
            .filter(|(path, _)| path.starts_with(UNIT_DIR) || path.starts_with(".local/bin/cargo"))
            .map(|(path, entry)| (path.clone(), format!("{entry:?}")))
            .collect()
    };
    assert_eq!(lane(&sandbox.snapshot()), lane(&before));
    sandbox.ok(&["uninstall"]);

    fs::write(legacy.join(drawbar::install::LEGACY_MARKER), "dirty=0\n").unwrap();
    let elsewhere = sandbox.home("tools/mutants-remote");
    sandbox.write_script("tools/mutants-remote", "#!/bin/sh\n");
    let link = sandbox.home(".local/bin/mutants-remote");
    fs::remove_file(&link).unwrap();
    symlink(&elsewhere, &link).unwrap();
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("drawbar: left the cargo lane off:"), "{out}");
    assert!(out.contains(&link.display().to_string()), "{out}");
    assert_eq!(fs::read_link(&link).unwrap(), elsewhere);
    assert_eq!(fs::read_link(sandbox.home(".local/bin/cargo")).unwrap(), legacy.join("bin/cargo"));
    sandbox.ok(&["uninstall"]);

    fs::remove_file(&link).unwrap();
    symlink(legacy.join("bin/mutants-remote"), &link).unwrap();
    let slice = sandbox.home(UNIT_DIR).join("cargo-lane.slice");
    fs::write(&slice, "[Slice]\nMemoryMax=4G\n").unwrap();
    let before = sandbox.snapshot();
    let out = sandbox.ok(&["install"]);
    assert!(out.contains(&format!("drawbar: left the cargo lane off: {} is not drawbar's", slice.display())), "{out}");
    assert_eq!(lane(&sandbox.snapshot()), lane(&before));
    assert!(sandbox.home(".local/opt/drawbar/displaced/units").symlink_metadata().is_err());
    sandbox.ok(&["uninstall"]);
    fs::write(&slice, legacy_unit(&legacy, "cargo-lane.slice")).unwrap();

    let units = sandbox.home(UNIT_DIR);
    let pool = legacy_unit(&legacy, "cargo-lane-golden.service");
    let path = pool.lines().find(|line| line.starts_with("Environment=\"PATH=")).unwrap();
    let standard = "%h/.local/bin:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin";
    let paths = [
        String::new(),
        "/opt/acme/bin:/usr/bin:/bin".to_owned(),
        "/opt/acme/bin:%h/.cargo/bin:%h/.local/bin:/usr/local/bin:/usr/bin:/bin".to_owned(),
        "/opt/acme/bin:%h/.local/bin:/opt/mine:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin".to_owned(),
        format!("/opt/acme/bin:{standard}:/usr/bin"),
        format!("/opt/../acme/bin:{standard}"),
        format!("//opt/acme/bin:{standard}"),
        format!("/opt/acme/bin:{standard}:/opt/acme/sccache/"),
    ];
    let changed = [
        (drawbar::install::LANE_DROP_IN, "[Slice]\nCPUQuota=123%\n".to_owned()),
        (drawbar::install::LANE_DROP_IN, "[Slice]\nCPUQuota=0%\n".to_owned()),
    ]
    .into_iter()
    .chain(
        paths.map(|dirs| ("cargo-lane-golden.service", pool.replace(path, &format!("Environment=\"PATH={dirs}\"")))),
    );
    for (name, contents) in changed {
        let file = units.join(name);
        let kept = fs::read_to_string(&file).unwrap();
        fs::write(&file, &contents).unwrap();
        let before = sandbox.snapshot();
        let out = sandbox.ok(&["install"]);
        assert!(
            out.contains(&format!("drawbar: left the cargo lane off: {} is not drawbar's", file.display())),
            "{out}"
        );
        assert_eq!(lane(&sandbox.snapshot()), lane(&before), "{contents}");
        sandbox.ok(&["uninstall"]);
        fs::write(&file, kept).unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_install_sh_lane_linked_from_another_bin_is_left_until_its_links_are_gone() {
    let sandbox = Sandbox::with_lane();
    let legacy = legacy_lane(&sandbox);
    let tools = sandbox.home("tools/bin");
    fs::create_dir_all(&tools).unwrap();
    for name in drawbar::lane::SCRIPTS {
        fs::remove_file(sandbox.home(&format!(".local/bin/{name}"))).unwrap();
        symlink(legacy.join("bin").join(name), tools.join(name)).unwrap();
    }
    let units = sandbox.home(UNIT_DIR);
    for (name, _) in drawbar::install::LANE_UNITS.into_iter().filter(|(name, _)| name.ends_with(".service")) {
        let unit = legacy_unit(&legacy, name).replace("PATH=/opt/acme/bin:", &format!("PATH={}:", tools.display()));
        fs::write(units.join(name), unit).unwrap();
    }
    let before = sandbox.snapshot();

    let out = sandbox.ok(&["install"]);
    assert!(
        out.contains(&format!(
            "drawbar: left the cargo lane off: {} still runs the lane install.sh installed in {}",
            tools.join("cargo").display(),
            legacy.display()
        )),
        "{out}"
    );
    let after = sandbox.snapshot();
    let lane = |snapshot: &BTreeMap<PathBuf, Entry>| -> Vec<String> {
        snapshot
            .iter()
            .filter(|(path, _)| {
                path.starts_with(UNIT_DIR) || path.starts_with("tools") || path.starts_with(".config/cargo-lane")
            })
            .map(|(path, entry)| format!("{path:?} {entry:?}"))
            .collect()
    };
    assert_eq!(lane(&after), lane(&before));

    for name in drawbar::lane::SCRIPTS {
        fs::remove_file(tools.join(name)).unwrap();
    }
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("drawbar: took over the cargo lane that contrib/cargo-lane/install.sh installed in"), "{out}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_takeover_that_stopped_after_moving_a_unit_and_a_link_aside_finishes() {
    let sandbox = Sandbox::with_lane();
    let legacy = legacy_lane(&sandbox);
    let (slice, cargo) = set_aside_halfway(&sandbox);

    let out = sandbox.ok(&["install"]);
    assert!(out.contains("drawbar: took over the cargo lane"), "{out}");
    assert_eq!(fs::read_to_string(&slice).unwrap(), legacy_unit(&legacy, "cargo-lane.slice"));
    assert_eq!(fs::read_link(&cargo).unwrap(), legacy.join("bin/cargo"));
    assert!(
        fs::read_to_string(sandbox.home(UNIT_DIR).join("cargo-lane.slice")).unwrap().starts_with("# drawbar unit:")
    );

    sandbox.ok(&["uninstall"]);
    assert_legacy_lane(&sandbox, &legacy);
}

#[cfg(target_os = "linux")]
#[test]
fn uninstall_drops_what_an_install_that_stopped_set_aside() {
    let sandbox = Sandbox::with_lane();
    let legacy = legacy_lane(&sandbox);
    let (slice, cargo) = set_aside_halfway(&sandbox);

    let out = sandbox.ok(&["uninstall"]);
    assert!(
        out.contains(&format!("drawbar: removed {}, which an install that stopped set aside", slice.display())),
        "{out}"
    );
    assert!(
        out.contains(&format!("drawbar: removed {}, which an install that stopped set aside", cargo.display())),
        "{out}"
    );
    assert!(slice.symlink_metadata().is_err());
    assert!(cargo.symlink_metadata().is_err());
    assert_legacy_lane(&sandbox, &legacy);
}

/// Hard-links the legacy `cargo-lane.slice` and `~/.local/bin/cargo` link into the displaced
/// directory, as an install that stopped before replacing them leaves them, and returns both.
#[cfg(target_os = "linux")]
fn set_aside_halfway(sandbox: &Sandbox) -> (PathBuf, PathBuf) {
    let displaced = sandbox.home(".local/opt/drawbar/displaced");
    let slice = displaced.join("units/cargo-lane.slice");
    fs::create_dir_all(slice.parent().unwrap()).unwrap();
    fs::hard_link(sandbox.home(UNIT_DIR).join("cargo-lane.slice"), &slice).unwrap();
    let cargo = displaced.join("cargo");
    fs::hard_link(sandbox.home(".local/bin/cargo"), &cargo).unwrap();
    (slice, cargo)
}

#[cfg(target_os = "linux")]
#[test]
fn a_lane_unit_that_is_a_fifo_is_named_without_being_opened() {
    use std::os::unix::fs::FileTypeExt;
    let sandbox = Sandbox::with_lane();
    legacy_lane(&sandbox);
    let timer = sandbox.home(UNIT_DIR).join("cargo-lane-golden.timer");
    fs::remove_file(&timer).unwrap();
    assert!(Command::new("mkfifo").arg(&timer).status().unwrap().success());

    let out = sandbox.ok(&["install"]);
    assert!(out.contains(&format!("drawbar: left the cargo lane off: {} is not drawbar's", timer.display())), "{out}");
    assert!(timer.symlink_metadata().unwrap().file_type().is_fifo());
}

#[cfg(target_os = "linux")]
#[test]
fn install_removes_older_lane_directories_and_keeps_one_a_run_holds() {
    let sandbox = Sandbox::with_lane();
    let root = sandbox.home(".local/opt/drawbar/lane");
    for old in ["0.0.1-0000000000000000", "0.0.2-0000000000000000"] {
        fs::create_dir_all(root.join(old).join("cargo-lane/bin")).unwrap();
        fs::write(root.join(old).join(drawbar::lane::MARKER), drawbar::lane::MARKER_TEXT).unwrap();
    }
    let held = rustix::fs::open(
        root.join("0.0.2-0000000000000000"),
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockShared).unwrap();

    let out = sandbox.ok(&["install"]);
    assert!(out.contains(&format!("removed {}", root.join("0.0.1-0000000000000000").display())), "{out}");
    assert!(out.contains("0.0.2-0000000000000000: a cargo run still uses it"), "{out}");
    let mut left: Vec<String> =
        fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["0.0.2-0000000000000000".to_owned(), drawbar::lane::dir_name()]);

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("0.0.2-0000000000000000: a cargo run still uses it"), "{out}");
    assert!(sandbox.home(".local/bin/cargo").symlink_metadata().is_err());
    drop(held);
    let out = sandbox.ok(&["uninstall"]);
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err(), "{out}");
}

#[cfg(target_os = "linux")]
#[test]
fn uninstall_keeps_the_lane_and_the_binary_until_systemctl_stops_the_lane() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    for verb in ["disable", "stop"] {
        sandbox.fail_systemctl(verb, true);
        let err = sandbox.refused(&["uninstall"]);
        assert!(err.contains("kept the cargo lane's units"), "{verb}: {err}");
        sandbox.assert_installed();
        sandbox.assert_lane(true);
        sandbox.fail_systemctl(verb, false);
    }
    sandbox.ok(&["uninstall"]);
    sandbox.assert_lane(false);
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn a_cargo_run_keeps_its_lane_directory_until_it_ends() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    let mut cmd = sandbox.with_real_cargo(sandbox.home(".local/bin/cargo"));
    let (started, go) = (sandbox.root.join("started"), sandbox.root.join("go"));
    let wait =
        format!("#!/bin/sh\n: > '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\n", started.display(), go.display());
    fs::write(sandbox.root.join("fake/cargo"), wait).unwrap();
    let mut run = cmd.arg("build").spawn().unwrap();
    while !started.exists() {
        assert!(run.try_wait().unwrap().is_none(), "the cargo run ended early");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains(&format!("kept {}: a cargo run still uses it", sandbox.lane_dir().display())), "{out}");
    assert!(sandbox.home(".local/bin/cargo").symlink_metadata().is_err());

    fs::write(&go, "").unwrap();
    assert!(run.wait().unwrap().success());
    let out = sandbox.ok(&["uninstall"]);
    assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err(), "{out}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_cargo_that_runs_the_lane_again_stops_after_sixteen_hops() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    let mut cmd = sandbox.with_real_cargo(sandbox.home(".local/bin/cargo"));
    let fake = sandbox.root.join("fake/cargo");
    fs::write(&fake, format!("#!/bin/sh\nexec '{}' \"$@\"\n", sandbox.home(".local/bin/cargo").display())).unwrap();
    let out = cmd.arg("build").output().unwrap();
    assert_eq!(out.status.code(), Some(127), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("the cargo lane's cargo ran itself 16 times"), "{err}");
    sandbox.ok(&["uninstall"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_reload_after_uninstall_stops_the_lane_says_what_to_run() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    sandbox.fail_systemctl("daemon-reload", true);
    let err = sandbox.refused(&["uninstall"]);
    assert!(
        err.contains("the cargo lane's units are stopped and removed, so run `systemctl --user daemon-reload`"),
        "{err}"
    );
    assert_eq!(sandbox.systemctl_calls()[2..4], LANE_STOP[..2]);
    sandbox.assert_lane(false);
}

#[cfg(target_os = "linux")]
mod boat_shim {
    use super::*;

    const POOL_FILES: [&str; 2] = ["drawbar-pool-reap.service", "drawbar-pool-reap.timer"];

    /// A real boat CLI outside `~/.local/bin`, named in the drawbar config.
    fn with_real_boat(extra: &str) -> Sandbox {
        let sandbox = Sandbox::with_local_dirs();
        let real = sandbox.root.join("opt/boat/bin/boat");
        fs::create_dir_all(real.parent().unwrap()).unwrap();
        fs::write(&real, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
        fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
        let config = format!("{LANE_OFF}[pool]\nboat = \"{}\"\n{extra}", real.display());
        fs::write(sandbox.home(".config/drawbar/config.toml"), config).unwrap();
        sandbox
    }

    #[test]
    fn install_links_the_boat_shim_and_enables_the_reaper_and_uninstall_takes_both_off() {
        let sandbox = with_real_boat("");
        fs::write(sandbox.home(".gitconfig"), "[user]\n\tname = Acme\n").unwrap();
        let before = sandbox.snapshot();

        let out = sandbox.ok(&["install"]);
        assert!(out.contains("linked") && out.contains("the boat shim"), "{out}");
        let binary = sandbox.home(".local/opt/drawbar/drawbar");
        assert_eq!(fs::read_link(sandbox.home(".local/bin/boat")).unwrap(), binary);
        assert_eq!(sandbox.unit_files(), POOL_FILES);
        assert!(sandbox.systemctl_calls().contains(&"--user enable --now drawbar-pool-reap.timer".to_owned()));

        let out = sandbox.ok(&["install"]);
        assert!(out.contains(".local/bin/boat already links to"), "{out}");

        sandbox.ok(&["uninstall"]);
        let calls = sandbox.systemctl_calls();
        assert!(calls.contains(&"--user disable --now drawbar-pool-reap.timer".to_owned()), "{calls:?}");
        assert!(calls.contains(&"--user stop drawbar-pool-reap.service".to_owned()), "{calls:?}");
        assert_eq!(sandbox.snapshot(), before);
    }

    #[test]
    fn a_boat_found_on_path_serves_callers_whose_path_lacks_it() {
        let sandbox = with_real_boat("");
        let config = sandbox.home(CONFIG);
        fs::write(&config, LANE_OFF).unwrap();
        let real = sandbox.root.join("opt/boat/bin/boat");
        fs::write(&real, "#!/bin/sh\necho \"real boat $*\"\n").unwrap();

        let path = format!("{}:/usr/bin:/bin", real.parent().unwrap().display());
        let out = sandbox.command(DRAWBAR).env("PATH", path).arg("install").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(fs::read_link(sandbox.home(".local/opt/drawbar/real-boat")).unwrap(), real);
        let out = sandbox.command(sandbox.home(".local/bin/boat")).arg("list").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "real boat list\n", "{out:?}");

        let out = sandbox.ok(&["install"]);
        assert!(out.contains(&format!("calls the real boat at {}", real.display())), "{out}");

        let other = sandbox.root.join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("boat"), "#!/bin/sh\necho \"other boat $*\"\n").unwrap();
        fs::set_permissions(other.join("boat"), fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", other.display());
        let mut list = sandbox.command(sandbox.home(".local/bin/boat"));
        list.env("PATH", &path).arg("list");
        assert_eq!(String::from_utf8_lossy(&list.output().unwrap().stdout), "real boat list\n");
        assert!(sandbox.command(DRAWBAR).env("PATH", &path).arg("install").output().unwrap().status.success());
        assert_eq!(String::from_utf8_lossy(&list.output().unwrap().stdout), "other boat list\n");
        sandbox.ok(&["uninstall"]);
        assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
    }

    #[test]
    fn a_boat_drawbar_did_not_make_stays_without_force_and_comes_back_after_uninstall() {
        let sandbox = with_real_boat("");
        sandbox.write_script(".local/bin/boat", "#!/bin/sh\necho other pool\n");
        let before = sandbox.snapshot();

        let out = sandbox.ok(&["install"]);
        assert!(out.contains("left the boat shim off") && out.contains("--force"), "{out}");
        sandbox.assert_installed();
        assert_eq!(fs::read(sandbox.home(".local/bin/boat")).unwrap(), b"#!/bin/sh\necho other pool\n");
        assert!(sandbox.unit_files().is_empty());

        let out = sandbox.ok(&["install", "--force"]);
        assert!(out.contains("moved the old one to"), "{out}");
        assert!(out.contains("next step: stop and disable the reaper"), "{out}");
        assert!(sandbox.home(".local/opt/drawbar/displaced/boat").is_file());

        sandbox.ok(&["uninstall"]);
        let mut after = sandbox.snapshot();
        let mut before = before;
        for snapshot in [&mut after, &mut before] {
            snapshot.remove(Path::new(".gitconfig"));
        }
        assert_eq!(after, before);
    }

    #[test]
    fn a_real_boat_in_the_shims_own_place_is_never_replaced() {
        let sandbox = with_real_boat("");
        sandbox.write_script(".local/bin/boat", "#!/bin/sh\necho the real boat\n");
        let config = format!("{LANE_OFF}[pool]\nboat = \"{}\"\n", sandbox.home(".local/bin/boat").display());
        fs::write(sandbox.home(CONFIG), config).unwrap();
        let out = sandbox.ok(&["install", "--force"]);
        assert!(out.contains("left the boat shim off") && out.contains("keep the real one elsewhere"), "{out}");
        assert_eq!(fs::read(sandbox.home(".local/bin/boat")).unwrap(), b"#!/bin/sh\necho the real boat\n");
        sandbox.assert_installed();
    }

    #[test]
    fn refresh_units_adds_no_boat_shim_and_disabling_the_pool_takes_it_off() {
        let sandbox = with_real_boat("");
        sandbox.ok(&["install", "--refresh-units"]);
        assert!(sandbox.home(".local/bin/boat").symlink_metadata().is_err());

        sandbox.ok(&["install"]);
        assert!(sandbox.home(".local/bin/boat").symlink_metadata().is_ok());
        let out = sandbox.ok(&["install", "--refresh-units"]);
        assert!(!out.contains("boat shim"), "{out}");
        assert!(sandbox.home(".local/bin/boat").symlink_metadata().is_ok());

        let config = sandbox.home(".config/drawbar/config.toml");
        let text = fs::read_to_string(&config).unwrap();
        fs::write(&config, text.replace("[pool]\n", "[pool]\nenabled = false\n")).unwrap();
        let out = sandbox.ok(&["install"]);
        assert!(out.contains("took the boat shim and the pool's reaper off"), "{out}");
        assert!(sandbox.home(".local/bin/boat").symlink_metadata().is_err());
        assert!(sandbox.unit_files().is_empty());
        sandbox.assert_installed();

        let record = sandbox.home(".local/opt/drawbar/real-boat");
        assert!(record.symlink_metadata().is_err());
        std::os::unix::fs::symlink("/opt/boat", &record).unwrap();
        sandbox.ok(&["install"]);
        assert!(record.symlink_metadata().is_err(), "a failed install left the record behind");
    }

    #[test]
    fn no_real_boat_or_no_systemd_leaves_the_shim_off_and_installs_the_rest() {
        let sandbox = Sandbox::with_local_dirs();
        let out = sandbox.ok(&["install"]);
        assert!(out.contains("left the boat shim off: no boat CLI on PATH"), "{out}");
        assert!(sandbox.home(".local/bin/boat").symlink_metadata().is_err());

        let sandbox = with_real_boat("");
        sandbox.fail_systemctl("show-environment", true);
        let out = sandbox.ok(&["install"]);
        assert!(out.contains("left the boat shim off: the systemd user manager is not reachable"), "{out}");
        assert!(sandbox.home(".local/bin/boat").symlink_metadata().is_err());
        sandbox.assert_installed();
    }

    #[test]
    fn off_path_ascii_boat_migration_records_same_cli_for_shim_and_reaper_and_uninstall_restores_shim() {
        let sandbox = Sandbox::with_local_dirs();
        fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
        fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
        fs::write(sandbox.home(CONFIG), LANE_OFF).unwrap();

        let call_log = sandbox.root.join("boat.calls");
        let ascii_boat = sandbox.home(".ascii/bin/boat");
        fs::create_dir_all(ascii_boat.parent().unwrap()).unwrap();
        fs::write(
            &ascii_boat,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = list ]; then printf '{{\"sandboxes\":[]}}\\n'; else printf 'stub %s\\n' \"$*\"; fi\n",
                call_log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&ascii_boat, fs::Permissions::from_mode(0o755)).unwrap();

        // Foreign legacy shim symlink and foreign reaper unit.
        let legacy_shim = sandbox.root.join("legacy-pool/boat");
        fs::create_dir_all(legacy_shim.parent().unwrap()).unwrap();
        fs::write(&legacy_shim, "#!/bin/sh\necho legacy-pool\n").unwrap();
        fs::set_permissions(&legacy_shim, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&legacy_shim, sandbox.home(".local/bin/boat")).unwrap();
        let foreign_unit = sandbox.home(UNIT_DIR).join("legacy-boat-pool.timer");
        let foreign_unit_body = "[Unit]\nDescription=legacy pool reaper\n";
        fs::write(&foreign_unit, foreign_unit_body).unwrap();

        // Isolated PATH with no host /usr/local/bin or /usr/bin, so any host `boat` cannot interfere.
        let sys_bin = sandbox.root.join("sys-bin");
        fs::create_dir_all(&sys_bin).unwrap();
        let cat = ["/usr/bin/cat", "/bin/cat"].into_iter().find(|p| Path::new(p).exists()).unwrap();
        std::os::unix::fs::symlink(cat, sys_bin.join("cat")).unwrap();
        let service_path = sys_bin.display().to_string();
        let minimal_path = format!("{}:{service_path}", sandbox.home(".local/bin").display());

        // Plain install and --refresh-units preserve the foreign shim and foreign unit.
        let out = sandbox.command(DRAWBAR).env("PATH", &minimal_path).arg("install").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("left the boat shim off") && stdout.contains("--force"), "{stdout}");
        assert_eq!(fs::read_link(sandbox.home(".local/bin/boat")).unwrap(), legacy_shim);
        assert_eq!(fs::read_to_string(&foreign_unit).unwrap(), foreign_unit_body);
        assert!(sandbox.home(".local/opt/drawbar/real-boat").symlink_metadata().is_err());
        assert!(sandbox.home(UNIT_DIR).join("drawbar-pool-reap.timer").symlink_metadata().is_err());

        let out =
            sandbox.command(DRAWBAR).env("PATH", &minimal_path).args(["install", "--refresh-units"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(fs::read_link(sandbox.home(".local/bin/boat")).unwrap(), legacy_shim);
        assert_eq!(fs::read_to_string(&foreign_unit).unwrap(), foreign_unit_body);
        assert!(sandbox.home(".local/opt/drawbar/real-boat").symlink_metadata().is_err());
        assert!(sandbox.home(UNIT_DIR).join("drawbar-pool-reap.timer").symlink_metadata().is_err());

        // Forced install records ~/.ascii/bin/boat, installs drawbar's reaper, preserves foreign unit.
        let out = sandbox.command(DRAWBAR).env("PATH", &minimal_path).args(["install", "--force"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains(&format!("calls the real boat at {}", ascii_boat.display())), "{stdout}");
        assert!(stdout.contains("next step: stop and disable the reaper"), "{stdout}");
        assert_eq!(fs::read_link(sandbox.home(".local/bin/boat")).unwrap(), sandbox.home(".local/opt/drawbar/drawbar"));
        assert_eq!(fs::read_link(sandbox.home(".local/opt/drawbar/real-boat")).unwrap(), ascii_boat);
        assert_eq!(fs::read_link(sandbox.home(".local/opt/drawbar/displaced/boat")).unwrap(), legacy_shim);
        assert_eq!(fs::read_to_string(&foreign_unit).unwrap(), foreign_unit_body);
        assert!(!sandbox.systemctl_calls().iter().any(|c| c.contains("legacy-boat-pool")));

        // Under minimal service PATH, both the shim and the reaper invoke the exact same recorded CLI.
        let shim_out = sandbox
            .command(sandbox.home(".local/bin/boat"))
            .env("PATH", &service_path)
            .arg("--version")
            .output()
            .unwrap();
        assert!(shim_out.status.success(), "{shim_out:?}");
        assert_eq!(String::from_utf8_lossy(&shim_out.stdout), "stub --version\n");

        let reap_out = sandbox
            .command(sandbox.home(".local/opt/drawbar/drawbar"))
            .env("PATH", &service_path)
            .env("XDG_STATE_HOME", sandbox.home(".local/state"))
            .args(["pool", "reap"])
            .output()
            .unwrap();
        assert!(reap_out.status.success(), "{reap_out:?}");
        let calls = fs::read_to_string(&call_log).unwrap();
        assert_eq!(calls, "--version\nlist --all --json\n");

        // Uninstall restores the displaced foreign symlink and leaves the foreign unit intact.
        sandbox.ok(&["uninstall"]);
        assert_eq!(fs::read_link(sandbox.home(".local/bin/boat")).unwrap(), legacy_shim);
        assert_eq!(fs::read_to_string(&foreign_unit).unwrap(), foreign_unit_body);
        assert!(sandbox.home(".local/opt/drawbar").symlink_metadata().is_err());
        assert!(sandbox.home(UNIT_DIR).join("drawbar-pool-reap.timer").symlink_metadata().is_err());
    }

    #[test]
    fn off_path_ascii_boat_with_missing_shim_installs_plain_and_rejects_unusable_fallback() {
        let sandbox = Sandbox::with_local_dirs();
        fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
        fs::create_dir_all(sandbox.home(UNIT_DIR)).unwrap();
        fs::write(sandbox.home(CONFIG), LANE_OFF).unwrap();

        // Isolated PATH with no host /usr/local/bin or /usr/bin, so any host `boat` cannot interfere.
        let sys_bin = sandbox.root.join("sys-bin");
        fs::create_dir_all(&sys_bin).unwrap();
        let cat = ["/usr/bin/cat", "/bin/cat"].into_iter().find(|p| Path::new(p).exists()).unwrap();
        std::os::unix::fs::symlink(cat, sys_bin.join("cat")).unwrap();
        let isolated_path = format!("{}:{}", sandbox.home(".local/bin").display(), sys_bin.display());
        let run_install = |args: &[&str]| {
            let out = sandbox.command(DRAWBAR).env("PATH", &isolated_path).args(args).output().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        // Unusable fallback (non-executable) leaves the shim off.
        let ascii_boat = sandbox.home(".ascii/bin/boat");
        fs::create_dir_all(ascii_boat.parent().unwrap()).unwrap();
        fs::write(&ascii_boat, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&ascii_boat, fs::Permissions::from_mode(0o644)).unwrap();
        let out = run_install(&["install"]);
        assert!(out.contains("left the boat shim off"), "{out}");
        assert!(sandbox.home(".local/bin/boat").symlink_metadata().is_err());

        // Alias ~/.ascii/bin/boat -> ~/.local/bin/boat is rejected even with --force.
        sandbox.write_script(".local/bin/boat", "#!/bin/sh\necho legacy\n");
        fs::remove_file(&ascii_boat).unwrap();
        std::os::unix::fs::symlink(sandbox.home(".local/bin/boat"), &ascii_boat).unwrap();
        let out = run_install(&["install", "--force"]);
        assert!(out.contains("left the boat shim off"), "{out}");
        assert_eq!(fs::read(sandbox.home(".local/bin/boat")).unwrap(), b"#!/bin/sh\necho legacy\n");
        fs::remove_file(sandbox.home(".local/bin/boat")).unwrap();
        fs::remove_file(&ascii_boat).unwrap();

        // Explicit invalid pool.boat leaves the shim off even when ~/.ascii/bin/boat is executable.
        fs::write(&ascii_boat, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&ascii_boat, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            sandbox.home(CONFIG),
            format!("{LANE_OFF}[pool]\nboat = \"{}\"\n", sandbox.root.join("missing-boat").display()),
        )
        .unwrap();
        let out = run_install(&["install"]);
        assert!(out.contains("left the boat shim off") && out.contains("pool.boat"), "{out}");
        assert!(sandbox.home(".local/bin/boat").symlink_metadata().is_err());

        // Unsetting invalid pool.boat lets plain install discover and record ~/.ascii/bin/boat.
        fs::write(sandbox.home(CONFIG), LANE_OFF).unwrap();
        let out = run_install(&["install"]);
        assert!(out.contains(&format!("calls the real boat at {}", ascii_boat.display())), "{out}");
        assert_eq!(fs::read_link(sandbox.home(".local/bin/boat")).unwrap(), sandbox.home(".local/opt/drawbar/drawbar"));
        assert_eq!(fs::read_link(sandbox.home(".local/opt/drawbar/real-boat")).unwrap(), ascii_boat);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn install_moves_cargo_lanes_old_config_into_drawbars_once() {
    let sandbox = Sandbox::with_lane();
    let old = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(
        &old,
        "offload_repos=acme/widgets:0.5:1 acme/gears\nscope=1\npool_max=acme/widgets:6\nbogus=1\noffload=sometimes\n",
    )
    .unwrap();
    fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
    fs::write(sandbox.home(CONFIG), "# mine\n[lane]\nenabled = true\n").unwrap();
    fs::set_permissions(sandbox.home(CONFIG), fs::Permissions::from_mode(0o600)).unwrap();

    let out = sandbox.ok(&["install"]);
    let moved = sandbox.home(".config/cargo-lane/config.moved-to-drawbar");
    for line in [
        format!("drawbar: moved cargo-lane's config from {} into {}:", old.display(), sandbox.home(CONFIG).display()),
        "drawbar:   moved offload_repos to lane.cargo.offload_repos".to_owned(),
        "drawbar:   moved scope to lane.cargo.scope".to_owned(),
        "drawbar:   moved pool_max to pool.cargo.repo_slots".to_owned(),
        "drawbar:   left bogus out: drawbar does not know it, and cargo-lane ignored it".to_owned(),
        "drawbar:   left offload out: `lane.cargo.offload` must be \"auto\", \"off\" or \"always\", not \"sometimes\""
            .to_owned(),
        format!("drawbar: renamed {} to {}", old.display(), moved.display()),
    ] {
        assert!(out.contains(&line), "{line}\n{out}");
    }
    let text = fs::read_to_string(sandbox.home(CONFIG)).unwrap();
    assert_eq!(
        text,
        "# mine\n[lane]\nenabled = true\n\n[lane.cargo]\noffload_repos = [\"acme/widgets:0.5:1\", \"acme/gears\"]\n\
         scope = \"on\"\n\n[pool.cargo]\nrepo_slots = { \"acme/widgets\" = 6 }\n"
    );
    assert_eq!(fs::metadata(sandbox.home(CONFIG)).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(old.symlink_metadata().is_err());
    assert!(moved.is_file());
    sandbox.assert_lane(true);

    let out = sandbox.ok(&["install"]);
    assert!(!out.contains("cargo-lane's config"), "{out}");
    fs::write(&old, "offload_repos=acme/other\n").unwrap();
    let out = sandbox.ok(&["install"]);
    assert!(
        out.contains(&format!("drawbar: left {} alone: drawbar moved cargo-lane's config into", old.display())),
        "{out}"
    );
    assert_eq!(fs::read_to_string(sandbox.home(CONFIG)).unwrap(), text);
    assert!(old.is_file());
    sandbox.ok(&["uninstall"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_lane_left_off_leaves_cargo_lanes_old_config_alone() {
    let sandbox = Sandbox::new();
    let old = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "offload=off\n").unwrap();
    let out = sandbox.ok(&["install"]);
    assert!(!out.contains("cargo-lane's config"), "{out}");
    assert_eq!(fs::read_to_string(&old).unwrap(), "offload=off\n");
    assert_eq!(fs::read_to_string(sandbox.home(CONFIG)).unwrap(), LANE_OFF);
}

#[cfg(target_os = "linux")]
#[test]
fn a_broken_config_leaves_cargo_lanes_old_config_where_it_is() {
    let sandbox = Sandbox::with_lane();
    let old = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "offload=off\n").unwrap();
    fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
    fs::write(sandbox.home(CONFIG), "[lane.cargo]\nbogus = 1\n").unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install"]);
    assert!(err.contains(&format!("drawbar: left {} where it is: drawbar ignores", old.display())), "{err}");
    assert!(err.contains("(unknown key `lane.cargo.bogus`); fix it and run drawbar install again"), "{err}");
    assert_eq!(sandbox.snapshot(), before, "install changes nothing until the old config can move");
}

#[cfg(target_os = "linux")]
#[test]
fn a_move_that_would_outgrow_drawbars_config_stops_install() {
    let sandbox = Sandbox::with_lane();
    let old = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "local_slots=1\n").unwrap();
    fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
    fs::write(sandbox.home(CONFIG), format!("# {}\n", "x".repeat(65_520))).unwrap();
    let before = sandbox.snapshot();
    let err = sandbox.refused(&["install"]);
    assert!(err.contains(&format!("drawbar: left {} where it is: its keys would take", old.display())), "{err}");
    assert!(err.contains("past 65536 bytes, which drawbar ignores"), "{err}");
    assert_eq!(sandbox.snapshot(), before, "install changes nothing until the old config can move");
}

#[cfg(target_os = "linux")]
#[test]
fn an_old_config_drawbar_cannot_reach_stops_install_before_it_changes_anything() {
    let sandbox = Sandbox::with_lane();
    let dir = sandbox.home(".config/cargo-lane");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config"), "local_slots=1\n").unwrap();
    let before = sandbox.snapshot();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
    let out = sandbox.drawbar(&["install"]);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains(&format!("drawbar: left {} where it is: cannot read", dir.join("config").display())), "{err}");
    assert_eq!(sandbox.snapshot(), before);
}

#[cfg(target_os = "linux")]
#[test]
fn an_old_config_that_cannot_be_renamed_fails_install_and_moves_on_the_next() {
    let sandbox = Sandbox::with_lane();
    let dir = sandbox.home(".config/cargo-lane");
    let old = dir.join("config");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&old, "local_slots=1\n").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let err = sandbox.refused(&["install"]);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(err.contains(&format!("drawbar: cannot rename {}", old.display())), "{err}");
    assert_eq!(fs::read_to_string(sandbox.home(CONFIG)).unwrap(), "[lane.cargo]\nlocal_slots = 1\n");
    sandbox.assert_lane(true);
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("drawbar:   left local_slots out:"), "{out}");
    assert!(old.symlink_metadata().is_err());
    assert_eq!(fs::read_to_string(sandbox.home(CONFIG)).unwrap(), "[lane.cargo]\nlocal_slots = 1\n");
    sandbox.ok(&["uninstall"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_lane_install_that_fails_moves_the_keys_but_leaves_cargo_lanes_old_config() {
    let sandbox = Sandbox::with_lane();
    let old = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "local_slots=1\n").unwrap();
    sandbox.fail_systemctl("daemon-reload", true);
    let err = sandbox.refused(&["install"]);
    assert!(err.contains("daemon-reload"), "{err}");
    assert_eq!(fs::read_to_string(&old).unwrap(), "local_slots=1\n");
    assert_eq!(fs::read_to_string(sandbox.home(CONFIG)).unwrap(), "[lane.cargo]\nlocal_slots = 1\n");
    sandbox.fail_systemctl("daemon-reload", false);
    let out = sandbox.ok(&["install"]);
    assert!(out.contains("drawbar:   left local_slots out:"), "{out}");
    assert!(old.symlink_metadata().is_err());
    sandbox.ok(&["uninstall"]);
}

#[cfg(target_os = "linux")]
#[test]
fn moved_keys_are_no_more_readable_than_in_cargo_lanes_old_config() {
    let sandbox = Sandbox::with_lane();
    let old = sandbox.home(".config/cargo-lane/config");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "golden_repos=acme/private\n").unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o600)).unwrap();
    sandbox.ok(&["install"]);
    assert_eq!(fs::read_to_string(sandbox.home(CONFIG)).unwrap(), "[lane.cargo]\ngolden_repos = [\"acme/private\"]\n");
    assert_eq!(mode(&sandbox.home(CONFIG)), 0o600);

    let moved = sandbox.home(".config/cargo-lane/config.moved-to-drawbar");
    fs::remove_file(&moved).unwrap();
    fs::write(&old, "local_slots=1\n").unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o640)).unwrap();
    fs::set_permissions(sandbox.home(CONFIG), fs::Permissions::from_mode(0o644)).unwrap();
    sandbox.ok(&["install"]);
    assert_eq!(mode(&sandbox.home(CONFIG)), 0o640);

    fs::remove_file(&moved).unwrap();
    fs::write(&old, "seed_timeout=5\n").unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(old.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(sandbox.home(CONFIG), fs::Permissions::from_mode(0o644)).unwrap();
    sandbox.ok(&["install"]);
    assert!(fs::read_to_string(sandbox.home(CONFIG)).unwrap().contains("seed_timeout = 5"));
    assert_eq!(mode(&sandbox.home(CONFIG)), 0o600, "a private directory kept the old file private");
    sandbox.ok(&["uninstall"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_linked_config_stays_linked_when_install_moves_keys_into_it() {
    let sandbox = Sandbox::with_lane();
    let old = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "local_slots=1\n").unwrap();
    let real = sandbox.root.join("dotfiles/config.toml");
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    fs::write(&real, "[lane]\nenabled = true\n").unwrap();
    fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
    symlink(&real, sandbox.home(CONFIG)).unwrap();
    sandbox.ok(&["install"]);
    assert_eq!(fs::read_link(sandbox.home(CONFIG)).unwrap(), real);
    assert_eq!(fs::read_to_string(&real).unwrap(), "[lane]\nenabled = true\n\n[lane.cargo]\nlocal_slots = 1\n");
    sandbox.ok(&["uninstall"]);
}

/// Runs `cargo build` through the installed lane with a `systemd-run` that records its arguments,
/// and returns them with the run's stderr.
#[cfg(target_os = "linux")]
fn scoped_build(sandbox: &Sandbox, extra: &[(&str, &str)]) -> (String, String) {
    let mut cmd = sandbox.with_real_cargo(sandbox.home(".local/bin/cargo"));
    let fake = sandbox.root.join("fake");
    let log = sandbox.root.join("systemd-run.log");
    let _ = fs::remove_file(&log);
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = --help ] && exit 0\necho \"$*\" >> '{}'\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
        log.display()
    );
    fs::write(fake.join("systemd-run"), script).unwrap();
    fs::set_permissions(fake.join("systemd-run"), fs::Permissions::from_mode(0o755)).unwrap();
    let work = sandbox.root.join("work");
    fs::create_dir_all(&work).unwrap();
    cmd.current_dir(&work).env("CARGO_LANE_SYSTEMD", "1").arg("build");
    for (name, value) in extra {
        cmd.env(name, value);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("real cargo build"), "{out:?}");
    (fs::read_to_string(&log).unwrap_or_default(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[cfg(target_os = "linux")]
#[test]
fn a_lane_run_takes_its_settings_from_drawbars_config() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    let (calls, err) = scoped_build(&sandbox, &[]);
    assert!(calls.contains("--slice=cargo-lane.slice"), "{calls}");
    assert!(!err.contains("drawbar:"), "{err}");

    fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
    fs::write(sandbox.home(CONFIG), "[lane.cargo]\nscope_slice = \"build.slice\"\n").unwrap();
    let (calls, err) = scoped_build(&sandbox, &[]);
    assert!(calls.contains("--slice=build.slice"), "{calls}");
    assert!(!err.contains("drawbar:"), "{err}");

    let old = sandbox.home(".config/cargo-lane/config");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "scope_slice=old.slice\n").unwrap();
    let (calls, err) = scoped_build(&sandbox, &[]);
    assert!(calls.contains("--slice=build.slice"), "the lane reads no old file: {calls}");
    assert!(!err.contains("drawbar:"), "{err}");
    sandbox.ok(&["install"]);
    assert!(old.with_file_name("config.moved-to-drawbar").exists());

    fs::write(sandbox.home(CONFIG), "[lane.cargo]\nscope_slice = \"wide-open.slice\"\nscope = \"off\"\nbogus = 1\n")
        .unwrap();
    let (calls, err) = scoped_build(&sandbox, &[]);
    assert!(calls.contains("--slice=cargo-lane.slice"), "a broken config keeps the cap: {calls}");
    let warnings: Vec<&str> = err.lines().filter(|line| line.starts_with("drawbar:")).collect();
    assert_eq!(warnings.len(), 1, "{err}");
    assert!(warnings[0].contains("unknown key `lane.cargo.bogus`"), "{err}");
    sandbox.ok(&["uninstall"]);
}

#[cfg(target_os = "linux")]
#[test]
fn an_agent_override_cannot_move_the_lane_out_of_its_slice() {
    let sandbox = Sandbox::with_lane();
    sandbox.ok(&["install"]);
    let over = sandbox.root.join("override.toml");
    fs::write(&over, "[lane.cargo]\nscope_slice = \"wide-open.slice\"\n").unwrap();
    fs::create_dir_all(sandbox.home(".config/drawbar")).unwrap();
    fs::write(sandbox.home(CONFIG), "[lane]\nenabled = true\n").unwrap();
    let over_shown = over.display().to_string();
    let (calls, err) = scoped_build(&sandbox, &[("CARGO_LANE_CONFIG", &over_shown), ("CLAUDECODE", "1")]);
    assert!(calls.contains("--slice=cargo-lane.slice"), "{calls}");
    assert!(err.contains("cargo-lane: ignoring lane.cargo.scope_slice = \"wide-open.slice\" from"), "{err}");
    let decisions = fs::read_to_string(sandbox.home(".local/state/cargo-lane/decisions.jsonl")).unwrap();
    assert!(decisions.contains("\"decision\":\"override-refused\""), "{decisions}");
    let (calls, _) = scoped_build(&sandbox, &[("CARGO_LANE_CONFIG", &over_shown)]);
    assert!(calls.contains("--slice=wide-open.slice"), "outside an agent session the override replaces: {calls}");
    sandbox.ok(&["uninstall"]);
}
