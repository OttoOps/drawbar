#![cfg(unix)]

mod fake_releases;

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use fake_releases::{FakeReleases, host_target};

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const NEWER: &str = "99.0.0";
const OLDER: &str = "0.0.1";

fn drawbar(args: &[&str], releases: &str) -> Output {
    drawbar_in(&std::env::temp_dir(), args, releases)
}

fn drawbar_in(home: &Path, args: &[&str], releases: &str) -> Output {
    Command::new(DRAWBAR)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("DRAWBAR_RELEASES_URL", releases)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn expect(out: &Output, code: i32) -> (String, String) {
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(code), "stdout: {stdout}\nstderr: {stderr}");
    (stdout, stderr)
}

fn host(versions: &[&str], latest: &str) -> FakeReleases {
    let releases = FakeReleases::start();
    for version in versions {
        releases.release(version, &[&host_target()], Path::new(DRAWBAR));
    }
    releases.set_latest(&format!("v{latest}"));
    releases
}

#[test]
fn check_exits_0_when_the_latest_release_is_this_version() {
    let releases = host(&[VERSION], VERSION);
    let (stdout, _) = expect(&drawbar(&["update", "--check"], releases.base()), 0);
    assert_eq!(stdout, format!("drawbar: up to date ({VERSION})\n"));
    assert_eq!(releases.requests(), ["HEAD /latest".to_owned(), format!("GET /download/v{VERSION}/SHA256SUMS")]);
}

#[test]
fn check_exits_10_when_a_newer_release_exists() {
    let releases = host(&[VERSION, NEWER], NEWER);
    let (stdout, _) = expect(&drawbar(&["update", "--check"], releases.base()), 10);
    assert_eq!(stdout, format!("drawbar: {VERSION} -> {NEWER} available; run `drawbar update`\n"));
    let (stdout, _) = expect(&drawbar(&["upgrade", "--check"], releases.base()), 10);
    assert!(stdout.contains(&format!("-> {NEWER} available")), "{stdout}");
}

#[test]
fn an_older_latest_release_is_up_to_date() {
    let releases = host(&[OLDER], OLDER);
    let (stdout, _) = expect(&drawbar(&["update", "--check"], releases.base()), 0);
    assert_eq!(stdout, format!("drawbar: up to date ({VERSION})\n"));
    let (stdout, _) = expect(&drawbar(&["update"], releases.base()), 0);
    assert_eq!(stdout, format!("drawbar: up to date ({VERSION})\n"));
}

#[test]
fn version_resolves_the_named_release_not_the_latest() {
    let releases = host(&[OLDER, VERSION, NEWER], NEWER);

    let (stdout, _) = expect(&drawbar(&["update", "--check", "--version", &format!("v{OLDER}")], releases.base()), 10);
    assert_eq!(stdout, format!("drawbar: {VERSION} -> {OLDER} available; run `drawbar update --version v{OLDER}`\n"));
    assert_eq!(releases.requests(), [format!("GET /download/v{OLDER}/SHA256SUMS")]);

    let (stdout, _) = expect(&drawbar(&["update", "--check", "--version", VERSION], releases.base()), 0);
    assert_eq!(stdout, format!("drawbar: up to date ({VERSION})\n"));

    let (_, stderr) = expect(&drawbar(&["update", "--check", "--version=v42.0.0"], releases.base()), 1);
    assert!(stderr.starts_with("drawbar: cannot find release v42.0.0 at http://127.0.0.1:"), "{stderr}");
    assert!(stderr.contains("404"), "{stderr}");
    assert!(!releases.requests().iter().any(|r| r.contains("/latest")), "{:?}", releases.requests());
}

#[test]
fn plain_update_reports_up_to_date_or_stops_before_installing() {
    let releases = host(&[VERSION, NEWER], VERSION);
    let (stdout, _) = expect(&drawbar(&["update"], releases.base()), 0);
    assert_eq!(stdout, format!("drawbar: up to date ({VERSION})\n"));

    releases.set_latest(&format!("v{NEWER}"));
    let (stdout, stderr) = expect(&drawbar(&["update"], releases.base()), 1);
    assert_eq!(stdout, "");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with(&format!("drawbar: {VERSION} -> {NEWER}: installing a release is not implemented yet")));
    assert!(!releases.requests().iter().any(|r| r.ends_with(".tar.gz")), "{:?}", releases.requests());
}

#[test]
fn a_release_without_this_targets_archive_is_an_error() {
    let releases = FakeReleases::start();
    releases.release(NEWER, &["mips-unknown-linux-musl"], Path::new(DRAWBAR));
    releases.set_latest(&format!("v{NEWER}"));
    let (_, stderr) = expect(&drawbar(&["update", "--check"], releases.base()), 1);
    let want = format!("release v{NEWER} has no drawbar-{NEWER}-{}.tar.gz in its SHA256SUMS", host_target());
    assert!(stderr.contains(&want), "{stderr}");
}

#[test]
fn lookup_failures_exit_1() {
    let releases = FakeReleases::start();
    let (_, stderr) = expect(&drawbar(&["update", "--check"], releases.base()), 1);
    assert!(stderr.contains("/latest"), "{stderr}");

    releases.publish("nightly");
    releases.set_latest("nightly");
    let (_, stderr) = expect(&drawbar(&["update", "--check"], releases.base()), 1);
    assert!(stderr.contains("no published release at"), "{stderr}");

    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (_, stderr) = expect(&drawbar(&["update", "--check"], &format!("http://127.0.0.1:{port}")), 1);
    assert!(
        stderr.starts_with("drawbar: cannot look up the latest release")
            && stderr.contains("curl exit 7: cannot connect"),
        "{stderr}"
    );

    let (_, stderr) = expect(&drawbar(&["update", "--check"], "http://example.com/releases"), 1);
    assert!(stderr.contains("must be https"), "{stderr}");
}

#[test]
fn bad_arguments_exit_2_and_help_exits_0() {
    let (_, stderr) = expect(&drawbar(&["update", "--version", "latest"], "http://127.0.0.1:1"), 2);
    assert!(stderr.contains("--version needs vX.Y.Z"), "{stderr}");
    expect(&drawbar(&["update", "--bogus"], "http://127.0.0.1:1"), 2);
    let (stdout, _) = expect(&drawbar(&["update", "--help"], "http://127.0.0.1:1"), 0);
    assert!(stdout.starts_with("Usage: drawbar update"), "{stdout}");
    let (stdout, _) = expect(&drawbar(&["--help"], "http://127.0.0.1:1"), 0);
    assert!(stdout.contains("update "), "{stdout}");
}

#[test]
fn a_leading_zero_never_selects_another_release() {
    let releases = host(&[NEWER], NEWER);
    let (_, stderr) = expect(&drawbar(&["update", "--check", "--version", "v099.0.0"], releases.base()), 2);
    assert!(stderr.contains("--version needs vX.Y.Z"), "{stderr}");
    releases.set_latest("v099.0.0");
    let (_, stderr) = expect(&drawbar(&["update", "--check"], releases.base()), 1);
    assert!(stderr.contains("does not redirect to a vX.Y.Z tag"), "{stderr}");
    assert!(!releases.requests().iter().any(|r| r.contains("/download/")), "{:?}", releases.requests());
}

#[test]
fn a_malformed_digest_is_an_error() {
    let releases = host(&[NEWER], NEWER);
    let name = format!("drawbar-{NEWER}-{}.tar.gz", host_target());
    releases.put(&format!("v{NEWER}"), "SHA256SUMS", format!("invalid  {name}\n"));
    let (_, stderr) = expect(&drawbar(&["update", "--check"], releases.base()), 1);
    assert!(stderr.contains(&format!("lists no valid SHA-256 for {name}")), "{stderr}");
}

#[test]
fn a_plain_http_host_can_redirect_only_to_https() {
    let releases = host(&[NEWER], NEWER);
    let elsewhere = FakeReleases::start();
    let sums = format!("/download/v{NEWER}/SHA256SUMS");
    releases.redirect(&sums, &format!("{}{sums}", elsewhere.base()));
    expect(&drawbar(&["update", "--check"], releases.base()), 1);
    assert!(elsewhere.requests().is_empty(), "{:?}", elsewhere.requests());
}

#[test]
fn latest_follows_a_chain_of_redirects_to_its_tag() {
    let releases = host(&[NEWER], NEWER);
    releases.redirect("/latest", &format!("{}/current", releases.base()));
    releases.redirect("/current", &format!("{}/tag/v{NEWER}", releases.base()));
    expect(&drawbar(&["update", "--check"], releases.base()), 10);
    assert_eq!(
        releases.requests(),
        ["HEAD /latest".to_owned(), "HEAD /current".to_owned(), format!("GET /download/v{NEWER}/SHA256SUMS")]
    );
}

#[test]
fn latest_never_follows_a_redirect_to_another_plain_http_host() {
    let releases = host(&[NEWER], NEWER);
    let elsewhere = host(&[NEWER], NEWER);
    releases.redirect("/latest", &format!("{}/latest", elsewhere.base()));
    expect(&drawbar(&["update", "--check"], releases.base()), 1);
    assert!(elsewhere.requests().is_empty(), "{:?}", elsewhere.requests());
}

#[test]
fn only_a_tag_page_ends_the_latest_lookup() {
    let releases = host(&[NEWER], NEWER);
    releases.redirect("/latest", &format!("{}/editions/v88.0.0", releases.base()));
    releases.redirect("/editions/v88.0.0", &format!("{}/tag/v{NEWER}", releases.base()));
    expect(&drawbar(&["update", "--check"], releases.base()), 10);
    releases.redirect("/latest", &format!("file:///tag/v{NEWER}"));
    expect(&drawbar(&["update", "--check"], releases.base()), 1);
}

#[test]
fn lookup_errors_never_print_a_path_or_redirect_target() {
    let releases = FakeReleases::start();
    let base = format!("{}/s3cret-path", releases.base());
    releases.redirect("/s3cret-path/latest", &format!("{}/signed?token=s3cret-query", releases.base()));
    let (_, stderr) = expect(&drawbar(&["update", "--check"], &base), 1);
    assert!(!stderr.contains("s3cret"), "{stderr}");
    let (_, stderr) = expect(&drawbar(&["update", "--check", "--version", "v1.0.0"], &base), 1);
    assert!(!stderr.contains("s3cret") && stderr.contains("404"), "{stderr}");
}

#[test]
fn credentials_in_the_release_host_are_refused_unprinted() {
    let releases = host(&[NEWER], NEWER);
    let base = releases.base().replacen("http://", "http://agent:hunter2@", 1);
    let (_, stderr) = expect(&drawbar(&["update", "--check"], &base), 1);
    assert!(stderr.contains("must be a plain host") && !stderr.contains("hunter2"), "{stderr}");
    assert!(releases.requests().is_empty(), "{:?}", releases.requests());
}

#[test]
fn check_ignores_the_users_curl_config() {
    let home = scratch("curlrc");
    let dump = home.join("dumped-headers");
    fs::write(home.join(".curlrc"), format!("dump-header = \"{}\"\n", dump.display())).unwrap();
    let releases = host(&[NEWER], NEWER);
    expect(&drawbar_in(&home, &["update", "--check"], releases.base()), 10);
    assert!(!dump.exists(), "curl read ~/.curlrc");
    let _ = fs::remove_dir_all(&home);
}

fn scratch(name: &str) -> PathBuf {
    fake_releases::fresh_dir(&format!("drawbar-update-{name}"))
}
