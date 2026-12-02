use std::path::{Path, PathBuf};

use super::gitconfig::{parse_origins, shell_quote};
use super::repos::{common_dir_at, flock_holder};
use super::*;

fn report(checks: Vec<Check>) -> Report {
    Report { version: "0.0.0", checks }
}

#[test]
fn only_warnings_and_failures_make_the_report_unhealthy() {
    let healthy = report(vec![Check::ok("a.b", "fine"), Check::skip("a.c", "cannot tell")]);
    assert!(healthy.healthy());
    assert_eq!(healthy.exit_code(), ExitCode::SUCCESS);
    assert!(healthy.render().ends_with("\nhealthy: 1 checks passed\n"));

    let warned = report(vec![Check::ok("a.b", "fine"), Check::warn("a.c", "odd", "do x")]);
    assert!(!warned.healthy());
    assert_eq!(warned.exit_code(), ExitCode::from(UNHEALTHY));

    let failed = report(vec![Check::fail("a.d", "broken", "do y")]);
    assert!(!failed.healthy());
    assert!(failed.render().ends_with("\nunhealthy: 1 failed, 0 warned\n"));
}

#[test]
fn renders_one_line_per_check_and_a_fix_under_each_problem() {
    let text = report(vec![Check::ok("install.git", "runs drawbar"), Check::fail("path.order", "bad\nline", "fix it")])
        .render();
    assert!(text.starts_with("drawbar doctor 0.0.0\n\n"), "{text}");
    assert!(text.contains("\nok    install.git: runs drawbar\n"), "{text}");
    assert!(text.contains("\nfail  path.order: bad\\nline\n      fix: fix it\n"), "{text}");
}

#[test]
fn json_lists_every_check_with_counts() {
    let value = report(vec![Check::ok("a.b", "fine"), Check::warn("a.c", "odd", "do x")]).to_json();
    assert_eq!(value["healthy"], false);
    assert_eq!(value["counts"]["ok"], 1);
    assert_eq!(value["counts"]["warn"], 1);
    assert_eq!(value["counts"]["fail"], 0);
    assert_eq!(value["checks"][0]["fix"], Value::Null);
    assert_eq!(value["checks"][1]["level"], "warn");
    assert_eq!(value["checks"][1]["fix"], "do x");
}

#[test]
fn parses_config_origins() {
    let raw = b"file:/srv/acme/.gitconfig\0true\0command line:\0false\0file:/srv/acme/inc\0\0";
    assert_eq!(
        parse_origins(raw),
        vec![
            (Some(PathBuf::from("/srv/acme/.gitconfig")), "true".to_owned()),
            (None, "false".to_owned()),
            (Some(PathBuf::from("/srv/acme/inc")), String::new()),
        ]
    );
    assert!(parse_origins(b"").is_empty());
}

#[test]
fn quotes_paths_only_when_needed() {
    assert_eq!(shell_quote(Path::new("/srv/acme/.gitconfig")), "/srv/acme/.gitconfig");
    assert_eq!(shell_quote(Path::new("/srv/acme widgets")), "'/srv/acme widgets'");
    assert_eq!(shell_quote(Path::new("/srv/it's")), r"'/srv/it'\''s'");
}

#[test]
fn finds_the_flock_holder_by_inode() {
    let locks = "\
1: POSIX  ADVISORY  WRITE 700 00:2a:4242 0 EOF
2: FLOCK  ADVISORY  WRITE 4102 00:2a:4242 0 EOF
2: -> FLOCK  ADVISORY  WRITE 4177 00:2a:4242 0 EOF
3: FLOCK  ADVISORY  READ 4230 fd:01:99 0 EOF
";
    assert_eq!(flock_holder(locks, 4242), Some(4102));
    assert_eq!(flock_holder(locks, 99), Some(4230));
    assert_eq!(flock_holder(locks, 7), None);
}

#[test]
fn finds_common_dirs_of_work_trees_linked_worktrees_and_bare_repos() {
    let root = std::env::temp_dir().join(format!("drawbar-doctor-unit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let main = root.join("widgets");
    std::fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
    std::fs::write(main.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
    let linked = root.join("wt");
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(linked.join(".git"), format!("gitdir: {}\n", main.join(".git/worktrees/wt").display())).unwrap();
    let bare = root.join("bare.git");
    std::fs::create_dir_all(bare.join("objects")).unwrap();
    std::fs::write(bare.join("HEAD"), "ref: refs/heads/main\n").unwrap();

    assert_eq!(common_dir_at(&main), Some(main.join(".git")));
    assert_eq!(common_dir_at(&linked), Some(main.join(".git")));
    assert_eq!(common_dir_at(&bare), Some(bare.clone()));
    assert_eq!(common_dir_at(&root), None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn compares_directories_lexically_and_canonically() {
    assert!(same_dir(Path::new("/usr/bin/"), Path::new("/usr/bin")));
    assert!(same_dir(Path::new("/usr/./bin"), Path::new("/usr/bin")));
    assert!(!same_dir(Path::new("/usr/local/bin"), Path::new("/usr/bin")));
}
