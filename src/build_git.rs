//! `drawbar build-git`: build a user-local Git from the official source tarball.
//!
//! The tarball comes from kernel.org, or from `--tarball`, and is copied into a scratch directory
//! under the cache dir before anything reads it, so the bytes that are hashed are the bytes that are
//! unpacked. Its SHA-256 must match `--sha256` or the digest pinned in [`PINNED`] for its file name.
//! `make` builds the tree with a bounded job count, then installs it with `DESTDIR` into a staging
//! directory next to `~/.local/opt/git-<version>`. The staged tree must hold every helper in
//! [`HELPERS`] before it is renamed into place, so a build without them never lands. The build
//! refuses to start when `/proc/meminfo` reports less available memory than the floor.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use sha2::{Digest, Sha256};

/// The Git version built when neither `--version` nor `--tarball` is given.
pub const DEFAULT_VERSION: &str = "2.56.1";
/// The default `make -j` job count.
pub const DEFAULT_JOBS: NonZeroU32 = NonZeroU32::new(4).unwrap();
/// The default available-memory floor: 4 GiB.
pub const DEFAULT_MIN_FREE_RAM: u64 = 4 << 30;
/// Where official Git source tarballs are downloaded from.
pub const SOURCE_URL: &str = "https://mirrors.edge.kernel.org/pub/software/scm/git";
/// The helpers a usable build must install in `libexec/git-core`.
pub const HELPERS: [&str; 2] = ["git-remote-https", "git-fsmonitor--daemon"];
/// The `make` variables every build passes: no Tcl/Tk GUIs and no translations, so the build needs
/// neither Tcl nor `msgfmt`.
pub const MAKE_VARS: [&str; 2] = ["NO_TCLTK=YesPlease", "NO_GETTEXT=YesPlease"];
/// The environment variable naming the `make` program, `make` when unset or empty.
pub const MAKE_ENV: &str = "DRAWBAR_MAKE";
/// Exit status when the build failed or was refused.
pub const FAILED: u8 = 1;
/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;

/// SHA-256 digests of official tarballs, from kernel.org's signed `sha256sums.asc`.
pub const PINNED: &[(&str, &str)] = &[
    ("git-2.56.0.tar.gz", "826817fd3671b8565586d6d49f688298de8354ab11db829c02720e5c74b9b39f"),
    ("git-2.56.0.tar.xz", "26c56c296b38c0695b26fa95f475f1d01704d2d38e73465ca30b0b2f5dc789d3"),
    ("git-2.56.1.tar.gz", "fd0c0495427dc9ac445fdced8e36bb5eb6f233a14da5db3c6dfd8dcfa7f85761"),
    ("git-2.56.1.tar.xz", "f0b0bf89264b9bd2e1c640363e7529643989da76281600473c50745cd34a607f"),
];

/// The subcommand's help text.
pub const USAGE: &str = "\
Usage: drawbar build-git [--version <v> | --tarball <path>] [--sha256 <digest>]
                         [--jobs <n>] [--min-free-ram <size>]

Builds Git from the official source tarball into ~/.local/opt/git-<version>.

Options:
  --version <v>          Download and build Git <v> (default 2.56.1)
  --tarball <path>       Build from a local git-<v>.tar.xz or git-<v>.tar.gz
  --sha256 <digest>      The tarball's expected SHA-256; required for a version
                         drawbar has no pinned digest for
  -j, --jobs <n>         make -j job count (default 4)
  --min-free-ram <size>  Refuse to start with less available memory than this,
                         such as 4G or 512M; 0 skips the check (default 4G)
  -h, --help             Print this help message

DRAWBAR_MAKE names the make program, make when unset.

Exit status: 0 when Git was built and installed; 1 when the build was refused
or failed; 2 for a bad argument.";

/// Where the source comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Download this version from [`SOURCE_URL`].
    Download(String),
    /// A local tarball.
    Tarball(PathBuf),
}

/// Parsed `build-git` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The source tarball.
    pub source: Source,
    /// `--sha256`, lowercased.
    pub sha256: Option<String>,
    /// `make -j` job count.
    pub jobs: NonZeroU32,
    /// Available-memory floor in bytes; 0 skips the check.
    pub min_free_ram: u64,
    /// `--help`.
    pub help: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            source: Source::Download(DEFAULT_VERSION.to_owned()),
            sha256: None,
            jobs: DEFAULT_JOBS,
            min_free_ram: DEFAULT_MIN_FREE_RAM,
            help: false,
        }
    }
}

impl Options {
    /// Parses the arguments after the subcommand.
    ///
    /// # Errors
    ///
    /// A message naming the bad argument.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut out = Self::default();
        let (mut version, mut tarball) = (None, None);
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let text = arg.to_str().ok_or_else(|| format!("argument is not UTF-8: {}", arg.to_string_lossy()))?;
            let (flag, inline) = match text.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag, Some(OsString::from(value))),
                _ => (text, None),
            };
            let mut value = || {
                inline
                    .clone()
                    .or_else(|| args.next())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("{flag} needs a value"))
            };
            match flag {
                "-h" | "--help" => out.help = true,
                "--version" => version = Some(value()?),
                "--tarball" => tarball = Some(PathBuf::from(value()?)),
                "--sha256" => out.sha256 = Some(parse_digest(&value()?).ok_or("--sha256 needs 64 hex digits")?),
                "-j" | "--jobs" => {
                    out.jobs = value()?
                        .to_str()
                        .and_then(|v| v.parse().ok())
                        .ok_or("--jobs needs a whole number of at least 1")?;
                }
                "--min-free-ram" => {
                    out.min_free_ram =
                        value()?.to_str().and_then(parse_size).ok_or("--min-free-ram needs a size such as 4G")?;
                }
                _ => return Err(format!("unknown argument '{text}'")),
            }
        }
        out.source = match (version, tarball) {
            (Some(_), Some(_)) => return Err("--version and --tarball cannot be combined".to_owned()),
            (Some(v), None) => {
                let v = v.into_string().ok().filter(|v| valid_version(v));
                Source::Download(v.ok_or("--version needs a release such as 2.56.1")?)
            }
            (None, Some(path)) => Source::Tarball(path),
            (None, None) => out.source,
        };
        Ok(out)
    }
}

fn parse_digest(value: &OsStr) -> Option<String> {
    let digest = value.to_str()?.to_ascii_lowercase();
    (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())).then_some(digest)
}

/// Parses a byte size: a whole number with an optional binary unit `K`, `M`, `G` or `T`, each
/// optionally followed by `iB` or `B`, in any case.
#[must_use]
pub fn parse_size(text: &str) -> Option<u64> {
    let split = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: u64 = number.parse().ok()?;
    let unit = unit.to_ascii_lowercase();
    let unit = unit.strip_suffix("ib").or_else(|| unit.strip_suffix('b')).unwrap_or(&unit);
    let shift = match unit {
        "" => 0,
        "k" => 10,
        "m" => 20,
        "g" => 30,
        "t" => 40,
        _ => return None,
    };
    number.checked_mul(1 << shift)
}

/// `MemAvailable` from the text of `/proc/meminfo`, in bytes.
#[must_use]
pub fn mem_available(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?;
    let kib = line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()?;
    kib.checked_mul(1024)
}

/// Whether `version` names a Git release: two to four dot-separated numbers, optionally followed
/// by `.rc<n>`.
#[must_use]
pub fn valid_version(version: &str) -> bool {
    let (numbers, rc) = match version.rsplit_once(".rc") {
        Some((numbers, rc)) => (numbers, Some(rc)),
        None => (version, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = numbers.split('.').collect();
    (2..=4).contains(&parts.len()) && parts.iter().all(|p| digits(p)) && rc.is_none_or(digits)
}

/// The version a tarball file name such as `git-2.56.1.tar.xz` carries.
#[must_use]
pub fn tarball_version(file_name: &str) -> Option<&str> {
    let stem = file_name.strip_prefix("git-")?;
    let version = stem.strip_suffix(".tar.xz").or_else(|| stem.strip_suffix(".tar.gz"))?;
    valid_version(version).then_some(version)
}

/// The pinned SHA-256 for a tarball file name.
#[must_use]
pub fn pinned(file_name: &str) -> Option<&'static str> {
    PINNED.iter().find(|(name, _)| *name == file_name).map(|(_, digest)| *digest)
}

/// The lowercase hex SHA-256 of a file.
///
/// # Errors
///
/// The error from opening or reading it.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        match file.read(&mut buf)? {
            0 => break,
            n => hasher.update(&buf[..n]),
        }
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The [`HELPERS`] missing from an installed tree at `prefix`.
#[must_use]
pub fn missing_helpers(prefix: &Path) -> Vec<&'static str> {
    let git_core = prefix.join("libexec/git-core");
    HELPERS.into_iter().filter(|helper| !git_core.join(helper).is_file()).collect()
}

/// A byte count printed in GiB.
struct Gib(u64);

impl fmt::Display for Gib {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.1} GiB", self.0 as f64 / f64::from(1u32 << 30))
    }
}

/// A directory removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn create(path: PathBuf) -> Result<Self, String> {
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).map_err(|err| format!("cannot create {}: {err}", path.display()))?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs `drawbar build-git` with the arguments after the subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar build-git --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    if options.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    match build(&options, env) {
        Ok(dest) => {
            println!("drawbar: built {}", dest.display());
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("drawbar: {message}");
            ExitCode::from(FAILED)
        }
    }
}

fn build(options: &Options, env: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let absolute = |name: &str| env(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let home = absolute("HOME").ok_or("HOME is not an absolute path")?;
    let cache = absolute("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));

    let (name, version) = match &options.source {
        Source::Download(version) => (format!("git-{version}.tar.xz"), version.clone()),
        Source::Tarball(path) => {
            let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
            let version = tarball_version(name)
                .ok_or_else(|| format!("{} is not named git-<version>.tar.xz or .tar.gz", path.display()))?;
            (name.to_owned(), version.to_owned())
        }
    };
    let expected = options.sha256.as_deref().or_else(|| pinned(&name)).ok_or_else(|| {
        format!("no pinned SHA-256 for {name}; pass --sha256 <digest> from kernel.org's sha256sums.asc")
    })?;

    let opt = home.join(".local/opt");
    let dest = opt.join(format!("git-{version}"));
    if dest.symlink_metadata().is_ok() {
        return Err(format!("{} already exists; remove it to rebuild", dest.display()));
    }
    check_memory(options.min_free_ram)?;

    let work = Scratch::create(cache.join(format!("drawbar/build-git-{}", std::process::id())))?;
    let tarball = work.0.join(&name);
    match &options.source {
        Source::Download(_) => download(&format!("{SOURCE_URL}/{name}"), &tarball)?,
        Source::Tarball(path) => {
            fs::copy(path, &tarball).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        }
    }
    let actual = sha256_file(&tarball).map_err(|err| format!("cannot hash {name}: {err}"))?;
    if actual != expected {
        return Err(format!("SHA-256 mismatch for {name}: expected {expected}, got {actual}; nothing was unpacked"));
    }

    let src_root = work.0.join("src");
    fs::create_dir(&src_root).map_err(|err| format!("cannot create {}: {err}", src_root.display()))?;
    let mut tar = Command::new("tar");
    tar.arg("--no-same-owner").arg("-xf").arg(&tarball).arg("-C").arg(&src_root);
    run_tool(&mut tar, "tar")?;
    let src = src_root.join(format!("git-{version}"));
    if !src.is_dir() {
        return Err(format!("{name} does not unpack to git-{version}/"));
    }

    let make = env(MAKE_ENV).unwrap_or_else(|| "make".into());
    let prefix = OsString::from(format!("prefix={}", dest.display()));
    let mut all = Command::new(&make);
    all.current_dir(&src).arg(format!("-j{}", options.jobs)).arg(&prefix).args(MAKE_VARS).arg("all");
    run_tool(&mut all, "make all")?;

    fs::create_dir_all(&opt).map_err(|err| format!("cannot create {}: {err}", opt.display()))?;
    let staging = Scratch::create(opt.join(format!(".git-{version}.drawbar-{}", std::process::id())))?;
    let mut destdir = OsString::from("DESTDIR=");
    destdir.push(&staging.0);
    let mut install = Command::new(&make);
    install
        .current_dir(&src)
        .arg(format!("-j{}", options.jobs))
        .arg(&prefix)
        .arg(destdir)
        .args(MAKE_VARS)
        .arg("install");
    run_tool(&mut install, "make install")?;

    let staged = staging.0.join(dest.strip_prefix("/").unwrap_or(&dest));
    let missing = missing_helpers(&staged);
    if !missing.is_empty() {
        return Err(format!(
            "the build has no {} in libexec/git-core; install the development headers it needs (libcurl for \
             git-remote-https) and rebuild",
            missing.join(" or ")
        ));
    }
    fs::rename(&staged, &dest).map_err(|err| format!("cannot move the build to {}: {err}", dest.display()))?;
    Ok(dest)
}

fn check_memory(floor: u64) -> Result<(), String> {
    if floor == 0 {
        return Ok(());
    }
    let meminfo = fs::read_to_string("/proc/meminfo")
        .map_err(|err| format!("cannot read /proc/meminfo: {err}; pass --min-free-ram 0 to skip the memory check"))?;
    let available = mem_available(&meminfo).ok_or("/proc/meminfo has no MemAvailable line")?;
    if available < floor {
        return Err(format!(
            "only {} of memory is available, below the {} floor; free some or lower --min-free-ram",
            Gib(available),
            Gib(floor)
        ));
    }
    Ok(())
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    let mut curl = Command::new("curl");
    curl.args(["-fsSL", "--proto", "=https", "--tlsv1.2", "-o"]).arg(to).arg(url);
    run_tool(&mut curl, &format!("downloading {url}"))
}

fn run_tool(cmd: &mut Command, what: &str) -> Result<(), String> {
    let status = cmd
        .stdin(Stdio::null())
        .status()
        .map_err(|err| format!("cannot run {}: {err}", Path::new(cmd.get_program()).display()))?;
    if status.success() { Ok(()) } else { Err(format!("{what} failed ({status})")) }
}

#[cfg(test)]
mod tests;
