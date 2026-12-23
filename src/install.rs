//! `drawbar install` and `drawbar uninstall`: put the running binary on `PATH` as both `drawbar`
//! and `git`, and take it off again.
//!
//! Install copies the running executable to `~/.local/opt/drawbar/drawbar` through a temporary file
//! and a rename, then points the `~/.local/bin/drawbar` and `~/.local/bin/git` symlinks at the copy.
//! Every check runs before anything changes, so a refusal leaves the home directory as it was. An
//! entry in `~/.local/bin` that drawbar did not make is replaced only with `--force`, or with
//! `--adopt-legacy` when it is the agent-git prototype's symlink. The replaced entry is hard-linked
//! into `~/.local/opt/drawbar/displaced/` first, and uninstall moves it back.
//!
//! When git's global config file leaves `init.defaultRefFormat` unset, install appends
//! [`REF_FORMAT_BLOCK`] to it under git's own `.lock` protocol and writes [`MARKER`] in the
//! install directory. Uninstall strips those exact bytes again, so the file returns byte for byte.
//!
//! With `--timers`, install writes the systemd user units in [`UNITS`] to the user unit directory
//! and enables their timers. With `--prune-worktrees`, it writes [`PRUNE_UNITS`] and enables
//! [`PRUNE_TIMER`]. With `--drawbard`, it writes [`DRAWBARD`], enables it and restarts it, so the
//! daemon runs the copy just installed. Uninstall stops and disables them, removes the units,
//! and removes drawbard's socket directory once no daemon holds its lock. Every `systemctl` call
//! goes through [`SYSTEMCTL_ENV`], so tests never reach the real one.
//!
//! Uninstall also removes the shim's [`registry`] of leased repositories, the list `drawbar
//! maintenance` adds to git's `maintenance.repo`. drawbar never writes `maintenance.repo`, so the
//! user's own entries there stay.
//!
//! On Linux, install also puts the cargo lane in place unless the config switches it off, and
//! uninstall removes it; see [`lane`].

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use rustix::fs::{FlockOperation, Mode, OFlags, flock};

use crate::daemon::LOCK_FILE;
use crate::resolve::Resolver;
use crate::{config, protocol, registry};

mod lane;
mod plan;

pub use lane::{
    DISPLACED_UNITS, DROP_IN as LANE_DROP_IN, LEGACY_DIR, LEGACY_MARKER, RETIRED as LANE_RETIRED, UNITS as LANE_UNITS,
    lane_installed, legacy_install, took_over,
};
pub(crate) use plan::check_directories;

/// Exit status when install or uninstall was refused or failed.
pub const FAILED: u8 = 1;
/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;
/// The install directory, relative to the home directory.
pub const INSTALL_DIR: &str = ".local/opt/drawbar";
/// The names install links in `~/.local/bin`, in the order uninstall removes them.
pub const LINKS: [&str; 2] = ["git", "drawbar"];
/// The agent-git prototype's wrapper, relative to the home directory.
pub const LEGACY_GIT: &str = ".local/opt/agent-git/git";
/// The bytes install appends to git's global config file.
pub const REF_FORMAT_BLOCK: &[u8] = b"[init]\n\tdefaultRefFormat = files\n";
/// The file in the install directory recording that drawbar appended [`REF_FORMAT_BLOCK`].
pub const MARKER: &str = "gitconfig.marker";
const MARKER_HEADER: &[u8] = b"drawbar-gitconfig 1";
/// The environment variable naming the `systemctl` program, `systemctl` when unset or empty.
pub const SYSTEMCTL_ENV: &str = "DRAWBAR_SYSTEMCTL";
/// The line every drawbar unit file starts with, which marks the file as drawbar's.
pub const UNIT_HEADER: &str = "# drawbar unit:";
/// The lock file in the install directory that `drawbar update` holds while it runs.
pub const UPDATE_LOCK: &str = "update.lock";
/// The environment variable `drawbar update` sets, to its process ID, for the install it runs, which
/// inherits the update lock it holds.
pub const UPDATE_LOCK_ENV: &str = "DRAWBAR_UPDATE_HOLDS_LOCK";
/// The marker in the install directory that `drawbar update` writes before its swap.
pub const UPDATE_PENDING: &str = "update.pending";
/// The systemd user units `install --timers` writes, by file name, from `deploy/`.
pub const UNITS: [(&str, &str); 4] = [
    ("drawbar-maintenance.service", include_str!("../deploy/drawbar-maintenance.service")),
    ("drawbar-maintenance.timer", include_str!("../deploy/drawbar-maintenance.timer")),
    ("drawbar-gc-daemons.service", include_str!("../deploy/drawbar-gc-daemons.service")),
    ("drawbar-gc-daemons.timer", include_str!("../deploy/drawbar-gc-daemons.timer")),
];
/// The timers in [`UNITS`] that install enables.
pub const TIMERS: [&str; 2] = ["drawbar-maintenance.timer", "drawbar-gc-daemons.timer"];
/// The systemd user units `install --prune-worktrees` writes, by file name, from `deploy/`.
pub const PRUNE_UNITS: [(&str, &str); 2] = [
    ("drawbar-worktree-prune.service", include_str!("../deploy/drawbar-worktree-prune.service")),
    ("drawbar-worktree-prune.timer", include_str!("../deploy/drawbar-worktree-prune.timer")),
];
/// The timer in [`PRUNE_UNITS`] that install enables.
pub const PRUNE_TIMER: &str = "drawbar-worktree-prune.timer";
/// The service [`PRUNE_TIMER`] starts, which uninstall stops so no run outlives the install.
pub const PRUNE_SERVICE: &str = PRUNE_UNITS[0].0;
/// The systemd user service that runs `drawbard`, which `install --drawbard` writes.
pub const DRAWBARD: &str = "drawbard.service";
/// [`DRAWBARD`]'s unit file, from `deploy/`.
pub const DRAWBARD_UNIT: &str = include_str!("../deploy/drawbard.service");
/// The `boat` shim's entry in `~/.local/bin` (ADR 0041), which install links when it finds the
/// real boat CLI and `pool.enabled` holds.
pub const BOAT: &str = "boat";
/// The boat pool's reaper units, which install writes with the `boat` shim, from `deploy/`.
pub const POOL_UNITS: [(&str, &str); 2] = [
    ("drawbar-pool-reap.service", include_str!("../deploy/drawbar-pool-reap.service")),
    ("drawbar-pool-reap.timer", include_str!("../deploy/drawbar-pool-reap.timer")),
];
/// The timer in [`POOL_UNITS`] that install enables.
pub const POOL_TIMER: &str = "drawbar-pool-reap.timer";
/// The service [`POOL_TIMER`] starts, which uninstall stops so no reap outlives the install.
pub const POOL_SERVICE: &str = POOL_UNITS[0].0;
/// Every unit drawbar can write: [`UNITS`], then [`DRAWBARD`], then [`PRUNE_UNITS`], then
/// [`POOL_UNITS`].
pub const ALL_UNITS: [(&str, &str); 9] = [
    UNITS[0],
    UNITS[1],
    UNITS[2],
    UNITS[3],
    (DRAWBARD, DRAWBARD_UNIT),
    PRUNE_UNITS[0],
    PRUNE_UNITS[1],
    POOL_UNITS[0],
    POOL_UNITS[1],
];

/// `drawbar install`'s help text.
pub const INSTALL_USAGE: &str = "\
Usage: drawbar install [--force] [--adopt-legacy] [--timers] [--drawbard]
                       [--prune-worktrees] [--refresh-units]
       drawbar install --plan --json
       drawbar install --apply-plan <ID> --json

Copies this drawbar binary to ~/.local/opt/drawbar/drawbar, links
~/.local/bin/drawbar and ~/.local/bin/git to it, and sets
init.defaultRefFormat=files in git's global config when nothing sets it.

On Linux, with the systemd user manager reachable, it also installs the cargo
lane: it links ~/.local/bin/cargo, cargo-lane, boat-cargo, mutants-remote and
browser-lane to the copy, and writes cargo-lane.slice with its CPU drop-in, the
cargo-lane-sccache service and the cargo-lane golden service and timer,
enabling no timer, and stops and removes the cargo-lane pool reaper an earlier
lane had. Set enabled = false under [lane] in
~/.config/drawbar/config.toml to leave the lane off, or to remove it. It takes
over a lane that contrib/cargo-lane/install.sh installed, keeping the links and
units it replaces for uninstall to put back, and moves the keys of
~/.config/cargo-lane/config into ~/.config/drawbar/config.toml.

On Linux, when it finds the real boat CLI (pool.boat, else the first boat on
PATH outside ~/.local/bin), it also links ~/.local/bin/boat, the boat shim, and
installs and enables the drawbar-pool-reap systemd user timer. Set
enabled = false under [pool] in that file to leave them off, or to remove them.
With both installed, drawbar agents enable requires Boat for heavy agent jobs.

Options:
  --plan --json   Print what a first install would change as one JSON object,
                  and change nothing; takes no other option
  --apply-plan <ID> --json
                  Install as the plan with that ID says, and refuse when
                  anything the plan covers has changed since; run it with the
                  same binary, and with no other option
  --force         Replace a ~/.local/bin/git, drawbar, boat or cargo lane link
                  that drawbar did not make; uninstall puts it back
  --adopt-legacy  Replace a ~/.local/bin/git symlink to the agent-git wrapper
                  at ~/.local/opt/agent-git/git; uninstall puts it back
  --timers        Also install the drawbar-maintenance and drawbar-gc-daemons
                  systemd user units and enable their timers
  --drawbard      Also install the drawbard.service systemd user unit, which
                  runs drawbar daemon, then enable and restart it
  --prune-worktrees
                  Also install the drawbar-worktree-prune systemd user units
                  and enable their daily timer, which runs drawbar worktree
                  prune --merged --branches --apply
  --refresh-units Rewrite each installed drawbar unit from this binary, reload
                  systemd, and restart drawbard.service if it is running; adds,
                  enables and disables no unit, and carries an installed cargo
                  lane over to this binary without adding one
  -h, --help      Print this help message

Without --drawbard, an installed drawbard.service is restarted, so drawbard
runs the new copy. DRAWBAR_SYSTEMCTL names the systemctl program, systemctl
when unset.

Exit status: 0 when drawbar is installed; 1 when install was refused or
failed; 2 for a bad argument.";

/// `drawbar uninstall`'s help text.
pub const UNINSTALL_USAGE: &str = "\
Usage: drawbar uninstall

Removes the links and the binary copy that drawbar install made, the boat shim
among them, puts back anything install replaced, a cargo lane that
contrib/cargo-lane/install.sh installed and ~/.config/cargo-lane/config among
them, removes the
init.defaultRefFormat setting install added, stops, disables and removes the
systemd user units install wrote, removes the cargo lane's directories once no
cargo run holds them, removes $XDG_RUNTIME_DIR/drawbar once no drawbard holds
it, and removes the shim's record of the repositories it leased in, leaving
git's own maintenance.repo entries alone.

Options:
  -h, --help  Print this help message

Exit status: 0 when everything drawbar installed is gone or was left on
purpose; 1 when a step failed; 2 for a bad argument.";

/// Parsed `install` arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// `--plan`.
    pub plan: bool,
    /// The plan ID `--apply-plan` names.
    pub apply_plan: Option<String>,
    /// `--json`.
    pub json: bool,
    /// `--force`.
    pub force: bool,
    /// `--adopt-legacy`.
    pub adopt_legacy: bool,
    /// `--timers`.
    pub timers: bool,
    /// `--drawbard`.
    pub drawbard: bool,
    /// `--prune-worktrees`.
    pub prune_worktrees: bool,
    /// `--refresh-units`.
    pub refresh_units: bool,
    /// `--help`.
    pub help: bool,
}

impl Options {
    /// Parses the arguments after `install`.
    ///
    /// # Errors
    ///
    /// A message naming the bad argument.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut out = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--plan") => out.plan = true,
                Some("--apply-plan") => {
                    let value = args
                        .next()
                        .and_then(|arg| arg.into_string().ok())
                        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                        .ok_or("--apply-plan needs the ID from --plan --json")?;
                    out.apply_plan = Some(value);
                }
                Some("--json") => out.json = true,
                Some("--force") => out.force = true,
                Some("--adopt-legacy") => out.adopt_legacy = true,
                Some("--timers") => out.timers = true,
                Some("--drawbard") => out.drawbard = true,
                Some("--prune-worktrees") => out.prune_worktrees = true,
                Some("--refresh-units") => out.refresh_units = true,
                Some("-h" | "--help") => out.help = true,
                _ => return Err(format!("unknown argument '{}'", arg.to_string_lossy())),
            }
        }
        let managed = out.json || out.apply_plan.is_some() || out.plan;
        if managed
            && (!out.json
                || out.plan == out.apply_plan.is_some()
                || out.force
                || out.adopt_legacy
                || out.timers
                || out.prune_worktrees
                || out.drawbard)
        {
            return Err("use --plan or --apply-plan ID with --json and no takeover or service flags".to_owned());
        }
        Ok(out)
    }
}

/// Parses the arguments after `uninstall`: `true` for `--help`.
///
/// # Errors
///
/// A message naming the bad argument.
pub fn parse_uninstall(args: impl IntoIterator<Item = OsString>) -> Result<bool, String> {
    let mut help = false;
    for arg in args {
        match arg.to_str() {
            Some("-h" | "--help") => help = true,
            _ => return Err(format!("unknown argument '{}'", arg.to_string_lossy())),
        }
    }
    Ok(help)
}

/// Every path install and uninstall touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The home directory.
    pub home: PathBuf,
    /// `~/.local/bin`.
    pub bin: PathBuf,
    /// `~/.local/opt/drawbar`.
    pub opt: PathBuf,
    /// `~/.local/opt/drawbar/lane`, which holds the cargo lane's directories.
    pub lane: PathBuf,
    /// `~/.local/opt/drawbar/drawbar`, the installed copy.
    pub binary: PathBuf,
    /// `~/.local/opt/drawbar/displaced`, where replaced `~/.local/bin` entries wait.
    pub displaced: PathBuf,
    /// `~/.local/opt/drawbar/gitconfig.marker`.
    pub marker: PathBuf,
    /// `~/.local/opt/agent-git/git`.
    pub legacy_git: PathBuf,
    /// The file `git config --global` writes to.
    pub global_config: PathBuf,
    /// The systemd user unit directory: `$XDG_CONFIG_HOME/systemd/user`, else
    /// `~/.config/systemd/user`.
    pub units: PathBuf,
    /// The `systemctl` program, from [`SYSTEMCTL_ENV`].
    pub systemctl: OsString,
    /// drawbard's socket, below `XDG_RUNTIME_DIR`, when that is set to an absolute path.
    pub socket: Option<PathBuf>,
    /// The shim's [`registry`] of leased repositories.
    pub registry: Option<PathBuf>,
    /// Where drawbar's config file is.
    pub config: config::Location,
}

impl Layout {
    /// Builds the layout from an environment lookup that treats empty values as unset.
    ///
    /// # Errors
    ///
    /// When `HOME` is not an absolute path.
    pub fn from_lookup(env: impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        let home = env("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).ok_or("HOME is not an absolute path")?;
        let opt = home.join(INSTALL_DIR);
        let config_home = env("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        Ok(Self {
            units: config_home.unwrap_or_else(|| home.join(".config")).join("systemd/user"),
            systemctl: env(SYSTEMCTL_ENV).unwrap_or_else(|| OsString::from("systemctl")),
            socket: protocol::socket_path(&env),
            registry: registry::dir_from_lookup(&env),
            config: config::Location::from_lookup(&env),
            bin: home.join(".local/bin"),
            binary: opt.join("drawbar"),
            displaced: opt.join("displaced"),
            marker: opt.join(MARKER),
            lane: opt.join(crate::lane::DIR),
            legacy_git: home.join(LEGACY_GIT),
            global_config: global_config(&env, &home)?,
            home,
            opt,
        })
    }
}

/// The file `git config --global` writes to: `GIT_CONFIG_GLOBAL`, else `~/.gitconfig` unless only
/// `$XDG_CONFIG_HOME/git/config` exists.
///
/// # Errors
///
/// When `GIT_CONFIG_GLOBAL` is relative and the working directory is unknown.
pub fn global_config(env: impl Fn(&str) -> Option<OsString>, home: &Path) -> Result<PathBuf, String> {
    if let Some(path) = env("GIT_CONFIG_GLOBAL") {
        return std::path::absolute(&path).map_err(|err| format!("cannot resolve GIT_CONFIG_GLOBAL: {err}"));
    }
    let user = home.join(".gitconfig");
    let xdg_home = env("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let xdg = xdg_home.unwrap_or_else(|| home.join(".config")).join("git/config");
    Ok(if user.exists() || !xdg.exists() { user } else { xdg })
}

/// What sits at a `~/.local/bin` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// Nothing.
    Missing,
    /// A symlink to the installed copy.
    Ours,
    /// A symlink to the agent-git wrapper.
    Legacy,
    /// A directory, which drawbar never replaces.
    Directory,
    /// Anything else.
    Foreign,
}

/// Classifies the `~/.local/bin` entry `name`.
///
/// # Errors
///
/// The error from reading the entry.
pub fn classify(layout: &Layout, name: &str) -> io::Result<Slot> {
    let link = layout.bin.join(name);
    let meta = match link.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Slot::Missing),
        Err(err) => return Err(err),
    };
    if meta.is_dir() {
        return Ok(Slot::Directory);
    }
    if !meta.file_type().is_symlink() {
        return Ok(Slot::Foreign);
    }
    let same_file = |a: &Path, b: &Path| fs::canonicalize(a).is_ok_and(|a| fs::canonicalize(b).is_ok_and(|b| a == b));
    if fs::read_link(&link)? == layout.binary || same_file(&link, &layout.binary) {
        Ok(Slot::Ours)
    } else if name == "git" && same_file(&link, &layout.legacy_git) {
        Ok(Slot::Legacy)
    } else {
        Ok(Slot::Foreign)
    }
}

/// What install appended to the global config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    /// The config file.
    pub config: PathBuf,
    /// Whether install created the file.
    pub created: bool,
    /// Whether install added a newline to end the file's last line before the block.
    pub newline: bool,
}

impl Marker {
    /// The bytes install appended.
    #[must_use]
    pub fn appended(&self) -> Vec<u8> {
        let mut out = if self.newline { b"\n".to_vec() } else { Vec::new() };
        out.extend_from_slice(REF_FORMAT_BLOCK);
        out
    }

    /// The marker file's contents.
    #[must_use]
    pub fn render(&self) -> Vec<u8> {
        let created = if self.created { "created" } else { "existed" };
        let newline = if self.newline { "newline" } else { "no-newline" };
        let mut out = MARKER_HEADER.to_vec();
        out.extend_from_slice(format!("\n{created} {newline}\n").as_bytes());
        out.extend_from_slice(self.config.as_os_str().as_bytes());
        out
    }

    /// Parses a marker file's contents.
    #[must_use]
    pub fn parse(raw: &[u8]) -> Option<Self> {
        let mut parts = raw.splitn(3, |&b| b == b'\n');
        if parts.next()? != MARKER_HEADER {
            return None;
        }
        let (created, newline) = match parts.next()? {
            b"created newline" => (true, true),
            b"created no-newline" => (true, false),
            b"existed newline" => (false, true),
            b"existed no-newline" => (false, false),
            _ => return None,
        };
        let config = PathBuf::from(OsString::from_vec(parts.next()?.to_vec()));
        config.is_absolute().then_some(Self { config, created, newline })
    }
}

/// The config file's contents with install's block removed, when they still end with it.
#[must_use]
pub fn strip_block<'a>(contents: &'a [u8], marker: &Marker) -> Option<&'a [u8]> {
    contents.strip_suffix(marker.appended().as_slice())
}

/// Runs `drawbar install` with the arguments after the subcommand.
pub fn run_install(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar install --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    if options.help {
        println!("{INSTALL_USAGE}");
        return ExitCode::SUCCESS;
    }
    if options.json {
        return plan::run(&options);
    }
    let result = Layout::from_lookup(env).and_then(|layout| install(&layout, &options));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("drawbar: {message}");
            ExitCode::from(FAILED)
        }
    }
}

/// Runs `drawbar uninstall` with the arguments after the subcommand.
pub fn run_uninstall(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    match parse_uninstall(args) {
        Ok(true) => {
            println!("{UNINSTALL_USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(false) => {}
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar uninstall --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    }
    let layout = match Layout::from_lookup(env) {
        Ok(layout) => layout,
        Err(message) => {
            eprintln!("drawbar: {message}");
            return ExitCode::from(FAILED);
        }
    };
    let failures: Vec<String> = uninstall(&layout).into_iter().filter_map(Result::err).collect();
    for message in &failures {
        eprintln!("drawbar: {message}");
    }
    if failures.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(FAILED) }
}

fn env(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

enum ConfigStep {
    Append,
    Leave(String),
}

/// Installs the running executable into `layout`, refusing before any change when a check fails.
///
/// # Errors
///
/// A message naming the refusal or the step that failed.
pub fn install(layout: &Layout, options: &Options) -> Result<(), String> {
    if options.json || options.plan || options.apply_plan.is_some() {
        return Err("use the managed install entry point for a plan".into());
    }
    let _update = hold_update_lock(layout, "install", std::env::var_os(UPDATE_LOCK_ENV))?;
    apply_install(layout, options, prepare_install(layout, options)?)
}

struct Prepared {
    exe: PathBuf,
    slots: Vec<(&'static str, Slot)>,
    config: ConfigStep,
    units: Vec<(&'static str, &'static str)>,
    lane: lane::Plan,
    #[cfg(target_os = "linux")]
    pool: boat::Plan,
}

fn prepare_install(layout: &Layout, options: &Options) -> Result<Prepared, String> {
    let exe = std::env::current_exe().map_err(|err| format!("cannot find the running drawbar: {err}"))?;
    let mut slots = Vec::new();
    for name in LINKS {
        let slot =
            classify(layout, name).map_err(|err| format!("cannot read {}: {err}", layout.bin.join(name).display()))?;
        check_slot(layout, name, slot, options)?;
        slots.push((name, slot));
    }
    #[cfg(target_os = "linux")]
    crate::lane::agents::check_install(layout, false)?;
    let mut resolver = Resolver::from_env();
    if options.plan {
        resolver.cache_file = None;
    }
    let config = plan_config(layout, &resolver)?;
    #[cfg(target_os = "linux")]
    let pool = boat::plan(layout, options)?;
    let units = planned_units(layout, options)?;
    if !units.is_empty() {
        let asked: Vec<(&str, &str)> = requested_units(options);
        check_units(layout, &units, &asked)?;
    }
    let lane = lane::plan(layout, options)?;
    Ok(Prepared {
        exe,
        slots,
        config,
        units,
        lane,
        #[cfg(target_os = "linux")]
        pool,
    })
}

fn apply_install(layout: &Layout, options: &Options, prepared: Prepared) -> Result<(), String> {
    let Prepared {
        exe,
        slots,
        config,
        units,
        lane,
        #[cfg(target_os = "linux")]
        pool,
    } = prepared;

    for dir in [&layout.opt, &layout.bin] {
        fs::create_dir_all(dir).map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    }
    lane::prepare(layout, &lane)?;
    copy_binary(&exe, layout).map_err(|err| format!("cannot copy drawbar to {}: {err}", layout.binary.display()))?;
    println!("drawbar: installed {}", layout.binary.display());

    for (name, slot) in slots {
        link(layout, name, slot)?;
    }

    match config {
        ConfigStep::Leave(why) => println!("drawbar: {why}"),
        ConfigStep::Append => println!("drawbar: {}", append_block(layout)?),
    }
    if !units.is_empty() {
        install_units(layout, options, &units)?;
    }
    #[cfg(target_os = "linux")]
    boat::apply(layout, pool)?;
    let drawbard_ours = unit_is_ours(&layout.units.join(DRAWBARD)).ok().flatten() == Some(true);
    if options.refresh_units && !options.drawbard && drawbard_ours {
        match restart_hazard(layout) {
            None => {
                systemctl(layout, &["try-restart", DRAWBARD], Stdio::inherit()).map_err(|err| {
                    format!("{err}; drawbard may still run the old copy: run `systemctl --user restart {DRAWBARD}`")
                })?;
                println!("drawbar: restarted {DRAWBARD} if it was running");
            }
            Some(fix) => println!("drawbar: left {DRAWBARD} running as it is; {fix}"),
        }
    } else if !options.drawbard && drawbard_ours {
        match systemctl(layout, &["try-restart", DRAWBARD], Stdio::inherit()) {
            Ok(()) => println!("drawbar: restarted {DRAWBARD} if it was running"),
            Err(err) => println!(
                "drawbar: {err}; run `systemctl --user restart {DRAWBARD}` so drawbard runs {}",
                layout.binary.display()
            ),
        }
    }
    lane::apply(layout, lane)
}

/// Points the `~/.local/bin` entry `name`, which [`classify`] found as `slot`, at the installed copy,
/// moving an entry drawbar did not make into the displaced directory first.
fn link(layout: &Layout, name: &str, slot: Slot) -> Result<(), String> {
    let link = layout.bin.join(name);
    match slot {
        Slot::Ours => println!("drawbar: {} already links to {}", link.display(), layout.binary.display()),
        Slot::Missing => {
            place_link(layout, name).map_err(|err| format!("cannot link {}: {err}", link.display()))?;
            println!("drawbar: linked {}", link.display());
        }
        Slot::Legacy | Slot::Foreign | Slot::Directory => {
            let aside = layout.displaced.join(name);
            if !same_file(&link, &aside) {
                fs::create_dir_all(&layout.displaced)
                    .and_then(|()| fs::hard_link(&link, &aside))
                    .map_err(|err| format!("cannot move {} aside to {}: {err}", link.display(), aside.display()))?;
            }
            place_link(layout, name).map_err(|err| format!("cannot link {}: {err}", link.display()))?;
            println!("drawbar: linked {} and moved the old one to {}", link.display(), aside.display());
        }
    }
    Ok(())
}

/// The units `--timers`, `--drawbard` and `--prune-worktrees` ask for.
fn requested_units(options: &Options) -> Vec<(&'static str, &'static str)> {
    ALL_UNITS.into_iter().filter(|(name, _)| asks_for(options, name)).collect()
}

/// Whether the flag that installs the unit `name` was given. No flag asks for [`POOL_UNITS`],
/// which install writes with the `boat` shim.
fn asks_for(options: &Options, name: &str) -> bool {
    if POOL_UNITS.iter().any(|(unit, _)| *unit == name) {
        false
    } else if name == DRAWBARD {
        options.drawbard
    } else if PRUNE_UNITS.iter().any(|(unit, _)| *unit == name) {
        options.prune_worktrees
    } else {
        options.timers
    }
}

/// The units install writes: those the flags ask for, and with `--refresh-units`
/// every unit in [`ALL_UNITS`] that is installed and is drawbar's, in [`ALL_UNITS`] order.
fn planned_units(layout: &Layout, options: &Options) -> Result<Vec<(&'static str, &'static str)>, String> {
    let mut units = Vec::new();
    for (name, contents) in ALL_UNITS {
        let asked = asks_for(options, name);
        let refresh = options.refresh_units && {
            let path = layout.units.join(name);
            unit_is_ours(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))? == Some(true)
        };
        if asked || refresh {
            units.push((name, contents));
        }
    }
    Ok(units)
}

/// The drawbar units that are installed and differ from this binary's copies, which
/// `install --refresh-units` would rewrite.
///
/// # Errors
///
/// The error from reading a unit file.
pub fn stale_units(layout: &Layout) -> Result<Vec<&'static str>, String> {
    let mut stale = Vec::new();
    for (name, contents) in ALL_UNITS {
        let path = layout.units.join(name);
        let read = |err: io::Error| format!("cannot read {}: {err}", path.display());
        if unit_is_ours(&path).map_err(read)? == Some(true) && fs::read(&path).map_err(read)? != contents.as_bytes() {
            stale.push(name);
        }
    }
    stale.extend(lane::stale(layout)?);
    Ok(stale)
}

/// Why restarting [`DRAWBARD`] might not run drawbar's own unit file, as the fix to apply first:
/// `None` once systemd confirms it loads that file with no drop-ins. A unit file systemd searches
/// first, such as one in `user.control`, or a drop-in that replaces `ExecStart` or `KillMode`, would
/// make the restart start another program or kill drawbard's fetches. A unit systemd has no file
/// for, or loads from another file, may only need a reload, so the fix asks for one first.
#[must_use]
pub fn restart_hazard(layout: &Layout) -> Option<String> {
    let unit = layout.units.join(DRAWBARD);
    let inspect = format!(
        "check that `systemctl --user cat {DRAWBARD}` shows {} running `drawbar daemon`, then run \
         `systemctl --user restart {DRAWBARD}`",
        unit.display()
    );
    let Ok(loaded) = fragments(layout, &[DRAWBARD]).map(|mut found| found.remove(0)) else {
        return Some(inspect);
    };
    let Some(fragment) = loaded.fragment else {
        return Some(format!(
            "systemd has not loaded {}; run `systemctl --user daemon-reload` and run `drawbar doctor` again",
            unit.display()
        ));
    };
    if !loads_ours(layout, DRAWBARD, Some(&fragment)) {
        return Some(format!(
            "systemd loads {DRAWBARD} from {}, not {}; run `systemctl --user daemon-reload` and run \
             `drawbar doctor` again, and if that file still wins, move it away and reload before you restart \
             drawbard",
            fragment.display(),
            unit.display()
        ));
    }
    loaded.drop_ins.then_some(inspect)
}

/// Whether the unit file at `path` is one drawbar wrote: a regular file that starts with
/// [`UNIT_HEADER`]. `None` when nothing is there.
///
/// # Errors
///
/// The error from reading the file.
pub fn unit_is_ours(path: &Path) -> io::Result<Option<bool>> {
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() => Ok(Some(false)),
        Ok(_) => Ok(Some(fs::read(path)?.starts_with(UNIT_HEADER.as_bytes()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Checks that every unit in `units` is drawbar's or absent and that the user manager answers. For
/// the units in `asked` it also checks that systemd loads them from drawbar's directory; a unit
/// only refreshed may be shadowed, since rewriting drawbar's own file changes nothing systemd runs.
fn check_units(layout: &Layout, units: &[(&str, &str)], asked: &[(&str, &str)]) -> Result<(), String> {
    for (name, _) in units {
        let path = layout.units.join(name);
        if unit_is_ours(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))? == Some(false) {
            return Err(format!("{} is not drawbar's; move it away first, nothing was changed", path.display()));
        }
    }
    systemctl(layout, &["show-environment"], Stdio::null()).map_err(|err| {
        format!("the systemd user manager is not reachable ({err}); its units need it, nothing was changed")
    })?;
    let names: Vec<&str> = asked.iter().map(|(name, _)| *name).collect();
    if names.is_empty() {
        return Ok(());
    }
    for Loaded { name, fragment, .. } in fragments(layout, &names)? {
        if !loads_ours(layout, &name, fragment.as_deref()) {
            return Err(format!(
                "systemd loads {name} from {}, not from {}; move that file away first, nothing was changed",
                fragment.unwrap_or_default().display(),
                layout.units.display()
            ));
        }
    }
    Ok(())
}

/// What systemd loads for one unit, as `systemctl --user show` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// The unit's name.
    pub name: String,
    /// The unit file, or `None` when systemd finds no file for it.
    pub fragment: Option<PathBuf>,
    /// Whether drop-ins, such as `systemctl --user edit` writes, change the unit.
    pub drop_ins: bool,
}

/// What systemd loads for each of `names`, in their order, by `systemctl --user show -p Id -p
/// FragmentPath -p DropInPaths`.
///
/// # Errors
///
/// When `systemctl` cannot run, fails, or reports no record for one of `names`.
pub fn fragments(layout: &Layout, names: &[&str]) -> Result<Vec<Loaded>, String> {
    let mut args = vec!["--user", "show", "-p", "Id", "-p", "FragmentPath", "-p", "DropInPaths", "--"];
    args.extend(names);
    let shown = format!("systemctl {}", args.join(" "));
    let output = Command::new(&layout.systemctl)
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("cannot run `{shown}`: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("no error output");
        return Err(format!("`{shown}` failed ({}): {first}", output.status));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let records: Vec<Loaded> = text
        .split("\n\n")
        .filter_map(|block| {
            let field = |key: &str| block.lines().find_map(|line| line.strip_prefix(key)).filter(|v| !v.is_empty());
            Some(Loaded {
                name: field("Id=")?.to_owned(),
                fragment: field("FragmentPath=").map(PathBuf::from),
                drop_ins: field("DropInPaths=").is_some(),
            })
        })
        .collect();
    names
        .iter()
        .map(|name| {
            records
                .iter()
                .find(|record| record.name == *name)
                .cloned()
                .ok_or_else(|| format!("`{shown}` reported nothing for {name}"))
        })
        .collect()
}

/// Whether systemd loads `name` from drawbar's unit directory, or finds no file for it.
#[must_use]
pub fn loads_ours(layout: &Layout, name: &str, fragment: Option<&Path>) -> bool {
    let ours = layout.units.join(name);
    fragment.is_none_or(|fragment| {
        fragment == ours || fs::canonicalize(fragment).is_ok_and(|a| fs::canonicalize(&ours).is_ok_and(|b| a == b))
    })
}

fn install_units(layout: &Layout, options: &Options, units: &[(&str, &str)]) -> Result<(), String> {
    fs::create_dir_all(&layout.units).map_err(|err| format!("cannot create {}: {err}", layout.units.display()))?;
    for (name, contents) in units {
        let path = layout.units.join(name);
        write_atomic(&path, contents.as_bytes()).map_err(|err| format!("cannot write {}: {err}", path.display()))?;
        println!("drawbar: wrote {}", path.display());
    }
    let mut steps: Vec<Vec<&str>> = vec![vec!["daemon-reload"]];
    if options.timers {
        steps.push(["enable", "--now"].into_iter().chain(TIMERS).collect());
    }
    if options.prune_worktrees {
        steps.push(vec!["enable", "--now", PRUNE_TIMER]);
    }
    if options.drawbard {
        steps.extend([vec!["enable", DRAWBARD], vec!["restart", DRAWBARD]]);
    }
    for args in &steps {
        systemctl(layout, args, Stdio::inherit()).map_err(|err| {
            format!("{err}; the units are in {}, and drawbar uninstall removes them", layout.units.display())
        })?;
    }
    if options.timers {
        println!("drawbar: enabled {}", TIMERS.join(" and "));
    }
    if options.prune_worktrees {
        println!("drawbar: enabled {PRUNE_TIMER}");
    }
    if options.drawbard {
        println!("drawbar: enabled and started {DRAWBARD}");
    }
    Ok(())
}

fn systemctl(layout: &Layout, args: &[&str], stdout: Stdio) -> Result<(), String> {
    let shown = format!("systemctl --user {}", args.join(" "));
    let status = Command::new(&layout.systemctl).arg("--user").args(args).stdin(Stdio::null()).stdout(stdout).status();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("`{shown}` failed ({status})")),
        Err(err) => Err(format!("cannot run `{shown}`: {err}")),
    }
}

fn check_slot(layout: &Layout, name: &str, slot: Slot, options: &Options) -> Result<(), String> {
    let link = layout.bin.join(name);
    let allowed = match slot {
        Slot::Missing | Slot::Ours => return Ok(()),
        Slot::Directory => return Err(format!("{} is a directory; drawbar will not replace it", link.display())),
        Slot::Legacy => options.force || options.adopt_legacy,
        Slot::Foreign => options.force,
    };
    if !allowed {
        let flag = if slot == Slot::Legacy { "--adopt-legacy" } else { "--force" };
        return Err(format!(
            "{} is not drawbar's; pass {flag} to replace it (uninstall puts it back), nothing was changed",
            link.display()
        ));
    }
    let aside = layout.displaced.join(name);
    if aside.symlink_metadata().is_ok() {
        return Err(format!("{} already holds a replaced {name}; move it away first", aside.display()));
    }
    Ok(())
}

fn plan_config(layout: &Layout, resolver: &Resolver) -> Result<ConfigStep, String> {
    let config = &layout.global_config;
    if layout.marker.symlink_metadata().is_ok() {
        if !uncommitted_marker(layout, resolver)? {
            return Ok(ConfigStep::Leave(format!(
                "init.defaultRefFormat is already drawbar's in {}",
                config.display()
            )));
        }
        let (_, lock) = lock_paths(config).map_err(|err| format!("cannot resolve {}: {err}", config.display()))?;
        if lock.symlink_metadata().is_ok() {
            return Err(format!(
                "{} is left from an install that stopped while it wrote {}; delete it once no git is running, \
                 then run drawbar update (or drawbar install) again; nothing was changed",
                lock.display(),
                config.display()
            ));
        }
    }
    let git = real_git(resolver)?;
    Ok(match ref_format(&git, config)? {
        None => ConfigStep::Append,
        Some(value) if value == "files" => {
            ConfigStep::Leave(format!("{} already sets init.defaultRefFormat=files", config.display()))
        }
        Some(value) => ConfigStep::Leave(format!(
            "left init.defaultRefFormat={value} in {}; linked worktrees need files to avoid reftable lock errors",
            config.display()
        )),
    })
}

/// Whether the marker records a block that never reached the config file: install writes the
/// marker before it commits the block, so a crash between the two leaves a marker for a config that
/// neither holds the block nor sets `init.defaultRefFormat`. A config the user edited after install
/// still sets the value, so its marker stays drawbar's.
fn uncommitted_marker(layout: &Layout, resolver: &Resolver) -> Result<bool, String> {
    let raw = fs::read(&layout.marker).map_err(|err| format!("cannot read {}: {err}", layout.marker.display()))?;
    let Some(marker) = Marker::parse(&raw) else { return Ok(false) };
    let contents = match fs::read(&marker.config) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(format!("cannot read {}: {err}", marker.config.display())),
    };
    if contents.windows(REF_FORMAT_BLOCK.len()).any(|window| window == REF_FORMAT_BLOCK) {
        return Ok(false);
    }
    Ok(marker.config == layout.global_config && ref_format(&real_git(resolver)?, &marker.config)?.is_none())
}

/// The file git writes for `config`, which is the file a symlinked config resolves to, and the
/// `<file>.lock` git takes to write it.
fn lock_paths(config: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let target = match config.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(config)?,
        _ => config.to_owned(),
    };
    let mut lock = target.clone().into_os_string();
    lock.push(".lock");
    Ok((target, PathBuf::from(lock)))
}

fn real_git(resolver: &Resolver) -> Result<PathBuf, String> {
    resolver.resolve().map(|git| git.path).map_err(|err| format!("cannot read git config: {err}"))
}

fn ref_format(git: &Path, config: &Path) -> Result<Option<String>, String> {
    let output = git_config(git, config).args(["--includes", "--get", "init.defaultRefFormat"]).output();
    let output = output.map_err(|err| format!("cannot run {}: {err}", git.display()))?;
    match output.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())),
        Some(1) => Ok(None),
        _ => Err(format!(
            "cannot read {}: {}",
            config.display(),
            String::from_utf8_lossy(&output.stderr).trim_end().trim_start_matches("fatal: ")
        )),
    }
}

fn git_config(git: &Path, config: &Path) -> Command {
    let mut cmd = Command::new(git);
    cmd.env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .arg("config")
        .arg("--file")
        .arg(config)
        .stdin(Stdio::null());
    cmd
}

fn copy_binary(exe: &Path, layout: &Layout) -> io::Result<()> {
    let tmp = layout.opt.join(format!(".drawbar.tmp-{}", std::process::id()));
    let result = (|| {
        fs::copy(exe, &tmp)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        fs::File::open(&tmp)?.sync_all()?;
        fs::rename(&tmp, &layout.binary)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn place_link(layout: &Layout, name: &str) -> io::Result<()> {
    let tmp = layout.bin.join(format!(".{name}.drawbar-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    symlink(&layout.binary, &tmp)?;
    fs::rename(&tmp, layout.bin.join(name)).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn append_block(layout: &Layout) -> Result<String, String> {
    let config = &layout.global_config;
    let fail = |err: io::Error| format!("cannot add init.defaultRefFormat to {}: {err}", config.display());
    let lock = ConfigLock::acquire(config).map_err(fail)?;
    if layout.marker.symlink_metadata().is_ok() && uncommitted_marker(layout, &Resolver::from_env())? {
        fs::remove_file(&layout.marker).map_err(|err| format!("cannot remove {}: {err}", layout.marker.display()))?;
        println!("drawbar: removed {}, whose block never reached the config", layout.marker.display());
    }
    if let ConfigStep::Leave(why) = plan_config(layout, &Resolver::from_env())? {
        return Ok(why);
    }
    let existing = lock.read().map_err(fail)?;
    let created = existing.is_none();
    let mut contents = existing.unwrap_or_default();
    let marker =
        Marker { config: config.clone(), created, newline: !contents.is_empty() && !contents.ends_with(b"\n") };
    write_atomic(&layout.marker, &marker.render())
        .map_err(|err| format!("cannot write {}: {err}", layout.marker.display()))?;
    contents.extend_from_slice(&marker.appended());
    lock.commit(&contents).map_err(|err| {
        let _ = fs::remove_file(&layout.marker);
        fail(err)
    })?;
    Ok(format!("set init.defaultRefFormat=files in {}", config.display()))
}

/// Git's lock on a config file: `<file>.lock`, created exclusively and renamed over the file to
/// commit, with a symlinked file locked and written at its target. Dropping it uncommitted removes
/// the lock.
struct ConfigLock {
    target: PathBuf,
    lock: PathBuf,
    file: Option<fs::File>,
}

impl ConfigLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        let (target, lock) = lock_paths(path)?;
        let file = OpenOptions::new().write(true).create_new(true).open(&lock).map_err(|err| {
            if err.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(err.kind(), format!("{} exists; another git is writing the file", lock.display()))
            } else {
                err
            }
        })?;
        Ok(Self { target, lock, file: Some(file) })
    }

    fn read(&self) -> io::Result<Option<Vec<u8>>> {
        match fs::read(&self.target) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn commit(mut self, contents: &[u8]) -> io::Result<()> {
        let file = self.file.as_mut().expect("an uncommitted lock holds its file");
        if let Ok(meta) = fs::metadata(&self.target) {
            file.set_permissions(meta.permissions())?;
        }
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&self.lock, &self.target)?;
        self.file = None;
        Ok(())
    }

    fn remove(self) -> io::Result<()> {
        fs::remove_file(&self.target)
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        if self.file.is_some() {
            let _ = fs::remove_file(&self.lock);
        }
    }
}

fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut tmp = path.to_owned().into_os_string();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = fs::write(&tmp, contents).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// The units install enables, which uninstall stops and disables before it removes them.
const ENABLED: [&str; 5] = [TIMERS[0], TIMERS[1], DRAWBARD, PRUNE_TIMER, POOL_TIMER];

/// The services a timer starts, which uninstall stops before it removes them.
const STARTED: [&str; 2] = [PRUNE_SERVICE, POOL_SERVICE];

/// Removes what [`install`] put in `layout`, putting back what it replaced. Every step runs even
/// when an earlier one fails, and each step's error is in the result, except that the links and the
/// binary stay while one of drawbar's timers, drawbard's unit, the worktree prune service or a unit
/// of the cargo lane is still installed, because its service runs them.
pub fn uninstall(layout: &Layout) -> Vec<Result<(), String>> {
    let _update = match hold_update_lock(layout, "uninstall", None) {
        Ok(lock) => lock,
        Err(message) => return vec![Err(message)],
    };
    #[cfg(target_os = "linux")]
    if let Err(message) = crate::lane::agents::check_install(layout, true) {
        return vec![Err(message)];
    }
    let mut results = vec![remove_units(layout), remove_socket_dir(layout), lane::remove_units(layout)];
    let units_left = lane::units_left(layout)
        || ENABLED
            .iter()
            .chain(&STARTED)
            .any(|name| unit_is_ours(&layout.units.join(name)).ok().flatten() == Some(true));
    if units_left {
        println!("drawbar: kept the links and {} while drawbar's units are installed", layout.binary.display());
    } else {
        let links = crate::lane::SCRIPTS.iter().chain(&LINKS).chain([&BOAT]);
        results.extend(links.map(|name| remove_link(layout, name)));
        results.push(lane::remove_dirs(layout));
        results.push(lane::restore_config(layout));
    }
    results.push(remove_ref_format(layout));
    if !units_left {
        results.push(remove_registry(layout));
        results.push(remove_install_dir(layout));
    }
    results
}

/// Removes the links in the shim's [`registry`] of leased repositories, then the directory unless
/// something else is in it. A registry that is not [`registry::trusted`] is left alone.
fn remove_registry(layout: &Layout) -> Result<(), String> {
    let Some(dir) = layout.registry.as_deref() else { return Ok(()) };
    if fs::symlink_metadata(dir).is_err_and(|err| err.kind() == io::ErrorKind::NotFound) {
        return Ok(());
    }
    registry::trusted(dir)?;
    let failed = |path: &Path, err: io::Error| format!("cannot remove {}: {err}", path.display());
    for entry in fs::read_dir(dir).map_err(|err| failed(dir, err))? {
        let entry = entry.map_err(|err| failed(dir, err))?;
        if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
            match fs::remove_file(entry.path()) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(failed(&entry.path(), err)),
                _ => {}
            }
        }
    }
    match fs::remove_dir(dir) {
        Ok(()) => println!("drawbar: removed {}", dir.display()),
        Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => {
            println!("drawbar: kept {}: it still holds other entries", dir.display());
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(failed(dir, err)),
    }
    Ok(())
}

/// Removes drawbard's socket directory, its socket and its lock file, unless a daemon still holds
/// the lock, or another user could reach the directory or put files in it, as the shim's own trust
/// checks in [`protocol::send`] decide.
fn remove_socket_dir(layout: &Layout) -> Result<(), String> {
    let Some((socket, dir)) = layout.socket.as_deref().and_then(|socket| Some((socket, socket.parent()?))) else {
        return Ok(());
    };
    let meta = match dir.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("cannot inspect {}: {err}", dir.display())),
    };
    let me = rustix::process::geteuid().as_raw();
    if !meta.is_dir() || meta.uid() != me || meta.mode() & 0o077 != 0 || protocol::trusted_dir(dir).is_err() {
        println!("drawbar: left {} alone: it is not a directory private to this user", dir.display());
        return Ok(());
    }
    let lock = dir.join(LOCK_FILE);
    let flags = OFlags::RDONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let held = rustix::fs::open(&lock, flags, Mode::RUSR | Mode::WUSR)
        .map(fs::File::from)
        .map_err(|err| format!("cannot open {}: {}", lock.display(), io::Error::from(err)))?;
    if held.metadata().is_ok_and(|meta| !meta.is_file() || meta.uid() != me) {
        println!("drawbar: left {} alone: {} is not drawbard's lock file", dir.display(), lock.display());
        return Ok(());
    }
    if flock(&held, FlockOperation::NonBlockingLockExclusive).is_err() {
        println!("drawbar: left {} alone: a drawbard is still running", dir.display());
        return Ok(());
    }
    if socket.symlink_metadata().is_ok_and(|meta| meta.file_type().is_socket()) {
        fs::remove_file(socket).map_err(|err| format!("cannot remove {}: {err}", socket.display()))?;
    }
    fs::remove_file(&lock).map_err(|err| format!("cannot remove {}: {err}", lock.display()))?;
    match fs::remove_dir(dir) {
        Ok(()) => println!("drawbar: removed {}", dir.display()),
        Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => {
            println!("drawbar: kept {}: it still holds files drawbar did not remove", dir.display());
        }
        Err(err) => return Err(format!("cannot remove {}: {err}", dir.display())),
    }
    Ok(())
}

fn remove_units(layout: &Layout) -> Result<(), String> {
    remove_units_in(layout, &ALL_UNITS)
}

/// Stops, disables and removes those of `units` that are drawbar's, then reloads systemd.
fn remove_units_in(layout: &Layout, units: &[(&str, &str)]) -> Result<(), String> {
    let mut ours = Vec::new();
    for &(name, _) in units {
        let path = layout.units.join(name);
        match unit_is_ours(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))? {
            Some(true) => ours.push(name),
            Some(false) => println!("drawbar: left {} alone: drawbar did not write it", path.display()),
            None => {}
        }
    }
    if ours.is_empty() {
        return Ok(());
    }
    let mut enabled: Vec<&str> =
        ours.iter().copied().filter(|name| ENABLED.contains(name) || STARTED.contains(name)).collect();
    if !enabled.is_empty() {
        let loaded = fragments(layout, &enabled).map_err(|err| {
            format!("{err}; kept the units in {} so uninstall can disable them later", layout.units.display())
        })?;
        for Loaded { name, fragment, .. } in loaded {
            if !loads_ours(layout, &name, fragment.as_deref()) {
                println!(
                    "drawbar: left {name} running: systemd loads it from {}",
                    fragment.unwrap_or_default().display()
                );
                enabled.retain(|n| *n != name);
            }
        }
    }
    let (stop, enabled): (Vec<&str>, Vec<&str>) = enabled.into_iter().partition(|name| STARTED.contains(name));
    if !enabled.is_empty() {
        let disable = ["disable", "--now"].into_iter().chain(enabled.iter().copied()).collect::<Vec<_>>();
        systemctl(layout, &disable, Stdio::inherit()).map_err(|err| {
            format!("{err}; kept the units in {} so uninstall can disable them later", layout.units.display())
        })?;
        println!("drawbar: stopped and disabled {}", enabled.join(" and "));
    }
    if !stop.is_empty() {
        let args = ["stop"].into_iter().chain(stop.iter().copied()).collect::<Vec<_>>();
        systemctl(layout, &args, Stdio::inherit()).map_err(|err| {
            format!("{err}; kept the units in {} so uninstall can stop them later", layout.units.display())
        })?;
        println!("drawbar: stopped {}", stop.join(" and "));
    }
    for name in ours {
        let path = layout.units.join(name);
        fs::remove_file(&path).map_err(|err| format!("cannot remove {}: {err}", path.display()))?;
        println!("drawbar: removed {}", path.display());
    }
    systemctl(layout, &["daemon-reload"], Stdio::inherit())
}

/// Removes the `~/.local/bin` entry `name` when it links to the installed copy, and puts back the
/// entry install replaced, if any, by renaming it over the link, so a name such as `cargo` resolves
/// at every moment.
fn remove_link(layout: &Layout, name: &str) -> Result<(), String> {
    let link = layout.bin.join(name);
    let aside = layout.displaced.join(name);
    let replaced = aside.symlink_metadata().is_ok();
    match classify(layout, name).map_err(|err| format!("cannot read {}: {err}", link.display()))? {
        Slot::Ours if replaced => {}
        Slot::Ours => {
            fs::remove_file(&link).map_err(|err| format!("cannot remove {}: {err}", link.display()))?;
            println!("drawbar: removed {}", link.display());
            return Ok(());
        }
        Slot::Missing if replaced => {}
        Slot::Missing => return Ok(()),
        Slot::Legacy | Slot::Foreign | Slot::Directory => {
            if same_file(&link, &aside) {
                fs::remove_file(&aside).map_err(|err| format!("cannot remove {}: {err}", aside.display()))?;
                println!("drawbar: removed {}, which an install that stopped set aside", aside.display());
            }
            println!("drawbar: left {} alone: it does not link to {}", link.display(), layout.binary.display());
            return Ok(());
        }
    }
    fs::rename(&aside, &link).map_err(|err| format!("cannot restore {}: {err}", link.display()))?;
    if link.metadata().is_err() {
        fs::remove_file(&link).map_err(|err| format!("cannot remove {}: {err}", link.display()))?;
        println!("drawbar: dropped the replaced {} because its target is gone", link.display());
        return Ok(());
    }
    println!("drawbar: put back the {} that install replaced", link.display());
    Ok(())
}

/// Whether `a` and `b` are the same file, neither followed if a symlink.
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.symlink_metadata(), b.symlink_metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

fn remove_ref_format(layout: &Layout) -> Result<(), String> {
    let raw = match fs::read(&layout.marker) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("cannot read {}: {err}", layout.marker.display())),
    };
    let marker = Marker::parse(&raw).ok_or_else(|| format!("{} is not a drawbar marker", layout.marker.display()))?;
    let config = &marker.config;
    let fail = |err: io::Error| format!("cannot remove init.defaultRefFormat from {}: {err}", config.display());
    let lock = ConfigLock::acquire(config).map_err(fail)?;
    if let Some(contents) = lock.read().map_err(fail)? {
        match strip_block(&contents, &marker) {
            Some(rest) if rest.is_empty() && marker.created && !config.is_symlink() => {
                lock.remove().map_err(fail)?;
                println!("drawbar: removed {}, which install created", config.display());
            }
            Some(rest) => {
                lock.commit(rest).map_err(fail)?;
                println!("drawbar: removed init.defaultRefFormat from {}", config.display());
            }
            None => {
                drop(lock);
                unset_edited(config)?;
            }
        }
    }
    fs::remove_file(&layout.marker).map_err(|err| format!("cannot remove {}: {err}", layout.marker.display()))
}

fn unset_edited(config: &Path) -> Result<(), String> {
    let git = real_git(&Resolver::from_env())?;
    let status = git_config(&git, config).args(["--unset", "init.defaultRefFormat", "^files$"]).status();
    match status.map(|status| status.code()) {
        Ok(Some(0)) => println!("drawbar: unset init.defaultRefFormat in {} with git config", config.display()),
        Ok(Some(5)) => {
            let files = git_config(&git, config).args(["--get-all", "init.defaultRefFormat", "^files$"]).output();
            if files.map_or(true, |files| files.status.code() != Some(1)) {
                return Err(format!(
                    "init.defaultRefFormat=files is still set in {}, likely more than once; remove the extra \
                     entries and run uninstall again",
                    config.display()
                ));
            }
            println!("drawbar: left init.defaultRefFormat in {}: it is no longer files", config.display());
        }
        Ok(code) => return Err(format!("git config --unset init.defaultRefFormat failed (exit {code:?})")),
        Err(err) => return Err(format!("cannot run {}: {err}", git.display())),
    }
    Ok(())
}

/// Takes `drawbar update`'s lock without waiting, so install and uninstall never run beside an
/// update, and holds it until dropped. `None` when the install directory does not exist, or when
/// the update that runs this install holds it: `holder`, from [`UPDATE_LOCK_ENV`], names that
/// update's process ID, which must be this process's parent and the ID the update wrote into the
/// lock file. `what` names the command in the refusal.
fn hold_update_lock(layout: &Layout, what: &str, holder: Option<OsString>) -> Result<Option<fs::File>, String> {
    if !layout.opt.is_dir() {
        return Ok(None);
    }
    let path = layout.opt.join(UPDATE_LOCK);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    match flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(file)),
        Err(rustix::io::Errno::WOULDBLOCK) if holder.is_some_and(|holder| held_by_parent(&path, &holder)) => Ok(None),
        Err(_) => Err(format!(
            "a drawbar update holds {}; run {what} once it has finished, nothing was changed",
            path.display()
        )),
    }
}

fn held_by_parent(lock: &Path, holder: &std::ffi::OsStr) -> bool {
    let Some(parent) = rustix::process::getppid().map(|pid| pid.as_raw_nonzero().get().to_string()) else {
        return false;
    };
    holder == parent.as_str() && fs::read_to_string(lock).is_ok_and(|held| held.trim_end() == parent)
}

/// Removes the record of the real boat, the installed copy, then the update marker and lock, then the install directory. The lock
/// goes after the copy, so an update that starts once the lock file is gone finds no installed copy
/// and refuses.
fn remove_install_dir(layout: &Layout) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    boat::forget(layout)?;
    #[cfg(target_os = "linux")]
    crate::lane::agents::uninstall(layout)?;
    match fs::remove_file(&layout.binary) {
        Ok(()) => println!("drawbar: removed {}", layout.binary.display()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("cannot remove {}: {err}", layout.binary.display())),
    }
    for file in [UPDATE_PENDING, UPDATE_LOCK] {
        let path = layout.opt.join(file);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("cannot remove {}: {err}", path.display())),
        }
    }
    for dir in [&layout.displaced, &layout.opt] {
        match fs::remove_dir(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => {
                println!("drawbar: kept {}: it still holds files drawbar did not remove", dir.display());
            }
            Err(err) => return Err(format!("cannot remove {}: {err}", dir.display())),
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub mod boat;
#[cfg(test)]
mod tests;
