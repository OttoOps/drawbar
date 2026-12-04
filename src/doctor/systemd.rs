//! The `systemd` check: the systemd user services that run git find the shim through `PATH`.
//!
//! The services inspected are drawbar's own units, when installed, and every active user service
//! whose command line or environment points at git: an `ExecStartPre`, `ExecStart` or
//! `ExecStartPost` word named `git` or `git-<something>`, or a `GIT_*` variable. Other services are
//! left out, because most never run git and the user manager's default `PATH` would flag them all.
//!
//! A service's effective `PATH` is the last one its `EnvironmentFile`s set, else its own
//! `Environment=PATH=`, else the user manager's, from `systemctl --user show-environment`, else
//! systemd's default. Every `systemctl` call goes through [`crate::install::SYSTEMCTL_ENV`].

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Check, Context, Order, path_order};
use crate::install::{ALL_UNITS, Layout};

/// The `PATH` systemd gives a service when the user manager sets none.
pub const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

const ID: &str = "systemd.path";
const PROPERTIES: &str = "Id,LoadState,Environment,EnvironmentFiles,ExecStartPre,ExecStart,ExecStartPost";

/// Checks the `PATH` of the user services that run git.
#[must_use]
pub fn checks(ctx: &Context<'_>) -> Vec<Check> {
    let Some(layout) = ctx.layout() else {
        return vec![Check::skip(ID, "HOME is not an absolute path, so ~/.local/bin is unknown")];
    };
    match inspect(&layout) {
        Ok(checks) => checks,
        Err(why) => vec![Check::skip(ID, format!("cannot read the systemd user services: {why}"))],
    }
}

fn inspect(layout: &Layout) -> Result<Vec<Check>, String> {
    let active = systemctl(layout, &["list-units", "--type=service", "--state=active", "--no-legend", "--plain"])?;
    let manager = parse_manager_path(&systemctl(layout, &["show-environment"])?);
    let ours: Vec<&str> = ALL_UNITS.iter().map(|(name, _)| *name).filter(|name| name.ends_with(".service")).collect();
    let mut names: Vec<String> = ours.iter().map(|name| (*name).to_owned()).collect();
    for name in parse_unit_list(&active) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let mut args = vec!["show", "-p", PROPERTIES, "--"];
    args.extend(names.iter().map(String::as_str));
    let units: Vec<Unit> = parse_show(&systemctl(layout, &args)?)
        .into_iter()
        .filter(|unit| unit.load_state == "loaded" && (ours.contains(&unit.id.as_str()) || unit.runs_git()))
        .collect();
    let mut problems = Vec::new();
    for unit in &units {
        let (path, source) = unit.effective_path(manager.as_deref());
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        problems.extend(direct_git(layout, unit));
        problems.extend(unit_problem(layout, unit, &dirs, &source));
    }
    if !problems.is_empty() {
        return Ok(problems);
    }
    let bin = layout.bin.display();
    Ok(vec![if units.is_empty() {
        Check::ok(ID, "no active systemd user service runs git by its command line or environment")
    } else {
        let ids: Vec<&str> = units.iter().map(|unit| unit.id.as_str()).collect();
        Check::ok(
            ID,
            format!(
                "{} user services that run git have {bin} ahead of /usr/bin on PATH: {}",
                ids.len(),
                ids.join(", ")
            ),
        )
    }])
}

fn direct_git(layout: &Layout, unit: &Unit) -> Vec<Check> {
    let id = &unit.id;
    let mut programs: Vec<&String> = unit
        .programs
        .iter()
        .filter(|program| {
            let path = Path::new(program.as_str());
            path.is_absolute()
                && path.file_name() == Some("git".as_ref())
                && !path.parent().is_some_and(|dir| super::same_dir(dir, &layout.bin))
                && !crate::resolve::is_drawbar_binary(path)
        })
        .collect();
    programs.dedup();
    programs
        .into_iter()
        .map(|program| {
            Check::warn(
                ID,
                format!("{id} runs {program} directly, so that git skips the shim whatever its PATH"),
                format!(
                    "run `systemctl --user edit --full {id}`, change {program} in its Exec lines to %h/.local/bin/git, \
                     then run `systemctl --user restart {id}`"
                ),
            )
        })
        .collect()
}

fn unit_problem(layout: &Layout, unit: &Unit, dirs: &[PathBuf], source: &Source) -> Option<Check> {
    let bin = layout.bin.display();
    let id = &unit.id;
    let from = source.describe();
    let message = match path_order(dirs, &layout.bin) {
        Order::Ok => return None,
        Order::Missing => format!("{id} gets PATH from {from} without {bin}, so git run by name in it skips the shim"),
        Order::After => {
            format!("{id} gets PATH from {from} with /usr/bin ahead of {bin}, so git run by name in it skips the shim")
        }
    };
    let fix = match source {
        Source::File(file) => {
            format!("edit {} so its PATH starts with {bin}, then run `systemctl --user restart {id}`", file.display())
        }
        Source::Unit | Source::Manager | Source::Default => {
            let rest: Vec<String> = dirs
                .iter()
                .filter(|dir| !super::same_dir(dir, &layout.bin))
                .map(|dir| dir.display().to_string())
                .collect();
            format!(
                "run `systemctl --user edit {id}`, add `Environment=\"PATH=%h/.local/bin:{}\"` under [Service], then \
                 run `systemctl --user restart {id}`",
                rest.join(":")
            )
        }
    };
    Some(Check::warn(ID, message, fix))
}

fn systemctl(layout: &Layout, args: &[&str]) -> Result<String, String> {
    let output = Command::new(&layout.systemctl)
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => format!("{} not found", layout.systemctl.to_string_lossy()),
            _ => format!("cannot run {}: {err}", layout.systemctl.to_string_lossy()),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().find(|line| !line.trim().is_empty()).unwrap_or("no error output");
        return Err(format!("`systemctl --user {}` failed: {}", args.first().unwrap_or(&""), first.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Where a service's `PATH` comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// An `EnvironmentFile`.
    File(PathBuf),
    /// The unit's own `Environment=`.
    Unit,
    /// The user manager's environment.
    Manager,
    /// systemd's default, as the manager sets none.
    Default,
}

impl Source {
    fn describe(&self) -> String {
        match self {
            Self::File(file) => format!("its EnvironmentFile {}", file.display()),
            Self::Unit => "its Environment=".to_owned(),
            Self::Manager => "the user manager".to_owned(),
            Self::Default => "systemd's default".to_owned(),
        }
    }
}

/// One unit, as `systemctl show` reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unit {
    /// `Id`.
    pub id: String,
    /// `LoadState`.
    pub load_state: String,
    /// `Environment`, as `NAME=value` assignments, in order.
    pub environment: Vec<String>,
    /// `EnvironmentFiles`, in order.
    pub env_files: Vec<PathBuf>,
    /// The words of every `ExecStartPre`, `ExecStart` and `ExecStartPost` command line.
    pub argv: Vec<String>,
    /// The program each of those command lines runs, as systemd resolved it.
    pub programs: Vec<String>,
}

impl Unit {
    /// Whether a command word names git, or the environment sets a `GIT_*` variable.
    #[must_use]
    pub fn runs_git(&self) -> bool {
        let words =
            self.argv.iter().flat_map(|arg| arg.split(|c: char| c.is_whitespace() || ";|&()'\"=`<>".contains(c)));
        let named_git = |word: &str| {
            let base = word.rsplit('/').next().unwrap_or(word);
            base == "git" || base.starts_with("git-")
        };
        let own = self.environment.iter().filter_map(|pair| pair.split_once('=').map(|(name, _)| name.to_owned()));
        let files = self.env_files.iter().filter_map(|file| std::fs::read_to_string(file).ok());
        let names: Vec<String> = own.chain(files.flat_map(|text| env_file_names(&text))).collect();
        words.into_iter().any(named_git) || names.iter().any(|name| name.starts_with("GIT_"))
    }

    /// The `PATH` the service runs with, and where it comes from.
    #[must_use]
    pub fn effective_path(&self, manager: Option<&str>) -> (String, Source) {
        let from_file = self.env_files.iter().rev().find_map(|file| {
            let text = std::fs::read_to_string(file).ok()?;
            Some((env_file_var(&text, "PATH")?, Source::File(file.clone())))
        });
        if let Some(found) = from_file {
            return found;
        }
        let own = self.environment.iter().rev().find_map(|pair| pair.strip_prefix("PATH="));
        match (own, manager) {
            (Some(path), _) => (path.to_owned(), Source::Unit),
            (None, Some(path)) => (path.to_owned(), Source::Manager),
            (None, None) => (DEFAULT_PATH.to_owned(), Source::Default),
        }
    }
}

/// The unit names in `systemctl list-units --plain --no-legend` output.
#[must_use]
pub fn parse_unit_list(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.split_whitespace().find(|word| word.ends_with(".service")))
        .map(str::to_owned)
        .collect()
}

/// The units in `systemctl show` output, one block each, blocks split by blank lines.
#[must_use]
pub fn parse_show(text: &str) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut unit = Unit::default();
    let mut seen = false;
    for line in text.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if seen {
                units.push(std::mem::take(&mut unit));
            }
            seen = false;
            continue;
        }
        seen = true;
        let Some((key, value)) = line.split_once('=') else { continue };
        match key {
            "Id" => value.clone_into(&mut unit.id),
            "LoadState" => value.clone_into(&mut unit.load_state),
            "Environment" => unit.environment.extend(split_words(value)),
            "EnvironmentFiles" => {
                let path = value.rsplit_once(" (ignore_errors=").map_or(value, |(path, _)| path);
                if !path.is_empty() {
                    unit.env_files.push(PathBuf::from(path));
                }
            }
            "ExecStartPre" | "ExecStart" | "ExecStartPost" => {
                unit.argv.extend(exec_argv(value));
                unit.programs.extend(exec_programs(value));
            }
            _ => {}
        }
    }
    units
}

/// The `argv[]=` command lines in an `Exec*` property.
fn exec_argv(value: &str) -> Vec<String> {
    value
        .split("argv[]=")
        .skip(1)
        .map(|rest| rest.split_once(" ; ignore_errors=").map_or(rest, |(argv, _)| argv).to_owned())
        .collect()
}

/// The `path=` programs in an `Exec*` property.
fn exec_programs(value: &str) -> Vec<String> {
    value
        .split("{ path=")
        .skip(1)
        .map(|rest| rest.split_once(" ; ").map_or(rest, |(path, _)| path).to_owned())
        .collect()
}

/// Splits a space-separated `systemctl show` list, where a word holding a space is quoted.
#[must_use]
pub fn split_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut started) = (false, false);
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => (quoted, started) = (!quoted, true),
            '\\' if quoted => word.extend(chars.next()),
            ' ' if !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                }
                started = false;
            }
            _ => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// The manager's `PATH` from `systemctl show-environment` output.
#[must_use]
pub fn parse_manager_path(text: &str) -> Option<String> {
    let raw = text.lines().find_map(|line| line.strip_prefix("PATH="))?;
    Some(unquote(raw))
}

fn unquote(raw: &str) -> String {
    if let Some(inner) = raw.strip_prefix("$'").and_then(|r| r.strip_suffix('\'')) {
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            out.push(if c == '\\' { chars.next().unwrap_or('\\') } else { c });
        }
        return out;
    }
    for quote in ['"', '\''] {
        if let Some(inner) = raw.strip_prefix(quote).and_then(|r| r.strip_suffix(quote)) {
            return inner.to_owned();
        }
    }
    raw.to_owned()
}

fn env_file_pairs(text: &str) -> impl Iterator<Item = (String, String)> + '_ {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with(';'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_owned(), unquote(value.trim())))
}

fn env_file_names(text: &str) -> Vec<String> {
    env_file_pairs(text).map(|(name, _)| name).collect()
}

/// The last value `name` gets in an `EnvironmentFile`'s text.
#[must_use]
pub fn env_file_var(text: &str, name: &str) -> Option<String> {
    env_file_pairs(text).filter(|(key, _)| key == name).map(|(_, value)| value).last()
}
