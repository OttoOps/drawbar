//! `drawbar doctor`: check that the shim is installed and on `PATH` ahead of the system git, and
//! that the git config and the repositories drawbar looks after hold nothing that breaks it.
//!
//! Every check returns [`Check`]s with a [`Level`], a message, and for a problem one actionable fix
//! line. The report is healthy when no check warns or fails, and the exit status says so. Doctor
//! changes nothing: it reads files and `/proc`, probes gits with `--version`, and runs `git config`
//! and `systemctl --user` reads.
//!
//! The checks come in groups, each a function from the shared [`Context`] to its checks:
//!
//! - [`install_checks`]: the installed copy, the `~/.local/bin` entries, the real git, the config.
//! - [`path_checks`]: `~/.local/bin` comes before `/usr/bin`, and `git` on `PATH` is the shim.
//! - [`gitconfig::checks`]: `init.defaultRefFormat` and `core.fsmonitor` in the shared config.
//! - [`repos::checks`]: `extensions.relativeWorktrees` and the lease lock files in the configured
//!   repositories, the ones [`repos::configured`] lists, and that `drawbar maintenance` covers every
//!   repository the shim leased in while it holds back automatic GC.
//! - `systemd::checks` (Linux): the systemd user services that run git have `~/.local/bin` ahead of
//!   `/usr/bin` on their effective `PATH`.
//! - `daemons::checks` (Linux): the `git fsmonitor--daemon` processes, their RSS and verdicts, and
//!   inotify watches against `fs.inotify.max_user_watches`.
//! - [`drawbard_checks`]: whether `drawbard` answers on its socket in this drawbar's protocol.
//! - `lane::checks` (Linux): the cargo lane, installed or not, and once installed its directory,
//!   the tools it runs, its links, `cargo` on `PATH`, its units, slice, reaper, config and state.
//! - `pool::checks` (Linux): the `boat` shim, that it comes first on `PATH`, the pool's boat config,
//!   its reaper timer and its state.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use serde_json::{Value, json};

use crate::config::Config;
use crate::fsmonitor::normalize;
use crate::install::{DRAWBARD, Layout, Slot};
use crate::maintenance::LOCATION_VARS;
use crate::output;
use crate::protocol::VERSION;
use crate::resolve::{self, RealGit, Rejection, ResolveError, SYSTEM_GIT};
use crate::status::{ConfigState, DaemonState, Status, UnitState};

#[cfg(target_os = "linux")]
pub mod daemons;
pub mod gitconfig;
#[cfg(target_os = "linux")]
pub mod lane;
#[cfg(target_os = "linux")]
pub mod pool;
pub mod repos;
#[cfg(target_os = "linux")]
pub mod systemd;

/// Exit status when a check warned or failed.
pub const UNHEALTHY: u8 = 1;
/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;
/// The fix for a `~/.local/bin` that is missing from `PATH` or comes after `/usr/bin`.
pub const PATH_FIX: &str = "put ~/.local/bin first on PATH: add `export PATH=\"$HOME/.local/bin:$PATH\"` to your \
                            shell profile and start a new shell";

/// The subcommand's help text.
pub const USAGE: &str = "\
Usage: drawbar doctor [--json]

Checks the drawbar install and the settings it depends on, and prints one line
per check, with a one-line fix under each problem:

  install    the installed copy and the ~/.local/bin/git and drawbar entries,
             the real git the shim runs, and the drawbar config file
  path       ~/.local/bin comes before /usr/bin on PATH, and git on PATH is the
             drawbar shim
  gitconfig  init.defaultRefFormat is files, and the global and system git
             config do not set core.fsmonitor
  repos      in the maintenance.repo repositories, the fsmonitor.include
             repositories and the current one: no extensions.relativeWorktrees
             while a git older than 2.48 is installed, and no drawbar-lease.lock
             that is unreadable or held longer than the lease wait; and every
             repository the shim leased in while it holds back auto-GC is one
             drawbar maintenance covers
  systemd    the active systemd user services that run git, by their command
             line or a GIT_* variable, and drawbar's own units: ~/.local/bin
             comes before /usr/bin on the PATH each one runs with (Linux)
  daemons    the git fsmonitor--daemon processes: count, total RSS, and how
             many are orphaned or unneeded; inotify watches in use against
             fs.inotify.max_user_watches (Linux)
  drawbard   drawbard answers on $XDG_RUNTIME_DIR/drawbar/drawbard.sock in this
             drawbar's protocol, and runs when drawbard.service is installed
  lane       the cargo lane is installed, or says how to add it; once installed,
             its directory holds the files this drawbar carries, PATH holds
             bash, jq, flock and systemd-run, its links in ~/.local/bin are
             drawbar's, cargo on PATH is the lane and a real cargo follows it,
             its units are drawbar's and loaded, no unit of an earlier lane's
             pool reaper is left, and its slice, config, state and last day of
             runs (Linux)
  pool       ~/.local/bin/boat is the boat shim when the real boat CLI is
             installed, and comes first on PATH; the pool's boat config is
             private, its reaper timer is enabled, and its state reads (Linux)

Doctor changes nothing; it asks drawbard only for its protocol version. DRAWBAR_SYSTEMCTL names the systemctl program, and
DRAWBAR_PROC the /proc tree to read.

Options:
  --json      Print one JSON object instead of text
  -h, --help  Print this help message

Exit status: 0 when every check passed; 1 when a check warned or failed; 2 for
a bad argument.";

/// Runs `drawbar doctor` with the arguments after the subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match output::Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar doctor --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    if options.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let cwd = std::env::current_dir().ok();
    let report = Report::gather(&|name| std::env::var_os(name).filter(|v| !v.is_empty()), cwd.as_deref());
    if options.json {
        output::print_json(&report.to_json());
    } else {
        print!("{}", report.render());
    }
    report.exit_code()
}

/// How a check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Nothing to fix.
    Ok,
    /// Could not be checked, because something it needs is missing; another check names that.
    Skip,
    /// Works today, but breaks some callers or will break.
    Warn,
    /// Broken: the shim does not run, or runs wrongly.
    Fail,
}

impl Level {
    /// The level's name in the text and JSON reports.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Skip => "skip",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }

    /// Whether this level makes the report unhealthy.
    #[must_use]
    pub const fn is_problem(self) -> bool {
        matches!(self, Self::Warn | Self::Fail)
    }
}

/// One check's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// A stable id, `<group>.<name>`, for scripts.
    pub id: &'static str,
    /// How it came out.
    pub level: Level,
    /// What was found, in one line.
    pub message: String,
    /// For a warning or failure, the one line that fixes it.
    pub fix: Option<String>,
}

impl Check {
    /// A passed check.
    #[must_use]
    pub fn ok(id: &'static str, message: impl Into<String>) -> Self {
        Self { id, level: Level::Ok, message: message.into(), fix: None }
    }

    /// A check that could not run.
    #[must_use]
    pub fn skip(id: &'static str, message: impl Into<String>) -> Self {
        Self { id, level: Level::Skip, message: message.into(), fix: None }
    }

    /// A warning and its fix.
    #[must_use]
    pub fn warn(id: &'static str, message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self { id, level: Level::Warn, message: message.into(), fix: Some(fix.into()) }
    }

    /// A failure and its fix.
    #[must_use]
    pub fn fail(id: &'static str, message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self { id, level: Level::Fail, message: message.into(), fix: Some(fix.into()) }
    }
}

/// What every check group reads: the environment, the working directory, and the `status` report.
pub struct Context<'a> {
    /// The environment lookup, with empty values treated as unset.
    pub var: &'a dyn Fn(&str) -> Option<OsString>,
    /// The working directory.
    pub cwd: Option<&'a Path>,
    /// The install layout, the real git, the cache and the config, as `drawbar status` reports them.
    pub status: Status,
}

impl Context<'_> {
    /// The install layout, when `HOME` is absolute.
    #[must_use]
    pub fn layout(&self) -> Option<Layout> {
        Layout::from_lookup(self.var).ok()
    }

    /// The real git the shim runs, when one resolves.
    #[must_use]
    pub fn real_git(&self) -> Option<&RealGit> {
        self.status.real_git.as_ref().ok()
    }

    /// The drawbar settings in force.
    #[must_use]
    pub fn settings(&self) -> &Config {
        &self.status.config.settings
    }

    /// The directories on `PATH`, in order, with an empty entry as `.`, the working directory.
    #[must_use]
    pub fn path_dirs(&self) -> Vec<PathBuf> {
        let dirs = (self.var)("PATH").map(|path| std::env::split_paths(&path).collect::<Vec<_>>()).unwrap_or_default();
        dirs.into_iter().map(|dir| if dir.as_os_str().is_empty() { PathBuf::from(".") } else { dir }).collect()
    }
}

/// A `git` command for reading persistent config: the real git, run from `/` so no repository's
/// config counts, with the variables that point git at another repository or add per-process config
/// removed.
#[must_use]
pub fn git_config_reader(git: &Path) -> Command {
    let mut cmd = Command::new(git);
    for var in LOCATION_VARS.iter().chain(&["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT"]) {
        cmd.env_remove(var);
    }
    cmd.current_dir("/").stdin(Stdio::null());
    cmd
}

/// Everything `drawbar doctor` reports.
#[derive(Debug, Clone)]
pub struct Report {
    /// This drawbar's version.
    pub version: &'static str,
    /// Every check, in the order they ran.
    pub checks: Vec<Check>,
}

impl Report {
    /// Runs every check from an environment lookup that treats empty values as unset, and the
    /// working directory.
    pub fn gather(var: &dyn Fn(&str) -> Option<OsString>, cwd: Option<&Path>) -> Self {
        let ctx = Context { var, cwd, status: Status::gather(var, cwd) };
        let groups: [fn(&Context<'_>) -> Vec<Check>; 7] = [
            install_checks,
            path_checks,
            gitconfig::checks,
            repos::checks,
            systemd_checks,
            daemon_checks,
            drawbard_checks,
        ];
        let mut checks: Vec<_> = groups.iter().flat_map(|group| group(&ctx)).collect();
        let home = crate::lane::managed_home();
        let routing = |name: &str| match (&home, name) {
            (Some(path), "HOME") => Some(path.as_os_str().to_owned()),
            (Some(_), "XDG_CONFIG_HOME" | "XDG_STATE_HOME") => None,
            _ => var(name),
        };
        let mut ctx = Context { var: &routing, cwd, status: ctx.status };
        if home.is_some() {
            ctx.status.config.settings = crate::config::load_at(&crate::lane::location(), |_| {});
        }
        checks.extend(lane_checks(&ctx));
        checks.extend(pool_checks(&ctx));
        Self { version: crate::version(), checks }
    }

    /// Whether no check warned or failed.
    #[must_use]
    pub fn healthy(&self) -> bool {
        !self.checks.iter().any(|check| check.level.is_problem())
    }

    /// `0` when healthy, else [`UNHEALTHY`].
    pub fn exit_code(&self) -> ExitCode {
        if self.healthy() { ExitCode::SUCCESS } else { ExitCode::from(UNHEALTHY) }
    }

    fn count(&self, level: Level) -> usize {
        self.checks.iter().filter(|check| check.level == level).count()
    }

    /// The report as one JSON object.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|check| json!({ "id": check.id, "level": check.level.name(), "message": check.message, "fix": check.fix }))
            .collect();
        let levels = [Level::Ok, Level::Skip, Level::Warn, Level::Fail];
        let counts: serde_json::Map<String, Value> =
            levels.iter().map(|&level| (level.name().to_owned(), json!(self.count(level)))).collect();
        json!({ "version": self.version, "healthy": self.healthy(), "counts": counts, "checks": checks })
    }

    /// The report as text: one line per check, a `fix:` line under each problem, and a summary.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = format!("drawbar doctor {}\n\n", self.version);
        for check in &self.checks {
            let _ = writeln!(out, "{:<5} {}: {}", check.level.name(), check.id, one_line(&check.message));
            if let Some(fix) = &check.fix {
                let _ = writeln!(out, "      fix: {}", one_line(fix));
            }
        }
        let (fails, warns) = (self.count(Level::Fail), self.count(Level::Warn));
        if self.healthy() {
            let _ = writeln!(out, "\nhealthy: {} checks passed", self.count(Level::Ok));
        } else {
            let _ = writeln!(out, "\nunhealthy: {fails} failed, {warns} warned");
        }
        out
    }
}

fn one_line(text: &str) -> String {
    text.replace('\n', "\\n").replace('\r', "\\r")
}

/// The installed copy, the `~/.local/bin` entries, the real git, and the drawbar config file.
#[must_use]
pub fn install_checks(ctx: &Context<'_>) -> Vec<Check> {
    let mut out = Vec::new();
    match &ctx.status.install {
        Err(err) => out.push(Check::fail("install.layout", err.clone(), "set HOME to your home directory")),
        Ok(install) => {
            out.push(if install.binary_present {
                Check::ok("install.binary", format!("{} is a drawbar binary", install.binary.display()))
            } else {
                Check::fail(
                    "install.binary",
                    format!("{} is missing or not an executable drawbar binary", install.binary.display()),
                    "run `drawbar install` from a drawbar build",
                )
            });
            for link in &install.links {
                out.push(link_check(link));
            }
        }
    }
    out.push(match &ctx.status.real_git {
        Ok(git) => Check::ok("install.real-git", format!("the shim runs {} (git {})", git.path.display(), git.version)),
        Err(err) => match config_error(err) {
            Some(error) => Check::fail(
                "install.real-git",
                format!("git cannot read its config, so every git call fails: {error}"),
                "correct the git config file that the error names",
            ),
            None => Check::fail(
                "install.real-git",
                crate::shim::diagnostic(err),
                "install git, run `drawbar build-git`, or set DRAWBAR_REAL_GIT to a real git binary",
            ),
        },
    });
    let config = &ctx.status.config;
    let shown = config.path.as_deref().map_or_else(|| "the drawbar config".to_owned(), |p| p.display().to_string());
    out.push(match &config.state {
        ConfigState::Ignored(reason) => Check::fail(
            "install.config",
            format!("the shim ignores {shown} and uses the defaults: {reason}"),
            format!("correct or remove {shown}"),
        ),
        ConfigState::Loaded => Check::ok("install.config", format!("{shown} loads")),
        ConfigState::Absent | ConfigState::Unset => {
            Check::ok("install.config", format!("{shown} is absent, so the defaults apply"))
        }
    });
    out
}

/// Git's config error, when a candidate git failed its `--version` probe because it cannot read
/// the config.
fn config_error(err: &ResolveError) -> Option<String> {
    let ResolveError::NotFound { rejected } = err else {
        return None;
    };
    rejected.iter().find_map(|r| match &r.reason {
        Rejection::ProbeFailed(why) => {
            let error = why.split_once(": fatal: ")?.1;
            error.contains("config").then(|| error.to_owned())
        }
        _ => None,
    })
}

fn link_check(link: &crate::status::Link) -> Check {
    let id = if link.name == "git" { "install.git" } else { "install.drawbar" };
    let path = link.path.display();
    match &link.slot {
        Ok(Slot::Ours) if link.drawbar => Check::ok(id, format!("{path} runs drawbar")),
        Ok(Slot::Foreign) if link.drawbar => Check::warn(
            id,
            format!("{path} runs a drawbar binary that drawbar install did not place, so upgrades skip it"),
            "run `drawbar install --force` to replace it with a link to the installed copy",
        ),
        Ok(Slot::Ours) => Check::fail(
            id,
            format!("{path} links to the installed copy, which is missing or not executable"),
            "run `drawbar install` from a drawbar build",
        ),
        Ok(Slot::Missing) => Check::fail(id, format!("{path} is missing"), "run `drawbar install`"),
        Ok(Slot::Legacy) => Check::fail(
            id,
            format!("{path} is the agent-git wrapper, not drawbar"),
            "run `drawbar install --adopt-legacy`",
        ),
        Ok(Slot::Directory) => Check::fail(
            id,
            format!("{path} is a directory, not drawbar"),
            format!("move {path} out of the way, then run `drawbar install`"),
        ),
        Ok(Slot::Foreign) => Check::fail(
            id,
            format!("{path} is not drawbar"),
            "run `drawbar install --force` (uninstall puts the old entry back)",
        ),
        Err(err) => Check::fail(id, format!("cannot read {path}: {err}"), format!("make {path} readable")),
    }
}

/// `~/.local/bin` comes before `/usr/bin` on `PATH`, and `git` on `PATH` is the drawbar shim.
#[must_use]
pub fn path_checks(ctx: &Context<'_>) -> Vec<Check> {
    let Some(layout) = ctx.layout() else {
        return vec![Check::skip("path.order", "HOME is not an absolute path, so ~/.local/bin is unknown")];
    };
    let dirs = ctx.path_dirs();
    let bin = layout.bin.display();
    let order = match path_order(&dirs, &layout.bin) {
        Order::Missing => Check::fail("path.order", format!("{bin} is not on PATH"), PATH_FIX),
        Order::After => Check::fail(
            "path.order",
            format!("/usr/bin comes before {bin} on PATH, so git runs {SYSTEM_GIT} and skips the shim"),
            PATH_FIX,
        ),
        Order::Ok => Check::ok("path.order", format!("{bin} comes before /usr/bin on PATH")),
    };
    let first = dirs.iter().map(|dir| dir.join("git")).find(|git| is_executable_file(git));
    let install_fix = ctx.status.install.as_ref().ok().and_then(|install| {
        let link = install.links.iter().find(|link| link.name == "git")?;
        link_check(link).fix
    });
    let git = match first {
        None => Check::fail("path.git", "no git on PATH", PATH_FIX),
        Some(git) if resolve::is_drawbar_binary(&git) => {
            Check::ok("path.git", format!("git on PATH is {}, the drawbar shim", git.display()))
        }
        Some(git) => {
            let fix = install_fix
                .unwrap_or_else(|| format!("put {bin} ahead of {} on PATH", git.parent().unwrap_or(&git).display()));
            Check::fail("path.git", format!("git on PATH is {}, not the drawbar shim", git.display()), fix)
        }
    };
    vec![order, git]
}

/// Where `bin` stands on a `PATH` against `/usr/bin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// `bin` is on it, and `/usr/bin` is not ahead of it.
    Ok,
    /// `bin` is not on it.
    Missing,
    /// `/usr/bin` comes before `bin`.
    After,
}

/// Where `bin` stands among `dirs` against `/usr/bin`.
#[must_use]
pub fn path_order(dirs: &[PathBuf], bin: &Path) -> Order {
    let position = |want: &Path| dirs.iter().position(|dir| same_dir(dir, want));
    match (position(bin), position(Path::new("/usr/bin"))) {
        (None, _) => Order::Missing,
        (Some(local), Some(system)) if system < local => Order::After,
        (Some(_), _) => Order::Ok,
    }
}

/// Whether `drawbard` answers on its socket in this drawbar's protocol. drawbard is optional, so
/// a daemon that is not running is a problem only when its unit is installed.
#[must_use]
pub fn drawbard_checks(ctx: &Context<'_>) -> Vec<Check> {
    const ID: &str = "drawbard.daemon";
    let report = &ctx.status.drawbard;
    let unit = report.unit.as_deref().map_or_else(|| DRAWBARD.to_owned(), |p| p.display().to_string());
    if let UnitState::Unreadable(err) = &report.unit_state {
        return vec![Check::warn(
            ID,
            format!("cannot read {unit}: {err}"),
            format!("make {unit} readable, or remove it"),
        )];
    }
    let present = report.unit_state.present();
    let restart = || match report.unit_state {
        UnitState::Installed => restart_installed(ctx, &unit),
        UnitState::Foreign => format!(
            "drawbar did not write {unit}: make it run `drawbar daemon` and restart it, or move it away and run \
             `drawbar install --drawbard`"
        ),
        UnitState::Absent | UnitState::Unreadable(_) => {
            "stop the running `drawbar daemon` and start it again, or run `drawbar install --drawbard`".to_owned()
        }
    };
    let socket = report.socket.as_deref().map_or_else(String::new, |p| p.display().to_string());
    let check = match &report.state {
        DaemonState::NoRuntimeDir if present => Check::warn(
            ID,
            format!("{unit} is there, but XDG_RUNTIME_DIR is not set here, so git does not look for drawbard"),
            "set XDG_RUNTIME_DIR to the directory `systemctl --user show-environment` prints for it",
        ),
        DaemonState::NoRuntimeDir => Check::ok(ID, "XDG_RUNTIME_DIR is not set, so git does not look for drawbard"),
        DaemonState::NotRunning if present => Check::warn(
            ID,
            format!("{unit} is there, but nothing listens on {socket}, so each fetch takes the lease"),
            format!("{}; `journalctl --user -u {DRAWBARD}` says why it stopped", restart()),
        ),
        DaemonState::NotRunning => Check::ok(
            ID,
            "drawbard is not running, so each fetch takes the lease; `drawbar install --drawbard` runs it",
        ),
        DaemonState::NotSocket => Check::warn(
            ID,
            format!("{socket} is not a socket, so drawbard refuses to start there and each fetch takes the lease"),
            format!("look at what {socket} is and remove it, then {}", restart()),
        ),
        DaemonState::Untrusted(why) => Check::warn(
            ID,
            format!("git will not use {socket}, so each fetch takes the lease: {why}"),
            format!(
                "{}, which gives drawbard's directory mode 0700 (or run `chmod 0700` on it); give any other path the \
                 message names to this user or root, with no write access for other users",
                restart()
            ),
        ),
        DaemonState::NoAnswer(why) => Check::warn(
            ID,
            format!("{socket} is there, but drawbard does not answer, so each fetch takes the lease: {why}"),
            restart(),
        ),
        DaemonState::Running(version) if *version == VERSION => {
            Check::ok(ID, format!("drawbard answers on {socket} in protocol {version}"))
        }
        DaemonState::Running(version) => Check::warn(
            ID,
            format!(
                "drawbard on {socket} speaks protocol {version}, not this drawbar's {VERSION}, so it refuses every \
                 fetch and each takes the lease"
            ),
            format!("restart drawbard so it runs this drawbar: {}", restart()),
        ),
    };
    vec![check]
}

/// The restart fix for drawbar's own unit: a plain restart once systemd confirms it loads that file
/// with no drop-ins, else what [`crate::install::restart_hazard`] says to check first.
fn restart_installed(ctx: &Context<'_>, unit: &str) -> String {
    let Some(layout) = ctx.layout() else {
        return format!(
            "check that `systemctl --user cat {DRAWBARD}` shows {unit} running `drawbar daemon`, then run \
             `systemctl --user restart {DRAWBARD}`"
        );
    };
    crate::install::restart_hazard(&layout).unwrap_or_else(|| format!("run `systemctl --user restart {DRAWBARD}`"))
}

#[cfg(target_os = "linux")]
fn systemd_checks(ctx: &Context<'_>) -> Vec<Check> {
    systemd::checks(ctx)
}

#[cfg(target_os = "linux")]
fn daemon_checks(ctx: &Context<'_>) -> Vec<Check> {
    daemons::checks(ctx)
}

#[cfg(target_os = "linux")]
fn lane_checks(ctx: &Context<'_>) -> Vec<Check> {
    lane::checks(ctx)
}

#[cfg(not(target_os = "linux"))]
fn lane_checks(_ctx: &Context<'_>) -> Vec<Check> {
    vec![Check::ok("lane.install", "the cargo lane needs systemd, so drawbar installs it on Linux only")]
}

#[cfg(target_os = "linux")]
fn pool_checks(ctx: &Context<'_>) -> Vec<Check> {
    pool::checks(ctx)
}

#[cfg(not(target_os = "linux"))]
fn pool_checks(_ctx: &Context<'_>) -> Vec<Check> {
    vec![Check::skip("pool.shim", "the boat pool needs Linux and is checked on Linux only")]
}

#[cfg(not(target_os = "linux"))]
fn systemd_checks(_ctx: &Context<'_>) -> Vec<Check> {
    vec![Check::skip("systemd.path", "systemd user services are checked on Linux only")]
}

#[cfg(not(target_os = "linux"))]
fn daemon_checks(_ctx: &Context<'_>) -> Vec<Check> {
    let why = "fsmonitor daemons are found through Linux /proc, so they are checked on Linux only";
    vec![Check::skip("daemons.fsmonitor", why), Check::skip("daemons.inotify", why)]
}

/// Whether two directories are the same, comparing lexically and then by their canonical paths.
#[must_use]
pub fn same_dir(a: &Path, b: &Path) -> bool {
    normalize(a) == normalize(b)
        || std::fs::canonicalize(a).is_ok_and(|a| std::fs::canonicalize(b).is_ok_and(|b| a == b))
}

/// Whether `path`, after symlinks, is a regular file with an execute bit.
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests;
