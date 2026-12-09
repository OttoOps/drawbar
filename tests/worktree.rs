#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const GIT: &str = "/usr/bin/git";

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-wt-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).unwrap();
        for private in [&dir, &dir.join("home")] {
            fs::set_permissions(private, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self(dir)
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn command(&self, program: &str, cwd: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_CONFIG_HOME", self.at("home/.config"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("DRAWBAR_REAL_GIT", GIT)
            .env("GIT_AUTHOR_NAME", "Acme Dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "Acme Dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .current_dir(cwd)
            .stdin(Stdio::null());
        cmd
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.command(GIT, cwd).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn commit(&self, cwd: &Path, file: &str, body: &str) {
        fs::write(cwd.join(file), body).unwrap();
        self.git(cwd, &["add", file]);
        self.git(cwd, &["commit", "-q", "-m", file]);
    }

    fn config(&self, body: &str) {
        let path = self.at("home/.config/drawbar/config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn audit(&self, args: &[&str]) -> Output {
        self.command(DRAWBAR, &self.0).args(["worktree", "audit"]).args(args).output().unwrap()
    }

    fn prune(&self, args: &[&str]) -> Output {
        self.command(DRAWBAR, &self.0).args(["worktree", "prune"]).args(args).output().unwrap()
    }

    fn pruned(&self, args: &[&str]) -> String {
        let out = self.prune(args);
        assert!(out.status.success(), "prune failed: {}{}", stdout(&out), String::from_utf8_lossy(&out.stderr));
        stdout(&out)
    }

    fn listed(&self, main: &Path) -> Vec<PathBuf> {
        let out = self.git(main, &["worktree", "list", "--porcelain"]);
        out.lines().filter_map(|l| l.strip_prefix("worktree ")).skip(1).map(PathBuf::from).collect()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.audit(&[&["--json"], args].concat());
        assert!(out.status.success(), "audit failed: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).expect("audit --json prints one JSON object")
    }

    /// A repository `widgets` with a bare `origin`, and one linked worktree per case under `wt/`.
    fn widgets(&self) -> PathBuf {
        let main = self.at("widgets");
        fs::create_dir_all(&main).unwrap();
        self.git(&self.0, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        self.git(&main, &["init", "-q", "-b", "main"]);
        self.git(&main, &["remote", "add", "origin", &s(&self.at("origin.git"))]);
        self.commit(&main, "README.md", "widgets\n");
        self.commit(&main, ".gitignore", "target/\nnode_modules/\n.venv/\n");
        fs::create_dir_all(main.join("vendor/target")).unwrap();
        fs::write(main.join("vendor/target/keep.txt"), "vendored\n").unwrap();
        self.git(&main, &["add", "-f", "vendor/target/keep.txt"]);
        self.git(&main, &["commit", "-q", "-m", "vendor"]);
        self.git(&main, &["push", "-q", "-u", "origin", "main"]);
        self.git(&main, &["remote", "set-head", "origin", "-a"]);

        self.git(&main, &["worktree", "add", "-q", "-b", "feat/merged", "../wt/merged"]);
        let merged = self.at("wt/merged");
        self.commit(&merged, "merged.txt", "merged\n");
        self.git(&merged, &["push", "-q", "-u", "origin", "feat/merged"]);
        self.git(&main, &["merge", "-q", "--ff-only", "feat/merged"]);

        self.git(&main, &["worktree", "add", "-q", "-b", "feat/rebased", "../wt/rebased"]);
        let rebased = self.at("wt/rebased");
        self.commit(&rebased, "rebased.txt", "rebased\n");
        self.git(&rebased, &["push", "-q", "-u", "origin", "feat/rebased"]);
        self.commit(&main, "main.txt", "main moves on\n");
        self.git(&main, &["cherry-pick", "feat/rebased"]);
        self.git(&main, &["push", "-q", "origin", "main", ":feat/rebased"]);
        self.git(&main, &["fetch", "-q", "--prune", "origin"]);

        self.git(&main, &["worktree", "add", "-q", "-b", "feat/dirty", "../wt/dirty"]);
        fs::write(self.at("wt/dirty/README.md"), "widgets, edited\n").unwrap();
        fs::write(self.at("wt/dirty/notes.txt"), "scratch\n").unwrap();

        self.git(&main, &["worktree", "add", "-q", "-b", "feat/unpushed", "../wt/unpushed"]);
        self.commit(&self.at("wt/unpushed"), "unpushed.txt", "local only\n");

        self.git(
            &main,
            &["worktree", "add", "-q", "--lock", "--reason", "agent busy", "-b", "feat/locked", "../wt/locked"],
        );

        self.git(&main, &["worktree", "add", "-q", "-b", "feat/artifacts", "../wt/artifacts"]);
        let artifacts = self.at("wt/artifacts");
        for (dir, size) in
            [("target/debug", 256 * 1024), ("web/node_modules/left-pad", 64 * 1024), (".venv/lib", 16 * 1024)]
        {
            fs::create_dir_all(artifacts.join(dir)).unwrap();
            fs::write(artifacts.join(dir).join("blob"), noise(size)).unwrap();
        }

        self.git(&main, &["worktree", "add", "-q", "--detach", "../wt/detached"]);

        self.git(&main, &["worktree", "add", "-q", "-b", "feat/missing", "../wt/missing"]);
        fs::remove_dir_all(self.at("wt/missing")).unwrap();
        main
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn noise(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn line_for<'a>(text: &'a str, path: &Path) -> &'a str {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(&format!(" {} ", path.display())) || l.contains(&format!(" {}:", path.display())))
        .collect();
    assert_eq!(lines.len(), 1, "expected one line for {} in {text}", path.display());
    lines[0]
}

fn s(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

fn worktree<'a>(report: &'a Value, path: &Path) -> &'a Value {
    report["repositories"][0]["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["path"] == s(path))
        .unwrap_or_else(|| panic!("no worktree {} in {report:#}", path.display()))
}

fn warnings(entry: &Value) -> Vec<&str> {
    let mut out: Vec<&str> = entry["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
    if entry["sessions"].is_null() && entry["errors"].as_array().unwrap().is_empty() {
        assert!(!cfg!(target_os = "linux") || entry["exists"] == false, "sessions are listed on Linux: {entry:#}");
        assert_eq!(out.pop(), Some("unchecked"), "{entry:#}");
    }
    out
}

#[test]
fn lists_every_linked_worktree_with_its_state() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let report = sb.json(&[main.to_str().unwrap()]);
    let repo = &report["repositories"][0];
    assert_eq!(report["repositories"].as_array().unwrap().len(), 1);
    assert_eq!(repo["path"], s(&main));
    assert_eq!(repo["base"], "refs/remotes/origin/main");
    assert_eq!(repo["error"], Value::Null);
    let listed: Vec<&str> = repo["worktrees"].as_array().unwrap().iter().map(|w| w["path"].as_str().unwrap()).collect();
    let expected: Vec<String> =
        ["artifacts", "detached", "dirty", "locked", "merged", "missing", "rebased", "unpushed"]
            .iter()
            .map(|name| s(&sb.at(&format!("wt/{name}"))))
            .collect();
    assert_eq!(listed, expected, "the main worktree is not listed");

    let merged = worktree(&report, &sb.at("wt/merged"));
    assert_eq!(merged["branch"], "refs/heads/feat/merged");
    assert_eq!(merged["merge"]["state"], "merged");
    assert_eq!(merged["upstream"]["ref"], "refs/remotes/origin/feat/merged");
    assert_eq!(merged["upstream"]["gone"], false);
    assert_eq!(merged["unpushed"], 0);
    assert_eq!(merged["dirty"], false);
    assert!(warnings(merged).is_empty(), "{merged:#}");

    let rebased = worktree(&report, &sb.at("wt/rebased"));
    assert_eq!(rebased["merge"]["state"], "patch-merged");
    assert_eq!(rebased["upstream"]["gone"], true);
    assert_eq!(rebased["unpushed"], 0, "a rebase-merged branch has nothing unpushed");
    assert!(warnings(rebased).is_empty(), "{rebased:#}");

    let dirty = worktree(&report, &sb.at("wt/dirty"));
    assert_eq!(dirty["changes"]["tracked"], 1);
    assert_eq!(dirty["changes"]["untracked"], 1);
    assert_eq!(dirty["dirty"], true);
    assert_eq!(warnings(dirty), ["dirty"]);

    let unpushed = worktree(&report, &sb.at("wt/unpushed"));
    assert_eq!(unpushed["merge"]["state"], "unmerged");
    assert_eq!(unpushed["merge"]["commits"], 1);
    assert_eq!(unpushed["upstream"], Value::Null);
    assert_eq!(unpushed["unpushed"], 1);
    assert_eq!(warnings(unpushed), ["unpushed"]);

    let locked = worktree(&report, &sb.at("wt/locked"));
    assert_eq!(locked["locked"]["reason"], "agent busy");
    assert_eq!(warnings(locked), ["locked"]);

    let artifacts = worktree(&report, &sb.at("wt/artifacts"));
    let found: Vec<(&str, u64)> = artifacts["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["path"].as_str().unwrap(), a["bytes"].as_u64().unwrap()))
        .collect();
    let names: Vec<&str> = found.iter().map(|(path, _)| *path).collect();
    assert_eq!(names, ["target", "web/node_modules", ".venv"], "tracked vendor/target is left out");
    assert!(found[0].1 >= 256 * 1024 && found[1].1 >= 64 * 1024 && found[2].1 >= 16 * 1024, "{found:?}");
    let size = artifacts["size_bytes"].as_u64().unwrap();
    assert!(size >= found.iter().map(|(_, bytes)| bytes).sum::<u64>(), "{size} {found:?}");
    assert_eq!(artifacts["size_complete"], true);
    assert_eq!(artifacts["dirty"], false, "ignored artifacts are not changes");

    let detached = worktree(&report, &sb.at("wt/detached"));
    assert_eq!(detached["detached"], true);
    assert_eq!(detached["branch"], Value::Null);
    assert_eq!(detached["merge"]["state"], "merged");

    let missing = worktree(&report, &sb.at("wt/missing"));
    assert_eq!(missing["exists"], false);
    assert!(missing["prunable"].is_string(), "{missing:#}");
    assert_eq!(missing["size_bytes"], Value::Null);
    assert_eq!(missing["changes"], Value::Null);
    assert!(warnings(missing).contains(&"missing"), "{missing:#}");
}

#[test]
fn prints_one_table_per_repository() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let out = sb.audit(&[main.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with(&format!("{} (base origin/main)\n", main.display())), "{text}");
    let row = |name: &str| {
        let path = s(&sb.at(&format!("wt/{name}")));
        text.lines().find(|line| line.trim_start().starts_with(&format!("{path} "))).unwrap_or_else(|| panic!("{text}"))
    };
    assert!(text.lines().nth(1).unwrap().contains("WORKTREE"), "{text}");
    assert!(row("merged").contains("feat/merged") && row("merged").contains(" merged "), "{text}");
    assert!(row("rebased").contains("patch-merged"), "{text}");
    assert!(row("dirty").contains("dirty (1 changed, 1 untracked)"), "{text}");
    assert!(row("unpushed").contains("unmerged 1") && row("unpushed").contains("unpushed 1"), "{text}");
    assert!(row("locked").contains("locked (agent busy)"), "{text}");
    let artifacts = row("artifacts");
    let at = |name: &str| artifacts.find(&format!("{name} ")).unwrap_or_else(|| panic!("{name}: {text}"));
    assert!(at("target") < at("web/node_modules") && at("web/node_modules") < at(".venv"), "{text}");
    assert!(artifacts.contains(" KiB, "), "{text}");
    assert!(row("detached").contains("(detached "), "{text}");
    assert!(row("missing").contains("missing"), "{text}");
}

#[test]
fn audit_changes_nothing() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let index = |name: &str| sb.git(&sb.at(&format!("wt/{name}")), &["rev-parse", "--git-path", "index"]);
    let snapshot = || {
        ["dirty", "merged", "artifacts"]
            .map(|name| {
                let path = sb.at(&format!("wt/{name}")).join(index(name).trim());
                (fs::read(&path).unwrap(), fs::metadata(&path).unwrap().modified().unwrap())
            })
            .to_vec()
    };
    let before = snapshot();
    let refs = sb.git(&main, &["for-each-ref"]);
    sb.json(&[main.to_str().unwrap()]);
    assert_eq!(snapshot(), before);
    assert_eq!(sb.git(&main, &["for-each-ref"]), refs);
    assert!(sb.at("wt/missing").symlink_metadata().is_err());
    assert_eq!(sb.git(&main, &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 9);
    assert!(!sb.at("cache/drawbar/real-git.cache").exists(), "audit does not write the resolve cache");
}

#[test]
fn reads_roots_from_the_config_and_counts_each_repository_once() {
    let sb = Sandbox::new();
    sb.widgets();
    let other = sb.at("home/gadgets");
    fs::create_dir_all(&other).unwrap();
    sb.git(&other, &["init", "-q", "-b", "trunk"]);
    sb.commit(&other, "README.md", "gadgets\n");
    sb.git(&other, &["worktree", "add", "-q", "-b", "feat/x", "../gadgets-x"]);
    sb.config(&format!(
        "[worktree]\nroots = [{:?}, {:?}, \"~/gadgets\"]\n",
        s(&sb.at("widgets")),
        s(&sb.at("wt/merged"))
    ));
    let report = sb.json(&[]);
    let repos = report["repositories"].as_array().unwrap();
    let paths: Vec<&str> = repos.iter().map(|r| r["path"].as_str().unwrap()).collect();
    assert_eq!(paths, [s(&sb.at("widgets")), s(&other)]);
    assert_eq!(report["roots"].as_array().unwrap().len(), 3);
    assert_eq!(repos[1]["root"], s(&other));
    assert_eq!(repos[1]["base"], Value::Null, "no origin and no main or master branch");
    let x = &repos[1]["worktrees"][0];
    assert_eq!(x["path"], s(&sb.at("home/gadgets-x")));
    assert_eq!(x["merge"]["state"], "no-base");
    assert_eq!(x["unpushed"], 1, "with no remote, every commit is unpushed");

    let named = sb.json(&[sb.at("home/gadgets").to_str().unwrap()]);
    assert_eq!(named["repositories"].as_array().unwrap().len(), 1, "named repositories replace the config's");
}

#[test]
fn falls_back_to_a_local_default_branch() {
    let sb = Sandbox::new();
    let main = sb.at("solo");
    fs::create_dir_all(&main).unwrap();
    sb.git(&main, &["init", "-q", "-b", "main"]);
    sb.commit(&main, "README.md", "solo\n");
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/y", "../solo-y"]);
    sb.commit(&sb.at("solo-y"), "y.txt", "y\n");
    let report = sb.json(&[main.to_str().unwrap()]);
    assert_eq!(report["repositories"][0]["base"], "refs/heads/main");
    let y = worktree(&report, &sb.at("solo-y"));
    assert_eq!(y["merge"]["state"], "unmerged");
    assert_eq!(y["unpushed"], 2, "a local base does not vouch for what a remote holds");
}

#[test]
fn reports_a_root_it_cannot_read_and_fails() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    fs::create_dir_all(sb.at("plain")).unwrap();
    let out = sb.audit(&["--json", s(&sb.at("gone")).as_str(), s(&sb.at("plain")).as_str(), main.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let repos = report["repositories"].as_array().unwrap();
    assert_eq!(repos.len(), 3);
    assert_eq!(repos[0]["error"], "not a directory");
    assert!(repos[1]["error"].as_str().unwrap().contains("not a git repository"), "{report:#}");
    assert_eq!(repos[2]["path"], s(&main));
    assert_eq!(repos[2]["worktrees"].as_array().unwrap().len(), 8);

    let text = sb.audit(&[s(&sb.at("gone")).as_str()]);
    assert_eq!(text.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(text.stdout).unwrap(),
        format!("{}: cannot read: not a directory\n", sb.at("gone").display())
    );
}

#[test]
fn says_when_there_is_nothing_to_audit() {
    let sb = Sandbox::new();
    let out = sb.audit(&[]);
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout).unwrap().contains("no repositories to audit"));
    assert_eq!(sb.json(&[]), serde_json::json!({ "roots": [], "repositories": [] }));
}

/// A repository `name` with one commit, and a linked worktree `name-wt` when `linked`, whose
/// repository the drawbar shim then takes a lease in.
fn leased(sb: &Sandbox, name: &str, linked: bool) -> PathBuf {
    let main = sb.at(name);
    fs::create_dir_all(&main).unwrap();
    sb.git(&main, &["init", "-q", "-b", "main"]);
    sb.commit(&main, "README.md", "acme\n");
    if linked {
        sb.git(&main, &["worktree", "add", "-q", "-b", "feat/x", &s(&sb.at(&format!("{name}-wt")))]);
    }
    lease(sb, &main);
    main
}

/// Runs a leased command through the drawbar shim in `dir`.
fn lease(sb: &Sandbox, dir: &Path) {
    let shim = sb.at("bin/git");
    if !shim.exists() {
        fs::create_dir_all(sb.at("bin")).unwrap();
        std::os::unix::fs::symlink(DRAWBAR, &shim).unwrap();
    }
    let out = sb.command(shim.to_str().unwrap(), dir).args(["pack-refs", "--all"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn audits_the_leased_repositories_with_linked_worktrees_when_roots_is_unset() {
    let sb = Sandbox::new();
    let widgets = leased(&sb, "widgets", true);
    leased(&sb, "gadgets", false);
    lease(&sb, &sb.at("widgets-wt"));
    let registry = sb.at("home/.local/state/drawbar/repositories");
    assert_eq!(fs::read_dir(&registry).unwrap().count(), 2);
    assert!(!sb.at("home/.gitconfig").exists());
    fs::write(sb.at("home/.gitconfig"), "[safe]\n\tbareRepository = explicit\n").unwrap();

    let report = sb.json(&[]);
    assert_eq!(report["roots"], serde_json::json!([s(&widgets)]));
    assert_eq!(report["repositories"].as_array().unwrap().len(), 1);
    assert_eq!(report["repositories"][0]["path"], s(&widgets));
    worktree(&report, &sb.at("widgets-wt"));

    let plan = sb.pruned(&[]);
    assert!(plan.contains(&s(&widgets)), "{plan}");

    sb.config("[worktree]\nroots = []\n");
    let out = sb.audit(&[]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("no repositories to audit: worktree.roots is empty"), "{}", stdout(&out));
}

#[test]
fn a_repository_made_at_a_recorded_path_is_not_discovered_until_it_is_leased() {
    let sb = Sandbox::new();
    leased(&sb, "widgets", true);
    fs::remove_dir_all(sb.at("widgets")).unwrap();
    fs::remove_dir_all(sb.at("widgets-wt")).unwrap();
    let out = sb.audit(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout(&out).contains("no repository the shim has leased in has linked worktrees"), "{}", stdout(&out));

    let main = sb.at("widgets");
    fs::create_dir_all(&main).unwrap();
    sb.git(&main, &["init", "-q", "-b", "main"]);
    sb.commit(&main, "README.md", "another widgets\n");
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/y", &s(&sb.at("widgets-wt"))]);
    fs::write(main.join(".git/drawbar-lease.lock"), "").unwrap();
    assert_eq!(sb.json(&[])["roots"], serde_json::json!([]));
    assert!(!sb.pruned(&["--apply"]).contains("widgets"));
    assert!(sb.at("widgets-wt").exists());

    lease(&sb, &main);
    assert_eq!(sb.json(&[])["roots"], serde_json::json!([s(&main)]));
}

#[test]
fn a_recorded_repository_that_cannot_be_checked_fails_the_audit() {
    let sb = Sandbox::new();
    let widgets = leased(&sb, "widgets", true);
    let gadgets = leased(&sb, "gadgets", true);
    let worktrees = widgets.join(".git/worktrees");
    fs::set_permissions(&worktrees, fs::Permissions::from_mode(0o000)).unwrap();
    let audit = sb.audit(&["--json"]);
    let prune = sb.prune(&[]);
    fs::set_permissions(&worktrees, fs::Permissions::from_mode(0o755)).unwrap();
    if rustix::process::geteuid().is_root() {
        return;
    }
    for out in [&audit, &prune] {
        assert_eq!(out.status.code(), Some(1), "{}", stdout(out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(&format!("cannot check {}", widgets.join(".git").display())), "{stderr}");
    }
    let report: Value = serde_json::from_slice(&audit.stdout).unwrap();
    assert_eq!(report["roots"], serde_json::json!([s(&gadgets)]));
    assert!(stdout(&prune).contains(&s(&gadgets)), "{}", stdout(&prune));
}

#[test]
fn a_discovered_repository_replaced_after_discovery_is_not_audited() {
    use drawbar::worktree::{Git, Root, Roots, audit};
    let sb = Sandbox::new();
    let widgets = leased(&sb, "widgets", true);
    let registry = sb.at("home/.local/state/drawbar/repositories");
    let roots = Roots::of(&drawbar::config::Worktree::default(), Some(&registry)).roots;
    assert_eq!(roots.iter().map(|root| root.path.clone()).collect::<Vec<_>>(), std::slice::from_ref(&widgets));
    let git = Git::new(PathBuf::from(GIT));
    assert!(!audit(&git, &roots).failed());

    fs::create_dir_all(sb.at("keep")).unwrap();
    fs::rename(&widgets, sb.at("keep/widgets")).unwrap();
    fs::create_dir_all(&widgets).unwrap();
    sb.git(&widgets, &["init", "-q", "-b", "main"]);
    sb.commit(&widgets, "README.md", "another widgets\n");
    sb.git(&widgets, &["worktree", "add", "-q", "-b", "feat/y", &s(&sb.at("other-wt"))]);

    let report = audit(&git, &roots);
    let Err(why) = &report.repositories[0].result else { panic!("{report:?}") };
    assert!(why.to_string().contains("is no longer the repository drawbar leased in"), "{why}");
    let named = [Root::named(widgets.clone())];
    assert!(!audit(&git, &named).failed());
}

#[test]
fn a_registry_another_user_could_change_is_not_read() {
    let sb = Sandbox::new();
    leased(&sb, "widgets", true);
    let registry = sb.at("home/.local/state/drawbar/repositories");
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o777)).unwrap();
    let out = sb.prune(&["--apply"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a directory only this user can open"));
    assert!(sb.at("widgets-wt").exists());
}

#[test]
fn an_ignored_config_fails_the_audit() {
    let sb = Sandbox::new();
    sb.config("[worktree]\nroots = [\"relative/repo\"]\n");
    let out = sb.audit(&[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("`worktree.roots` must be"), "{stderr}");
}

#[test]
fn prints_help_and_refuses_bad_arguments() {
    let sb = Sandbox::new();
    for args in [&["worktree", "--help"][..], &["worktree", "audit", "-h"], &["worktree", "prune", "--help"]] {
        let out = sb.command(DRAWBAR, &sb.0).args(args).output().unwrap();
        assert!(out.status.success());
        assert!(String::from_utf8(out.stdout).unwrap().starts_with("Usage: drawbar worktree audit"));
    }
    for (args, message) in [
        (&["worktree"][..], "missing worktree action"),
        (&["worktree", "tidy"], "unknown worktree action 'tidy'"),
        (&["worktree", "audit", "--all"], "unknown argument '--all'"),
        (&["worktree", "audit", "--apply"], "unknown argument '--apply'"),
        (&["worktree", "prune", "--json"], "unknown argument '--json'"),
        (&["worktree", "prune", "-n", "--apply"], "--dry-run and --apply cannot be combined"),
        (&["worktree", "prune", "--allow", "unchecked"], "unchecked worktrees cannot be allowed"),
    ] {
        let out = sb.command(DRAWBAR, &sb.0).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8(out.stderr).unwrap().contains(message), "{args:?}");
    }
    let help = sb.command(DRAWBAR, &sb.0).arg("--help").output().unwrap();
    assert!(String::from_utf8(help.stdout).unwrap().contains("worktree    Audit"));
}

#[cfg(target_os = "linux")]
#[test]
fn reports_processes_working_inside_a_worktree() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let mut child = Command::new("/bin/sleep").arg("30").current_dir(sb.at("wt/merged/")).spawn().unwrap();
    let report = sb.json(&[main.to_str().unwrap()]);
    let _ = child.kill();
    let _ = child.wait();
    let merged = worktree(&report, &sb.at("wt/merged"));
    let sessions = merged["sessions"].as_array().unwrap();
    assert!(sessions.iter().any(|p| p["pid"] == child.id() && p["command"] == "sleep"), "{merged:#}");
    assert_eq!(warnings(merged), ["session"]);
    assert!(worktree(&report, &sb.at("wt/rebased"))["sessions"].as_array().unwrap().is_empty());
}

#[test]
fn a_path_that_no_longer_holds_its_worktree_is_not_read() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    fs::remove_dir_all(sb.at("wt/merged")).unwrap();
    sb.git(&sb.0, &["init", "-q", "-b", "main", "wt/merged"]);
    fs::create_dir_all(sb.at("wt/merged/target")).unwrap();
    fs::write(sb.at("wt/merged/target/blob"), noise(64 * 1024)).unwrap();
    fs::remove_dir_all(sb.at("wt/rebased")).unwrap();
    std::os::unix::fs::symlink(sb.at("wt/artifacts"), sb.at("wt/rebased")).unwrap();
    fs::rename(sb.at("wt/dirty"), sb.at("wt/swap")).unwrap();
    fs::rename(sb.at("wt/unpushed"), sb.at("wt/dirty")).unwrap();
    fs::rename(sb.at("wt/swap"), sb.at("wt/unpushed")).unwrap();
    fs::write(main.join(".git/worktrees/bogus"), "not a directory\n").unwrap();
    fs::write(sb.at("wt/detached/.git"), format!("gitdir: {}\n", main.join(".git/worktrees/bogus").display())).unwrap();

    let mut child = Command::new("/bin/sleep").arg("30").current_dir(sb.at("wt/merged")).spawn().unwrap();
    let report = sb.json(&[main.to_str().unwrap()]);
    let _ = child.kill();
    let _ = child.wait();
    for name in ["merged", "rebased", "dirty", "unpushed", "detached"] {
        let entry = worktree(&report, &sb.at(&format!("wt/{name}")));
        assert_eq!(entry["presence"], "replaced", "{name}: {entry:#}");
        assert_eq!(entry["exists"], true, "{name}");
        assert_eq!(entry["changes"], Value::Null, "{name}");
        assert_eq!(entry["size_bytes"], Value::Null, "{name}");
        assert!(entry["artifacts"].as_array().unwrap().is_empty(), "{name}");
        assert_eq!(entry["sessions"], Value::Null, "{name}: a process in the replacement is not this worktree's");
        assert!(!warnings(entry).contains(&"session"), "{name}");
        assert!(warnings(entry).contains(&"unchecked"), "{name}: {entry:#}");
    }
    assert_eq!(worktree(&report, &sb.at("wt/merged"))["merge"]["state"], "merged");
    assert_eq!(worktree(&report, &sb.at("wt/artifacts"))["presence"], "present");
}

#[test]
fn an_unreadable_path_is_unchecked_not_missing() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let sb = Sandbox::new();
    let main = sb.widgets();
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/hidden", "../hidden/inner"]);
    fs::set_permissions(sb.at("hidden"), fs::Permissions::from_mode(0o000)).unwrap();
    fs::set_permissions(sb.at("wt/dirty/.git"), fs::Permissions::from_mode(0o000)).unwrap();
    let out = sb.audit(&["--json", main.to_str().unwrap()]);
    fs::set_permissions(sb.at("hidden"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(sb.at("wt/dirty/.git"), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let hidden = worktree(&report, &sb.at("hidden/inner"));
    assert_eq!(hidden["presence"], "unreadable", "{hidden:#}");
    assert_eq!(hidden["exists"], true);
    assert!(!warnings(hidden).contains(&"missing"), "{hidden:#}");
    assert!(warnings(hidden).contains(&"unchecked"), "{hidden:#}");
    let dirty = worktree(&report, &sb.at("wt/dirty"));
    assert_eq!(dirty["presence"], "unreadable", "an unreadable .git file is not a replacement: {dirty:#}");
    assert!(warnings(dirty).contains(&"unchecked"), "{dirty:#}");
}

#[test]
fn a_merge_commit_with_its_own_changes_is_unmerged_and_unpushed() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/evil", "../wt/evil", "main~1"]);
    let evil = sb.at("wt/evil");
    sb.git(&evil, &["merge", "-q", "--no-ff", "--no-commit", "main"]);
    fs::write(evil.join("resolution.txt"), "only in the merge\n").unwrap();
    sb.git(&evil, &["add", "resolution.txt"]);
    sb.git(&evil, &["commit", "-q", "-m", "merge main"]);
    let report = sb.json(&[main.to_str().unwrap()]);
    let entry = worktree(&report, &evil);
    assert_eq!(entry["merge"]["state"], "unmerged", "{entry:#}");
    assert_eq!(entry["merge"]["commits"], 1);
    assert_eq!(entry["unpushed"], 1);
    assert_eq!(warnings(entry), ["unpushed"]);
}

#[test]
fn changes_inside_an_ignored_submodule_still_make_it_dirty() {
    let sb = Sandbox::new();
    let lib = sb.at("lib");
    fs::create_dir_all(&lib).unwrap();
    sb.git(&lib, &["init", "-q", "-b", "main"]);
    sb.commit(&lib, "README.md", "lib\n");
    let main = sb.at("solo");
    fs::create_dir_all(&main).unwrap();
    sb.git(&main, &["init", "-q", "-b", "main"]);
    sb.commit(&main, "README.md", "solo\n");
    sb.git(&main, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", lib.to_str().unwrap(), "lib"]);
    sb.git(&main, &["config", "-f", ".gitmodules", "submodule.lib.ignore", "all"]);
    sb.git(&main, &["config", "diff.ignoreSubmodules", "all"]);
    sb.git(&main, &["add", ".gitmodules"]);
    sb.git(&main, &["commit", "-q", "-m", "add lib"]);
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/sub", "../solo-sub"]);
    let linked = sb.at("solo-sub");
    sb.git(&linked, &["-c", "protocol.file.allow=always", "submodule", "update", "-q", "--init"]);
    fs::write(linked.join("lib/README.md"), "changed\n").unwrap();
    let report = sb.json(&[main.to_str().unwrap()]);
    let entry = worktree(&report, &linked);
    assert_eq!(entry["changes"]["tracked"], 1, "{entry:#}");
    assert!(warnings(entry).contains(&"dirty"), "{entry:#}");
}

#[test]
fn the_upstream_comes_from_the_worktree_config() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    sb.git(&main, &["config", "extensions.worktreeConfig", "true"]);
    let unpushed = sb.at("wt/unpushed");
    sb.git(&unpushed, &["config", "--worktree", "branch.feat/unpushed.remote", "origin"]);
    sb.git(&unpushed, &["config", "--worktree", "branch.feat/unpushed.merge", "refs/heads/main"]);
    let report = sb.json(&[main.to_str().unwrap()]);
    let entry = worktree(&report, &unpushed);
    assert_eq!(entry["upstream"]["ref"], "refs/remotes/origin/main", "{entry:#}");
    assert_eq!(entry["unpushed"], 1);
}

#[test]
fn inherited_pathspec_settings_do_not_change_what_is_tracked() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let artifacts = sb.at("wt/artifacts");
    fs::create_dir_all(artifacts.join("vendor/target/junk")).unwrap();
    for var in ["GIT_LITERAL_PATHSPECS", "GIT_ICASE_PATHSPECS", "GIT_GLOB_PATHSPECS"] {
        let out =
            sb.command(DRAWBAR, &sb.0).env(var, "1").args(["worktree", "audit", "--json"]).arg(&main).output().unwrap();
        assert!(out.status.success(), "{var}: {}", String::from_utf8_lossy(&out.stderr));
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        let paths: Vec<&str> = worktree(&report, &artifacts)["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["target", "web/node_modules", ".venv"], "{var}");
    }
}

#[test]
fn control_characters_in_paths_cannot_break_the_table() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/odd", "../wt/new\nline\u{1b}[31m"]);
    let odd = sb.at("wt/new\nline\u{1b}[31m");
    let report = sb.json(&[main.to_str().unwrap()]);
    assert_eq!(worktree(&report, &odd)["presence"], "present");
    let out = sb.audit(&[main.to_str().unwrap()]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains('\u{1b}'), "{text:?}");
    let row = text.lines().find(|l| l.contains("feat/odd")).unwrap();
    assert!(row.contains(&format!("{}\\nline\\u{{1b}}[31m", sb.at("wt/new").display())), "{row:?}");
    assert_eq!(text.lines().count(), 2 + 9, "{text}");
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "APFS refuses file names that are not UTF-8")]
fn paths_that_are_not_utf8_are_still_worktrees() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let sb = Sandbox::new();
    let odd = sb.0.join(OsStr::from_bytes(b"caf\xff"));
    let main = odd.join("solo");
    let linked = odd.join("solo-wt");
    fs::create_dir_all(&main).unwrap();
    sb.git(&main, &["init", "-q", "-b", "main"]);
    sb.commit(&main, "README.md", "solo\n");
    let out = sb.command(GIT, &main).args(["worktree", "add", "-q", "-b", "feat/odd"]).arg(&linked).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    fs::write(linked.join("notes.txt"), "scratch\n").unwrap();
    let out = sb.command(DRAWBAR, &sb.0).args(["worktree", "audit", "--json"]).arg(&main).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let entry = &report["repositories"][0]["worktrees"][0];
    assert_eq!(entry["path"], linked.to_string_lossy().as_ref());
    assert_eq!(entry["presence"], "present", "{entry:#}");
    assert_eq!(entry["changes"]["untracked"], 1, "{entry:#}");
    assert!(entry["size_bytes"].is_u64(), "{entry:#}");
}

#[test]
fn a_symlinked_worktrees_directory_still_holds_its_worktrees() {
    let sb = Sandbox::new();
    let main = sb.at("solo");
    fs::create_dir_all(&main).unwrap();
    sb.git(&main, &["init", "-q", "-b", "main"]);
    sb.commit(&main, "README.md", "solo\n");
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/z", "../solo-z"]);
    fs::rename(main.join(".git/worktrees"), main.join(".git/admin")).unwrap();
    std::os::unix::fs::symlink("admin", main.join(".git/worktrees")).unwrap();
    let report = sb.json(&[main.to_str().unwrap()]);
    let entry = worktree(&report, &sb.at("solo-z"));
    assert_eq!(entry["presence"], "present", "{entry:#}");
    assert_eq!(entry["changes"]["tracked"], 0, "{entry:#}");
    assert_eq!(warnings(entry), ["unpushed"], "no remote, so its commit is unpushed");
}

#[test]
fn an_entry_whose_path_now_holds_another_worktree_is_not_read() {
    use drawbar::worktree::{Audit, Git, discover};
    let sb = Sandbox::new();
    let main = sb.widgets();
    let git = Git::new(PathBuf::from(GIT));
    let repo = discover(&git, &main).unwrap();
    let stale = repo.worktrees.iter().find(|e| e.path == sb.at("wt/merged")).unwrap().clone();
    sb.git(&main, &["worktree", "move", "../wt/merged", "../wt/merged-moved"]);
    sb.git(&main, &["worktree", "move", "../wt/dirty", "../wt/merged"]);
    let audit = Audit::of(&git, &repo, &stale, Some(&[]));
    assert!(matches!(audit.presence, drawbar::worktree::Presence::Replaced(_)), "{audit:?}");
    assert_eq!(audit.changes, None, "the moved-in worktree's changes are not this one's");
    assert_eq!(audit.disk, None);
    assert!(audit.warnings().contains(&drawbar::worktree::Warning::Unchecked));
}

#[test]
fn a_size_that_could_not_be_read_whole_is_unchecked() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let sb = Sandbox::new();
    let main = sb.widgets();
    let locked = sb.at("wt/artifacts/target/debug");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let out = sb.audit(&["--json", main.to_str().unwrap()]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let entry = worktree(&report, &sb.at("wt/artifacts"));
    assert_eq!(entry["size_complete"], false, "{entry:#}");
    assert!(warnings(entry).contains(&"unchecked"), "{entry:#}");
}

#[cfg(target_os = "linux")]
const KEPT: [&str; 3] = ["dirty", "locked", "unpushed"];
const CLEAN: [&str; 5] = ["artifacts", "detached", "merged", "missing", "rebased"];

#[test]
fn prune_is_a_dry_run_by_default() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let before = sb.listed(&main);
    let text = sb.pruned(&[main.to_str().unwrap()]);
    let dry = sb.pruned(&["--dry-run", main.to_str().unwrap()]);
    assert_eq!(dry, text);
    assert_eq!(sb.listed(&main), before, "a dry run removes nothing");
    assert!(sb.at("wt/merged").is_dir());
    if !cfg!(target_os = "linux") {
        return;
    }
    assert!(text.starts_with(&format!("{} (base origin/main)\n", main.display())), "{text}");
    for name in CLEAN {
        let line = line_for(&text, &sb.at(&format!("wt/{name}")));
        assert!(line.trim_start().starts_with("would remove "), "{name}: {text}");
    }
    assert!(line_for(&text, &sb.at("wt/merged")).contains("(feat/merged, merged, "), "{text}");
    assert!(line_for(&text, &sb.at("wt/dirty")).ends_with(": dirty (1 changed, 1 untracked)"), "{text}");
    assert!(line_for(&text, &sb.at("wt/unpushed")).ends_with(": unpushed 1"), "{text}");
    assert!(line_for(&text, &sb.at("wt/locked")).ends_with(": locked (agent busy)"), "{text}");
    assert!(text.ends_with("\ndry run: would remove 5 of 8 worktrees; pass --apply to remove them\n"), "{text}");

    let merged = sb.pruned(&["--merged", main.to_str().unwrap()]);
    let unpushed = line_for(&merged, &sb.at("wt/unpushed"));
    assert!(unpushed.ends_with(": unpushed 1, not merged (unmerged 1)"), "{merged}");
}

#[cfg(target_os = "linux")]
fn start_daemon(sb: &Sandbox, dir: &Path) -> Option<u32> {
    let out = sb.command(GIT, dir).args(["fsmonitor--daemon", "start"]).output().unwrap();
    if !out.status.success() {
        eprintln!("skipped the daemon check: {GIT} cannot start fsmonitor--daemon");
        return None;
    }
    let ipc = PathBuf::from(sb.git(dir, &["rev-parse", "--absolute-git-dir"]).trim()).join("fsmonitor--daemon.ipc");
    let net = fs::read_to_string("/proc/net/unix").unwrap();
    let inode = net
        .lines()
        .find(|l| l.ends_with(&format!(" {}", ipc.display())))
        .map(|l| l.split_whitespace().nth(6).unwrap().to_owned());
    let inode = inode.unwrap_or_else(|| panic!("no socket at {}", ipc.display()));
    let socket = format!("socket:[{inode}]");
    let holder = || {
        fs::read_dir("/proc").unwrap().flatten().find_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let fds = fs::read_dir(entry.path().join("fd")).ok()?;
            fds.flatten()
                .any(|fd| fs::read_link(fd.path()).is_ok_and(|t| t.as_os_str() == socket.as_str()))
                .then_some(pid)
        })
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(pid) = holder() {
            return Some(pid);
        }
        assert!(std::time::Instant::now() < deadline, "no process holds the daemon socket");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(target_os = "linux")]
fn is_daemon(pid: u32) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.windows(17).any(|w| w == b"fsmonitor--daemon"))
}

#[cfg(target_os = "linux")]
#[test]
fn prune_removes_merged_worktrees_after_stopping_their_daemon() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let unpushed_head = sb.git(&sb.at("wt/unpushed"), &["rev-parse", "HEAD"]);
    let daemon = start_daemon(&sb, &sb.at("wt/merged"));
    let out = sb.prune(&["--apply", "--merged", main.to_str().unwrap()]);
    let alive = daemon.filter(|&pid| is_daemon(pid));
    if let Some(pid) = alive {
        let _ = Command::new("/bin/kill").arg(pid.to_string()).status();
    }
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    for name in CLEAN {
        let line = line_for(&text, &sb.at(&format!("wt/{name}")));
        assert!(line.trim_start().starts_with("removed "), "{name}: {text}");
        assert!(sb.at(&format!("wt/{name}")).symlink_metadata().is_err(), "{name} is gone");
    }
    if let Some(pid) = daemon {
        assert_eq!(alive, None, "the daemon still runs: {text}");
        let line = line_for(&text, &sb.at("wt/merged"));
        assert!(line.ends_with(&format!("; stopped fsmonitor daemon {pid}")), "{text}");
    }
    assert!(text.ends_with("\nremoved 5 of 8 worktrees\n"), "{text}");
    let kept: Vec<PathBuf> = KEPT.iter().map(|name| sb.at(&format!("wt/{name}"))).collect();
    assert_eq!(sb.listed(&main), kept);
    assert!(!main.join(".git/worktrees/merged").exists());
    assert_eq!(fs::read_to_string(sb.at("wt/dirty/README.md")).unwrap(), "widgets, edited\n");
    assert!(sb.at("wt/dirty/notes.txt").is_file());
    assert_eq!(sb.git(&sb.at("wt/unpushed"), &["rev-parse", "HEAD"]), unpushed_head);
    sb.git(&main, &["rev-parse", "--verify", "-q", "refs/heads/feat/merged"]);
}

#[cfg(target_os = "linux")]
#[test]
fn prune_stops_a_daemon_that_started_just_before_removal() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    let main = sb.widgets();
    if start_daemon(&sb, &sb.at("wt/rebased")).is_none() {
        return;
    }
    sb.git(&sb.at("wt/rebased"), &["fsmonitor--daemon", "stop"]);
    let wrapper = sb.at("late-git");
    let script = format!(
        "#!/bin/sh\nfor last; do :; done\ncase \"$*\" in *\"worktree remove\"*) {GIT} -C \"$last\" fsmonitor--daemon start >/dev/null 2>&1;; esac\nexec {GIT} \"$@\"\n"
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let out = sb
        .command(DRAWBAR, &sb.0)
        .env("DRAWBAR_REAL_GIT", &wrapper)
        .args(["worktree", "prune", "--apply", "--merged"])
        .arg(&main)
        .output()
        .unwrap();
    let text = stdout(&out);
    let left = daemons(&sb);
    for pid in &left {
        let _ = Command::new("/bin/kill").arg(pid.to_string()).status();
    }
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let line = line_for(&text, &sb.at("wt/rebased"));
    assert!(line.trim_start().starts_with("removed ") && line.contains("stopped fsmonitor daemon"), "{text}");
    assert!(left.is_empty(), "daemons outlived their worktrees: {left:?}\n{text}");
}

#[cfg(target_os = "linux")]
fn daemons(sb: &Sandbox) -> Vec<u32> {
    let home = format!("HOME={}", sb.at("home").display());
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|&pid| is_daemon(pid))
        .filter(|pid| {
            fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|env| env.split(|&b| b == 0).any(|v| v == home.as_bytes()))
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn prune_allow_lifts_only_the_named_skip() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let text = sb.pruned(&["--apply", "--allow", "dirty", main.to_str().unwrap()]);
    assert!(line_for(&text, &sb.at("wt/dirty")).trim_start().starts_with("removed "), "{text}");
    assert!(!sb.at("wt/dirty").exists());
    assert!(line_for(&text, &sb.at("wt/unpushed")).ends_with(": unpushed 1"), "{text}");
    assert!(line_for(&text, &sb.at("wt/locked")).ends_with(": locked (agent busy)"), "{text}");

    let head = sb.git(&sb.at("wt/unpushed"), &["rev-parse", "HEAD"]);
    let text = sb.pruned(&["--apply", "--allow=unpushed", "--allow", "locked", main.to_str().unwrap()]);
    assert!(line_for(&text, &sb.at("wt/unpushed")).trim_start().starts_with("removed "), "{text}");
    assert!(line_for(&text, &sb.at("wt/locked")).trim_start().starts_with("removed "), "{text}");
    assert!(sb.listed(&main).is_empty());
    assert_eq!(sb.git(&main, &["rev-parse", "refs/heads/feat/unpushed"]), head, "the branch keeps its commit");
}

#[cfg(target_os = "linux")]
#[test]
fn prune_keeps_a_worktree_with_a_session() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let mut child = Command::new("/bin/sleep").arg("30").current_dir(sb.at("wt/merged")).spawn().unwrap();
    let out = sb.prune(&["--apply", main.to_str().unwrap()]);
    let _ = child.kill();
    let _ = child.wait();
    let text = stdout(&out);
    assert!(out.status.success(), "{text}");
    let line = line_for(&text, &sb.at("wt/merged"));
    assert!(line.ends_with(&format!(": session (pid {})", child.id())), "{text}");
    assert!(sb.at("wt/merged/merged.txt").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn prune_keeps_a_worktree_that_holds_another_repository() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/inner", "../wt/artifacts/target/inner"]);
    let inner = sb.at("wt/artifacts/target/inner");
    sb.commit(&inner, "inner.txt", "inner work\n");
    let vendor = sb.at("wt/merged/target/vendor");
    fs::create_dir_all(&vendor).unwrap();
    sb.git(&vendor, &["init", "-q", "-b", "main"]);
    fs::write(vendor.join("notes.txt"), "not in any root\n").unwrap();
    let backup = sb.at("wt/rebased/target/backup.git");
    sb.git(&sb.0, &["clone", "-q", "--bare", main.to_str().unwrap(), backup.to_str().unwrap()]);
    let text = sb.pruned(&["--apply", "--allow", "dirty", main.to_str().unwrap()]);
    let artifacts = line_for(&text, &sb.at("wt/artifacts"));
    assert!(artifacts.ends_with(": another repository or filesystem is inside it at target/inner"), "{text}");
    let merged = line_for(&text, &sb.at("wt/merged"));
    assert!(merged.ends_with(": another repository or filesystem is inside it at target/vendor"), "{text}");
    assert!(line_for(&text, &inner).ends_with(": unpushed 1"), "{text}");
    assert!(inner.join("inner.txt").is_file());
    assert!(vendor.join("notes.txt").is_file());
    let rebased = line_for(&text, &sb.at("wt/rebased"));
    assert!(rebased.ends_with(": another repository or filesystem is inside it at target/backup.git"), "{text}");
    assert!(backup.join("HEAD").is_file());
}

/// Run in a user and mount namespace as `sh -c CHROOT_ON_TMPFS sh <root> <sandbox> <drawbar>
/// <source> <mount point> <repository>`: bind-mounts the source at the mount point, then runs
/// `drawbar worktree prune --apply` on the repository, chrooted into a tmpfs at `<root>` that holds
/// the system directories and the sandbox and drawbar at their own paths. In the namespace the real
/// root's `/` belongs to an unmapped user, which prune does not trust; the tmpfs belongs to the
/// namespace's root, the caller.
#[cfg(target_os = "linux")]
const CHROOT_ON_TMPFS: &str = r#"set -e
umask 022
new=$1 sandbox=$2 bin=$3
mount -t tmpfs -o mode=0755 none "$new"
for d in usr etc proc dev bin sbin lib lib32 lib64; do
  if [ -L "/$d" ]; then cp -P "/$d" "$new/$d"
  elif [ -d "/$d" ]; then mkdir "$new/$d"; mount --rbind "/$d" "$new/$d"; fi
done
mkdir -p "$new$sandbox" "$new${bin%/*}"
mount --bind "$sandbox" "$new$sandbox"
touch "$new$bin"
mount --bind "$bin" "$new$bin"
mount --bind "$4" "$new$5"
chroot=$(PATH=/usr/sbin:/usr/bin:/sbin:/bin command -v chroot)
exec "$chroot" "$new" "$bin" worktree prune --apply "$6"
"#;

#[cfg(target_os = "linux")]
#[test]
fn prune_keeps_a_worktree_with_a_bind_mount_inside() {
    let sb = Sandbox::new();
    let root = sb.at("root");
    fs::create_dir_all(&root).unwrap();
    let probe = ["-rm", "mount", "-t", "tmpfs", "none", root.to_str().unwrap()];
    if !sb.command("/usr/bin/unshare", &sb.0).args(probe).status().is_ok_and(|s| s.success()) {
        eprintln!("skipped: unprivileged mount namespaces are not available");
        return;
    }
    let main = sb.widgets();
    let mount = sb.at("wt/merged/target/mnt");
    fs::create_dir_all(&mount).unwrap();
    fs::create_dir_all(sb.at("keep")).unwrap();
    fs::write(sb.at("keep/precious.txt"), "same filesystem\n").unwrap();
    let out = sb
        .command("/usr/bin/unshare", &sb.0)
        .args(["-rm", "sh", "-c", CHROOT_ON_TMPFS, "sh"])
        .args([root, sb.0.clone(), PathBuf::from(DRAWBAR), sb.at("keep"), mount, main])
        .output()
        .unwrap();
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let line = line_for(&text, &sb.at("wt/merged"));
    assert!(line.ends_with(": another repository or filesystem is inside it at target/mnt"), "{text}");
    assert_eq!(fs::read_to_string(sb.at("keep/precious.txt")).unwrap(), "same filesystem\n");
}

#[cfg(target_os = "linux")]
#[test]
fn prune_allow_locked_still_refuses_a_worktree_that_turned_dirty() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    let main = sb.widgets();
    let wrapper = sb.at("late-git");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nfor last; do :; done\ncase \"$*\" in *\"worktree remove\"*) echo late > \"$last/late.txt\";; esac\nexec {GIT} \"$@\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let out = sb
        .command(DRAWBAR, &sb.0)
        .env("DRAWBAR_REAL_GIT", &wrapper)
        .args(["worktree", "prune", "--apply", "--allow", "locked"])
        .arg(&main)
        .output()
        .unwrap();
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let line = line_for(&text, &sb.at("wt/locked"));
    assert!(line.trim_start().starts_with("failed ") && line.ends_with("; locked it again"), "{text}");
    assert_eq!(fs::read_to_string(sb.at("wt/locked/late.txt")).unwrap(), "late\n");
    let listed = sb.git(&main, &["worktree", "list", "--porcelain"]);
    assert!(listed.contains("locked agent busy"), "{listed}");
}

#[cfg(target_os = "linux")]
#[test]
fn prune_waits_for_the_repository_lease() {
    use rustix::fs::{FlockOperation, flock};
    let sb = Sandbox::new();
    let main = sb.widgets();
    let lock = fs::File::create(main.join(".git/drawbar-lease.lock")).unwrap();
    flock(&lock, FlockOperation::LockExclusive).unwrap();
    let out = sb
        .command(DRAWBAR, &sb.0)
        .env("DRAWBAR_LEASE_WAIT", "0")
        .args(["worktree", "prune", "--apply"])
        .arg(&main)
        .output()
        .unwrap();
    drop(lock);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(line_for(&text, &sb.at("wt/merged")).trim_start().starts_with("failed "), "{text}");
    assert!(sb.at("wt/merged/merged.txt").is_file());
    assert_eq!(sb.listed(&main).len(), 8);
}

#[cfg(target_os = "linux")]
#[test]
fn prune_keeps_the_lease_until_git_exits_after_a_signal() {
    use rustix::fs::{FlockOperation, flock};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;
    use std::time::{Duration, Instant};
    let sb = Sandbox::new();
    let main = sb.widgets();
    let started = sb.at("started");
    let wrapper = sb.at("slow-git");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ncase \"$*\" in *\"worktree remove\"*) trap '' TERM; touch {}; sleep 2;; esac\nexec {GIT} \"$@\"\n",
            started.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = sb
        .command(DRAWBAR, &sb.0)
        .env("DRAWBAR_REAL_GIT", &wrapper)
        .args(["worktree", "prune", "--apply"])
        .arg(&main)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !started.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(started.exists(), "git worktree remove never started");
    Command::new("/bin/kill").args(["-TERM", &child.id().to_string()]).status().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let lock = fs::File::open(main.join(".git/drawbar-lease.lock")).unwrap();
    let held = flock(&lock, FlockOperation::NonBlockingLockExclusive).is_err();
    let status = child.wait().unwrap();
    assert!(held, "the lease was free while git still removed the worktree");
    assert_eq!(status.signal(), Some(15), "{status:?}");
    assert_eq!(sb.listed(&main).len(), 7, "prune went on after the signal");
}

#[test]
fn prune_never_removes_a_worktree_it_cannot_vouch_for() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    fs::rename(sb.at("wt/dirty"), sb.at("wt/swap")).unwrap();
    fs::rename(sb.at("wt/unpushed"), sb.at("wt/dirty")).unwrap();
    fs::rename(sb.at("wt/swap"), sb.at("wt/unpushed")).unwrap();
    let all = ["--apply", "--allow", "dirty", "--allow", "unpushed", "--allow", "locked", "--allow", "session"];
    let text = sb.pruned(&[&all[..], &[main.to_str().unwrap()]].concat());
    for name in ["dirty", "unpushed"] {
        let line = line_for(&text, &sb.at(&format!("wt/{name}")));
        assert!(line.trim_start().starts_with("skipped ") && line.contains("unchecked"), "{name}: {text}");
    }
    assert!(sb.at("wt/dirty/unpushed.txt").is_file());
    assert!(sb.at("wt/unpushed/notes.txt").is_file());
    if !cfg!(target_os = "linux") {
        assert_eq!(sb.listed(&main).len(), 8, "no process list means nothing is removed: {text}");
    }
}

#[test]
fn an_ignored_config_makes_prune_remove_nothing() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    sb.config("[worktree]\nroots = [\"relative/repo\"]\n");
    let out = sb.prune(&["--apply", main.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("worktree prune removes nothing"), "{out:?}");
    assert!(stdout(&out).contains("dry run: would remove"), "{}", stdout(&out));
    assert_eq!(sb.listed(&main).len(), 8);
}

/// Adds to `widgets` the branches whose upstream is gone: `feat/done`, merged with no worktree;
/// `feat/ahead`, merged and then given a commit no remote holds; `feat/held`, merged and checked out
/// in the dirty worktree `wt/held`; and `feat/bisected`, merged and bisected in the locked worktree
/// `wt/bisected`.
fn gone_branches(sb: &Sandbox, main: &Path) {
    let gone = |name: &str, worktree: &str, commits: usize| {
        let dir = sb.at(worktree);
        sb.git(main, &["worktree", "add", "-q", "-b", name, &s(&dir)]);
        for i in 0..commits {
            sb.commit(&dir, &format!("{}-{i}.txt", name.replace('/', "-")), "done\n");
        }
        sb.git(&dir, &["push", "-q", "-u", "origin", name]);
        sb.git(main, &["merge", "-q", "--ff-only", name]);
        sb.git(main, &["push", "-q", "origin", "main", &format!(":{name}")]);
        dir
    };
    let done = gone("feat/done", "scratch/done", 1);
    sb.git(main, &["worktree", "remove", &s(&done)]);
    let ahead = gone("feat/ahead", "scratch/ahead", 1);
    sb.commit(&ahead, "ahead.txt", "local only\n");
    sb.git(main, &["worktree", "remove", &s(&ahead)]);
    let held = gone("feat/held", "wt/held", 1);
    fs::write(held.join("notes.txt"), "scratch\n").unwrap();
    let bisected = gone("feat/bisected", "wt/bisected", 3);
    sb.git(&bisected, &["bisect", "start", "HEAD", "HEAD~2"]);
    sb.git(main, &["worktree", "lock", &s(&bisected)]);
    sb.git(main, &["fetch", "-q", "--prune", "origin"]);
}

fn has_branch(sb: &Sandbox, main: &Path, name: &str) -> bool {
    let out = sb.command(GIT, main).args(["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")]).output();
    out.unwrap().status.success()
}

fn branch_line<'a>(text: &'a str, name: &str) -> &'a str {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(&format!(" branch {name} ")) || l.contains(&format!(" branch {name}:")))
        .collect();
    assert_eq!(lines.len(), 1, "expected one line for branch {name} in {text}");
    lines[0].trim_start()
}

#[test]
fn prune_branches_is_a_dry_run_by_default() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let text = sb.pruned(&["--branches", main.to_str().unwrap()]);
    for name in ["done", "ahead", "held", "bisected", "rebased"] {
        assert!(has_branch(&sb, &main, &format!("feat/{name}")), "a dry run deletes nothing: {text}");
    }
    assert!(!text.contains("branch feat/merged"), "its upstream is not gone: {text}");
    assert_eq!(
        branch_line(&text, "feat/done"),
        "would delete branch feat/done (merged, upstream origin/feat/done gone)"
    );
    assert!(branch_line(&text, "feat/ahead").ends_with(": unpushed 1, not merged (unmerged 1)"), "{text}");
    let held = format!("skipped branch feat/held: checked out in {}", sb.at("wt/held").display());
    assert_eq!(branch_line(&text, "feat/held"), held);
    assert_eq!(branch_line(&text, "feat/bisected"), "skipped branch feat/bisected: being bisected in a worktree");
    if cfg!(target_os = "linux") {
        let rebased = branch_line(&text, "feat/rebased");
        assert_eq!(rebased, "would delete branch feat/rebased (patch-merged, upstream origin/feat/rebased gone)");
        assert!(text.ends_with("would remove 5 of 10 worktrees and delete 2 of 5 branches; pass --apply to do it\n"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn prune_branches_deletes_only_merged_pushed_branches_no_worktree_holds() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let heads = |name: &str| sb.git(&main, &["rev-parse", &format!("refs/heads/{name}")]);
    let kept: Vec<(&str, String)> =
        ["feat/ahead", "feat/held", "feat/bisected", "feat/merged", "main"].map(|b| (b, heads(b))).into();
    let text = sb.pruned(&["--apply", "--branches", main.to_str().unwrap()]);
    let done = branch_line(&text, "feat/done");
    assert!(
        done.starts_with("deleted branch feat/done (was ")
            && done.ends_with(", merged, upstream origin/feat/done gone)")
    );
    assert!(branch_line(&text, "feat/rebased").starts_with("deleted branch feat/rebased "), "{text}");
    assert!(line_for(&text, &sb.at("wt/rebased")).trim_start().starts_with("removed "), "{text}");
    assert!(!has_branch(&sb, &main, "feat/done") && !has_branch(&sb, &main, "feat/rebased"));
    assert_eq!(sb.git(&main, &["config", "branch.feat/done.remote"]), "origin\n", "its config stays");
    for (name, head) in &kept {
        assert_eq!(&heads(name), head, "{name} is kept: {text}");
    }
    assert!(branch_line(&text, "feat/ahead").ends_with(": unpushed 1, not merged (unmerged 1)"), "{text}");
    assert!(branch_line(&text, "feat/held").starts_with("skipped branch feat/held: checked out in "), "{text}");
    assert!(text.ends_with("\nremoved 5 of 10 worktrees, deleted 2 of 5 branches\n"), "{text}");
}

#[test]
fn prune_branches_never_deletes_the_branch_checked_out_in_the_main_worktree() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    sb.git(&main, &["switch", "-q", "feat/done"]);
    let text = sb.pruned(&["--apply", "--branches", main.to_str().unwrap()]);
    let line = format!("skipped branch feat/done: checked out in {}", main.display());
    assert_eq!(branch_line(&text, "feat/done"), line);
    assert!(has_branch(&sb, &main, "feat/done"));
}

/// Runs `prune --apply --branches` on `main` through a git that first runs `action` in the shell
/// whenever its arguments match the `case` pattern `when`.
fn prune_through(sb: &Sandbox, main: &Path, when: &str, action: &str) -> Output {
    use std::os::unix::fs::PermissionsExt;
    let wrapper = sb.at("hooked-git");
    let script = format!("#!/bin/sh\ncase \"$*\" in {when}) {action};; esac\nexec {GIT} \"$@\"\n");
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    sb.command(DRAWBAR, &sb.0)
        .env("DRAWBAR_REAL_GIT", &wrapper)
        .args(["worktree", "prune", "--apply", "--branches"])
        .arg(main)
        .output()
        .unwrap()
}

#[test]
fn prune_branches_refuses_a_branch_that_moved_after_the_check() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let moved = sb.git(&main, &["rev-parse", "main~1"]);
    let action = format!("{GIT} -C {} update-ref refs/heads/feat/done {}", main.display(), moved.trim());
    let out = prune_through(&sb, &main, "*\"update-ref --no-deref -m\"*refs/heads/feat/done*", &action);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(branch_line(&text, "feat/done").starts_with("failed branch feat/done: "), "{text}");
    assert_eq!(sb.git(&main, &["rev-parse", "refs/heads/feat/done"]), moved);
}

#[test]
fn prune_branches_restores_a_branch_a_worktree_took_up_during_its_deletion() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let tip = sb.git(&main, &["rev-parse", "refs/heads/feat/done"]);
    let late = sb.at("wt/late");
    let action = format!("{GIT} -C {} worktree add -q {} feat/done", main.display(), late.display());
    let out = prune_through(&sb, &main, "*\"update-ref --no-deref -m\"*\" -d refs/heads/feat/done \"*", &action);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let line = format!(
        "skipped branch feat/done: checked out in {} while prune deleted it, so prune created it again",
        late.display()
    );
    assert_eq!(branch_line(&text, "feat/done"), line);
    assert_eq!(sb.git(&main, &["rev-parse", "refs/heads/feat/done"]), tip);
    assert_eq!(sb.git(&late, &["symbolic-ref", "HEAD"]), "refs/heads/feat/done\n");
    assert_eq!(sb.git(&main, &["config", "branch.feat/done.remote"]), "origin\n", "its config stays");
}

#[test]
fn prune_branches_restores_a_branch_a_reftable_worktree_switched_to_during_its_deletion() {
    let sb = Sandbox::new();
    fs::write(sb.at("home/.gitconfig"), "[init]\n\tdefaultRefFormat = reftable\n").unwrap();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    if sb.git(&main, &["rev-parse", "--show-ref-format"]) != "reftable\n" {
        eprintln!("skipped: this git has no reftable support");
        return;
    }
    let tip = sb.git(&main, &["rev-parse", "refs/heads/feat/done"]);
    let locked = sb.at("wt/locked");
    let action = format!("{GIT} -C {} switch -q feat/done", locked.display());
    let out = prune_through(&sb, &main, "*\"update-ref --no-deref -m\"*\" -d refs/heads/feat/done \"*", &action);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let line = format!(
        "skipped branch feat/done: checked out in {} while prune deleted it, so prune created it again",
        locked.display()
    );
    assert_eq!(branch_line(&text, "feat/done"), line);
    assert_eq!(sb.git(&main, &["rev-parse", "refs/heads/feat/done"]), tip);
}

#[test]
fn prune_branches_keeps_a_branch_a_paused_rebase_will_update() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let tip = sb.git(&main, &["rev-parse", "refs/heads/feat/done"]);
    let stacked = sb.at("wt/stacked");
    sb.git(&main, &["worktree", "add", "-q", "--lock", "-b", "feat/stacked", &s(&stacked), "feat/done"]);
    sb.commit(&stacked, "stacked.txt", "stacked\n");
    let rebase = sb
        .command(GIT, &stacked)
        .args(["rebase", "--update-refs", "--no-ff", "--exec", "false", "feat/done~1"])
        .output()
        .unwrap();
    let state = stacked.join(sb.git(&stacked, &["rev-parse", "--git-path", "rebase-merge/update-refs"]).trim());
    if !fs::read_to_string(&state).is_ok_and(|refs| refs.contains("refs/heads/feat/done\n")) {
        eprintln!("skipped: this git pauses no rebase --update-refs: {rebase:?}");
        return;
    }
    let text = sb.pruned(&["--apply", "--branches", main.to_str().unwrap()]);
    assert_eq!(branch_line(&text, "feat/done"), "skipped branch feat/done: being rebased in a worktree");
    assert_eq!(sb.git(&main, &["rev-parse", "refs/heads/feat/done"]), tip);
}

#[test]
fn prune_branches_keeps_a_branch_whose_change_the_default_branch_holds_only_up_to_whitespace() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let spaced = sb.at("scratch/spaced");
    sb.git(&main, &["worktree", "add", "-q", "-b", "feat/spaced", &s(&spaced)]);
    sb.commit(&spaced, "spaced.py", "if ok:\n    run()\n");
    sb.git(&spaced, &["push", "-q", "-u", "origin", "feat/spaced"]);
    sb.git(&main, &["worktree", "remove", &s(&spaced)]);
    sb.commit(&main, "spaced.py", "if ok:\n  run()\n");
    sb.git(&main, &["push", "-q", "origin", "main", ":feat/spaced"]);
    sb.git(&main, &["fetch", "-q", "--prune", "origin"]);
    let cherry = sb.git(&main, &["cherry", "origin/main", "feat/spaced"]);
    assert!(cherry.starts_with("- "), "git cherry matches it up to whitespace: {cherry}");
    let text = sb.pruned(&["--apply", "--branches", main.to_str().unwrap()]);
    let line = branch_line(&text, "feat/spaced");
    assert_eq!(line, "skipped branch feat/spaced: unpushed 1, not merged (unmerged 1)");
    assert!(has_branch(&sb, &main, "feat/spaced"));
}

#[test]
fn prune_branches_deletes_nothing_when_a_worktree_head_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let head = main.join(".git/worktrees/held/HEAD");
    fs::set_permissions(&head, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&head).is_ok() {
        eprintln!("skipped: this user reads files without read permission");
        return;
    }
    let out = sb.prune(&["--apply", "--branches", main.to_str().unwrap()]);
    fs::set_permissions(&head, fs::Permissions::from_mode(0o644)).unwrap();
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains(&format!("  branches not checked: cannot read {}: ", head.display())), "{text}");
    for name in ["done", "held", "rebased"] {
        assert!(has_branch(&sb, &main, &format!("feat/{name}")), "feat/{name} is kept: {text}");
    }
}

#[test]
fn prune_branches_works_from_a_linked_worktree_root_it_removes() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let root = sb.at("wt/rebased");
    let text = sb.pruned(&["--apply", "--branches", root.to_str().unwrap()]);
    if cfg!(target_os = "linux") {
        assert!(!root.exists(), "{text}");
        assert!(branch_line(&text, "feat/rebased").starts_with("deleted branch feat/rebased "), "{text}");
        assert!(!has_branch(&sb, &main, "feat/rebased"));
    }
    assert!(branch_line(&text, "feat/done").starts_with("deleted branch feat/done "), "{text}");
}

#[test]
fn prune_branches_never_follows_a_symbolic_branch() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    sb.git(&main, &["symbolic-ref", "refs/heads/alias", "refs/heads/feat/done"]);
    sb.git(&main, &["config", "branch.alias.remote", "origin"]);
    sb.git(&main, &["config", "branch.alias.merge", "refs/heads/alias"]);
    let text = sb.pruned(&["--apply", "--branches", main.to_str().unwrap()]);
    assert!(!text.contains("branch alias"), "{text}");
    assert_eq!(sb.git(&main, &["symbolic-ref", "refs/heads/alias"]), "refs/heads/feat/done\n");
}

#[test]
fn prune_branches_restores_a_branch_a_worktree_took_up_through_a_symbolic_branch() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let tip = sb.git(&main, &["rev-parse", "refs/heads/feat/done"]);
    sb.git(&main, &["symbolic-ref", "refs/heads/alias", "refs/heads/feat/done"]);
    let locked = sb.at("wt/locked");
    sb.git(&locked, &["checkout", "-q", "--detach", "feat/done"]);
    let action = format!("{GIT} -C {} symbolic-ref HEAD refs/heads/alias", locked.display());
    let out = prune_through(&sb, &main, "*\"update-ref --no-deref -m\"*\" -d refs/heads/feat/done \"*", &action);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let line = format!(
        "skipped branch feat/done: checked out in {} while prune deleted it, so prune created it again",
        locked.display()
    );
    assert_eq!(branch_line(&text, "feat/done"), line);
    assert_eq!(sb.git(&main, &["rev-parse", "refs/heads/feat/done"]), tip);
}

#[test]
fn prune_branches_reads_upstreams_only_from_the_shared_config() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    sb.git(&main, &["config", "extensions.worktreeConfig", "true"]);
    sb.git(&main, &["config", "--remove-section", "branch.feat/done"]);
    sb.git(&main, &["config", "--worktree", "branch.feat/done.remote", "origin"]);
    sb.git(&main, &["config", "--worktree", "branch.feat/done.merge", "refs/heads/feat/done"]);
    let tracked = sb.git(&main, &["for-each-ref", "--format=%(upstream:track)", "refs/heads/feat/done"]);
    assert_eq!(tracked, "[gone]\n", "git sees the worktree's upstream");
    let text = sb.pruned(&["--apply", "--branches", main.to_str().unwrap()]);
    assert!(!text.contains("branch feat/done"), "{text}");
    assert!(has_branch(&sb, &main, "feat/done"));
}

#[test]
fn prune_branches_keeps_a_bisected_branch_whose_name_starts_with_refs() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let dir = sb.at("wt/topic");
    sb.git(&main, &["worktree", "add", "-q", "-b", "refs/topic", &s(&dir)]);
    for i in 0..3 {
        sb.commit(&dir, &format!("topic-{i}.txt"), "done\n");
    }
    sb.git(&dir, &["push", "-q", "-u", "origin", "refs/heads/refs/topic"]);
    sb.git(&main, &["merge", "-q", "--ff-only", "refs/heads/refs/topic"]);
    sb.git(&main, &["push", "-q", "origin", "main", ":refs/heads/refs/topic"]);
    sb.git(&main, &["fetch", "-q", "--prune", "origin"]);
    sb.git(&dir, &["bisect", "start", "HEAD", "HEAD~2"]);
    sb.git(&main, &["worktree", "lock", &s(&dir)]);
    let text = sb.pruned(&["--apply", "--branches", main.to_str().unwrap()]);
    assert_eq!(branch_line(&text, "refs/topic"), "skipped branch refs/topic: being bisected in a worktree");
    assert!(has_branch(&sb, &main, "refs/topic"));
}

#[test]
fn prune_without_branches_deletes_no_branch() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    let text = sb.pruned(&["--apply", main.to_str().unwrap()]);
    assert!(!text.contains(" branch "), "{text}");
    assert!(has_branch(&sb, &main, "feat/done") && has_branch(&sb, &main, "feat/rebased"));
}

fn status(sb: &Sandbox, args: &[&str]) -> String {
    let out = sb.command(DRAWBAR, &sb.0).arg("status").args(args).output().unwrap();
    assert!(out.status.success(), "status failed: {}", String::from_utf8_lossy(&out.stderr));
    stdout(&out)
}

#[cfg(target_os = "linux")]
#[test]
fn status_counts_what_prune_merged_would_remove_and_changes_nothing() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    sb.config(&format!("[worktree]\nroots = [{:?}]\n", s(&main)));
    let before = sb.listed(&main);
    let refs = sb.git(&main, &["for-each-ref"]);

    let report: Value = serde_json::from_str(&status(&sb, &["--json"])).unwrap();
    let found = &report["reclaimable"];
    assert_eq!(found["state"], "counted", "{found}");
    assert_eq!(found["repositories"], 1);
    assert_eq!(found["linked_worktrees"], 10);
    assert_eq!(found["worktrees"], 5);
    assert_eq!(found["gone_branches"], 5);
    assert_eq!(found["branches"], 2);
    assert_eq!(found["problems"], serde_json::json!([]));
    let bytes = found["bytes"].as_u64().unwrap();
    assert!(bytes >= 336 * 1024, "the artifacts worktree alone holds 336 KiB: {found}");

    let plan = sb.pruned(&["--merged", "--branches", main.to_str().unwrap()]);
    assert!(
        plan.ends_with("would remove 5 of 10 worktrees and delete 2 of 5 branches; pass --apply to do it\n"),
        "{plan}"
    );

    let text = status(&sb, &[]);
    let section = text.split("\nreclaimable\n").nth(1).unwrap_or_default();
    assert!(
        section.starts_with("  5 of 10 linked worktrees in 1 repository, ")
            && section.contains(" KiB: `drawbar worktree prune --merged` would remove them\n")
            && section.contains(
                "  2 of 5 branches whose upstream is gone: `drawbar worktree prune --merged --branches` would delete them\n"
            ),
        "{text}"
    );

    assert_eq!(sb.listed(&main), before, "status removed a worktree");
    assert_eq!(sb.git(&main, &["for-each-ref"]), refs, "status changed a ref");
    assert!(sb.at("wt/merged").is_dir());
}

#[test]
fn status_reports_a_root_it_cannot_read() {
    let sb = Sandbox::new();
    let gone = sb.at("gone");
    sb.config(&format!("[worktree]\nroots = [{:?}]\n", s(&gone)));
    let report: Value = serde_json::from_str(&status(&sb, &["--json"])).unwrap();
    let found = &report["reclaimable"];
    assert_eq!(found["state"], "counted", "{found}");
    assert_eq!(found["repositories"], 0);
    assert_eq!(found["problems"], serde_json::json!([format!("{}: cannot read: not a directory", gone.display())]));
}

#[test]
fn status_names_why_discovered_roots_could_not_be_read() {
    let sb = Sandbox::new();
    leased(&sb, "widgets", true);
    let registry = sb.at("home/.local/state/drawbar/repositories");
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o777)).unwrap();
    let report: Value = serde_json::from_str(&status(&sb, &["--json"])).unwrap();
    let found = &report["reclaimable"];
    assert_eq!(found["state"], "counted", "{found}");
    let problems = found["problems"].as_array().unwrap();
    assert!(
        problems.iter().any(|p| p.as_str().unwrap().starts_with("worktree.roots discovery: ")
            && p.as_str().unwrap().contains("not a directory only this user can open")),
        "{found}"
    );
    let text = status(&sb, &[]);
    let section = text.split("\nreclaimable\n").nth(1).unwrap_or_default();
    assert!(section.contains("  worktree.roots discovery: "), "{text}");
}

/// Runs the prune timer's service as systemd would: its own `ExecStart` words, from the home
/// directory, with no repository named, so prune covers the leased repositories it discovers.
#[cfg(target_os = "linux")]
fn run_prune_unit(sb: &Sandbox) -> Output {
    let service = drawbar::install::PRUNE_UNITS[0].1;
    let exec = service.lines().find_map(|l| l.strip_prefix("ExecStart=")).unwrap();
    let mut words = exec.split_whitespace();
    assert_eq!(words.next(), Some("%h/.local/bin/drawbar"));
    sb.command(DRAWBAR, &sb.at("home")).args(words).output().unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn the_prune_timer_keeps_dirty_unpushed_locked_and_in_session_worktrees() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    gone_branches(&sb, &main);
    lease(&sb, &main);
    let heads = |name: &str| sb.git(&main, &["rev-parse", &format!("refs/heads/{name}")]);
    let branches = ["feat/dirty", "feat/unpushed", "feat/locked", "feat/artifacts", "feat/ahead", "feat/held"];
    let kept_heads: Vec<String> = branches.iter().map(|name| heads(name)).collect();
    let mut session = Command::new("/bin/sleep").arg("30").current_dir(sb.at("wt/artifacts")).spawn().unwrap();
    let out = run_prune_unit(&sb);
    let _ = session.kill();
    let _ = session.wait();
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    assert!(text.starts_with(&format!("{} (base origin/main)\n", main.display())), "{text}");

    for name in ["merged", "detached", "missing", "rebased"] {
        assert!(line_for(&text, &sb.at(&format!("wt/{name}"))).trim_start().starts_with("removed "), "{name}: {text}");
    }
    let kept =
        ["artifacts", "bisected", "dirty", "held", "locked", "unpushed"].map(|name| sb.at(&format!("wt/{name}")));
    let mut listed = sb.listed(&main);
    listed.sort();
    assert_eq!(listed, kept);
    assert!(line_for(&text, &sb.at("wt/dirty")).contains(": dirty (1 changed, 1 untracked)"), "{text}");
    assert!(line_for(&text, &sb.at("wt/unpushed")).contains(": unpushed 1"), "{text}");
    assert!(line_for(&text, &sb.at("wt/locked")).contains(": locked (agent busy)"), "{text}");
    let in_session = line_for(&text, &sb.at("wt/artifacts"));
    assert!(in_session.ends_with(&format!(": session (pid {})", session.id())), "{text}");
    assert_eq!(fs::read_to_string(sb.at("wt/dirty/README.md")).unwrap(), "widgets, edited\n");
    assert!(sb.at("wt/dirty/notes.txt").is_file() && sb.at("wt/held/notes.txt").is_file());
    assert!(sb.at("wt/artifacts/target/debug/blob").is_file());
    assert!(main.join(".git/worktrees/locked/locked").is_file());

    assert!(branch_line(&text, "feat/done").starts_with("deleted branch feat/done "), "{text}");
    assert!(!has_branch(&sb, &main, "feat/done"));
    for (name, head) in branches.iter().zip(&kept_heads) {
        assert_eq!(&heads(name), head, "{name} is kept: {text}");
    }
}

#[test]
fn prune_skips_a_repository_other_users_can_write_and_reports_why() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    let admin = main.join(".git/worktrees/merged");
    fs::set_permissions(&admin, fs::Permissions::from_mode(0o757)).unwrap();
    for args in [&["--merged", main.to_str().unwrap()][..], &["--apply", "--merged", main.to_str().unwrap()]] {
        let text = sb.pruned(args);
        let why = format!("{}: skipped, untrusted: other users can write to {}\n", main.display(), admin.display());
        assert!(text.starts_with(&why), "{text}");
        assert!(!text.lines().any(|line| line.starts_with("  ")), "{text}");
    }
    assert!(sb.at("wt/merged").is_dir());
    assert_eq!(sb.listed(&main).len(), 8);
}

#[cfg(target_os = "linux")]
#[test]
fn the_prune_timer_skips_a_leased_repository_other_users_can_write() {
    let sb = Sandbox::new();
    let main = sb.widgets();
    lease(&sb, &main);
    fs::set_permissions(main.join(".git/refs/heads"), fs::Permissions::from_mode(0o777)).unwrap();
    let out = run_prune_unit(&sb);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains(": skipped, untrusted: other users can write to "), "{text}");
    assert!(text.contains(&format!("{}\n", main.join(".git/refs/heads").display())), "{text}");
    assert!(sb.at("wt/merged").is_dir() && sb.at("wt/rebased").is_dir());
}

/// Whether this user's primary group has no other user in it, as `/etc/passwd` and `/etc/group`
/// list them, and those files list every user and group: the private group a `002` umask relies on.
#[cfg(target_os = "linux")]
fn primary_group_is_private() -> bool {
    let nsswitch = fs::read_to_string("/etc/nsswitch.conf").unwrap_or_default();
    let sss_live = Path::new("/var/lib/sss/pipes/nss").exists();
    let local = ["DropIn", "DynamicUser", "Home", "Machine", "Multiplexer", "NameServiceSwitch", "NamespaceResource"];
    let userdb_local = match fs::read_dir("/run/systemd/userdb") {
        Ok(entries) => entries.into_iter().all(|entry| {
            entry.is_ok_and(|entry| {
                entry.file_name().to_str().is_some_and(|name| {
                    name == "org.gnome.DisplayManager"
                        || name.strip_prefix("io.systemd.").is_some_and(|s| local.contains(&s))
                })
            })
        }),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    };
    let sources = nsswitch
        .lines()
        .filter_map(|l| l.split('#').next().unwrap_or_default().split_once(':'))
        .filter(|(db, _)| matches!(db.trim(), "passwd" | "group"))
        .flat_map(|(_, words)| words.split_whitespace().filter(|w| !w.contains(['[', ']', '='])).collect::<Vec<_>>())
        .all(|w| matches!(w, "files" | "compat") || (w == "systemd" && userdb_local) || (w == "sss" && !sss_live));
    if !sources {
        return false;
    }
    let id = |flag: &str| {
        let out = Command::new("id").arg(flag).output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let (uid, gid, name) = (id("-u"), id("-g"), id("-un"));
    let (Ok(passwd), Ok(group)) = (fs::read_to_string("/etc/passwd"), fs::read_to_string("/etc/group")) else {
        return false;
    };
    let others =
        passwd.lines().map(|l| l.split(':').collect::<Vec<_>>()).any(|f| f.len() > 3 && f[3] == gid && f[2] != uid);
    let entry = group.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.len() > 3 && f[2] == gid);
    !others
        && !passwd.lines().chain(group.lines()).any(|l| l.starts_with(['+', '-']))
        && entry.is_some_and(|f| {
            !["gdm", "gdm-greeter", "gnome-initial-setup"].contains(&f[0])
                && f[3].split(',').all(|m| m.is_empty() || m == name)
        })
}

#[cfg(target_os = "linux")]
#[test]
fn prune_still_removes_from_a_group_writable_repository_in_a_private_group() {
    if !primary_group_is_private() {
        eprintln!("skipped: this user's primary group has other members");
        return;
    }
    let sb = Sandbox::new();
    let main = sb.widgets();
    let mut left = vec![sb.0.clone()];
    while let Some(at) = left.pop() {
        let meta = fs::symlink_metadata(&at).unwrap();
        if meta.file_type().is_symlink() {
            continue;
        }
        fs::set_permissions(&at, fs::Permissions::from_mode(meta.permissions().mode() | 0o020)).unwrap();
        if meta.is_dir() {
            left.extend(fs::read_dir(&at).unwrap().map(|entry| entry.unwrap().path()));
        }
    }
    let text = sb.pruned(&["--apply", "--merged", main.to_str().unwrap()]);
    assert!(!text.contains("untrusted"), "{text}");
    assert!(line_for(&text, &sb.at("wt/merged")).trim_start().starts_with("removed "), "{text}");
    assert!(!sb.at("wt/merged").exists());
}
