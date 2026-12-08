#![cfg(unix)]

use std::fs;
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
    for args in [&["worktree", "--help"][..], &["worktree", "audit", "-h"]] {
        let out = sb.command(DRAWBAR, &sb.0).args(args).output().unwrap();
        assert!(out.status.success());
        assert!(String::from_utf8(out.stdout).unwrap().starts_with("Usage: drawbar worktree audit"));
    }
    for (args, message) in [
        (&["worktree"][..], "missing worktree action"),
        (&["worktree", "tidy"], "unknown worktree action 'tidy'"),
        (&["worktree", "audit", "--all"], "unknown argument '--all'"),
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
