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
