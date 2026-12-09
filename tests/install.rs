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
    fn new() -> Self {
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
    let sandbox = Sandbox::new();
    sandbox.ok(&["install"]);
    sandbox.assert_installed();
    assert_eq!(fs::read_to_string(sandbox.home(".gitconfig")).unwrap(), BLOCK);

    let out = sandbox.ok(&["uninstall"]);
    assert!(out.contains("which install created"), "{out}");
    let left: Vec<_> = sandbox.snapshot().into_iter().collect();
    assert_eq!(
        left,
        [
            (PathBuf::from(".local"), Entry::Dir),
            (PathBuf::from(".local/bin"), Entry::Dir),
            (PathBuf::from(".local/opt"), Entry::Dir),
        ]
    );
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
