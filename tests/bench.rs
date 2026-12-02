#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const SYSTEM_GIT: &str = "/usr/bin/git";

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-bench-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("plain")).unwrap();
        let sb = Self { root };
        sb.git(&["init", "-q", sb.at("src/widgets").to_str().unwrap()]);
        fs::write(sb.at("src/widgets/README"), "widgets\n").unwrap();
        sb
    }

    fn installed() -> Self {
        let sb = Self::new();
        let binary = sb.at("home/.local/opt/drawbar/drawbar");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::create_dir_all(sb.at("home/.local/bin")).unwrap();
        fs::copy(DRAWBAR, &binary).unwrap();
        for name in ["git", "drawbar"] {
            symlink(&binary, sb.at("home/.local/bin").join(name)).unwrap();
        }
        sb
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.at("home/.local/bin").display()))
            .env("HOME", self.at("home"))
            .env("XDG_CONFIG_HOME", self.at("home/.config"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("DRAWBAR_REAL_GIT", SYSTEM_GIT)
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .current_dir(self.at("src/widgets"))
            .stdin(Stdio::null());
        cmd
    }

    fn git(&self, args: &[&str]) {
        let out = self.command(SYSTEM_GIT).current_dir(&self.root).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn bench(&self, args: &[&str]) -> Output {
        self.command(DRAWBAR).arg("bench").args(args).output().unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn assert_stats(stats: &Value) {
    let median = stats["median_us"].as_i64().unwrap_or_else(|| panic!("median_us in {stats}"));
    let p95 = stats["p95_us"].as_i64().unwrap_or_else(|| panic!("p95_us in {stats}"));
    assert!(median > 0 && p95 >= median, "{stats}");
}

#[test]
fn json_reports_median_and_p95_for_both_commands() {
    let sb = Sandbox::installed();
    let repo = sb.at("src/widgets");
    let out = sb.bench(&["--repo", repo.to_str().unwrap(), "--iterations", "3", "--warmup", "1", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(out.stderr.is_empty(), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).expect("bench --json prints one JSON object");

    assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(report["real_git"]["path"], SYSTEM_GIT);
    assert!(report["real_git"]["version"].as_str().is_some_and(|v| !v.is_empty()));
    assert_eq!(report["shim"], sb.at("home/.local/bin/git").to_str().unwrap());
    assert_eq!(report["repo"], repo.to_str().unwrap());
    assert_eq!((report["iterations"].as_u64(), report["warmup"].as_u64()), (Some(3), Some(1)));

    let commands = report["commands"].as_array().unwrap();
    let names: Vec<&str> = commands.iter().map(|c| c["command"].as_str().unwrap()).collect();
    assert_eq!(names, ["git --version", "git status --porcelain"]);
    for command in commands {
        assert_stats(&command["direct"]);
        assert_stats(&command["shim"]);
        for key in ["median_us", "p95_us"] {
            let shim = command["shim"][key].as_i64().unwrap();
            let direct = command["direct"][key].as_i64().unwrap();
            assert_eq!(command["overhead"][key].as_i64(), Some(shim - direct), "{command}");
        }
    }
}

#[test]
fn text_reports_each_command_and_defaults_to_the_current_repo() {
    let sb = Sandbox::installed();
    let out = sb.bench(&["--iterations=2", "--warmup=0"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with(&format!("drawbar bench {}\n", env!("CARGO_PKG_VERSION"))), "{text}");
    assert!(text.contains(&format!("\nrepo      {}\n", sb.at("src/widgets").display())), "{text}");
    assert!(text.contains("\nruns      2 of each command each way, after 0 warmup\n"), "{text}");
    for command in ["git --version", "git status --porcelain"] {
        let section = text.split(&format!("\n{command}\n")).nth(1).unwrap_or_else(|| panic!("no {command} in {text}"));
        let lines: Vec<&str> = section.lines().take(3).collect();
        for (line, label) in lines.iter().zip(["direct", "shim", "overhead"]) {
            assert!(line.starts_with(&format!("  {label}")), "{line:?} in {text}");
            assert!(line.contains("median") && line.contains("p95") && line.ends_with(" ms"), "{line:?}");
        }
    }
    assert!(text.contains("  overhead  median "), "{text}");
}

#[test]
fn a_subdirectory_reports_the_repository_root() {
    let sb = Sandbox::installed();
    fs::create_dir_all(sb.at("src/widgets/docs")).unwrap();
    let out = sb.bench(&["--repo", sb.at("src/widgets/docs").to_str().unwrap(), "--iterations", "1", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["repo"], sb.at("src/widgets").to_str().unwrap());
    assert_eq!(report["warmup"], 5);
}

#[test]
fn a_missing_shim_fails_with_the_install_command() {
    let sb = Sandbox::new();
    let out = sb.bench(&["--iterations", "1", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let message = stderr(&out);
    assert!(message.contains("is not the drawbar shim; run `drawbar install` first"), "{message}");
}

#[test]
fn a_path_outside_a_repository_fails() {
    let sb = Sandbox::installed();
    let plain = sb.at("plain");
    let out = sb.bench(&["--repo", plain.to_str().unwrap(), "--iterations", "1"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains(&format!("{} is not inside a git working tree", plain.display())),
        "{}",
        stderr(&out)
    );

    let missing = sb.at("nowhere");
    let out = sb.bench(&["--repo", missing.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains(&format!("{} is not a directory", missing.display())), "{}", stderr(&out));
}

#[test]
fn an_unresolvable_real_git_fails_with_the_resolver_fix() {
    let sb = Sandbox::installed();
    let out =
        sb.command(DRAWBAR).env("DRAWBAR_REAL_GIT", sb.at("home/.local/bin/git")).args(["bench"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("DRAWBAR_REAL_GIT"), "{}", stderr(&out));
}

#[test]
fn bad_arguments_exit_two_and_help_exits_zero() {
    let sb = Sandbox::installed();
    for args in [&["--iterations", "0"][..], &["--warmup"], &["--jsn"], &["status"]] {
        let out = sb.bench(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(stderr(&out).contains("(run `drawbar bench --help`)"), "{args:?}: {}", stderr(&out));
    }
    let help = sb.bench(&["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8(help.stdout).unwrap().starts_with("Usage: drawbar bench"));
}

#[test]
fn top_level_help_lists_bench() {
    let out = Command::new(DRAWBAR).arg("--help").output().unwrap();
    assert!(String::from_utf8(out.stdout).unwrap().contains("\n  bench       "));
}
