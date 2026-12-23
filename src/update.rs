//! `drawbar update` (alias `upgrade`): find the latest drawbar release, or the one `--version`
//! names, and compare it with the running version.
//!
//! Releases come from GitHub, or from `DRAWBAR_RELEASES_URL` under the rule `deploy/install.sh`
//! applies. The latest tag is where `<base>/latest` redirects, and a release resolves only when its
//! `SHA256SUMS` lists the archive for this machine's target. `curl` does every download, as in
//! `build-git`. See ADR 0018.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use child::{Failed, Runner};

pub mod apply;
pub mod cache;
pub mod child;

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
Usage: drawbar update [--check] [--version <vX.Y.Z>] [--require-attestation]
       drawbar update --version <vX.Y.Z> --require-attestation --json
                      [--from-sha256 <hex>]

Finds the latest drawbar release, or the one --version names, and installs it
when it differs: downloads the archive, checks it against SHA256SUMS and, when
gh is signed in to github.com, its build attestation, then runs the new
binary's `drawbar install --refresh-units`, which swaps the installed copy and
refreshes the systemd user units you have installed, the cargo lane's among
them. It takes over a cargo lane that contrib/cargo-lane/install.sh installed,
and adds no lane where there is none. Ends with `drawbar doctor`.
`drawbar upgrade` is the same command.

Run it as the installed copy, ~/.local/opt/drawbar/drawbar (`drawbar` on PATH).
A failed update leaves the old install as it was; one stopped after the swap
is finished by running `drawbar update` again.

Options:
  --check              Report whether the release differs from this drawbar,
                       and change nothing
  --version <vX.Y.Z>   Use that release instead of the latest, including an
                       older one, back to v0.7.0, or v0.31.0 while the cargo
                       lane is installed
  --require-attestation
                       Stop unless gh verifies that the release workflow built
                       the archive from the release's own tag
  --json               Print the result as one JSON object on stdout and the
                       rest on stderr; needs --version and
                       --require-attestation, and refuses a downgrade, a
                       takeover and any new link
  --from-sha256 <hex>  With --json, stop unless the installed copy has this
                       SHA-256
  -h, --help           Print this help message

DRAWBAR_RELEASES_URL replaces https://github.com/OttoOps/drawbar/releases as the
release host (https, or plain http on 127.0.0.1 or localhost). DRAWBAR_GH names
the gh program, and DRAWBAR_SYSTEMCTL the systemctl program.

Exit status: 0 when drawbar is up to date or was updated; 10 with --check when
an update is available; 1 when the lookup, the update or doctor failed; 2 for a
bad argument.";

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
    /// `--require-attestation`.
    pub require_attestation: bool,
    /// `--json`.
    pub json: bool,
    /// `--from-sha256`, in lowercase.
    pub from_sha256: Option<String>,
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
                "--require-attestation" if inline.is_none() => out.require_attestation = true,
                "--json" if inline.is_none() => out.json = true,
                "--from-sha256" => {
                    let value = inline
                        .or_else(|| args.next())
                        .and_then(|v| v.into_string().ok())
                        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                        .ok_or("--from-sha256 needs a SHA-256 digest")?;
                    out.from_sha256 = Some(value.to_ascii_lowercase());
                }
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
        if out.json && (!out.require_attestation || out.check || out.version.is_none()) {
            return Err("--json needs --require-attestation and --version without --check".to_owned());
        }
        if out.from_sha256.is_some() && !out.json {
            return Err("--from-sha256 needs --json".to_owned());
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
pub fn resolve(runner: &Runner, base: &str, version: Option<Version>, target: &str) -> Result<Release, Stop> {
    let version = match version {
        Some(version) => version,
        None => latest(runner, base)?,
    };
    let mut release =
        Release { base: base.to_owned(), version, archive: archive_name(version, target), sha256: String::new() };
    let sums_url = release.url("SHA256SUMS");
    let sums = curl(runner, base, &["-fsL", "--max-redirs", "5", "--max-filesize", "1048576"], "", &sums_url, 60)
        .map_err(|err| {
            err.context(|err| format!("cannot find release {} at {}: {err}", version.tag(), origin(base)))
        })?;
    release.sha256 = match listed_sum(&sums, &release.archive) {
        Some(Some(digest)) => digest,
        Some(None) => {
            return Err(format!("release {} lists no valid SHA-256 for {}", version.tag(), release.archive).into());
        }
        None => {
            return Err(Stop::Error(format!(
                "release {} has no {} in its SHA256SUMS; there is no build for {target}",
                version.tag(),
                release.archive
            )));
        }
    };
    Ok(release)
}

/// The most redirects `<base>/latest` may take to reach its tag, as many as a mirror that
/// canonicalizes the path first needs.
const MAX_REDIRECTS: usize = 5;

/// Follows `<base>/latest` one redirect at a time, each on `base`'s own origin or https, until a
/// `.../tag/<name>` URL, which it does not fetch. Errors name only `base`'s origin.
fn latest(runner: &Runner, base: &str) -> Result<Version, Stop> {
    let origin = origin(base);
    let missing = || format!("no published release at {origin}: its /latest does not redirect to a vX.Y.Z tag");
    let mut url = format!("{base}/latest");
    for _ in 0..MAX_REDIRECTS {
        let next = curl(runner, base, &["-fsI", "-o", "/dev/null"], "%{redirect_url}", &url, 60).map_err(|err| {
            err.context(|err| format!("cannot look up the latest release (/latest) at {origin}: {err}"))
        })?;
        let next = next.trim();
        if !(next.starts_with("https://") || next.starts_with(&format!("{origin}/"))) {
            break;
        }
        if let Some(tag) = tag_in_url(next) {
            return tag.ok_or_else(|| missing().into());
        }
        url = next.to_owned();
    }
    Err(missing().into())
}

/// Downloads `url` from the release host `base` to `dest`.
///
/// # Errors
///
/// What failed, without the URL.
pub fn download(runner: &Runner, base: &str, url: &str, dest: &Path) -> Result<(), Stop> {
    let args = ["-fsL", "--max-redirs", "5", "--max-filesize", "268435456", "-o"].map(OsStr::new);
    let args = [&args[..], &[dest.as_os_str()]].concat();
    curl(runner, base, &args, "", url, 600).map(|_| ())
}

/// Why an update, or its lookup, stopped.
#[derive(Debug)]
pub enum Stop {
    /// A failure, as the one line to print.
    Error(String),
    /// A stopping signal, which update exits with once it has cleaned up.
    Signal(i32),
}

impl Stop {
    fn context(self, wrap: impl FnOnce(&str) -> String) -> Self {
        match self {
            Self::Error(message) => Self::Error(wrap(&message)),
            stop @ Self::Signal(_) => stop,
        }
    }
}

impl From<String> for Stop {
    fn from(message: String) -> Self {
        Self::Error(message)
    }
}

impl From<&str> for Stop {
    fn from(message: &str) -> Self {
        Self::Error(message.to_owned())
    }
}

/// Runs curl with no config file but the one on its stdin that names `url`, no TLS key log, only `base`'s scheme for the first request, and
/// https for every redirect, so a plain-http host on loopback can only send curl on to https.
fn curl(
    runner: &Runner,
    base: &str,
    args: &[impl AsRef<OsStr>],
    write_out: &str,
    url: &str,
    limit: u32,
) -> Result<String, Stop> {
    let proto = if base.starts_with("http://") { "=http,https" } else { "=https" };
    let mut cmd = Command::new("curl");
    cmd.arg("--disable")
        .args(args)
        .args(["--proto", proto, "--proto-redir", "=https", "--tlsv1.2", "--connect-timeout", "15"])
        .args(["--max-time", &limit.to_string()])
        .args(["--write-out", &format!("{write_out}{STATUS_MARK}%{{http_code}}")])
        .args(["--config", "-"])
        .env_remove("SSLKEYLOGFILE");
    let out = runner.output_with_input(&mut cmd, curl_config(url).into_bytes()).map_err(|failed| match failed {
        Failed::Spawn(err) => Stop::Error(format!("cannot run curl: {err}")),
        Failed::Signal(signo) => Stop::Signal(signo),
    })?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (body, status) = stdout.rsplit_once(STATUS_MARK).unwrap_or((&stdout, ""));
    let status = status.trim().parse::<u16>().ok().filter(|&code| code != 0);
    if !out.status.success() {
        return Err(curl_failure(out.status.code(), status).into());
    }
    if std::str::from_utf8(&out.stdout).is_err() {
        return Err("the reply is not UTF-8 text".into());
    }
    Ok(body.to_owned())
}

/// The curl config that names `url`, which curl reads from stdin so a token in the URL never shows
/// in its command line, where other users can read it.
#[must_use]
pub fn curl_config(url: &str) -> String {
    let quoted: String = url
        .chars()
        .flat_map(|c| match c {
            '"' | '\\' => vec!['\\', c],
            '\n' => vec!['\\', 'n'],
            '\r' => vec!['\\', 'r'],
            '\t' => vec!['\\', 't'],
            c => vec![c],
        })
        .collect();
    format!("url = \"{quoted}\"\n")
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
        && Command::new("/usr/sbin/sysctl")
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
    let mut report = match options.json.then(crate::operation::Report::open).transpose() {
        Ok(report) => report,
        Err(_) => return ExitCode::from(FAILED),
    };
    let mut outcome = apply::Outcome::default();
    let result = update(&options, &mut outcome);
    if matches!(result, Err(Stop::Signal(_))) {
        outcome.stopped_by = "interrupted".into();
    }
    if let Some(output) = &mut report {
        if output.send(&outcome.json(options.version)).is_err() {
            return ExitCode::from(FAILED);
        }
    }
    match result {
        Ok(code) => code,
        Err(Stop::Error(message)) => {
            eprintln!("drawbar: {message}");
            ExitCode::from(FAILED)
        }
        Err(Stop::Signal(signo)) => {
            eprintln!("drawbar: update stopped by signal {signo}");
            child::die_of(signo)
        }
    }
}

fn env(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

/// The release host from [`RELEASES_ENV`], checked by [`releases_base`], and this machine's
/// release target.
///
/// # Errors
///
/// When the host is refused or no release is built for this machine.
pub fn release_host(env: impl Fn(&str) -> Option<OsString>) -> Result<(String, String), String> {
    let configured = env(RELEASES_ENV).map(|v| v.to_string_lossy().into_owned());
    Ok((releases_base(configured.as_deref().unwrap_or(DEFAULT_RELEASES))?, host_target()?))
}

/// How long `drawbar status` trusts a cached latest release.
pub const HINT_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;

/// For `drawbar status`: the release newer than `running` that the release cache holds for this
/// release host and target, read with [`cache::peek`], so nothing is written and the network is
/// never reached. The release target is worked out only once some entry in the cache, for any
/// host and target, would give a hint, so on x86_64 macOS `sysctl` runs only then. `None` when there is no such entry, the cache cannot be read or is refused, or
/// its entry is not from the last [`HINT_MAX_AGE_SECS`].
#[must_use]
pub fn cached_update(env: impl Fn(&str) -> Option<OsString>, running: Version, now: u64) -> Option<Version> {
    let doc = cache::peek(&cache::dir(&env)?)?;
    if !cache::entries(&doc).any(|entry| newer(&entry, running, now).is_some()) {
        return None;
    }
    let (base, target) = release_host(&env).ok()?;
    newer(&cache::entry(&doc, &base, &target)?, running, now)
}

/// The cached release when it is newer than `running` and was looked up in the
/// [`HINT_MAX_AGE_SECS`] before `now`. A lookup time later than `now`, left by a clock that was
/// ahead, counts as stale, as it does in [`cache::claim`].
#[must_use]
pub fn newer(entry: &cache::Entry, running: Version, now: u64) -> Option<Version> {
    let fresh = entry.checked <= now && now - entry.checked < HINT_MAX_AGE_SECS;
    (fresh && entry.latest > running).then_some(entry.latest)
}

/// How long the maintenance timer job keeps a cached latest release before it looks again.
pub const CACHE_REFRESH_SECS: u64 = 24 * 60 * 60;

/// For the maintenance timer job: looks up the latest release when the cache has no entry for this
/// release host and target from the last day, and records it. Returns the release it looked up,
/// `None` when the entry was fresh.
///
/// # Errors
///
/// Why the lookup or the cache write failed.
pub fn refresh_cache(env: impl Fn(&str) -> Option<OsString>) -> Result<Option<Version>, String> {
    let (base, target) = release_host(&env)?;
    let file = cache::dir(&env).ok_or("neither XDG_CACHE_HOME nor HOME is an absolute path")?.join(cache::FILE);
    let now = cache::now();
    if !cache::claim(&file, &base, &target, now, CACHE_REFRESH_SECS)? {
        return Ok(None);
    }
    let release = resolve(&Runner::plain(), &base, None, &target).map_err(|stop| match stop {
        Stop::Error(message) => message,
        Stop::Signal(signo) => format!("stopped by signal {signo}"),
    })?;
    cache::write(&file, &base, &target, &cache::Entry { latest: release.version, checked: now })?;
    Ok(Some(release.version))
}

fn update(options: &Options, outcome: &mut apply::Outcome) -> Result<ExitCode, Stop> {
    let running = Version::parse(crate::version())
        .ok_or_else(|| format!("this drawbar's version {} is not X.Y.Z", crate::version()))?;
    if !options.check {
        let layout = crate::install::Layout::from_lookup(env)?;
        let exe = std::env::current_exe().map_err(|err| format!("cannot find the running drawbar: {err}"))?;
        apply::preflight(&layout, &exe, options.version, running)?;
        let seen = apply::file_id(&layout.binary);
        outcome.stopped_by = "busy".into();
        let lock = apply::lock(&layout)?;
        outcome.stopped_by = "preflight".into();
        let runner = Runner::guarded().map_err(|err| format!("cannot handle signals: {err}"))?;
        apply::preflight(&layout, &exe, options.version, running)?;
        apply::still_installed(&layout, &runner, seen, running)?;
        outcome.installed = Some(running);
        if options.json {
            if options.version.is_some_and(|version| version < running) {
                outcome.stopped_by = "downgrade".into();
                return Err("a managed update cannot downgrade drawbar; nothing was changed".into());
            }
            if let Some(expected) = &options.from_sha256 {
                if *expected != crate::operation::digest(&layout.binary)? {
                    outcome.stopped_by = "digest-mismatch".into();
                    return Err(
                        "the installed copy does not have the SHA-256 --from-sha256 names; nothing was changed".into(),
                    );
                }
            }
        }
        let mut update = apply::Update { layout, exe, runner, lock, env: &env, options, outcome };
        return update.run(options.version, running);
    }
    let (base, target) = release_host(env)?;
    let release = resolve(&Runner::plain(), &base, options.version, &target)?;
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
    println!("drawbar: {running} -> {} available; run `{command}`", release.version);
    Ok(ExitCode::from(AVAILABLE))
}

#[cfg(test)]
mod tests;
