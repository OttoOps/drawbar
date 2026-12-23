#![cfg(unix)]

mod fake_releases;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");

struct Sandbox {
    root: PathBuf,
    real_git: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-st-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("work")).unwrap();
        let sandbox = Self { real_git: root.join("real/git"), root };
        sandbox.fake_git("2.56.1");
        sandbox
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn home(&self, rel: &str) -> PathBuf {
        self.root.join("home").join(rel)
    }

    fn fake_git(&self, version: &str) {
        fs::create_dir_all(self.real_git.parent().unwrap()).unwrap();
        let tmp = self.at("real/.git.tmp");
        fs::write(&tmp, format!("#!/bin/sh\n[ \"$1\" = config ] && exit 1\necho 'git version {version}'\n")).unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&tmp, &self.real_git).unwrap();
    }

    fn fake_git_failing_config(&self) {
        let tmp = self.at("real/.git.tmp");
        let script = "#!/bin/sh\nif [ \"$1\" = config ]; then echo 'fatal: bad config line 1' >&2; exit 128; fi\necho 'git version 2.56.1'\n";
        fs::write(&tmp, script).unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&tmp, &self.real_git).unwrap();
    }

    fn config(&self, body: &str) -> PathBuf {
        let path = self.home(".config/drawbar/config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        path
    }

    fn repo(&self, rel: &str, entries: u32) -> PathBuf {
        let root = self.at(rel);
        fs::create_dir_all(root.join(".git")).unwrap();
        let mut index = b"DIRC".to_vec();
        index.extend_from_slice(&2u32.to_be_bytes());
        index.extend_from_slice(&entries.to_be_bytes());
        index.extend_from_slice(&[0; 20]);
        fs::write(root.join(".git/index"), index).unwrap();
        root
    }

    fn install_layout(&self) {
        let binary = self.home(".local/opt/drawbar/drawbar");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::create_dir_all(self.home(".local/bin")).unwrap();
        fs::copy(DRAWBAR, &binary).unwrap();
        for name in ["git", "drawbar"] {
            symlink(&binary, self.home(".local/bin").join(name)).unwrap();
        }
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>, cwd: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.home(""))
            .env("XDG_CONFIG_HOME", self.home(".config"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("DRAWBAR_REAL_GIT", &self.real_git)
            .current_dir(cwd)
            .stdin(Stdio::null());
        cmd
    }

    fn status_in(&self, cwd: &Path, args: &[&str]) -> Output {
        self.command(DRAWBAR, cwd).arg("status").args(args).output().unwrap()
    }

    fn text_in(&self, cwd: &Path) -> String {
        let out = self.status_in(cwd, &[]);
        assert!(out.status.success(), "status failed: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn json_in(&self, cwd: &Path) -> Value {
        let out = self.status_in(cwd, &["--json"]);
        assert!(out.status.success(), "status --json failed: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).expect("status --json prints one JSON object")
    }

    fn json(&self) -> Value {
        self.json_in(&self.at("work"))
    }

    fn text(&self) -> String {
        self.text_in(&self.at("work"))
    }

    fn cache_file(&self) -> PathBuf {
        self.at("cache/drawbar/real-git.cache")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn s(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

fn link<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["install"]["links"].as_array().unwrap().iter().find(|l| l["name"] == name).unwrap()
}

#[test]
fn reports_all_five_items_for_an_empty_home_and_writes_nothing() {
    let sb = Sandbox::new();
    let report = sb.json();

    for name in ["git", "drawbar"] {
        let entry = link(&report, name);
        assert_eq!(entry["path"], s(&sb.home(&format!(".local/bin/{name}"))));
        assert_eq!(entry["state"], "missing");
        assert_eq!(entry["drawbar"], false);
        assert_eq!(entry["target"], Value::Null);
    }
    assert_eq!(report["install"]["binary"]["path"], s(&sb.home(".local/opt/drawbar/drawbar")));
    assert_eq!(report["install"]["binary"]["present"], false);

    assert_eq!(report["real_git"]["path"], s(&sb.real_git));
    assert_eq!(report["real_git"]["version"], "2.56.1");

    assert_eq!(report["cache"]["path"], s(&sb.cache_file()));
    assert_eq!(report["cache"]["state"], "missing");

    assert_eq!(report["config"]["path"], s(&sb.home(".config/drawbar/config.toml")));
    assert_eq!(report["config"]["state"], "absent");
    assert_eq!(report["config"]["ignored_reason"], Value::Null);
    assert_eq!(report["config"]["settings"]["fsmonitor"]["mode"], "auto");
    assert_eq!(report["config"]["settings"]["fsmonitor"]["min_tracked_files"], 3000);
    assert_eq!(report["config"]["settings"]["lease"]["timeout_secs"], 120);
    assert_eq!(report["config"]["settings"]["lease"]["suppress_auto_gc"], true);
    assert_eq!(report["config"]["settings"]["lease"]["fetch_stall_secs"], 60);

    assert_eq!(report["env"]["DRAWBAR_REAL_GIT"], s(&sb.real_git));

    assert_eq!(report["fsmonitor"]["repo"], Value::Null);
    assert_eq!(report["fsmonitor"]["qualifies"], false);
    assert_eq!(report["fsmonitor"]["verdict"], "no-repo");

    let text = sb.text();
    for expected in [
        format!("{}: missing", sb.home(".local/bin/git").display()),
        format!("{}: git 2.56.1", sb.real_git.display()),
        format!("{}: missing: the next git call writes it", sb.cache_file().display()),
        format!("{}: absent, using the defaults", sb.home(".config/drawbar/config.toml").display()),
        "fsmonitor.mode = \"auto\"".to_owned(),
        "no core.fsmonitor: not inside a git repository".to_owned(),
    ] {
        assert!(text.contains(&expected), "missing {expected:?} in:\n{text}");
    }

    assert!(!sb.cache_file().exists(), "status wrote the resolve cache");
    assert!(!sb.home(".config").exists(), "status wrote a config file");
}

#[test]
fn reports_installed_and_foreign_entries() {
    let sb = Sandbox::new();
    sb.install_layout();
    let report = sb.json();
    let binary = sb.home(".local/opt/drawbar/drawbar");
    let binary_text = s(&binary);
    for name in ["git", "drawbar"] {
        let entry = link(&report, name);
        assert_eq!(entry["state"], "installed");
        assert_eq!(entry["drawbar"], true);
        assert_eq!(entry["target"], binary_text);
    }
    assert_eq!(report["install"]["binary"]["present"], true);
    assert!(sb.text().contains(&format!("{}: drawbar, links to {binary_text}", sb.home(".local/bin/git").display())));

    fs::set_permissions(&binary, fs::Permissions::from_mode(0o641)).unwrap();
    let report = sb.json();
    assert_eq!(link(&report, "git")["state"], "installed");
    assert_eq!(link(&report, "git")["drawbar"], false);
    assert_eq!(report["install"]["binary"]["present"], false);
    assert!(sb.text().contains("not drawbar: the installed copy is missing or not executable"));
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();

    let git = sb.home(".local/bin/git");
    fs::remove_file(&git).unwrap();
    fs::write(&git, "#!/bin/sh\nexec /usr/bin/git \"$@\"\n").unwrap();
    let drawbar = sb.home(".local/bin/drawbar");
    fs::remove_file(&drawbar).unwrap();
    fs::copy(DRAWBAR, &drawbar).unwrap();
    let report = sb.json();
    assert_eq!(link(&report, "git")["state"], "other");
    assert_eq!(link(&report, "git")["drawbar"], false);
    assert_eq!(link(&report, "drawbar")["state"], "other");
    assert_eq!(link(&report, "drawbar")["drawbar"], true);
    let text = sb.text();
    assert!(text.contains(&format!("{}: not drawbar", git.display())), "{text}");
    assert!(text.contains(&format!("{}: a drawbar binary drawbar install did not place", drawbar.display())), "{text}");
}

#[test]
fn reports_the_resolve_cache_as_the_shim_left_it() {
    let sb = Sandbox::new();
    fs::create_dir_all(sb.at("bin")).unwrap();
    symlink(DRAWBAR, sb.at("bin/git")).unwrap();
    let shim = sb.command(sb.at("bin/git"), &sb.at("work")).arg("--version").output().unwrap();
    assert!(shim.status.success(), "{}", String::from_utf8_lossy(&shim.stderr));
    assert!(sb.cache_file().exists());

    let report = sb.json();
    assert_eq!(report["cache"]["state"], "fresh");
    assert_eq!(report["cache"]["real_git"]["path"], s(&sb.real_git));
    assert_eq!(report["cache"]["real_git"]["version"], "2.56.1");

    sb.fake_git("2.56.2");
    let before = fs::read(sb.cache_file()).unwrap();
    let report = sb.json();
    assert_eq!(report["cache"]["state"], "stale");
    assert_eq!(report["real_git"]["version"], "2.56.2");
    assert_eq!(fs::read(sb.cache_file()).unwrap(), before, "status rewrote the resolve cache");
    assert!(sb.text().contains("stale: the next git call probes again and rewrites it"));
}

#[test]
fn reports_the_real_git_from_a_fresh_cache_as_the_shim_uses_it() {
    let sb = Sandbox::new();
    let version = sb.at("real/version");
    fs::write(&version, "2.56.1").unwrap();
    let script = format!("#!/bin/sh\necho \"git version $(cat '{}')\"\n", version.display());
    fs::write(&sb.real_git, script).unwrap();
    fs::create_dir_all(sb.at("bin")).unwrap();
    symlink(DRAWBAR, sb.at("bin/git")).unwrap();
    let shim = sb.command(sb.at("bin/git"), &sb.at("work")).arg("--version").output().unwrap();
    assert!(shim.status.success(), "{}", String::from_utf8_lossy(&shim.stderr));

    fs::write(&version, "2.54.0").unwrap();
    let report = sb.json();
    assert_eq!(report["cache"]["state"], "fresh");
    assert_eq!(report["real_git"]["version"], "2.56.1");
}

#[test]
fn reports_loaded_config_settings() {
    let sb = Sandbox::new();
    let path = sb.config(
        "[fsmonitor]\nmode = \"always\"\nmin_tracked_files = 10\ninclude = [\"~/src/acme\"]\n\
         exclude = [\"/srv/widgets\"]\n\n[lease]\ntimeout_secs = 30\nsuppress_auto_gc = false\n\n\
         [worktree]\nroots = [\"~/src/acme\"]\n",
    );
    let report = sb.json();
    assert_eq!(report["config"]["path"], s(&path));
    assert_eq!(report["config"]["state"], "loaded");
    let settings = &report["config"]["settings"];
    assert_eq!(settings["fsmonitor"]["mode"], "always");
    assert_eq!(settings["fsmonitor"]["min_tracked_files"], 10);
    assert_eq!(settings["fsmonitor"]["include"], serde_json::json!([s(&sb.home("src/acme"))]));
    assert_eq!(settings["fsmonitor"]["exclude"], serde_json::json!(["/srv/widgets"]));
    assert_eq!(settings["lease"]["timeout_secs"], 30);
    assert_eq!(settings["lease"]["suppress_auto_gc"], false);
    assert_eq!(settings["worktree"]["roots"], serde_json::json!([s(&sb.home("src/acme"))]));
    assert_eq!(settings["worktree"]["roots_from"], "config");

    let text = sb.text();
    assert!(text.contains(&format!("{}: loaded", path.display())), "{text}");
    assert!(text.contains("fsmonitor.exclude = [\"/srv/widgets\"]"), "{text}");
    assert!(text.contains("lease.timeout_secs = 30"), "{text}");
    assert!(
        text.contains(&format!("worktree.roots = [{:?}] (from the config file)", s(&sb.home("src/acme")))),
        "{text}"
    );
}

#[test]
fn reports_discovered_worktree_roots_when_the_config_sets_none() {
    let sb = Sandbox::new();
    let widgets = sb.at("acme/widgets/.git");
    let gadgets = sb.at("acme/gadgets/.git");
    fs::create_dir_all(widgets.join("worktrees/feat")).unwrap();
    fs::create_dir_all(&gadgets).unwrap();
    let registry = sb.home(".local/state/drawbar/repositories");
    drawbar::registry::record(&registry, &widgets).unwrap();
    drawbar::registry::record(&registry, &gadgets).unwrap();

    let worktree = &sb.json()["config"]["settings"]["worktree"];
    assert_eq!(worktree["roots"], serde_json::json!([s(&sb.at("acme/widgets"))]));
    assert_eq!(worktree["roots_from"], "discovered");
    assert_eq!(worktree["roots_problems"], serde_json::json!([]));
    let text = sb.text();
    assert!(
        text.contains(&format!(
            "worktree.roots = [{:?}] (unset; discovered from the repositories the shim leased in)",
            s(&sb.at("acme/widgets"))
        )),
        "{text}"
    );
}

#[test]
fn reports_the_maintained_repositories_with_their_last_maintenance() {
    let sb = Sandbox::new();
    let widgets = sb.at("acme/widgets/.git");
    fs::create_dir_all(widgets.join("worktrees/feat")).unwrap();
    drawbar::registry::record(&sb.home(".local/state/drawbar/repositories"), &widgets).unwrap();
    let gadgets = sb.at("acme/gadgets");
    fs::create_dir_all(gadgets.join(".git")).unwrap();
    sb.config(&format!("[worktree]\nroots = [{:?}]\n", s(&gadgets)));

    let report = sb.json();
    assert_eq!(
        report["maintenance"],
        serde_json::json!({
            "repos": [
                { "path": s(&sb.at("acme/widgets")), "last_maintained": null },
                { "path": s(&gadgets), "last_maintained": null },
            ],
            "problems": [],
        })
    );
    let text = sb.text();
    assert!(
        text.contains(&format!("\nmaintenance\n  {}: not maintained yet\n", sb.at("acme/widgets").display())),
        "{text}"
    );

    let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 3600 + 30);
    let stamp = fs::File::create(widgets.join("drawbar-maintenance.stamp")).unwrap();
    stamp.set_modified(two_hours_ago).unwrap();
    let secs = two_hours_ago.duration_since(UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(sb.json()["maintenance"]["repos"][0]["last_maintained"], secs);
    let text = sb.text();
    assert!(text.contains(&format!("  {}: maintained 2h ago\n", sb.at("acme/widgets").display())), "{text}");
    assert!(text.contains(&format!("  {}: not maintained yet\n", gadgets.display())), "{text}");
}

#[test]
fn reports_no_maintained_repositories_and_why_a_source_could_not_be_read() {
    let sb = Sandbox::new();
    let text = sb.text();
    assert!(text.contains("\nmaintenance\n  no repositories are registered for maintenance\n"), "{text}");

    sb.fake_git_failing_config();
    let report = sb.json();
    assert_eq!(report["maintenance"]["repos"], serde_json::json!([]));
    assert_eq!(
        report["maintenance"]["problems"],
        serde_json::json!(["cannot read maintenance.repo: bad config line 1"])
    );
    assert!(sb.text().contains("  cannot read maintenance.repo: bad config line 1\n"));
}

#[test]
fn reports_an_ignored_config_with_its_reason() {
    let sb = Sandbox::new();
    sb.config("[fsmonitor]\nmode = \"sometimes\"\n");
    let report = sb.json();
    assert_eq!(report["config"]["state"], "ignored");
    let reason = report["config"]["ignored_reason"].as_str().unwrap();
    assert!(reason.contains("fsmonitor.mode"), "{reason}");
    assert_eq!(report["config"]["settings"]["fsmonitor"]["mode"], "auto");

    sb.config("[lease\n");
    let report = sb.json();
    assert_eq!(report["config"]["state"], "ignored");
    assert!(report["config"]["ignored_reason"].as_str().unwrap().contains("invalid TOML"));
    assert!(sb.text().contains("ignored, using the defaults: invalid TOML"));
}

#[test]
fn judges_the_current_repository_for_fsmonitor() {
    let sb = Sandbox::new();
    let big = sb.repo("src/big", 5000);
    let small = sb.repo("src/small", 10);

    let report = sb.json_in(&big.join("."));
    assert_eq!(report["fsmonitor"]["repo"], s(&big));
    assert_eq!(report["fsmonitor"]["tracked_files"], 5000);
    assert_eq!(report["fsmonitor"]["qualifies"], true);
    assert_eq!(report["fsmonitor"]["verdict"], "qualifies");
    let text = sb.text_in(&big);
    assert!(text.contains(&format!("{}, 5000 tracked files", big.display())), "{text}");
    assert!(text.contains("gets core.fsmonitor: its tracked files reach fsmonitor.min_tracked_files"), "{text}");

    fs::create_dir_all(small.join("deep/dir")).unwrap();
    let report = sb.json_in(&small.join("deep/dir"));
    assert_eq!(report["fsmonitor"]["repo"], s(&small));
    assert_eq!(report["fsmonitor"]["qualifies"], false);
    assert_eq!(report["fsmonitor"]["verdict"], "below-threshold");
    assert_eq!(report["fsmonitor"]["reason"], "10 tracked files, below fsmonitor.min_tracked_files (3000)");

    sb.config(&format!("[fsmonitor]\ninclude = [\"{}\"]\nexclude = [\"{}\"]\n", small.display(), big.display()));
    assert_eq!(sb.json_in(&big)["fsmonitor"]["verdict"], "excluded");
    let report = sb.json_in(&small);
    assert_eq!(report["fsmonitor"]["verdict"], "qualifies");
    assert_eq!(report["fsmonitor"]["reason"], "an fsmonitor.include entry covers it");

    sb.config("[fsmonitor]\nmode = \"never\"\n");
    assert_eq!(sb.json_in(&big)["fsmonitor"]["verdict"], "never");

    sb.config("");
    sb.fake_git("2.54.0");
    let report = sb.json_in(&big);
    assert_eq!(report["fsmonitor"]["verdict"], "old-git");
    assert_eq!(report["fsmonitor"]["reason"], "the real git is older than 2.55.0");
}

#[test]
fn reports_a_real_git_that_does_not_resolve() {
    let sb = Sandbox::new();
    let big = sb.repo("src/big", 5000);
    let out = sb.command(DRAWBAR, &big).env("DRAWBAR_REAL_GIT", DRAWBAR).args(["status", "--json"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let error = report["real_git"]["error"].as_str().unwrap();
    assert!(error.contains("DRAWBAR_REAL_GIT"), "{error}");
    assert_eq!(report["fsmonitor"]["repo"], s(&big));
    assert_eq!(report["fsmonitor"]["qualifies"], false);
    assert_eq!(report["fsmonitor"]["verdict"], "unknown");
}

#[test]
fn prints_help_and_refuses_bad_arguments() {
    let sb = Sandbox::new();
    let help = sb.status_in(&sb.at("work"), &["--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).starts_with("Usage: drawbar status [--json]"));

    let bad = sb.status_in(&sb.at("work"), &["--verbose"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown argument '--verbose'"));

    let top = sb.command(DRAWBAR, &sb.at("work")).arg("--help").output().unwrap();
    assert!(String::from_utf8_lossy(&top.stdout).contains("\n  status "));
}

#[test]
fn drawbard_is_reported_with_its_socket_and_unit() {
    let sb = Sandbox::new();
    let report = sb.json();
    assert_eq!(report["drawbard"]["state"], "no-runtime-dir");
    assert_eq!(report["drawbard"]["socket"], Value::Null);
    assert_eq!(report["drawbard"]["expected_protocol"], 2);
    assert!(sb.text().contains("\ndrawbard\n  XDG_RUNTIME_DIR is not set"), "{}", sb.text());

    fs::create_dir_all(sb.home(".config/systemd/user")).unwrap();
    fs::write(sb.home(".config/systemd/user/drawbard.service"), drawbar::install::DRAWBARD_UNIT).unwrap();
    let out =
        sb.command(DRAWBAR, &sb.at("work")).env("XDG_RUNTIME_DIR", sb.at("run")).args(["status", "--json"]).output();
    let report: Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
    let drawbard = &report["drawbard"];
    assert_eq!(drawbard["state"], "not-running");
    assert_eq!(drawbard["socket"], s(&sb.at("run/drawbar/drawbard.sock")));
    assert_eq!(drawbard["unit"]["installed"], true);
    assert_eq!(drawbard["unit"]["path"], s(&sb.home(".config/systemd/user/drawbard.service")));
    assert_eq!(report["config"]["settings"]["drawbard"]["coalesce_ttl_secs"], 0);
    assert_eq!(report["config"]["settings"]["drawbard"]["share_worktrees"], false);
    assert_eq!(report["config"]["settings"]["drawbard"]["key_ignore_env"], serde_json::json!([]));

    std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
        .create(sb.at("run/drawbar"))
        .unwrap();
    fs::write(sb.at("run/drawbar/drawbard.sock"), "").unwrap();
    let out =
        sb.command(DRAWBAR, &sb.at("work")).env("XDG_RUNTIME_DIR", sb.at("run")).args(["status", "--json"]).output();
    let report: Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
    assert_eq!(report["drawbard"]["state"], "not-a-socket");

    fs::write(sb.home(".config/systemd/user/drawbard.service"), "[Service]\nExecStart=/bin/true\n").unwrap();
    let report = sb.json();
    assert_eq!(report["drawbard"]["unit"]["state"], "foreign");
    assert_eq!(report["drawbard"]["unit"]["installed"], false);
    assert!(sb.text().contains("drawbard.service: not drawbar's"), "{}", sb.text());
}

fn release_cache(sb: &Sandbox) -> PathBuf {
    sb.at("cache/drawbar").join(drawbar::update::cache::FILE)
}

fn cache_release(sb: &Sandbox, releases: &fake_releases::FakeReleases, latest: &str, checked: u64) {
    let base = drawbar::update::releases_base(releases.base()).unwrap();
    let entry = drawbar::update::cache::Entry { latest: drawbar::update::Version::parse(latest).unwrap(), checked };
    drawbar::update::cache::write(&release_cache(sb), &base, &fake_releases::host_target(), &entry).unwrap();
}

fn status_against(sb: &Sandbox, releases: &fake_releases::FakeReleases, args: &[&str]) -> Output {
    let out = sb
        .command(DRAWBAR, &sb.at("work"))
        .env("DRAWBAR_RELEASES_URL", releases.base())
        .arg("status")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "status failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    out
}

fn cache_snapshot(sb: &Sandbox) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    let Ok(dir) = fs::read_dir(sb.at("cache/drawbar")) else { return Vec::new() };
    let mut files: Vec<_> = dir
        .map(|entry| {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            (s(&path), fs::read(&path).unwrap_or_default(), meta.modified().unwrap())
        })
        .collect();
    files.sort();
    files
}

#[test]
fn names_a_newer_cached_release_without_reaching_the_network() {
    let sb = Sandbox::new();
    let releases = fake_releases::FakeReleases::start();
    releases.stall("/latest");
    cache_release(&sb, &releases, "99.0.0", drawbar::update::cache::now());
    let before = cache_snapshot(&sb);

    let text = String::from_utf8(status_against(&sb, &releases, &[]).stdout).unwrap();
    let header = format!(
        "drawbar {}\n  drawbar 99.0.0 is available: run `drawbar update`\n\ninstall\n",
        env!("CARGO_PKG_VERSION")
    );
    assert!(text.starts_with(&header), "{text}");
    let report: Value = serde_json::from_slice(&status_against(&sb, &releases, &["--json"]).stdout).unwrap();
    assert_eq!(report["update_available"], "99.0.0");

    assert_eq!(releases.requests(), Vec::<String>::new());
    assert_eq!(cache_snapshot(&sb), before, "status changed the release cache");
}

#[test]
fn says_nothing_about_updates_without_a_fresh_newer_cached_release() {
    let now = drawbar::update::cache::now();
    let week = drawbar::update::HINT_MAX_AGE_SECS;
    type Setup = fn(&Sandbox, &fake_releases::FakeReleases, u64, u64);
    let cases: [(&str, Setup); 7] = [
        ("missing", |_, _, _, _| {}),
        ("current", |sb, r, now, _| cache_release(sb, r, env!("CARGO_PKG_VERSION"), now)),
        ("older", |sb, r, now, _| cache_release(sb, r, "0.0.1", now)),
        ("stale", |sb, r, now, week| cache_release(sb, r, "99.0.0", now - week)),
        ("malformed", |sb, r, now, _| {
            cache_release(sb, r, "99.0.0", now);
            fs::write(release_cache(sb), "{\"entries\": not json").unwrap();
        }),
        ("unreadable", |sb, r, now, _| {
            cache_release(sb, r, "99.0.0", now);
            fs::remove_file(release_cache(sb)).unwrap();
            fs::create_dir(release_cache(sb)).unwrap();
        }),
        ("shared", |sb, r, now, _| {
            cache_release(sb, r, "99.0.0", now);
            fs::set_permissions(sb.at("cache/drawbar"), fs::Permissions::from_mode(0o777)).unwrap();
        }),
    ];
    for (name, setup) in cases {
        let sb = Sandbox::new();
        let releases = fake_releases::FakeReleases::start();
        releases.stall("/latest");
        setup(&sb, &releases, now, week);
        let before = cache_snapshot(&sb);

        let text = String::from_utf8(status_against(&sb, &releases, &[]).stdout).unwrap();
        assert!(!text.contains("is available"), "{name}: {text}");
        let report: Value = serde_json::from_slice(&status_against(&sb, &releases, &["--json"]).stdout).unwrap();
        assert_eq!(report["update_available"], Value::Null, "{name}");

        assert_eq!(releases.requests(), Vec::<String>::new(), "{name}");
        assert_eq!(cache_snapshot(&sb), before, "{name}: status changed the release cache");
        assert!(name != "missing" || !release_cache(&sb).exists(), "status wrote the release cache");
    }
}

fn event_log(sb: &Sandbox) -> PathBuf {
    sb.home(".local/state/drawbar/events.jsonl")
}

fn private_parents(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let tmp = std::env::temp_dir().canonicalize().unwrap();
    for dir in path.ancestors().skip(1).take_while(|dir| dir.starts_with(&tmp) && *dir != tmp) {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn write_log(path: &Path, lines: &[String]) {
    private_parents(path);
    fs::write(path, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

#[test]
fn counts_fetches_requests_and_lease_waits_from_the_last_day_of_the_event_log() {
    let sb = Sandbox::new();
    let t = now() - 60;
    let old = now() - 2 * 24 * 60 * 60;
    let record = |t: u64, src: &str, event: &str, rest: &str| {
        format!(r#"{{"t":{t},"v":1,"src":"{src}","pid":7,"event":"{event}"{rest}}}"#)
    };
    write_log(
        &PathBuf::from(format!("{}.1", event_log(&sb).display())),
        &[
            record(
                t,
                "drawbard",
                "fetch",
                r#","repo":"/srv/acme.git","waiters":2,"ms":800,"lease_wait_ms":30,"exit":0"#,
            ),
            record(old, "drawbard", "fetch", r#","ms":800,"lease_wait_ms":99999,"exit":0"#),
        ],
    );
    write_log(
        &event_log(&sb),
        &[
            record(t, "drawbard", "joined", r#","repo":"/srv/acme.git","exit":0"#),
            record(t, "drawbard", "reused", r#","repo":"/srv/acme.git","exit":0"#),
            "not json".to_owned(),
            record(t, "drawbard", "fallback", r#","reason":"repository-changed","ms":5,"lease_wait_ms":200"#),
            record(t, "drawbard", "fallback", r#","reason":"undelivered""#),
            record(t, "drawbard", "refused", r#","reason":"not-a-fetch""#),
            record(t, "drawbard", "lease", r#","cmd":"fetch","wait_ms":120000,"outcome":"timed-out","exit":75"#),
            record(t, "shim", "lease", r#","cmd":"gc","wait_ms":150,"outcome":"acquired""#),
            format!(r#"{{"t":{t},"v":2,"src":"drawbard","event":"joined"}}"#),
            r#"{"t":1,"v":1,"src":"drawbard","event":"fet"#.to_owned(),
        ],
    );

    let events = &sb.json()["events"];
    assert_eq!(events["path"], s(&event_log(&sb)));
    assert_eq!(events["state"], "read");
    assert_eq!(events["error"], Value::Null);
    assert_eq!(events["window_secs"], 86400);
    assert_eq!(events["fetches_run"], 2);
    assert_eq!(events["requests_served"], 4);
    assert_eq!(events["fetch_failures"], serde_json::json!({}));
    assert_eq!(events["lease_waits"], 4);
    assert_eq!(events["lease_wait_ms"], serde_json::json!({"p50": 150, "p95": 120000}));

    let text = sb.text();
    for expected in [
        "events, last 24 hours".to_owned(),
        format!("{}: read", event_log(&sb).display()),
        "drawbard: 2 fetches run for 4 requests served".to_owned(),
        "fetch failures: none".to_owned(),
        "lease waits: 4 logged, p50 150 ms, p95 120000 ms".to_owned(),
    ] {
        assert!(text.contains(&expected), "missing {expected:?} in:\n{text}");
    }
}

#[test]
fn counts_fetch_failures_by_class_in_text_and_json() {
    let sb = Sandbox::new();
    let t = now() - 60;
    let record =
        |event: &str, rest: &str| format!(r#"{{"t":{t},"v":1,"src":"drawbard","pid":7,"event":"{event}"{rest}}}"#);
    write_log(
        &PathBuf::from(format!("{}.1", event_log(&sb).display())),
        &[
            record(
                "fetch",
                r#","repo":"/srv/acme.git","waiters":2,"ms":400,"lease_wait_ms":10,"exit":128,"error":"missing-ref","stderr":"fatal: couldn't find remote ref gone""#,
            ),
            record("joined", r#","repo":"/srv/acme.git","exit":128,"error":"missing-ref""#),
        ],
    );
    write_log(
        &event_log(&sb),
        &[
            record(
                "fetch",
                r#","repo":"/srv/acme.git","waiters":1,"ms":300,"lease_wait_ms":5,"exit":128,"error":"missing-ref""#,
            ),
            record(
                "fetch",
                r#","repo":"/srv/acme.git","waiters":1,"ms":200,"lease_wait_ms":5,"exit":128,"error":"auth""#,
            ),
            record(
                "fallback",
                r#","reason":"output-too-large","repo":"/srv/acme.git","waiters":1,"ms":150,"lease_wait_ms":5,"exit":128,"error":"timeout""#,
            ),
            record("fetch", r#","repo":"/srv/acme.git","waiters":1,"ms":100,"lease_wait_ms":5,"exit":0"#),
            record("lease", r#","cmd":"fetch","wait_ms":1000,"outcome":"timed-out","exit":75"#),
        ],
    );

    let events = &sb.json()["events"];
    assert_eq!(events["fetches_run"], 5);
    assert_eq!(events["fetch_failures"], serde_json::json!({"auth": 1, "missing-ref": 2, "timeout": 1}));

    let text = sb.text();
    assert!(
        text.contains("  fetch failures: 4 (auth: 1, missing-ref: 2, timeout: 1)\n"),
        "missing failure counts in:\n{text}"
    );
}

#[test]
fn a_missing_or_empty_event_log_is_no_data_and_is_not_created() {
    let sb = Sandbox::new();
    let events = &sb.json()["events"];
    assert_eq!(events["state"], "missing");
    assert_eq!((events["fetches_run"].as_u64(), events["requests_served"].as_u64()), (Some(0), Some(0)));
    assert_eq!((events["lease_waits"].as_u64(), &events["lease_wait_ms"]), (Some(0), &Value::Null));
    assert!(sb.text().contains(&format!("{}: no data: nothing has been logged yet", event_log(&sb).display())));
    assert!(!sb.home(".local/state").exists(), "status made the state directory");

    write_log(&event_log(&sb), &[]);
    let events = &sb.json()["events"];
    assert_eq!(events["state"], "read");
    assert_eq!((events["fetches_run"].as_u64(), events["requests_served"].as_u64()), (Some(0), Some(0)));
    assert_eq!(events["lease_wait_ms"], Value::Null);
    assert!(sb.text().contains("lease waits: none logged"));
}

#[test]
fn an_event_log_that_cannot_be_read_is_no_data_and_does_not_hang_status() {
    let sb = Sandbox::new();
    let log = event_log(&sb);
    private_parents(&log);
    assert!(Command::new("mkfifo").arg(&log).status().unwrap().success());
    let events = &sb.json()["events"];
    assert_eq!(events["state"], "unreadable");
    assert_eq!(events["requests_served"], 0);
    assert!(events["error"].as_str().unwrap().contains("not this user's regular file"));
    assert!(sb.text().contains(&format!("{}: no data: cannot read it: ", log.display())));

    fs::remove_file(&log).unwrap();
    let elsewhere = sb.at("elsewhere.jsonl");
    write_log(&elsewhere, &[format!(r#"{{"t":{},"v":1,"src":"drawbard","event":"joined"}}"#, now())]);
    symlink(&elsewhere, &log).unwrap();
    let events = &sb.json()["events"];
    assert_eq!((events["state"].as_str(), events["requests_served"].as_u64()), (Some("unreadable"), Some(0)));

    fs::remove_file(&log).unwrap();
    write_log(&log, &[format!(r#"{{"t":{},"v":1,"src":"drawbard","event":"joined"}}"#, now())]);
    fs::set_permissions(sb.home(".local/state"), fs::Permissions::from_mode(0o777)).unwrap();
    let events = &sb.json()["events"];
    assert_eq!((events["state"].as_str(), events["requests_served"].as_u64()), (Some("unreadable"), Some(0)));
    assert!(events["error"].as_str().unwrap().contains("other users can write to"));
}

#[test]
fn a_rotated_log_still_counts_when_the_live_one_cannot_be_read() {
    let sb = Sandbox::new();
    let log = event_log(&sb);
    write_log(
        &PathBuf::from(format!("{}.1", log.display())),
        &[format!(r#"{{"t":{},"v":1,"src":"drawbard","event":"joined"}}"#, now())],
    );
    fs::create_dir(&log).unwrap();
    let events = &sb.json()["events"];
    assert_eq!((events["state"].as_str(), events["requests_served"].as_u64()), (Some("read"), Some(1)));
    assert!(events["error"].as_str().unwrap().starts_with(&s(&log)));
    assert!(sb.text().contains(&format!("{}: partly read: cannot read {}", log.display(), log.display())));
}

#[test]
fn reports_reclaimable_worktrees_as_unknown_when_the_count_runs_out_of_time() {
    let sb = Sandbox::new();
    let tmp = sb.at("real/.git.tmp");
    let script = "#!/bin/sh\n[ \"$1\" = config ] && exit 1\ncase \" $* \" in *' worktree list '*) exec sleep 30;; esac\necho 'git version 2.56.1'\n";
    fs::write(&tmp, script).unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&tmp, &sb.real_git).unwrap();
    fs::create_dir_all(sb.at("acme/widgets")).unwrap();
    sb.config(&format!("[worktree]\nroots = [{:?}]\n", s(&sb.at("acme/widgets"))));

    let started = std::time::Instant::now();
    let report = sb.json();
    assert!(started.elapsed() < Duration::from_secs(15), "status blocked for {:?}", started.elapsed());
    let found = &report["reclaimable"];
    assert_eq!(found["state"], "out-of-time", "{found}");
    assert_eq!(found["limit_secs"], 3);
    assert_eq!(found["worktrees"], Value::Null);
    assert_eq!(found["bytes"], Value::Null);
    let text = sb.text();
    assert!(
        text.contains(
            "\nreclaimable\n  unknown: counting took longer than 3s; `drawbar worktree prune --merged` lists them\n"
        ),
        "{text}"
    );
}

#[test]
fn reports_reclaimable_worktrees_as_unknown_without_a_real_git() {
    let sb = Sandbox::new();
    let out = sb.command(DRAWBAR, &sb.at("work")).env("DRAWBAR_REAL_GIT", DRAWBAR).args(["status", "--json"]).output();
    let out = out.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let found = &report["reclaimable"];
    assert_eq!(found["state"], "no-git", "{found}");
    assert_eq!(found["error"], report["real_git"]["error"]);
    assert_eq!(found["worktrees"], Value::Null);
}
