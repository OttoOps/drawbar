//! `drawbar update` (alias `upgrade`): find the latest drawbar release, or the one `--version`
//! names, and compare it with the running version.
//!
//! Releases come from GitHub, or from `DRAWBAR_RELEASES_URL` under the rule `deploy/install.sh`
//! applies. The latest tag is where `<base>/latest` redirects, and a release resolves only when its
//! `SHA256SUMS` lists the archive for this machine's target. `curl` does every download, as in
//! `build-git`. See ADR 0018.

use std::ffi::OsString;
use std::fmt;
use std::process::{Command, ExitCode, Stdio};

/// The repository releases are published from.
pub const REPO: &str = "OttoOps/drawbar";
/// Where releases are looked up when `DRAWBAR_RELEASES_URL` is unset or empty.
pub const DEFAULT_RELEASES: &str = "https://github.com/OttoOps/drawbar/releases";
/// The environment variable that replaces [`DEFAULT_RELEASES`].
pub const RELEASES_ENV: &str = "DRAWBAR_RELEASES_URL";
/// Exit status when the lookup or the update failed.
pub const FAILED: u8 = 1;
/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;
/// Exit status of `--check` when the release differs from the running version.
pub const AVAILABLE: u8 = 10;

/// The subcommand's help text.
pub const USAGE: &str = "\
Usage: drawbar update [--check] [--version <vX.Y.Z>]

Finds the latest drawbar release, or the one --version names, and compares it
with the running drawbar. `drawbar upgrade` is the same command.

Options:
  --check              Report whether the release differs from this drawbar,
                       and change nothing
  --version <vX.Y.Z>   Use that release instead of the latest, including an
                       older one
  -h, --help           Print this help message

DRAWBAR_RELEASES_URL replaces https://github.com/OttoOps/drawbar/releases as the
release host (https, or plain http on 127.0.0.1 or localhost).

Exit status: 0 when drawbar is up to date; 10 with --check when an update is
available; 1 when the lookup or the update failed; 2 for a bad argument.";

/// A release version, `X.Y.Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Parses `X.Y.Z` or `vX.Y.Z`, each part plain decimal digits with no leading zero, so a
    /// version prints back as the tag it was read from.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.').map(|part| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0'))
            {
                return None;
            }
            part.parse().ok()
        });
        let version = Self { major: parts.next()??, minor: parts.next()??, patch: parts.next()?? };
        parts.next().is_none().then_some(version)
    }

    /// The release tag, `vX.Y.Z`.
    #[must_use]
    pub fn tag(self) -> String {
        format!("v{self}")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Parsed `update` arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// `--check`.
    pub check: bool,
    /// `--version`.
    pub version: Option<Version>,
    /// `--help`.
    pub help: bool,
}

impl Options {
    /// Parses the arguments after the subcommand.
    ///
    /// # Errors
    ///
    /// A message naming the bad argument.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut out = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let text = arg.to_str().ok_or_else(|| format!("argument is not UTF-8: {}", arg.to_string_lossy()))?;
            let (flag, inline) = match text.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag, Some(OsString::from(value))),
                _ => (text, None),
            };
            match flag {
                "-h" | "--help" if inline.is_none() => out.help = true,
                "--check" if inline.is_none() => out.check = true,
                "--version" => {
                    let value =
                        inline.or_else(|| args.next()).filter(|v| !v.is_empty()).ok_or("--version needs a value")?;
                    let value = value.to_string_lossy();
                    out.version =
                        Some(Version::parse(&value).ok_or_else(|| format!("--version needs vX.Y.Z, not {value}"))?);
                }
                _ => return Err(format!("unknown argument '{text}'")),
            }
        }
        Ok(out)
    }
}

/// Checks a release host the way `deploy/install.sh` does: https, or plain http on `127.0.0.1` or
/// `localhost`. A host whose authority is empty or holds anything but a host name and port, or that
/// carries a query, a fragment, a backslash or whitespace, is refused without being printed, since
/// error messages quote the host and curl reads credentials from forms such as `https:///user@`.
/// Returns it without a trailing `/`.
///
/// # Errors
///
/// A message naming the refused host.
pub fn releases_base(value: &str) -> Result<String, String> {
    let authority = value.split_once("://").map_or(value, |(_, rest)| rest.split('/').next().unwrap_or(rest));
    let plain_host = !authority.is_empty()
        && authority.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b))
        && !value.bytes().any(|b| b"?#\\".contains(&b) || b.is_ascii_whitespace() || b.is_ascii_control());
    if !plain_host {
        return Err(format!("{RELEASES_ENV} must be a plain host and path, with no credentials, query or fragment"));
    }
    let local = ["http://127.0.0.1", "http://localhost"].into_iter().any(|host| {
        value.strip_prefix(host).is_some_and(|rest| {
            let rest = rest.strip_prefix(':').map_or(Some(rest), |port| {
                let digits = port.bytes().take_while(u8::is_ascii_digit).count();
                (digits > 0).then(|| &port[digits..])
            });
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    });
    if !value.starts_with("https://") && !local {
        return Err(format!(
            "{RELEASES_ENV} must be https (plain http only on 127.0.0.1 or localhost), not {}",
            origin(value)
        ));
    }
    Ok(value.trim_end_matches('/').to_owned())
}

/// The release build for an architecture and OS, named as `deploy/install.sh` names it: the musl
/// build on Linux, and on macOS the Mac's own architecture, so an x86_64 drawbar under Rosetta
/// (`translated`) gets the arm64 build.
#[must_use]
pub fn target_triple(arch: &str, os: &str, translated: bool) -> Option<String> {
    let arch = match arch {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        _ => return None,
    };
    match os {
        "linux" => Some(format!("{arch}-unknown-linux-musl")),
        "macos" => Some(format!("{}-apple-darwin", if translated { "aarch64" } else { arch })),
        _ => None,
    }
}

/// The release archive's file name for a version and target.
#[must_use]
pub fn archive_name(version: Version, target: &str) -> String {
    format!("drawbar-{version}-{target}.tar.gz")
}

/// The line `SHA256SUMS` has for `name`, in `sha256sum`'s text or binary (`*name`) form: `Some`
/// with the lowercase digest when it is 64 hex digits, `Some(None)` when it is not.
#[must_use]
pub fn listed_sum(sums: &str, name: &str) -> Option<Option<String>> {
    sums.lines().find_map(|line| {
        let (digest, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim_start();
        let valid = digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit());
        (file.strip_prefix('*').unwrap_or(file) == name).then(|| valid.then(|| digest.to_ascii_lowercase()))
    })
}

/// The scheme and authority of a URL, the only part of a release URL drawbar prints, since a path,
/// query or redirect target can carry a token.
#[must_use]
pub fn origin(url: &str) -> &str {
    url.find("://").map_or("", |at| url[at + 3..].find('/').map_or(url, |end| &url[..at + 3 + end]))
}

/// The tag of a `.../tag/<name>` URL, the page `<base>/latest` ends at: `None` for any other URL,
/// `Some(None)` when the name is not a `vX.Y.Z` tag.
#[must_use]
pub fn tag_in_url(url: &str) -> Option<Option<Version>> {
    let rest = url.trim_end().split_once("://")?.1.split(['?', '#']).next()?;
    let path = &rest[rest.find('/')?..];
    let mut segments = path.rsplit('/');
    let tag = segments.next()?;
    (segments.next() == Some("tag")).then(|| tag.starts_with('v').then(|| Version::parse(tag)).flatten())
}

/// A release resolved on a release host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The release host, without a trailing `/`.
    pub base: String,
    pub version: Version,
    /// The archive for this machine's target.
    pub archive: String,
    /// The archive's SHA-256 from the release's `SHA256SUMS`.
    pub sha256: String,
}

impl Release {
    /// The download URL of a file in this release.
    #[must_use]
    pub fn url(&self, file: &str) -> String {
        format!("{}/download/{}/{file}", self.base, self.version.tag())
    }
}

/// Resolves the release `version` names, or the latest, for `target` on the release host `base`.
///
/// # Errors
///
/// A message naming the URL that failed, or what the release lacks.
pub fn resolve(base: &str, version: Option<Version>, target: &str) -> Result<Release, String> {
    let version = match version {
        Some(version) => version,
        None => latest(base)?,
    };
    let mut release =
        Release { base: base.to_owned(), version, archive: archive_name(version, target), sha256: String::new() };
    let sums_url = release.url("SHA256SUMS");
    let sums = curl(base, &["-fsL", "--max-filesize", "1048576"], "", &sums_url)
        .map_err(|err| format!("cannot find release {} at {}: {err}", version.tag(), origin(base)))?;
    release.sha256 = match listed_sum(&sums, &release.archive) {
        Some(Some(digest)) => digest,
        Some(None) => {
            return Err(format!("release {} lists no valid SHA-256 for {}", version.tag(), release.archive));
        }
        None => {
            return Err(format!(
                "release {} has no {} in its SHA256SUMS; there is no build for {target}",
                version.tag(),
                release.archive
            ));
        }
    };
    Ok(release)
}

/// The most redirects `<base>/latest` may take to reach its tag, as many as a mirror that
/// canonicalizes the path first needs.
const MAX_REDIRECTS: usize = 5;

/// Follows `<base>/latest` one redirect at a time, each on `base`'s own origin or https, until a
/// `.../tag/<name>` URL, which it does not fetch. Errors name only `base`'s origin.
fn latest(base: &str) -> Result<Version, String> {
    let origin = origin(base);
    let missing = || format!("no published release at {origin}: its /latest does not redirect to a vX.Y.Z tag");
    let mut url = format!("{base}/latest");
    for _ in 0..MAX_REDIRECTS {
        let next = curl(base, &["-fsI", "-o", "/dev/null"], "%{redirect_url}", &url)
            .map_err(|err| format!("cannot look up the latest release (/latest) at {origin}: {err}"))?;
        let next = next.trim();
        if !(next.starts_with("https://") || next.starts_with(&format!("{origin}/"))) {
            break;
        }
        if let Some(tag) = tag_in_url(next) {
            return tag.ok_or_else(missing);
        }
        url = next.to_owned();
    }
    Err(missing())
}

/// Runs curl with no config file and no TLS key log, only `base`'s scheme for the first request, and
/// https for every redirect, so a plain-http host on loopback can only send curl on to https.
fn curl(base: &str, args: &[&str], write_out: &str, url: &str) -> Result<String, String> {
    let proto = if base.starts_with("http://") { "=http,https" } else { "=https" };
    let out = Command::new("curl")
        .arg("--disable")
        .args(args)
        .args(["--proto", proto, "--proto-redir", "=https", "--tlsv1.2", "--connect-timeout", "15", "--max-time", "60"])
        .args(["--write-out", &format!("{write_out}{STATUS_MARK}%{{http_code}}")])
        .arg(url)
        .env_remove("SSLKEYLOGFILE")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("cannot run curl: {err}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (body, status) = stdout.rsplit_once(STATUS_MARK).unwrap_or((&stdout, ""));
    let status = status.trim().parse::<u16>().ok().filter(|&code| code != 0);
    if !out.status.success() {
        return Err(curl_failure(out.status.code(), status));
    }
    if std::str::from_utf8(&out.stdout).is_err() {
        return Err("the reply is not UTF-8 text".to_owned());
    }
    Ok(body.to_owned())
}

/// Separates curl's output from the HTTP status written after it, on stdout, since `%{stderr}`
/// needs curl 7.63 and an older curl would glue the status to the output.
const STATUS_MARK: &str = "\n\u{1}drawbar-http-status:";

/// Describes a failed curl run from its exit code and HTTP status alone. curl's own message is never
/// shown, since it can quote the URL.
#[must_use]
pub fn curl_failure(exit: Option<i32>, http: Option<u16>) -> String {
    let what = match (exit, http) {
        (Some(22), Some(code)) => return format!("HTTP {code}"),
        (Some(6), _) => "cannot resolve the host",
        (Some(7), _) => "cannot connect",
        (Some(28), _) => "timed out",
        (Some(1), _) => "refused a redirect that is not https",
        (Some(47), _) => "too many redirects",
        (Some(63), _) => "the reply is too large",
        (Some(35 | 60), _) => "TLS failed",
        _ => "failed",
    };
    let what = match exit {
        Some(code) => format!("curl exit {code}: {what}"),
        None => format!("curl {what}: killed by a signal"),
    };
    match http {
        Some(code) => format!("{what} (HTTP {code})"),
        None => what,
    }
}

fn host_target() -> Result<String, String> {
    let (arch, os) = (std::env::consts::ARCH, std::env::consts::OS);
    let translated = os == "macos"
        && arch == "x86_64"
        && Command::new("sysctl")
            .args(["-n", "sysctl.proc_translated"])
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|out| out.stdout.trim_ascii() == b"1");
    target_triple(arch, os, translated).ok_or_else(|| format!("no drawbar release is built for {arch} {os}"))
}

/// Runs `drawbar update` with the arguments after the subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar update --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    if options.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match update(&options) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("drawbar: {message}");
            ExitCode::from(FAILED)
        }
    }
}

fn update(options: &Options) -> Result<ExitCode, String> {
    let running = Version::parse(crate::version())
        .ok_or_else(|| format!("this drawbar's version {} is not X.Y.Z", crate::version()))?;
    let configured = std::env::var(RELEASES_ENV).ok().filter(|v| !v.is_empty());
    let base = releases_base(configured.as_deref().unwrap_or(DEFAULT_RELEASES))?;
    let release = resolve(&base, options.version, &host_target()?)?;

    let wanted = match options.version {
        Some(_) => release.version != running,
        None => release.version > running,
    };
    if !wanted {
        println!("drawbar: up to date ({running})");
        return Ok(ExitCode::SUCCESS);
    }
    let command = match options.version {
        Some(version) => format!("drawbar update --version {}", version.tag()),
        None => "drawbar update".to_owned(),
    };
    if options.check {
        println!("drawbar: {running} -> {} available; run `{command}`", release.version);
        return Ok(ExitCode::from(AVAILABLE));
    }
    Err(format!(
        "{running} -> {}: installing a release is not implemented yet; run deploy/install.sh --version {} instead",
        release.version,
        release.version.tag()
    ))
}

#[cfg(test)]
mod tests;
