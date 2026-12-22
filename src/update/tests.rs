use super::*;

fn parse(args: &[&str]) -> Result<Options, String> {
    Options::parse(args.iter().map(OsString::from))
}

fn v(major: u64, minor: u64, patch: u64) -> Version {
    Version { major, minor, patch }
}

#[test]
fn versions_parse_with_or_without_the_v() {
    assert_eq!(Version::parse("0.5.1"), Some(v(0, 5, 1)));
    assert_eq!(Version::parse("v10.20.30"), Some(v(10, 20, 30)));
    assert_eq!(Version::parse("0.0.0"), Some(v(0, 0, 0)));
    for bad in [
        "",
        "v",
        "1.2",
        "1.2.3.4",
        "1.2.x",
        "1..3",
        "v1.2.3-rc.1",
        "+1.2.3",
        "1.2.3/../x",
        "v01.2.3",
        "0.05.1",
        "1.2.00",
    ] {
        assert_eq!(Version::parse(bad), None, "{bad}");
    }
    assert!(v(0, 10, 0) > v(0, 9, 9));
    assert_eq!(v(0, 5, 1).tag(), "v0.5.1");
}

#[test]
fn parses_every_option() {
    assert_eq!(parse(&[]).unwrap(), Options::default());
    let options = parse(&["--check", "--version", "v0.4.0"]).unwrap();
    assert!(options.check);
    assert_eq!(options.version, Some(v(0, 4, 0)));
    assert_eq!(parse(&["--version=0.4.0"]).unwrap().version, Some(v(0, 4, 0)));
    assert!(parse(&["-h"]).unwrap().help);
}

#[test]
fn bad_arguments_are_refused() {
    for (args, want) in [
        (&["--version"][..], "--version needs a value"),
        (&["--version", ""], "--version needs a value"),
        (&["--version", "latest"], "--version needs vX.Y.Z, not latest"),
        (&["--check=yes"], "unknown argument '--check=yes'"),
        (&["--force"], "unknown argument '--force'"),
    ] {
        assert_eq!(parse(args).unwrap_err(), want, "{args:?}");
    }
}

#[test]
fn release_hosts_follow_install_sh() {
    for ok in [
        "https://github.com/OttoOps/drawbar/releases/",
        "http://127.0.0.1:8080/releases",
        "http://localhost",
        "http://localhost/",
        "http://127.0.0.1:1",
    ] {
        assert!(releases_base(ok).is_ok(), "{ok}");
    }
    assert_eq!(releases_base("https://example.com/r/").unwrap(), "https://example.com/r");
    for bad in [
        "http://example.com/releases",
        "http://localhost.example.com",
        "http://127.0.0.1:/r",
        "http://127.0.0.1:80x",
        "http://127.0.0.10",
        "ftp://localhost",
    ] {
        assert!(releases_base(bad).unwrap_err().contains("must be https"), "{bad}");
    }
    for secret in [
        "https://user:hunter2@example.com/releases",
        "http://hunter2@127.0.0.1:8080",
        "https://example.com/releases?token=hunter2",
        "https://example.com/releases#hunter2",
        "https:///user:hunter2@example.com/releases",
        "https:hunter2@example.com",
        "https://example.com\\@hunter2/releases",
        "https://exa mple.com/hunter2",
        "https://",
        "file:///tmp/releases",
    ] {
        let err = releases_base(secret).unwrap_err();
        assert!(err.contains("must be a plain host") && !err.contains("hunter2"), "{err}");
    }
    assert!(releases_base("https://example.com/a@b/releases").is_ok());
}

#[test]
fn targets_match_install_sh() {
    assert_eq!(target_triple("x86_64", "linux", false).unwrap(), "x86_64-unknown-linux-musl");
    assert_eq!(target_triple("aarch64", "linux", false).unwrap(), "aarch64-unknown-linux-musl");
    assert_eq!(target_triple("aarch64", "macos", false).unwrap(), "aarch64-apple-darwin");
    assert_eq!(target_triple("x86_64", "macos", false).unwrap(), "x86_64-apple-darwin");
    assert_eq!(target_triple("x86_64", "macos", true).unwrap(), "aarch64-apple-darwin");
    assert_eq!(target_triple("riscv64", "linux", false), None);
    assert_eq!(target_triple("x86_64", "windows", false), None);
    assert_eq!(archive_name(v(0, 6, 0), "x86_64-unknown-linux-musl"), "drawbar-0.6.0-x86_64-unknown-linux-musl.tar.gz");
}

#[test]
fn sums_are_read_in_text_and_binary_form() {
    let (a, b) = ("A".repeat(64), "b".repeat(64));
    let sums = format!(
        "{a}  drawbar-0.6.0-x86_64-unknown-linux-musl.tar.gz\n{b} *drawbar-0.6.0-aarch64-apple-darwin.tar.gz\n\
         invalid  drawbar-0.6.0-x86_64-apple-darwin.tar.gz\n"
    );
    let sums = sums.as_str();
    assert_eq!(listed_sum(sums, "drawbar-0.6.0-x86_64-unknown-linux-musl.tar.gz"), Some(Some("a".repeat(64))));
    assert_eq!(listed_sum(sums, "drawbar-0.6.0-aarch64-apple-darwin.tar.gz"), Some(Some(b)));
    assert_eq!(listed_sum(sums, "drawbar-0.6.0-x86_64-apple-darwin.tar.gz"), Some(None));
    assert_eq!(listed_sum(sums, "drawbar-0.6.0-aarch64-unknown-linux-musl.tar.gz"), None);
    assert_eq!(listed_sum(sums, "drawbar-0.6.0"), None);
}

#[test]
fn the_latest_tag_is_the_redirects_last_segment() {
    assert_eq!(tag_in_url("https://github.com/OttoOps/drawbar/releases/tag/v0.5.1"), Some(Some(v(0, 5, 1))));
    assert_eq!(tag_in_url("http://127.0.0.1:9/tag/v1.0.0\n"), Some(Some(v(1, 0, 0))));
    assert_eq!(tag_in_url("https://mirror.example.com/tag/v1.0.0?from=latest#top"), Some(Some(v(1, 0, 0))));
    assert_eq!(tag_in_url("https://example.com/tag/0.5.1"), Some(None));
    assert_eq!(tag_in_url("https://example.com/tag/v099.0.0"), Some(None));
    assert_eq!(tag_in_url(""), None);
    assert_eq!(tag_in_url("https://github.com/OttoOps/drawbar/releases"), None);
    assert_eq!(tag_in_url("https://github.com/OttoOps/drawbar/releases/latest"), None);
    assert_eq!(tag_in_url("https://example.com/editions/v88.0.0"), None);
    assert_eq!(tag_in_url("https://tag/v1.0.0"), None);
    assert_eq!(tag_in_url("/tag/v1.0.0"), None);
    assert_eq!(tag_in_url("https://example.com?next=/tag/v1.2.3"), None);
    assert_eq!(tag_in_url("https://example.com#/tag/v1.2.3"), None);
    assert_eq!(origin("https://example.com:8443/r/s3cret?x=1"), "https://example.com:8443");
    assert_eq!(origin("http://127.0.0.1:9"), "http://127.0.0.1:9");
}

#[test]
fn curl_config_quotes_the_url() {
    assert_eq!(curl_config("https://h/a"), "url = \"https://h/a\"\n");
    assert_eq!(curl_config("https://h/\"x\\y\nz"), "url = \"https://h/\\\"x\\\\y\\nz\"\n");
}

#[test]
fn curl_failures_never_quote_curl() {
    assert_eq!(curl_failure(Some(22), Some(404)), "HTTP 404");
    assert_eq!(curl_failure(Some(7), None), "curl exit 7: cannot connect");
    assert_eq!(curl_failure(Some(3), None), "curl exit 3: failed");
    assert_eq!(curl_failure(None, None), "curl failed: killed by a signal");
    assert_eq!(curl_failure(Some(63), Some(200)), "curl exit 63: the reply is too large (HTTP 200)");
}

#[test]
fn release_urls_sit_under_the_tag() {
    let release = Release {
        base: "http://127.0.0.1:9".to_owned(),
        version: v(0, 6, 0),
        archive: String::new(),
        sha256: String::new(),
    };
    assert_eq!(release.url("SHA256SUMS"), "http://127.0.0.1:9/download/v0.6.0/SHA256SUMS");
}

#[test]
fn pending_markers_round_trip_and_refuse_anything_else() {
    let pending = apply::Pending { version: v(1, 2, 3), drawbard_active: true };
    assert_eq!(pending.render(), "drawbar-update 1\nversion 1.2.3\ndrawbard active\n");
    assert_eq!(apply::Pending::parse(&pending.render()), Some(pending));
    let inactive = apply::Pending { drawbard_active: false, ..pending };
    assert_eq!(apply::Pending::parse(&inactive.render()), Some(inactive));
    for text in [
        "",
        "drawbar-update 2\nversion 1.2.3\ndrawbard active\n",
        "drawbar-update 1\nversion 01.2.3\ndrawbard active\n",
        "drawbar-update 1\nversion 1.2.3\ndrawbard maybe\n",
        "drawbar-update 1\nversion 1.2.3\ndrawbard active\nextra\n",
    ] {
        assert_eq!(apply::Pending::parse(text), None, "{text:?}");
    }
}

#[test]
fn gh_versions_read_major_and_minor() {
    assert_eq!(apply::gh_version("gh version 2.49.0 (2024-04-30)\nhttps://github.com/cli/cli"), Some((2, 49)));
    assert_eq!(apply::gh_version("gh version 2.63.2-rc1 (2024-12-01)"), Some((2, 63)));
    assert_eq!(apply::gh_version("gh 2.49.0"), None);
    assert_eq!(apply::gh_version(""), None);
    assert!(Some((2, 48)) < Some(apply::GH_MINIMUM) && (3, 0) > apply::GH_MINIMUM);
}

#[test]
fn doctor_failures_pair_each_fail_with_its_fix() {
    let report = "drawbar doctor 1.0.0\n\nok    install.binary: fine\nwarn  path.order: late\n      fix: move it\n\
                  fail  path.git: git on PATH is /usr/bin/git, not the drawbar shim\n      fix: put it first\n\
                  fail  install.real-git: none\n\nunhealthy: 2 failed, 1 warned\n";
    assert_eq!(
        apply::doctor_failures(report),
        [
            ("path.git: git on PATH is /usr/bin/git, not the drawbar shim".to_owned(), "put it first".to_owned()),
            ("install.real-git: none".to_owned(), "see the report".to_owned()),
        ]
    );
    assert!(apply::doctor_failures("ok    a: b\nwarn  c: d\n      fix: e\n").is_empty());
}

#[test]
fn the_cache_directory_is_private_to_this_user() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let base = std::env::temp_dir().join(format!("drawbar-private-{}", std::process::id()));
    let dir = base.join("open").join("drawbar");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    cache::private(&dir).unwrap();
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);

    let target = base.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(base.join("shared")).unwrap();
    symlink(&target, base.join("shared").join("drawbar")).unwrap();
    let linked = base.join("shared").join("drawbar");
    assert!(cache::private(&linked).unwrap_err().contains("not a directory this user owns"));

    let open = base.join("unsticky");
    std::fs::create_dir_all(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(cache::private(&open.join("drawbar")).unwrap_err().contains("another user can change"));
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(cache::private(&open.join("drawbar")).unwrap_err().contains("another user can change"));
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o1777)).unwrap();
    cache::private(&open.join("drawbar")).unwrap();
    let entry = cache::Entry { latest: v(1, 0, 0), checked: 1 };
    assert!(cache::write(&linked.join(cache::FILE), "https://example.com", "t", &entry).is_err());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn the_cache_keeps_other_hosts_and_never_names_a_host() {
    let dir =
        std::env::temp_dir().join(format!("drawbar-cache-{}-{:?}", std::process::id(), std::thread::current().id()));
    let file = dir.join(cache::FILE);
    let (a, b) = ("https://example.com/s3cret/releases", "https://acme.example/releases");
    let entry = |latest, checked| cache::Entry { latest, checked };
    cache::write(&file, a, "x86_64-unknown-linux-musl", &entry(v(1, 0, 0), 10)).unwrap();
    cache::write(&file, b, "x86_64-unknown-linux-musl", &entry(v(2, 0, 0), 20)).unwrap();
    cache::write(&file, a, "x86_64-unknown-linux-musl", &entry(v(1, 1, 0), 30)).unwrap();
    assert_eq!(cache::read(&file, a, "x86_64-unknown-linux-musl"), Some(entry(v(1, 1, 0), 30)));
    assert_eq!(cache::read(&file, b, "x86_64-unknown-linux-musl"), Some(entry(v(2, 0, 0), 20)));
    assert_eq!(cache::read(&file, a, "aarch64-apple-darwin"), None);
    let raw = std::fs::read_to_string(&file).unwrap();
    assert!(!raw.contains("s3cret") && !raw.contains("example"), "{raw}");
    std::fs::write(&file, "not json").unwrap();
    assert_eq!(cache::read(&file, a, "x86_64-unknown-linux-musl"), None);
    cache::write(&file, a, "x86_64-unknown-linux-musl", &entry(v(1, 2, 0), 40)).unwrap();
    assert_eq!(cache::read(&file, a, "x86_64-unknown-linux-musl"), Some(entry(v(1, 2, 0), 40)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_named_downgrade_is_refused_below_the_first_updatable_release_or_the_lanes() {
    let home = std::env::temp_dir().join(format!("drawbar-floor-{}", std::process::id()));
    std::fs::create_dir_all(home.join(".local/opt/drawbar")).unwrap();
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    std::fs::write(home.join(".local/opt/drawbar/drawbar"), "").unwrap();
    let env = |name: &str| (name == "HOME").then(|| home.clone().into_os_string());
    let layout = crate::install::Layout::from_lookup(env).unwrap();
    let running = v(1, 4, 0);
    let check = |version| apply::preflight_as(&layout, &layout.binary, version, running);
    assert!(check(None).is_ok());
    assert!(check(Some(apply::REFRESH_FLOOR)).is_ok());
    assert!(check(Some(v(1, 2, 0))).is_ok());
    let err = check(Some(v(0, 6, 0))).unwrap_err();
    assert_eq!(err, "drawbar update installs v0.7.0 or later; run deploy/install.sh --version v0.6.0 for v0.6.0");
    let older = apply::preflight_as(&layout, &layout.binary, Some(v(0, 6, 0)), v(0, 6, 0));
    assert!(older.is_ok(), "{older:?}");
    let elsewhere = home.join("drawbar");
    std::fs::write(&elsewhere, "").unwrap();
    let err = apply::preflight_as(&layout, &elsewhere, None, running).unwrap_err();
    assert!(err.contains("not the installed copy"), "{err}");

    assert!(check(Some(v(0, 28, 0))).is_ok());
    std::os::unix::fs::symlink(&layout.binary, home.join(".local/bin/cargo")).unwrap();
    let err = check(Some(v(0, 28, 0))).unwrap_err();
    assert!(err.starts_with("drawbar 0.28.0 cannot run as the cargo lane that "), "{err}");
    assert!(check(Some(Version { major: 0, minor: 30, patch: 0 })).is_err());
    assert!(check(Some(apply::LANE_FLOOR)).is_ok());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn this_release_can_run_as_the_cargo_lane_and_the_boat_shim() {
    assert!(crate::install::INSTALL_USAGE.contains(apply::LANE_HELP));
    assert!(crate::install::INSTALL_USAGE.contains(apply::TAKEOVER_HELP));
    let deploy = include_str!("../../deploy/install.sh");
    assert!(deploy.contains(&format!("*\"{}\"*)", apply::TAKEOVER_HELP)));
    assert!(deploy.contains(&format!("older_than \"${{release%%[-+]*}}\" {}", apply::LANE_FLOOR)));
    assert!(crate::install::INSTALL_USAGE.contains(apply::BOAT_SHIM_HELP));
    assert!(crate::install::INSTALL_USAGE.contains(apply::AGENT_HELP));
    assert!(deploy.contains(&format!("*\"{}\"*)", apply::AGENT_HELP)));
}

#[test]
fn a_scratch_tree_with_read_only_directories_is_removed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("drawbar-scratch-{}", std::process::id()));
    let locked = dir.join("release").join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("drawbar"), "x").unwrap();
    std::os::unix::fs::symlink("/", locked.join("root")).unwrap();
    for path in [&locked, &locked.parent().unwrap().to_owned()] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    apply::remove_tree(&dir).unwrap();
    assert!(!dir.exists());
}

#[test]
fn only_one_lookup_a_day_claims_the_cache() {
    let dir = std::env::temp_dir().join(format!("drawbar-claim-{}", std::process::id()));
    let file = dir.join(cache::FILE);
    let (base, target) = ("https://acme.example/releases", "x86_64-unknown-linux-musl");
    assert!(cache::claim(&file, base, target, 1_000, 100).unwrap());
    assert!(!cache::claim(&file, base, target, 1_050, 100).unwrap());
    assert!(cache::claim(&file, "https://other.example/releases", target, 1_050, 100).unwrap());
    assert!(cache::claim(&file, base, target, 1_100, 100).unwrap());
    cache::write(&file, base, target, &cache::Entry { latest: v(1, 0, 0), checked: 1_190 }).unwrap();
    assert!(!cache::claim(&file, base, target, 1_250, 100).unwrap());
    assert_eq!(cache::read(&file, base, target).map(|e| e.latest), Some(v(1, 0, 0)));
    cache::write(&file, base, target, &cache::Entry { latest: v(1, 0, 0), checked: 9_000_000 }).unwrap();
    assert!(cache::claim(&file, base, target, 1_260, 100).unwrap());
    assert!(!cache::claim(&file, base, target, 1_270, 100).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_installed_copy_reporting_another_version_is_not_still_installed() {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::temp_dir().join(format!("drawbar-still-{}", std::process::id()));
    std::fs::create_dir_all(home.join(".local/opt/drawbar")).unwrap();
    let env = |name: &str| (name == "HOME").then(|| home.clone().into_os_string());
    let layout = crate::install::Layout::from_lookup(env).unwrap();
    std::fs::write(&layout.binary, "#!/bin/sh\necho 'drawbar 9.0.0'\n").unwrap();
    std::fs::set_permissions(&layout.binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let runner = child::Runner::plain();
    let seen = apply::file_id(&layout.binary);
    let message = |result: Result<(), Stop>| match result {
        Err(Stop::Error(message)) => message,
        other => panic!("{other:?}"),
    };
    assert!(apply::still_installed(&layout, &runner, seen, v(9, 0, 0)).is_ok());
    let err = message(apply::still_installed(&layout, &runner, seen, v(8, 0, 0)));
    assert!(err.contains("another install replaced") && err.contains("this drawbar 8.0.0 waited"), "{err}");
    let tmp = layout.opt.join("replacement");
    std::fs::copy(&layout.binary, &tmp).unwrap();
    std::fs::rename(&tmp, &layout.binary).unwrap();
    let err = message(apply::still_installed(&layout, &runner, seen, v(9, 0, 0)));
    assert!(err.contains("another install replaced"), "{err}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn status_names_only_a_newer_release_from_the_last_week() {
    let entry = |latest, checked| cache::Entry { latest, checked };
    let now = 10 * HINT_MAX_AGE_SECS;
    let running = v(1, 2, 3);
    assert_eq!(newer(&entry(v(1, 3, 0), now), running, now), Some(v(1, 3, 0)));
    assert_eq!(newer(&entry(v(2, 0, 0), now - HINT_MAX_AGE_SECS + 1), running, now), Some(v(2, 0, 0)));
    assert_eq!(newer(&entry(v(2, 0, 0), now - HINT_MAX_AGE_SECS), running, now), None);
    assert_eq!(newer(&entry(v(2, 0, 0), now + 1), running, now), None);
    assert_eq!(newer(&entry(v(1, 2, 3), now), running, now), None);
    assert_eq!(newer(&entry(v(1, 2, 2), now), running, now), None);
}

#[test]
fn peek_reads_only_a_private_cache_and_changes_nothing() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let mode = |path: &std::path::Path, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    let listing = |dir: &std::path::Path| {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let base = std::env::temp_dir().join(format!("drawbar-peek-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let dir = base.join("drawbar");
    let file = dir.join(cache::FILE);
    let (host, target) = ("https://example.com/releases", "x86_64-unknown-linux-musl");
    let peek = |dir: &std::path::Path, host| cache::peek(dir).and_then(|doc| cache::entry(&doc, host, target));

    assert_eq!(peek(&dir, host), None);
    assert!(!dir.exists(), "peek created the cache directory");

    let entry = cache::Entry { latest: v(2, 0, 0), checked: 5 };
    cache::write(&file, host, target, &entry).unwrap();
    let before = (listing(&dir), std::fs::read(&file).unwrap());
    assert_eq!(peek(&dir, host), Some(entry.clone()));
    assert_eq!(peek(&dir, "https://acme.example/releases"), None);
    assert_eq!(cache::peek(&dir).map(|doc| cache::entries(&doc).collect::<Vec<_>>()), Some(vec![entry.clone()]));

    mode(&file, 0o620).unwrap();
    assert_eq!(peek(&dir, host), None);
    mode(&file, 0o600).unwrap();
    mode(&dir, 0o770).unwrap();
    assert_eq!(peek(&dir, host), None);
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o770, "peek fixed the directory");
    mode(&dir, 0o700).unwrap();
    assert_eq!((listing(&dir), std::fs::read(&file).unwrap()), before, "peek changed the cache");

    let real = dir.join("real.json");
    std::fs::rename(&file, &real).unwrap();
    symlink(&real, &file).unwrap();
    assert_eq!(peek(&dir, host), None);
    std::fs::remove_file(&file).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
    assert_eq!(peek(&dir, host), None);
    std::fs::remove_file(&file).unwrap();
    std::fs::rename(&real, &file).unwrap();
    let valid = std::fs::read(&file).unwrap();
    let mut padded = valid.clone();
    padded.resize(1 << 20, b' ');
    std::fs::write(&file, &padded).unwrap();
    assert_eq!(peek(&dir, host), Some(entry.clone()));
    padded.push(b'x');
    std::fs::write(&file, &padded).unwrap();
    assert_eq!(peek(&dir, host), None);
    std::fs::write(&file, &valid).unwrap();

    let linked = base.join("linked");
    symlink(&dir, &linked).unwrap();
    assert_eq!(peek(&linked, host), None);

    let open = base.join("open");
    std::fs::create_dir_all(&open).unwrap();
    std::fs::rename(&dir, open.join("drawbar")).unwrap();
    assert_eq!(peek(&open.join("drawbar"), host), Some(entry));
    mode(&open, 0o777).unwrap();
    assert_eq!(peek(&open.join("drawbar"), host), None);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn the_cache_drops_records_status_and_claims_no_longer_read() {
    let dir =
        std::env::temp_dir().join(format!("drawbar-prune-{}-{:?}", std::process::id(), std::thread::current().id()));
    let file = dir.join(cache::FILE);
    let (old, new, target) =
        ("https://old.example/releases", "https://new.example/releases", "x86_64-unknown-linux-musl");
    let start = 10 * HINT_MAX_AGE_SECS;
    assert!(cache::claim(&file, old, target, start, 100).unwrap());
    cache::write(&file, old, target, &cache::Entry { latest: v(1, 0, 0), checked: start }).unwrap();
    let later = start + HINT_MAX_AGE_SECS;
    cache::write(&file, new, target, &cache::Entry { latest: v(2, 0, 0), checked: later }).unwrap();
    assert_eq!(cache::read(&file, old, target).map(|e| e.latest), Some(v(1, 0, 0)));
    assert!(cache::claim(&file, new, target, later + 1, 0).unwrap());
    assert_eq!(cache::read(&file, old, target), None);
    let raw = std::fs::read_to_string(&file).unwrap();
    assert!(!raw.contains(&cache::key(old, target)), "{raw}");
    assert_eq!(cache::read(&file, new, target).map(|e| e.latest), Some(v(2, 0, 0)));
    let _ = std::fs::remove_dir_all(&dir);
}
