//! The optional user config file, `$XDG_CONFIG_HOME/drawbar/config.toml` or else
//! `~/.config/drawbar/config.toml`.
//!
//! Loading never stops git from running. A missing file yields [`Config::default`] with no output,
//! and a file that cannot be read, is not valid TOML, or holds an invalid value yields the defaults
//! after one `drawbar:` warning line on stderr. Loading costs one file read, spawns nothing, and
//! never writes any file. A FIFO, device or directory at the path is refused without blocking.

use std::ffi::OsString;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

pub mod convert;
pub mod lane;
pub mod pool;

pub use lane::Lane;

/// Config file path below the config directory.
pub const CONFIG_FILE: &str = "drawbar/config.toml";
/// Largest config file read; a larger one is rejected so a stray file cannot slow every git call.
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;
/// Default `fsmonitor.min_tracked_files`.
pub const DEFAULT_MIN_TRACKED_FILES: u64 = 3000;
/// Default `fsmonitor.idle_hours`.
pub const DEFAULT_IDLE_HOURS: u64 = 12;
/// Default `lease.timeout_secs`.
pub const DEFAULT_LEASE_TIMEOUT_SECS: u64 = 120;
/// Default `lease.fetch_stall_secs`: half the lease wait, so whoever waits on a hung fetch gets its turn.
pub const DEFAULT_FETCH_STALL_SECS: u64 = 60;

const MODES: &str = r#""auto", "always" or "never""#;

/// All settings, each at its default unless the config file sets it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The `[fsmonitor]` table.
    pub fsmonitor: Fsmonitor,
    /// The `[lease]` table.
    pub lease: Lease,
    /// The `[drawbard]` table.
    pub drawbard: Drawbard,
    /// The `[worktree]` table.
    pub worktree: Worktree,
    /// The `[pool]` table.
    pub pool: pool::Pool,
    /// The `[lane]` table.
    pub lane: Lane,
}

/// When the shim injects `core.fsmonitor` and `core.untrackedCache`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FsmonitorMode {
    /// Repositories at or above `min_tracked_files`, plus `include`, minus `exclude`.
    #[default]
    Auto,
    /// Every repository not in `exclude`.
    Always,
    /// No repository.
    Never,
}

/// The `[fsmonitor]` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fsmonitor {
    /// `fsmonitor.mode`.
    pub mode: FsmonitorMode,
    /// `fsmonitor.min_tracked_files`: the index entry count at which `auto` mode qualifies a repository.
    pub min_tracked_files: u64,
    /// `fsmonitor.include`: absolute repository paths that always qualify, `~/` already expanded.
    pub include: Vec<PathBuf>,
    /// `fsmonitor.exclude`: absolute repository paths that never qualify, `~/` already expanded.
    pub exclude: Vec<PathBuf>,
    /// `fsmonitor.idle_hours`: the hours without git activity after which `drawbar gc-daemons` stops
    /// a daemon. `0` never stops one for idleness.
    pub idle_hours: u64,
}

impl Default for Fsmonitor {
    fn default() -> Self {
        Self {
            mode: FsmonitorMode::Auto,
            min_tracked_files: DEFAULT_MIN_TRACKED_FILES,
            include: Vec::new(),
            exclude: Vec::new(),
            idle_hours: DEFAULT_IDLE_HOURS,
        }
    }
}

/// The `[lease]` settings for the per-repository lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    /// `lease.timeout_secs`: how long a shared-state command waits for the lease.
    pub timeout_secs: u64,
    /// `lease.suppress_auto_gc`: whether agent calls run with `-c gc.auto=0`.
    pub suppress_auto_gc: bool,
    /// `lease.fetch_stall_secs`: how long a fetch that holds the lease may go without progress before
    /// drawbar ends it. `0` never does.
    pub fetch_stall_secs: u64,
}

impl Default for Lease {
    fn default() -> Self {
        Self {
            timeout_secs: DEFAULT_LEASE_TIMEOUT_SECS,
            suppress_auto_gc: true,
            fetch_stall_secs: DEFAULT_FETCH_STALL_SECS,
        }
    }
}

/// The `[drawbard]` settings for the fetch coalescer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Drawbard {
    /// `drawbard.coalesce_ttl_secs`: how long a successful fetch's result also answers equivalent
    /// requests that arrive after it finished. `0` coalesces only fetches still in flight.
    pub coalesce_ttl_secs: u64,
    /// `drawbard.share_worktrees`: whether equivalent fetches from different worktrees of one clone
    /// share a fetch under ADR 0037's repository key.
    pub share_worktrees: bool,
    /// `drawbard.key_ignore_env`: variable names, or prefixes that end in `*`, that a
    /// repository-key fetch leaves out of its key and its environment.
    pub key_ignore_env: Vec<String>,
}

/// The `[worktree]` settings for `drawbar worktree`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Worktree {
    /// `worktree.roots`: absolute repository paths whose linked worktrees `drawbar worktree`
    /// covers, `~/` already expanded, or `None` when the file does not set it.
    pub roots: Option<Vec<PathBuf>>,
}

/// Why a config file was ignored.
#[derive(Debug)]
pub enum ConfigError {
    /// The file exists but could not be read.
    Read(io::Error),
    /// The file is larger than [`MAX_CONFIG_BYTES`].
    TooLarge,
    /// The file is not UTF-8.
    NotUtf8,
    /// The file is not valid TOML.
    Syntax {
        /// 1-based line of the error, when the parser reports where it is.
        line: Option<usize>,
        /// 1-based column of the error, when the parser reports where it is.
        column: Option<usize>,
        /// The parser's message.
        message: String,
    },
    /// A key drawbar does not know.
    UnknownKey(String),
    /// A known key with a value of the wrong type or out of range.
    Invalid {
        /// Dotted key, such as `fsmonitor.mode`.
        key: String,
        /// What the value must be, and what it is.
        problem: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(err) => write!(f, "cannot read it: {err}"),
            Self::TooLarge => write!(f, "it is larger than {MAX_CONFIG_BYTES} bytes"),
            Self::NotUtf8 => f.write_str("it is not UTF-8"),
            Self::Syntax { line: Some(line), column: Some(column), message } => {
                write!(f, "invalid TOML at line {line}, column {column}: {message}")
            }
            Self::Syntax { message, .. } => write!(f, "invalid TOML: {message}"),
            Self::UnknownKey(key) => write!(f, "unknown key `{key}`"),
            Self::Invalid { key, problem } => write!(f, "`{key}` {problem}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Where the config file lives and how `~/` expands, taken from the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Location {
    /// The config file, or `None` when neither `XDG_CONFIG_HOME` nor `HOME` is an absolute path.
    pub file: Option<PathBuf>,
    /// The home directory `~/` expands to, when `HOME` is an absolute path.
    pub home: Option<PathBuf>,
}

impl Location {
    /// cargo-lane's old config file, in the config directory beside drawbar's.
    #[must_use]
    pub fn old_lane_file(&self) -> Option<PathBuf> {
        Some(self.file.as_deref()?.parent()?.parent()?.join(convert::OLD_FILE))
    }

    /// Reads the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var_os(name))
    }

    /// Reads an environment lookup. A relative `XDG_CONFIG_HOME` is ignored, as the XDG spec requires.
    #[must_use]
    pub fn from_lookup(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let absolute = |name| var(name).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = absolute("HOME");
        let dir = absolute("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        Self { file: dir.map(|d| d.join(CONFIG_FILE)), home }
    }
}

/// Loads the config from the process environment, printing any warning on stderr.
#[must_use]
pub fn load() -> Config {
    load_at(&Location::from_env(), |line| {
        let _ = writeln!(io::stderr().lock(), "{line}");
    })
}

/// Loads the config at `location`, passing at most one warning line to `warn`.
pub fn load_at(location: &Location, warn: impl FnOnce(&str)) -> Config {
    let Some(file) = location.file.as_deref() else {
        return Config::default();
    };
    load_file(file, location.home.as_deref()).unwrap_or_else(|err| {
        warn(&warning(file, &err));
        Config::default()
    })
}

/// Loads `path`, expanding `~/` in path lists against `home`. A missing file yields the defaults.
///
/// # Errors
///
/// Any [`ConfigError`]: the file is unreadable, too large, not UTF-8, not TOML, or holds a bad value.
pub fn load_file(path: &Path, home: Option<&Path>) -> Result<Config, ConfigError> {
    Ok(read_table(path, home)?.map(|(_, config)| config).unwrap_or_default())
}

/// Reads `path` as [`load_file`] does: `None` when it is missing, else its TOML table and the
/// settings it holds.
///
/// # Errors
///
/// As [`load_file`].
pub fn read_table(path: &Path, home: Option<&Path>) -> Result<Option<(Table, Config)>, ConfigError> {
    let Some(text) = read_text(path)? else { return Ok(None) };
    let table: Table = text.parse().map_err(|err: toml::de::Error| syntax_error(&text, &err))?;
    let config = parse_table(&table, home)?;
    Ok(Some((table, config)))
}

/// The text of `path`, or `None` when it is missing.
///
/// # Errors
///
/// [`ConfigError::Read`], [`ConfigError::TooLarge`] or [`ConfigError::NotUtf8`].
pub fn read_text(path: &Path) -> Result<Option<String>, ConfigError> {
    let file = match open_regular(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ConfigError::Read(err)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes).map_err(ConfigError::Read)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge);
    }
    String::from_utf8(bytes).map(Some).map_err(|_| ConfigError::NotUtf8)
}

/// Opens `path` for reading without blocking, and only when it is a regular file.
///
/// A FIFO opened this way returns at once instead of waiting for a writer, then fails the check.
///
/// # Errors
///
/// The open error, or [`io::ErrorKind::InvalidInput`] when `path` is not a regular file.
pub fn open_regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"))
    }
}

/// Parses config text, expanding `~/` in path lists against `home`.
///
/// # Errors
///
/// [`ConfigError::Syntax`] for invalid TOML, [`ConfigError::UnknownKey`] or [`ConfigError::Invalid`]
/// for a key drawbar does not accept.
pub fn parse(text: &str, home: Option<&Path>) -> Result<Config, ConfigError> {
    let table: Table = text.parse().map_err(|err: toml::de::Error| syntax_error(text, &err))?;
    parse_table(&table, home)
}

/// Reads the settings in a parsed TOML table, expanding `~/` in path lists against `home`.
///
/// # Errors
///
/// [`ConfigError::UnknownKey`] or [`ConfigError::Invalid`] for a key drawbar does not accept.
pub fn parse_table(table: &Table, home: Option<&Path>) -> Result<Config, ConfigError> {
    let mut config = Config::default();
    for (name, value) in table {
        match name.as_str() {
            "fsmonitor" => parse_fsmonitor(section(name, value)?, home, &mut config.fsmonitor)?,
            "lease" => parse_lease(section(name, value)?, &mut config.lease)?,
            "drawbard" => parse_drawbard(section(name, value)?, &mut config.drawbard)?,
            "worktree" => parse_worktree(section(name, value)?, home, &mut config.worktree)?,
            "pool" => pool::parse_pool(section(name, value)?, home, &mut config.pool)?,
            "lane" => lane::parse_lane(section(name, value)?, &mut config.lane)?,
            _ => return Err(ConfigError::UnknownKey(name.clone())),
        }
    }
    Ok(config)
}

/// The one stderr line for an ignored config file: the file, the cause, and the fix.
#[must_use]
pub fn warning(path: &Path, err: &ConfigError) -> String {
    let line = format!("drawbar: ignoring {}: {err}; fix or remove the file (using defaults)", path.display());
    line.replace('\n', "\\n").replace('\r', "\\r")
}

fn syntax_error(text: &str, err: &toml::de::Error) -> ConfigError {
    let message = err.message().trim().to_owned();
    let Some(start) = err.span().map(|span| span.start.min(text.len())) else {
        return ConfigError::Syntax { line: None, column: None, message };
    };
    let before = text.get(..start).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    ConfigError::Syntax { line: Some(line), column: Some(column), message }
}

fn section<'a>(name: &str, value: &'a Value) -> Result<&'a Table, ConfigError> {
    value.as_table().ok_or_else(|| invalid(name, "a table", value))
}

fn parse_fsmonitor(table: &Table, home: Option<&Path>, out: &mut Fsmonitor) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("fsmonitor.{name}");
        match name.as_str() {
            "mode" => out.mode = parse_mode(&key, value)?,
            "min_tracked_files" => out.min_tracked_files = count(&key, value)?,
            "include" => out.include = paths(&key, value, home)?,
            "exclude" => out.exclude = paths(&key, value, home)?,
            "idle_hours" => out.idle_hours = count(&key, value)?,
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_lease(table: &Table, out: &mut Lease) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("lease.{name}");
        match name.as_str() {
            "timeout_secs" => out.timeout_secs = count(&key, value)?,
            "fetch_stall_secs" => out.fetch_stall_secs = count(&key, value)?,
            "suppress_auto_gc" => {
                out.suppress_auto_gc = value.as_bool().ok_or_else(|| invalid(&key, "true or false", value))?;
            }
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_drawbard(table: &Table, out: &mut Drawbard) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("drawbard.{name}");
        match name.as_str() {
            "coalesce_ttl_secs" => out.coalesce_ttl_secs = count(&key, value)?,
            "share_worktrees" => {
                out.share_worktrees = value.as_bool().ok_or_else(|| invalid(&key, "true or false", value))?;
            }
            "key_ignore_env" => out.key_ignore_env = env_names(&key, value)?,
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_worktree(table: &Table, home: Option<&Path>, out: &mut Worktree) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("worktree.{name}");
        match name.as_str() {
            "roots" => out.roots = Some(paths(&key, value, home)?),
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_mode(key: &str, value: &Value) -> Result<FsmonitorMode, ConfigError> {
    match value.as_str() {
        Some("auto") => Ok(FsmonitorMode::Auto),
        Some("always") => Ok(FsmonitorMode::Always),
        Some("never") => Ok(FsmonitorMode::Never),
        _ => Err(invalid(key, MODES, value)),
    }
}

fn count(key: &str, value: &Value) -> Result<u64, ConfigError> {
    value
        .as_integer()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| invalid(key, "a whole number, 0 or more", value))
}

fn paths(key: &str, value: &Value, home: Option<&Path>) -> Result<Vec<PathBuf>, ConfigError> {
    let what = "a list of absolute paths or paths starting with `~/`";
    let items = value.as_array().ok_or_else(|| invalid(key, what, value))?;
    items
        .iter()
        .map(|item| {
            let text = item.as_str().ok_or_else(|| invalid(key, what, item))?;
            expand(text, home).ok_or_else(|| invalid(key, what, item))
        })
        .collect()
}

fn env_names(key: &str, value: &Value) -> Result<Vec<String>, ConfigError> {
    let what = "a list of environment variable names, each optionally ending in `*`";
    let items = value.as_array().ok_or_else(|| invalid(key, what, value))?;
    items
        .iter()
        .map(|item| {
            let name = item.as_str().ok_or_else(|| invalid(key, what, item))?;
            let stem = name.strip_suffix('*').unwrap_or(name);
            let plain = !stem.is_empty() && !stem.contains(['=', '*', '\0']);
            plain.then(|| name.to_owned()).ok_or_else(|| invalid(key, what, item))
        })
        .collect()
}

fn expand(text: &str, home: Option<&Path>) -> Option<PathBuf> {
    let path = match text.strip_prefix("~/") {
        Some(rest) => home?.join(rest.trim_start_matches('/')),
        None if text == "~" => home?.to_path_buf(),
        None => PathBuf::from(text),
    };
    path.is_absolute().then_some(path)
}

fn invalid(key: &str, expected: &str, found: &Value) -> ConfigError {
    ConfigError::Invalid { key: key.to_owned(), problem: format!("must be {expected}, not {}", describe(found)) }
}

fn describe(value: &Value) -> String {
    match value {
        Value::String(s) => format!("{s:?}"),
        Value::Integer(n) => n.to_string(),
        Value::Float(n) => format!("{n:?}"),
        Value::Boolean(b) => b.to_string(),
        Value::Datetime(d) => d.to_string(),
        Value::Array(_) => "an array".to_owned(),
        Value::Table(_) => "a table".to_owned(),
    }
}

#[cfg(test)]
mod tests;
