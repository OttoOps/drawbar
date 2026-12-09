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
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!("drawbar-doctor-unit-{}", std::process::id()));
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
#[cfg_attr(target_os = "macos", ignore = "APFS refuses file names that are not UTF-8")]
fn finds_common_dirs_through_gitfiles_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!("drawbar-doctor-odd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let linked = root.join("wt");
    std::fs::create_dir_all(&linked).unwrap();
    let odd = root.join(std::ffi::OsStr::from_bytes(b"gadgets-\xff.git"));
    std::fs::create_dir_all(odd.join("worktrees/wt")).unwrap();
    std::fs::write(odd.join("worktrees/wt/commondir"), "../..\n").unwrap();
    let separate = root.join("gadgets");
    std::fs::create_dir_all(&separate).unwrap();
    let mut gitfile = b"gitdir: ".to_vec();
    gitfile.extend_from_slice(odd.as_os_str().as_bytes());
    gitfile.push(b'\n');
    std::fs::write(separate.join(".git"), &gitfile).unwrap();
    let mut gitfile = b"gitdir: ".to_vec();
    gitfile.extend_from_slice(odd.join("worktrees/wt").as_os_str().as_bytes());
    std::fs::write(linked.join(".git"), &gitfile).unwrap();
    assert_eq!(common_dir_at(&separate), Some(odd.clone()));
    assert_eq!(common_dir_at(&linked), Some(odd));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn compares_directories_lexically_and_canonically() {
    assert!(same_dir(Path::new("/usr/bin/"), Path::new("/usr/bin")));
    assert!(same_dir(Path::new("/usr/./bin"), Path::new("/usr/bin")));
    assert!(!same_dir(Path::new("/usr/local/bin"), Path::new("/usr/bin")));
}

#[cfg(target_os = "linux")]
mod systemd_parsing {
    use std::path::PathBuf;

    use super::super::systemd::{
        Source, Unit, env_file_var, parse_manager_path, parse_show, parse_unit_list, split_words,
    };

    #[test]
    fn splits_quoted_environment_words() {
        assert_eq!(
            split_words(r#"A=1 "PATH=/opt/acme tools/bin:/usr/bin" B=\x"#),
            ["A=1", "PATH=/opt/acme tools/bin:/usr/bin", r"B=\x"]
        );
        assert_eq!(split_words(r#""Q=say \"hi\"""#), [r#"Q=say "hi""#]);
        assert!(split_words("").is_empty());
    }

    #[test]
    fn parses_show_blocks_and_exec_lines() {
        let text = "ExecStartPre={ path=/bin/true ; argv[]=/bin/true ; ignore_errors=no }\n\
                    ExecStart={ path=/usr/bin/acme ; argv[]=/usr/bin/acme --serve ; ignore_errors=no ; pid=0 }\n\
                    Environment=A=1 PATH=/usr/bin\n\
                    EnvironmentFiles=/srv/acme/one.env (ignore_errors=yes)\n\
                    EnvironmentFiles=/srv/acme/two.env (ignore_errors=no)\n\
                    Id=acme.service\nLoadState=loaded\n\nEnvironment=\nId=gone.service\nLoadState=not-found\n";
        let units = parse_show(text);
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].id, "acme.service");
        assert_eq!(units[0].argv, ["/bin/true", "/usr/bin/acme --serve"]);
        assert_eq!(units[0].programs, ["/bin/true", "/usr/bin/acme"]);
        assert_eq!(units[0].environment, ["A=1", "PATH=/usr/bin"]);
        assert_eq!(units[0].env_files, [PathBuf::from("/srv/acme/one.env"), PathBuf::from("/srv/acme/two.env")]);
        assert_eq!(units[1].load_state, "not-found");
        assert!(units[1].environment.is_empty());
    }

    #[test]
    fn lists_service_names() {
        let text = "acme.service loaded active running Acme\n  widgets.service loaded active exited W\n";
        assert_eq!(parse_unit_list(text), ["acme.service", "widgets.service"]);
    }

    #[test]
    fn tells_which_units_run_git() {
        let unit = |argv: &str, env: &str| Unit {
            argv: vec![argv.to_owned()],
            environment: split_words(env),
            ..Unit::default()
        };
        assert!(unit("/usr/bin/git fetch", "").runs_git());
        assert!(unit("/bin/sh -c \"cd /srv && git pull\"", "").runs_git());
        assert!(unit("/usr/local/bin/git-sync", "").runs_git());
        assert!(unit("/usr/bin/acme", "GIT_SSH_COMMAND=ssh").runs_git());
        assert!(!unit("/usr/bin/github-runner --digit", "GITHUB_TOKEN=x").runs_git());
        assert!(!unit("/usr/bin/legit", "").runs_git());
    }

    #[test]
    fn picks_the_effective_path() {
        let own = Unit { environment: vec!["PATH=/a".to_owned(), "PATH=/b".to_owned()], ..Unit::default() };
        assert_eq!(own.effective_path(Some("/m")), ("/b".to_owned(), Source::Unit));
        let none = Unit::default();
        assert_eq!(none.effective_path(Some("/m")), ("/m".to_owned(), Source::Manager));
        assert_eq!(none.effective_path(None).1, Source::Default);
        let missing = Unit { env_files: vec![PathBuf::from("/nonexistent/acme.env")], ..own };
        assert_eq!(missing.effective_path(None).1, Source::Unit);
    }

    #[test]
    fn reads_the_manager_path_and_env_files() {
        assert_eq!(parse_manager_path("HOME=/h\nPATH=/a:/b\n").as_deref(), Some("/a:/b"));
        assert_eq!(parse_manager_path("PATH=$'/a b:/c\\'d'\n").as_deref(), Some("/a b:/c'd"));
        assert_eq!(parse_manager_path("HOME=/h\n"), None);
        let file = "# c\n; c\nPATH=/a\n PATH = \"/b:/c\" \nOTHER=1\n";
        assert_eq!(env_file_var(file, "PATH").as_deref(), Some("/b:/c"));
        assert_eq!(env_file_var(file, "NOPE"), None);
    }
}
