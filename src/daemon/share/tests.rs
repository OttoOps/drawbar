use super::*;

fn words(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

fn entry(name: &str, value: Option<&str>) -> Entry {
    Entry { name: name.as_bytes().to_vec(), value: value.map(|v| v.as_bytes().to_vec()) }
}

fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs.iter().map(|(n, v)| (OsString::from(n), OsString::from(v))).collect()
}

#[test]
fn only_dash_c_may_come_before_fetch() {
    assert_eq!(global_options(&words(&["fetch", "origin"])), Ok(0));
    assert_eq!(global_options(&words(&["-c", "gc.auto=0", "-c", "a.b=c", "fetch"])), Ok(4));
    for args in [
        &["-C", "sub", "fetch"][..],
        &["--git-dir=/srv/acme.git", "fetch"],
        &["--work-tree", "/srv/acme", "fetch"],
        &["-c", "a.b=c", "--no-replace-objects", "fetch"],
        &["--config-env", "a.b=ACME", "fetch"],
        &["status"][..0],
    ] {
        assert_eq!(global_options(&words(args)), Err(Narrow::GlobalOption), "{args:?}");
    }
}

#[test]
fn fetch_options_must_be_on_the_list_and_spelled_out() {
    for args in [
        &["origin"][..],
        &["--prune", "--no-tags", "-q", "-v", "origin", "main"],
        &["-j", "4", "-j8", "--jobs=2", "--jobs", "3", "origin"],
        &["--filter=blob:none", "--filter", "tree:0", "--no-filter", "origin"],
        &["-o", "x", "-oy", "--server-option=z", "--negotiation-tip=main", "--negotiation-restrict", "main"],
        &["--negotiation-include=refs/heads/main", "origin"],
        &["--all", "--no-all", "--multiple", "origin", "upstream"],
        &["--dry-run", "--no-write-fetch-head", "--porcelain", "--atomic", "--refetch", "--update-shallow"],
        &["--auto-gc", "--no-auto-maintenance", "--write-commit-graph", "--show-forced-updates", "-4", "--ipv6"],
        &["-P", "--prune-tags", "-t", "-f", "--force", "-m", "-p", "-n", "--progress", "--verbose", "--quiet"],
        &["--recurse-submodules=no", "--no-recurse-submodules", "--", "origin", "--depth=1"],
    ] {
        assert!(fetch_options(&words(args)).is_ok(), "{args:?}");
    }
    for args in [
        &["--prefetch", "origin"][..],
        &["--refmap=+refs/heads/*:refs/x/*", "origin"],
        &["--upload-pack", "/bin/upload-pack", "origin"],
        &["--set-upstream", "origin", "main"],
        &["-u", "origin"],
        &["--update-head-ok", "origin"],
        &["-k", "origin"],
        &["--keep", "origin"],
        &["--negotiate-only", "origin"],
        &["--submodule-prefix=sub/", "origin"],
        &["--recurse-submodules-default=yes", "origin"],
        &["--pru", "origin"],
        &["-qp", "origin"],
        &["-vq", "origin"],
        &["--prune=yes", "origin"],
        &["--no-jobs=3", "origin"],
        &["-j"],
        &["--filter"],
        &["--depth=1", "origin"],
        &["--append", "origin"],
    ] {
        assert_eq!(fetch_options(&words(args)), Err(Narrow::Option), "{args:?}");
    }
}

#[test]
fn the_command_line_says_which_remotes_refspecs_and_recursion() {
    let parsed = words(&["--prune", "origin", "main", "+refs/heads/x"]);
    let fetch = fetch_options(&parsed).unwrap();
    assert_eq!(fetch.remotes, [OsStr::new("origin")]);
    assert_eq!(fetch.refspecs, [OsStr::new("main"), OsStr::new("+refs/heads/x")]);
    assert_eq!(fetch.recurse, None);
    let parsed = words(&["--multiple", "origin", "upstream", "--recurse-submodules"]);
    let fetch = fetch_options(&parsed).unwrap();
    assert_eq!(fetch.remotes, [OsStr::new("origin"), OsStr::new("upstream")]);
    assert!(fetch.refspecs.is_empty());
    assert_eq!(fetch.recurse, Some(true));
    let parsed = words(&["--recurse-submodules=on-demand", "--recurse-submodules=off"]);
    assert_eq!(fetch_options(&parsed).unwrap().recurse, Some(false));
    let parsed = words(&["--no-recurse-submodules", "--recurse-submodules=on-demand"]);
    assert_eq!(fetch_options(&parsed).unwrap().recurse, Some(true));
}

#[test]
fn a_refspec_that_names_a_destination_is_caught() {
    for refspec in ["main", "+refs/heads/*", "refs/heads/main:", "^refs/heads/wip", ":"] {
        assert!(!names_destination(OsStr::new(refspec)), "{refspec}");
    }
    for refspec in ["main:main", "+refs/heads/*:refs/remotes/origin/*", ":refs/heads/x", "tag", "+tag"] {
        assert!(names_destination(OsStr::new(refspec)), "{refspec}");
    }
    for refspec in ["+refs/heads/*:refs/remotes/origin/*", "refs/tags/*:refs/tags/*", "^refs/heads/x", "main", "x:"] {
        assert!(configured_destination_ok(refspec.as_bytes()), "{refspec}");
    }
    for refspec in ["+refs/heads/*:refs/heads/*", "main:refs/notes/x", "+refs/*:refs/*", "x:refs/remotesx"] {
        assert!(!configured_destination_ok(refspec.as_bytes()), "{refspec}");
    }
}

#[test]
fn config_list_output_is_read_with_and_without_origins() {
    let plain = b"core.bare\nfalse\0foo.bare\0foo.empty\n\0credential.https://Acme.example.helper\n!gh auth\0";
    let got = entries(plain, false);
    assert_eq!(
        got,
        [
            entry("core.bare", Some("false")),
            entry("foo.bare", None),
            entry("foo.empty", Some("")),
            entry("credential.https://Acme.example.helper", Some("!gh auth")),
        ]
    );
    let origins = b"file:.git/config\0core.bare\nfalse\0command line:\0gc.auto\n0\0";
    assert_eq!(entries(origins, true), [entry("core.bare", Some("false")), entry("gc.auto", Some("0"))]);
    let parts = |name: &str| {
        let e = entry(name, None);
        let (section, sub, key) = e.parts();
        (section.to_vec(), sub.map(<[u8]>::to_vec), key.to_vec())
    };
    assert_eq!(parts("core.bare"), (b"core".to_vec(), None, b"bare".to_vec()));
    assert_eq!(
        parts("credential.https://acme.example.helper"),
        (b"credential".to_vec(), Some(b"https://acme.example".to_vec()), b"helper".to_vec())
    );
}

#[test]
fn recursion_is_off_only_when_git_and_the_adr_both_read_it_off() {
    assert!(recursion_off(Some(false), &[entry("submodule.recurse", Some("true"))]));
    assert!(!recursion_off(Some(true), &[]));
    assert!(!recursion_off(None, &[]));
    assert!(recursion_off(None, &[entry("fetch.recursesubmodules", Some("false"))]));
    assert!(recursion_off(None, &[entry("submodule.recurse", Some("no"))]));
    assert!(!recursion_off(None, &[entry("fetch.recursesubmodules", Some("on-demand"))]));
    assert!(!recursion_off(None, &[entry("submodule.recurse", None)]));
    let later_on = [entry("fetch.recursesubmodules", Some("false")), entry("submodule.recurse", Some("true"))];
    assert!(!recursion_off(None, &later_on));
    let fetch_on = [entry("submodule.recurse", Some("false")), entry("fetch.recursesubmodules", Some("yes"))];
    assert!(!recursion_off(None, &fetch_on));
    let both_off = [entry("submodule.recurse", Some("true")), entry("fetch.recursesubmodules", Some("0"))];
    assert!(recursion_off(None, &both_off));
}

#[test]
fn only_gits_own_transports_at_absolute_addresses_pass() {
    for url in [
        "https://github.com/acme/widgets.git",
        "http://git.example.com/widgets",
        "ssh://git@example.com/acme/widgets",
        "git://example.com/widgets",
        "file:///srv/acme/widgets.git",
        "/srv/acme/widgets.git",
        "git@github.com:acme/widgets.git",
        "example.com:widgets",
    ] {
        assert!(own_transport(url.as_bytes()), "{url}");
    }
    for url in [
        "",
        "../widgets.git",
        "widgets.git",
        ".",
        "~/widgets.git",
        "file://widgets.git",
        "persistent-https://example.com/widgets",
        "s3::https://bucket/widgets",
        "gcrypt::rsync://example.com/widgets",
        "ext::ssh -i key example.com %S widgets",
        "./host:path",
        "https://",
    ] {
        assert!(!own_transport(url.as_bytes()), "{url}");
    }
}

#[test]
fn every_remote_a_fetch_could_reach_is_checked() {
    let config = [
        entry("remote.origin.url", Some("https://example.com/widgets")),
        entry("remote.origin.fetch", Some("+refs/heads/*:refs/remotes/origin/*")),
        entry("remote.mirror.fetch", Some("+refs/heads/*:refs/remotes/mirror/*")),
        entry("remotes.both", Some("origin  upstream")),
    ];
    let names = |named: &[&str]| -> Vec<String> {
        let named: Vec<&OsStr> = named.iter().map(OsStr::new).collect();
        remotes_to_check(&config, &named).into_iter().map(|n| String::from_utf8(n).unwrap()).collect()
    };
    assert_eq!(names(&[]), ["mirror", "origin"]);
    assert_eq!(names(&["origin"]), ["mirror", "origin"]);
    assert_eq!(names(&["both"]), ["mirror", "origin", "upstream"]);
    assert_eq!(names(&["../other.git"]), ["../other.git", "mirror", "origin"]);
    assert!(!starts_transport_programs(&config));
    for program in [
        entry("remote.origin.vcs", Some("hg")),
        entry("remote.origin.uploadpack", Some("/usr/bin/git-upload-pack")),
        entry("core.gitproxy", Some("/usr/bin/proxy")),
    ] {
        assert!(starts_transport_programs(std::slice::from_ref(&program)), "{program:?}");
    }
}

#[test]
fn a_hook_configured_for_a_fetch_event_is_caught() {
    assert!(!configures_fetch_hook(&[entry("hook.lint.event", Some("pre-commit"))]));
    assert!(configures_fetch_hook(&[entry("hook.audit.event", Some("reference-transaction"))]));
    assert!(configures_fetch_hook(&[entry("hook.gc.event", Some("pre-auto-gc"))]));
}

#[test]
fn settings_drawbard_does_not_know_are_unclassified() {
    assert_eq!(classify(&[entry("fetch.newsetting", Some("1"))], &[]), Err(Narrow::Unclassified));
    assert_eq!(classify(&[entry("core.newsetting", Some("1"))], &[]), Err(Narrow::Unclassified));
    assert_eq!(classify(&[entry("url.https://x/.newkey", Some("1"))], &[]), Err(Narrow::Unclassified));
    assert_eq!(classify(&[], &env(&[("GIT_TEST_ACME", "1")])), Err(Narrow::Unclassified));
    assert_eq!(classify(&[], &env(&[("GIT_PREFIX", "sub/")])), Err(Narrow::Unclassified));
    let known = [
        entry("alias.co", Some("checkout")),
        entry("user.name", Some("Acme")),
        entry("core.bare", Some("false")),
        entry("core.excludesfile", Some("/home/acme/.gitignore")),
        entry("remote.origin.url", Some("../relative.git")),
        entry("credential.https://github.com.helper", Some("")),
        entry("credential.https://github.com.helper", Some("!/usr/bin/gh auth git-credential")),
        entry("credential.helper", Some("cache --timeout 3600")),
        entry("http.https://example.com.sslcainfo", Some("/etc/ssl/acme.pem")),
        entry("http.pinnedpubkey", Some("sha256//AAAA;sha256//BBBB")),
        entry("fetch.fsck.skiplist", Some("/srv/acme/skip")),
        entry("fetch.fsck.missingemail", Some("ignore")),
        entry("maintenance.repo", Some("/srv/acme")),
        entry("maintenance.loose-objects.auto", Some("100")),
        entry("gc.refs/remotes/*.reflogexpire", Some("never")),
        entry("hook.lint.command", Some("make lint")),
        entry("protocol.file.allow", Some("always")),
        entry("submodule.recurse", Some("false")),
    ];
    let vars = env(&[
        ("GIT_TRACE", "1"),
        ("GIT_TRACE2_EVENT", "/tmp/trace.json"),
        ("GIT_TRACE_PACKET", "false"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "gc.auto"),
        ("GIT_CONFIG_VALUE_0", "0"),
        ("GIT_SSH_COMMAND", "ssh -i ~/.ssh/key"),
        ("PATH", "/usr/local/bin:/usr/bin:/bin"),
        ("HOME", "/home/acme"),
        ("SSH_AUTH_SOCK", "/run/user/1000/ssh-agent.sock"),
        ("KRB5CCNAME", "FILE:/tmp/krb5cc_1000"),
        ("CLAUDE_SESSION", "./anything"),
    ]);
    assert_eq!(classify(&known, &vars), Ok(()));
    for cache in ["/tmp/krb5cc_1000", "DIR:/run/user/1000/krb5cc", "KEYRING:persistent:1000", "KCM:"] {
        assert_eq!(classify(&[], &env(&[("KRB5CCNAME", cache)])), Ok(()), "{cache}");
    }
}

#[test]
fn a_value_that_could_name_a_file_under_the_worktree_fails() {
    for config in [
        entry("http.sslcert", Some("certs/acme.pem")),
        entry("http.sslcert", Some("~/certs/acme.pem")),
        entry("http.https://x.sslkey", Some("key.pem")),
        entry("http.pinnedpubkey", Some("pins.der")),
        entry("core.hookspath", Some(".githooks")),
        entry("core.askpass", Some("askpass.sh")),
        entry("core.excludesfile", Some("~/.gitignore")),
        entry("core.sshcommand", Some("ssh -Fconfig")),
        entry("credential.helper", Some("store --file=creds")),
        entry("credential.helper", Some("store --file creds")),
        entry("credential.helper", None),
        entry("fsck.skiplist", Some("skip")),
        entry("maintenance.repo", Some("relative")),
    ] {
        assert_eq!(classify(std::slice::from_ref(&config), &[]), Err(Narrow::RelativePath), "{config:?}");
    }
    for vars in [
        &[("GIT_SSL_CAINFO", "ca.pem")][..],
        &[("GIT_ASKPASS", "~/bin/askpass")],
        &[("SSH_ASKPASS", "askpass")],
        &[("GIT_SSH", "ssh-wrapper")],
        &[("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")],
        &[("GIT_OBJECT_DIRECTORY", ".git/objects")],
        &[("GIT_ALTERNATE_OBJECT_DIRECTORIES", "/srv/a:alt")],
        &[("PATH", "/usr/bin:")],
        &[("PATH", "bin:/usr/bin")],
        &[("GIT_TRACE", "trace.log")],
        &[("SSL_CERT_FILE", "cert.pem")],
        &[("HOME", "home")],
        &[("XDG_CONFIG_HOME", "./config")],
        &[("SSH_AUTH_SOCK", "agent.sock")],
        &[("KRB5CCNAME", "krb5cc")],
        &[("KRB5CCNAME", "FILE:krb5cc")],
        &[("KRB5CCNAME", "DIR:~/krb5")],
    ] {
        assert_eq!(classify(&[], &env(vars)), Err(Narrow::RelativePath), "{vars:?}");
    }
}

#[test]
fn command_words_follow_the_adr() {
    for command in [
        "",
        "cache --timeout 3600",
        "ssh -i ~/.ssh/key",
        "gh auth git-credential",
        "!/usr/bin/gh auth git-credential",
        "!gh auth git-credential",
        "/usr/bin/ssh -p 2222",
        "~/bin/helper --verbose",
        "osxkeychain",
        "ssh --config=/etc/ssh/acme",
    ] {
        assert!(command_ok(command.as_bytes()), "{command}");
    }
    for command in [
        "store --file=creds",
        "store --file creds",
        "ssh -Fconfig",
        "ssh -o BatchMode=yes",
        "./helper",
        "bin/helper",
        ".helper",
        "!./helper",
        "!~/bin/helper",
        "ssh --config=~/x",
        "gh auth ./creds",
        "helper -- creds",
        "ssh -l git",
    ] {
        assert!(!command_ok(command.as_bytes()), "{command}");
    }
}

#[test]
fn the_environment_leaves_out_the_denylist_but_never_the_allowlist() {
    let given = env(&[
        ("PWD", "/srv/acme"),
        ("INVOCATION_ID", "1"),
        ("JOURNAL_STREAM", "8:9"),
        ("EDITOR", "vim"),
        ("GIT_EDITOR", "vim"),
        ("GIT_PAGER", "less"),
        ("CLAUDE_SESSION_ID", "abc"),
        ("CLAUDECODE", "1"),
        ("T3CODE_THREAD_ID", "t1"),
        ("GIT_ASKPASS", "/usr/bin/askpass"),
        ("GH_TOKEN", "x"),
        ("HTTPS_PROXY", "http://proxy"),
        ("PATH", "/usr/bin"),
        ("ACME", "kept"),
    ]);
    let ignore = ["CLAUDE*".to_owned(), "T3CODE_THREAD_ID".to_owned(), "GIT_*".to_owned(), "GH_*".to_owned()];
    let ignore = [&ignore[..], &["HTTPS_PROXY".to_owned(), "PATH".to_owned()]].concat();
    let names: Vec<_> = repo_env(&given, &ignore).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["ACME", "GH_TOKEN", "GIT_ASKPASS", "HTTPS_PROXY", "PATH"].map(OsString::from));
    let names: Vec<_> = repo_env(&given, &[]).into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        names,
        [
            "ACME",
            "CLAUDECODE",
            "CLAUDE_SESSION_ID",
            "GH_TOKEN",
            "GIT_ASKPASS",
            "HTTPS_PROXY",
            "PATH",
            "T3CODE_THREAD_ID"
        ]
        .map(OsString::from)
    );
}

#[test]
fn the_upstream_is_the_current_branchs_remote_and_merge_values() {
    let config = [
        entry("branch.main.remote", Some("origin")),
        entry("branch.main.merge", Some("refs/heads/main")),
        entry("branch.main.merge", Some("refs/heads/also")),
        entry("branch.Main.remote", Some("other")),
    ];
    assert_eq!(
        upstream(&config, Some(b"refs/heads/main\n")),
        (vec![b"origin".to_vec()], vec![b"refs/heads/main".to_vec(), b"refs/heads/also".to_vec()])
    );
    assert_eq!(upstream(&config, Some(b"refs/heads/Main\n")), (vec![b"other".to_vec()], vec![]));
    assert_eq!(upstream(&config, Some(b"refs/heads/topic\n")), (vec![], vec![]));
    assert_eq!(upstream(&config, None), (vec![], vec![]));
}

#[test]
fn the_config_digest_holds_names_and_values_in_order() {
    let a = [entry("a.b", Some("1")), entry("a.c", None)];
    assert_eq!(config_digest(&a, None, false), config_digest(&a.clone(), None, false));
    assert_ne!(
        config_digest(&a, None, false),
        config_digest(&[entry("a.b", Some("1")), entry("a.c", Some(""))], None, false)
    );
    assert_ne!(
        config_digest(&a, None, false),
        config_digest(&[entry("a.c", None), entry("a.b", Some("1"))], None, false)
    );
    assert_ne!(
        config_digest(&[entry("a.b", Some("1c"))], None, false),
        config_digest(&[entry("a.b1", Some("c"))], None, false)
    );
}

#[test]
fn the_config_digest_leaves_out_other_branches_and_known_branch_settings() {
    let base = [entry("remote.origin.url", Some("https://example.com/widgets"))];
    let with_branches = [
        entry("remote.origin.url", Some("https://example.com/widgets")),
        entry("branch.a.remote", Some("origin")),
        entry("branch.a.merge", Some("refs/heads/main")),
        entry("branch.a.rebase", Some("true")),
        entry("branch.a.pushremote", Some("fork")),
        entry("branch.a.mergeoptions", Some("--no-ff")),
        entry("branch.a.description", Some("worktree a")),
        entry("branch.a.deletemerged", None),
        entry("branch.b.remote", Some("origin")),
        entry("branch.b.merge", Some("refs/heads/main")),
        entry("branch.b.deletemerged", Some("true")),
        entry("branch.b.rebase", None),
        entry("branch.feat/v1.2.remote", Some("origin")),
        entry("branch.feat/v1.2.custom", Some("ignored")),
        entry("branch.feat/v1.2.flag", None),
    ];
    let head_a = Some(b"refs/heads/a\n".as_slice());
    let head_b = Some(b"refs/heads/b\n".as_slice());
    assert_eq!(config_digest(&with_branches, head_a, false), config_digest(&base, head_a, false));
    assert_eq!(config_digest(&with_branches, head_a, false), config_digest(&with_branches, head_b, false));
    assert_eq!(config_digest(&with_branches, head_a, false), config_digest(&with_branches, None, false));
    // When keep_branch_config is set (negotiation tips or Trace2 config logging), branch entries
    // stay in the digest verbatim.
    assert_ne!(config_digest(&with_branches, head_a, true), config_digest(&base, head_a, true));

    // Top-level branch.* settings without a subsection stay in the digest.
    let top_level = [
        entry("remote.origin.url", Some("https://example.com/widgets")),
        entry("branch.autosetupmerge", Some("simple")),
    ];
    assert_ne!(config_digest(&top_level, head_a, false), config_digest(&base, head_a, false));

    // Malformed branch settings (empty subsection or valueless remote/merge/pushremote) stay in
    // the digest because git's remote config parser rejects them.
    for malformed in [
        entry("branch..remote", Some("origin")),
        entry("branch..description", Some("x")),
        entry("branch.other.remote", None),
        entry("branch.other.merge", None),
        entry("branch.other.pushremote", None),
    ] {
        let with_bad = [entry("remote.origin.url", Some("https://example.com/widgets")), malformed];
        assert_ne!(config_digest(&with_bad, head_a, false), config_digest(&base, head_a, false));
    }

    // An unknown setting on the current branch stays in the digest (including valueless boolean
    // form), normalized without the branch name in a separate tail after retained entries so two
    // branches with the same unknown setting still match even when interleaved with other config
    // entries, and never collides with a literal config key of the same name.
    let unknown_a =
        [entry("remote.origin.url", Some("https://example.com/widgets")), entry("branch.a.futurefetch", Some("1"))];
    let unknown_b =
        [entry("remote.origin.url", Some("https://example.com/widgets")), entry("branch.b.futurefetch", Some("1"))];
    let unknown_valueless_a =
        [entry("remote.origin.url", Some("https://example.com/widgets")), entry("branch.a.futurefetch", None)];
    let unknown_valueless_b =
        [entry("remote.origin.url", Some("https://example.com/widgets")), entry("branch.b.futurefetch", None)];
    let interleaved = [
        entry("branch.a.futurefetch", Some("1")),
        entry("remote.origin.url", Some("https://example.com/widgets")),
        entry("branch.b.futurefetch", Some("1")),
    ];
    let literal = [entry("remote.origin.url", Some("https://example.com/widgets")), entry("futurefetch", Some("1"))];
    assert_ne!(config_digest(&unknown_a, head_a, false), config_digest(&base, head_a, false));
    assert_ne!(config_digest(&unknown_valueless_a, head_a, false), config_digest(&base, head_a, false));
    assert_ne!(config_digest(&unknown_valueless_a, head_a, false), config_digest(&unknown_a, head_a, false));
    assert_eq!(config_digest(&unknown_valueless_a, head_a, false), config_digest(&unknown_valueless_b, head_b, false));
    assert_eq!(config_digest(&unknown_a, head_a, false), config_digest(&unknown_b, head_b, false));
    assert_eq!(config_digest(&interleaved, head_a, false), config_digest(&interleaved, head_b, false));
    assert_eq!(config_digest(&interleaved, head_a, false), config_digest(&unknown_a, head_a, false));
    assert_eq!(config_digest(&unknown_a, head_b, false), config_digest(&base, head_b, false));
    assert_ne!(config_digest(&unknown_a, head_a, false), config_digest(&literal, head_a, false));
}

#[test]
fn upstream_is_only_needed_when_command_line_omits_remote_or_refspecs_or_uses_negotiation() {
    for args in [
        &[][..],
        &["--all"],
        &["origin"],
        &["--prune", "origin"],
        &["--multiple", "origin", "upstream"],
        &["-m", "origin", "upstream"],
        &["--negotiation-tip=@{upstream}", "origin", "main"],
        &["--negotiation-restrict", "topic@{upstream}", "origin", "main"],
        &["--negotiation-include=@{upstream}", "origin", "main"],
    ] {
        let parsed = words(args);
        assert!(uses_upstream(&fetch_options(&parsed).unwrap(), &[]), "{args:?}");
    }
    for args in [
        &["origin", "main"][..],
        &["--prune", "origin", "main", "feat"],
        &["--tags", "origin", "+refs/heads/main"],
        &["--", "origin", "main"],
    ] {
        let parsed = words(args);
        assert!(!uses_upstream(&fetch_options(&parsed).unwrap(), &[]), "{args:?}");
    }
    let explicit = words(&["origin", "main"]);
    let fetch = fetch_options(&explicit).unwrap();
    for cfg in [
        entry("remote.origin.negotiationrestrict", Some("@{upstream}")),
        entry("remote.origin.negotiationinclude", Some("topic@{upstream}")),
    ] {
        assert!(uses_upstream(&fetch, std::slice::from_ref(&cfg)), "{cfg:?}");
        assert!(keeps_all_branch_config(&fetch, std::slice::from_ref(&cfg), &[]), "{cfg:?}");
    }
    assert!(!keeps_all_branch_config(&fetch, &[], &[]));
    assert!(keeps_all_branch_config(&fetch, &[], &env(&[("GIT_TRACE2_CONFIG_PARAMS", "branch.*.description")])));
    assert!(keeps_all_branch_config(&fetch, &[entry("trace2.configparams", Some("branch.*"))], &[]));
    assert!(!keeps_all_branch_config(
        &fetch,
        &[entry("trace2.configparams", Some(""))],
        &env(&[("GIT_TRACE2_CONFIG_PARAMS", "")])
    ));
}

#[test]
fn every_narrow_has_its_log_name() {
    let all = [
        Narrow::Disabled,
        Narrow::GlobalOption,
        Narrow::Option,
        Narrow::RefspecDestination,
        Narrow::Submodules,
        Narrow::Transport,
        Narrow::Hook,
        Narrow::Unclassified,
        Narrow::RelativePath,
        Narrow::Reseated,
        Narrow::Unread,
    ];
    let codes: Vec<_> = all.iter().map(|narrow| narrow.code()).collect();
    assert_eq!(
        codes,
        [
            "disabled",
            "global-option",
            "option",
            "refspec-destination",
            "submodules",
            "transport",
            "hook",
            "unclassified",
            "relative-path",
            "reseated",
            "unread"
        ]
    );
}

#[test]
fn a_path_the_daemon_cannot_inspect_counts_as_there() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("drawbar-share-inspect-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("empty")).unwrap();
    fs::write(dir.join("file"), "").unwrap();
    fs::create_dir_all(dir.join("closed/inner")).unwrap();
    fs::set_permissions(dir.join("closed"), fs::Permissions::from_mode(0o000)).unwrap();
    let open = fs::read_dir(dir.join("closed")).is_ok();
    let found = [
        may_exist(&dir.join("missing")),
        may_exist(&dir.join("file/below")),
        may_exist(&dir.join("closed/inner")),
        may_hold_files(&dir.join("missing")),
        may_hold_files(&dir.join("file")),
        may_hold_files(&dir.join("empty")),
        may_hold_files(&dir.join("closed")),
    ];
    fs::set_permissions(dir.join("closed"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    if !open {
        assert_eq!(found, [false, false, true, false, false, false, true]);
    }
}
