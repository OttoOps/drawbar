//! The `[lane]` table: whether `drawbar install` installs the cargo lane, and `[lane.cargo]` and
//! `[lane.browser]`, the settings of the lane's scripts (ADR 0041, ADR 0049).
//!
//! The binary is the only parser. Linked as one of the lane's scripts, it reads the config file, and
//! the agent session's override [`OVERRIDE_ENV`] names, and hands the script every setting it reads
//! as `name=value` lines in [`SETTINGS_ENV`]: the `[lane.cargo]` keys under the names cargo-lane
//! always gave them, the `[lane.browser]` keys with `browser_` before them, and the [`pool`](super::pool) keys that ADR 0041 moved out of cargo-lane's
//! config, under cargo-lane's names for them ([`settings`]).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use super::pool::valid_slug;
use super::{Config, ConfigError, Location, invalid, parse_table, read_table, section, warning};

/// The environment variable holding the settings the lane's scripts run with.
pub const SETTINGS_ENV: &str = "CARGO_LANE_SETTINGS";
/// The environment variable holding one line per key of the override that an agent session could
/// not use, which the lane reports once per run.
pub const REFUSED_ENV: &str = "CARGO_LANE_REFUSED";
/// The environment variable naming where the settings came from, which `cargo-lane status` prints.
pub const SOURCE_ENV: &str = "CARGO_LANE_SOURCE";
/// The environment variable naming the override file.
pub const OVERRIDE_ENV: &str = "CARGO_LANE_CONFIG";
/// The environment variables that mark an agent session, where the override can only tighten the
/// config file.
pub const AGENT_ENV: [&str; 3] = ["CLAUDECODE", "T3CODE_THREAD_ID", "CODEX_THREAD_ID"];
/// The largest whole number a `[lane.cargo]` key takes, which the lane's bash arithmetic holds.
pub const MAX_WHOLE: u64 = 999_999_999;
/// The most bytes of settings a lane run hands its script, well under the size of one environment
/// string that Linux passes through `exec`.
pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;

/// The `[lane]` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lane {
    /// `lane.enabled`: whether `drawbar install` installs the cargo lane on Linux, and keeps it.
    pub enabled: bool,
    /// `[lane.cargo]`.
    pub cargo: CargoLane,
    /// `[lane.browser]`.
    pub browser: BrowserLane,
}

impl Default for Lane {
    fn default() -> Self {
        Self { enabled: true, cargo: CargoLane::default(), browser: BrowserLane::default() }
    }
}

/// `lane.cargo.offload`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offload {
    /// Offload the runs `offload_repos` names, when the machine is busy.
    Auto,
    /// Never offload.
    Off,
    /// Offload every agent run in `offload_repos`.
    Always,
}

/// `lane.cargo.scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Run in the slice when the systemd user manager answers.
    Auto,
    /// Always run in the slice.
    On,
    /// Never run in the slice.
    Off,
}

/// A key that is `"auto"` or `"off"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// On, when the lane's conditions hold.
    Auto,
    /// Off.
    Off,
}

impl Offload {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::Always => "always",
        }
    }
}

impl Scope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

impl Switch {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }
}

/// A number, 0 or more, in the decimal form the lane's `awk` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decimal(String);

impl Decimal {
    /// The number as text, such as `1.25`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for Decimal {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

/// The `[lane.cargo]` settings: each field is the key of its name, as cargo-lane's old config named
/// it, and `docs/src/configuration.md` says what each one does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoLane {
    pub mutants_lane_memory_max: String,
    pub mutants_lane_build_jobs: u64,
    pub mutants_lane_max_jobs: u64,
    pub mutants_lane_wait: u64,
    pub mutants_cache_hours: u64,
    pub mutants_local_max: u64,
    pub mutants_local_hard_max: u64,
    pub mutants_remote: Switch,
    pub mutants_remote_type: String,
    pub mutants_remote_shards: u64,
    pub mutants_remote_per_shard: u64,
    pub mutants_remote_ttl: u64,
    pub mutants_remote_max_dollars: Decimal,
    pub mutants_seconds_per_mutant: BTreeMap<String, Decimal>,
    pub offload: Offload,
    pub offload_repos: Vec<String>,
    pub offload_min_rustc: u64,
    pub offload_min_load: Decimal,
    pub offload_min_mem_avail_gib: Decimal,
    pub offload_min_scopes: u64,
    pub offload_type: String,
    pub offload_ttl: u64,
    pub local_slots: u64,
    pub local_slot_wait: u64,
    pub pool: Switch,
    pub pool_disk_wipe_pct: u64,
    pub pool_resume_window_hours: u64,
    pub pool_resume_min_runs: u64,
    pub snapshot_base: String,
    pub golden_repos: Vec<String>,
    pub scope: Scope,
    pub scope_slice: String,
    pub status_post: Switch,
    pub seed_target: Switch,
    pub seed_timeout: u64,
}

impl Default for CargoLane {
    fn default() -> Self {
        let spm = [("default", "10"), ("drawbar", "6.5"), ("inspan", "45"), ("t3-codemode", "45")];
        Self {
            mutants_lane_memory_max: "12G".to_owned(),
            mutants_lane_build_jobs: 4,
            mutants_lane_max_jobs: 2,
            mutants_lane_wait: 0,
            mutants_cache_hours: 6,
            mutants_local_max: 40,
            mutants_local_hard_max: 200,
            mutants_remote: Switch::Off,
            mutants_remote_type: "large".to_owned(),
            mutants_remote_shards: 8,
            mutants_remote_per_shard: 40,
            mutants_remote_ttl: 14_400,
            mutants_remote_max_dollars: Decimal::from("0.5"),
            mutants_seconds_per_mutant: spm.into_iter().map(|(name, n)| (name.to_owned(), Decimal::from(n))).collect(),
            offload: Offload::Auto,
            offload_repos: Vec::new(),
            offload_min_rustc: 8,
            offload_min_load: Decimal::from("1.25"),
            offload_min_mem_avail_gib: Decimal::from("6"),
            offload_min_scopes: 2,
            offload_type: "large".to_owned(),
            offload_ttl: 3600,
            local_slots: 2,
            local_slot_wait: 1800,
            pool: Switch::Auto,
            pool_disk_wipe_pct: 70,
            pool_resume_window_hours: 168,
            pool_resume_min_runs: 5,
            snapshot_base: "rust-base".to_owned(),
            golden_repos: Vec::new(),
            scope: Scope::Auto,
            scope_slice: "cargo-lane.slice".to_owned(),
            status_post: Switch::Auto,
            seed_target: Switch::Auto,
            seed_timeout: 120,
        }
    }
}

/// The `[lane.browser]` settings, which `browser-lane` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserLane {
    /// `lane.browser.repos`: the repositories whose worktrees may go to boat.
    pub repos: Vec<String>,
    /// `lane.browser.type`: the boat machine type of a sandbox.
    pub machine_type: String,
    /// `lane.browser.ttl`: the boat TTL each run sets, in seconds.
    pub ttl: u64,
    /// `lane.browser.workers`: `--workers` for a `playwright test` that names none.
    pub workers: u64,
}

impl Default for BrowserLane {
    fn default() -> Self {
        Self { repos: Vec::new(), machine_type: "default".to_owned(), ttl: 3600, workers: 4 }
    }
}

pub(super) fn parse_lane(table: &Table, out: &mut Lane) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("lane.{name}");
        match name.as_str() {
            "enabled" => out.enabled = value.as_bool().ok_or_else(|| invalid(&key, "true or false", value))?,
            "cargo" => parse_cargo(section(&key, value)?, &mut out.cargo)?,
            "browser" => parse_browser(section(&key, value)?, &mut out.browser)?,
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_browser(table: &Table, out: &mut BrowserLane) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("lane.browser.{name}");
        match name.as_str() {
            "repos" => out.repos = list(&key, value, GOLDEN_REPO, valid_slug)?,
            "type" => out.machine_type = text(&key, value, BOAT_TYPE, boat_type)?,
            "ttl" => out.ttl = whole(&key, value, 1, MAX_WHOLE)?,
            "workers" => out.workers = whole(&key, value, 1, 99)?,
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_cargo(table: &Table, out: &mut CargoLane) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("lane.cargo.{name}");
        let (k, v) = (key.as_str(), value);
        match name.as_str() {
            "mutants_lane_memory_max" => out.mutants_lane_memory_max = text(k, v, MEMORY, memory_size)?,
            "mutants_lane_build_jobs" => out.mutants_lane_build_jobs = whole(k, v, 1, MAX_WHOLE)?,
            "mutants_lane_max_jobs" => out.mutants_lane_max_jobs = whole(k, v, 1, MAX_WHOLE)?,
            "mutants_lane_wait" => out.mutants_lane_wait = whole(k, v, 0, MAX_WHOLE)?,
            "mutants_cache_hours" => out.mutants_cache_hours = whole(k, v, 0, MAX_WHOLE)?,
            "mutants_local_max" => out.mutants_local_max = whole(k, v, 0, MAX_WHOLE)?,
            "mutants_local_hard_max" => out.mutants_local_hard_max = whole(k, v, 0, MAX_WHOLE)?,
            "mutants_remote" => out.mutants_remote = switch(k, v)?,
            "mutants_remote_type" => out.mutants_remote_type = text(k, v, BOAT_TYPE, boat_type)?,
            "mutants_remote_shards" => out.mutants_remote_shards = whole(k, v, 1, MAX_WHOLE)?,
            "mutants_remote_per_shard" => out.mutants_remote_per_shard = whole(k, v, 1, MAX_WHOLE)?,
            "mutants_remote_ttl" => out.mutants_remote_ttl = whole(k, v, 1, MAX_WHOLE)?,
            "mutants_remote_max_dollars" => out.mutants_remote_max_dollars = decimal(k, v)?,
            "mutants_seconds_per_mutant" => out.mutants_seconds_per_mutant = seconds_per_mutant(k, v)?,
            "offload" => {
                out.offload = match v.as_str() {
                    Some("auto") => Offload::Auto,
                    Some("off") => Offload::Off,
                    Some("always") => Offload::Always,
                    _ => return Err(invalid(k, r#""auto", "off" or "always""#, v)),
                };
            }
            "offload_repos" => out.offload_repos = list(k, v, OFFLOAD_REPO, offload_repo)?,
            "offload_min_rustc" => out.offload_min_rustc = whole(k, v, 0, MAX_WHOLE)?,
            "offload_min_load" => out.offload_min_load = decimal(k, v)?,
            "offload_min_mem_avail_gib" => out.offload_min_mem_avail_gib = decimal(k, v)?,
            "offload_min_scopes" => out.offload_min_scopes = whole(k, v, 0, MAX_WHOLE)?,
            "offload_type" => out.offload_type = text(k, v, BOAT_TYPE, boat_type)?,
            "offload_ttl" => out.offload_ttl = whole(k, v, 1, MAX_WHOLE)?,
            "local_slots" => out.local_slots = whole(k, v, 0, MAX_WHOLE)?,
            "local_slot_wait" => out.local_slot_wait = whole(k, v, 0, MAX_WHOLE)?,
            "pool" => out.pool = switch(k, v)?,
            "pool_disk_wipe_pct" => out.pool_disk_wipe_pct = whole(k, v, 0, 100)?,
            "pool_resume_window_hours" => out.pool_resume_window_hours = whole(k, v, 0, MAX_WHOLE)?,
            "pool_resume_min_runs" => out.pool_resume_min_runs = whole(k, v, 1, MAX_WHOLE)?,
            "snapshot_base" => out.snapshot_base = text(k, v, SNAPSHOT, snapshot)?,
            "golden_repos" => out.golden_repos = list(k, v, GOLDEN_REPO, valid_slug)?,
            "scope" => {
                out.scope = match v.as_str() {
                    Some("auto") => Scope::Auto,
                    Some("on") => Scope::On,
                    Some("off") => Scope::Off,
                    _ => return Err(invalid(k, r#""auto", "on" or "off""#, v)),
                };
            }
            "scope_slice" => out.scope_slice = text(k, v, SLICE, slice)?,
            "status_post" => out.status_post = switch(k, v)?,
            "seed_target" => out.seed_target = switch(k, v)?,
            "seed_timeout" => out.seed_timeout = whole(k, v, 1, MAX_WHOLE)?,
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

const MEMORY: &str = "a systemd memory size such as \"12G\", a percentage such as \"50%\", or \"infinity\"";
const BOAT_TYPE: &str = "a boat machine type such as \"large\"";
const SNAPSHOT: &str = "a boat snapshot name such as \"rust-base\"";
const SLICE: &str = "a systemd slice name such as \"cargo-lane.slice\"";
const OFFLOAD_REPO: &str = "a list of \"OWNER/REPO\", \"OWNER/REPO:LOAD\" or \"OWNER/REPO:LOAD:RUNS\"";
const GOLDEN_REPO: &str = "a list of \"OWNER/REPO\"";

fn whole(key: &str, value: &Value, min: u64, max: u64) -> Result<u64, ConfigError> {
    let what = if max == MAX_WHOLE {
        format!("a whole number from {min} to {MAX_WHOLE}")
    } else {
        format!("a whole number from {min} to {max}")
    };
    value
        .as_integer()
        .and_then(|n| u64::try_from(n).ok())
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| invalid(key, &what, value))
}

fn decimal(key: &str, value: &Value) -> Result<Decimal, ConfigError> {
    let what = "a number, 0 or more";
    match value {
        Value::Integer(n) if *n >= 0 => Ok(Decimal(n.to_string())),
        Value::Float(n) if n.is_finite() && *n >= 0.0 => Ok(Decimal(format!("{}", n.abs()))),
        _ => Err(invalid(key, what, value)),
    }
}

fn switch(key: &str, value: &Value) -> Result<Switch, ConfigError> {
    match value.as_str() {
        Some("auto") => Ok(Switch::Auto),
        Some("off") => Ok(Switch::Off),
        _ => Err(invalid(key, r#""auto" or "off""#, value)),
    }
}

fn text(key: &str, value: &Value, what: &str, valid: fn(&str) -> bool) -> Result<String, ConfigError> {
    value.as_str().filter(|text| valid(text)).map(str::to_owned).ok_or_else(|| invalid(key, what, value))
}

fn list(key: &str, value: &Value, what: &str, valid: fn(&str) -> bool) -> Result<Vec<String>, ConfigError> {
    let items = value.as_array().ok_or_else(|| invalid(key, what, value))?;
    items.iter().map(|item| text(key, item, what, valid)).collect()
}

fn seconds_per_mutant(key: &str, value: &Value) -> Result<BTreeMap<String, Decimal>, ConfigError> {
    let table = section(key, value)?;
    table
        .iter()
        .map(|(name, n)| {
            let key = format!("{key}.{name}");
            if !plain_name(name) {
                return Err(ConfigError::Invalid {
                    key,
                    problem: "must name a repository by its name, such as `widgets`, or be `default`".to_owned(),
                });
            }
            Ok((name.clone(), decimal(&key, n)?))
        })
        .collect()
}

fn plain_name(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn leading_alphanumeric(text: &str) -> bool {
    text.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
}

fn boat_type(text: &str) -> bool {
    leading_alphanumeric(text) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn snapshot(text: &str) -> bool {
    leading_alphanumeric(text) && plain_name(text)
}

fn slice(text: &str) -> bool {
    text.len() <= 255
        && text.strip_suffix(".slice").is_some_and(|stem| {
            leading_alphanumeric(stem) && plain_name(stem) && !stem.ends_with('-') && !stem.contains("--")
        })
}

/// Whether `text` is a number in the plain decimal form `awk` reads, such as `6` or `1.25`.
#[must_use]
pub fn decimal_text(text: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    match text.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(text),
    }
}

fn memory_size(text: &str) -> bool {
    if text == "infinity" {
        return true;
    }
    if let Some(percent) = text.strip_suffix('%') {
        let hundredths = percent.split_once('.').is_none_or(|(_, fraction)| fraction.len() <= 2);
        return decimal_text(percent) && hundredths && percent.parse::<f64>().is_ok_and(|n| n <= 100.0);
    }
    decimal_text(text.strip_suffix(['K', 'M', 'G', 'T', 'P', 'E']).unwrap_or(text))
}

fn offload_repo(text: &str) -> bool {
    let mut parts = text.split(':');
    let slug = parts.next().is_some_and(valid_slug);
    let load = parts.next().is_none_or(decimal_text);
    let runs =
        parts.next().is_none_or(|runs| (1..=9).contains(&runs.len()) && runs.bytes().all(|b| b.is_ascii_digit()));
    slug && load && runs && parts.next().is_none()
}

/// One setting the lane's scripts read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// Its name in the lane's scripts, which cargo-lane's old config used.
    pub name: &'static str,
    /// The config keys that set it, dotted.
    pub keys: &'static [&'static str],
    /// Its value, in the form the scripts read.
    pub value: String,
}

macro_rules! lane {
    ($cargo:ident . $name:ident, $value:expr) => {
        Setting { name: stringify!($name), keys: &[concat!("lane.cargo.", stringify!($name))], value: $value }
    };
}

/// Every setting under the name cargo-lane gave it, from `config`, in a fixed order. The lane's
/// scripts no longer read the pool's slot, wait, reaper and plan-hour settings, since the pool hands
/// out their sandboxes (ADR 0045); they stay so an old cargo-lane config converts.
#[must_use]
pub fn settings(config: &Config) -> Vec<Setting> {
    let c = &config.lane.cargo;
    let browser = &config.lane.browser;
    let pool = &config.pool;
    let n = |n: u64| n.to_string();
    let named = |name, keys, value| Setting { name, keys, value };
    let spm: Vec<String> = c.mutants_seconds_per_mutant.iter().map(|(name, n)| format!("{name}={n}")).collect();
    let mut slots: Vec<String> = pool.cargo.repo_slots.iter().map(|(repo, n)| format!("{repo}:{n}")).collect();
    slots.push(pool.cargo.slots.to_string());
    vec![
        lane!(c.mutants_lane_memory_max, c.mutants_lane_memory_max.clone()),
        lane!(c.mutants_lane_build_jobs, n(c.mutants_lane_build_jobs)),
        lane!(c.mutants_lane_max_jobs, n(c.mutants_lane_max_jobs)),
        lane!(c.mutants_lane_wait, n(c.mutants_lane_wait)),
        lane!(c.mutants_cache_hours, n(c.mutants_cache_hours)),
        lane!(c.mutants_local_max, n(c.mutants_local_max)),
        lane!(c.mutants_local_hard_max, n(c.mutants_local_hard_max)),
        lane!(c.mutants_remote, c.mutants_remote.as_str().to_owned()),
        lane!(c.mutants_remote_type, c.mutants_remote_type.clone()),
        lane!(c.mutants_remote_shards, n(c.mutants_remote_shards)),
        lane!(c.mutants_remote_per_shard, n(c.mutants_remote_per_shard)),
        lane!(c.mutants_remote_ttl, n(c.mutants_remote_ttl)),
        lane!(c.mutants_remote_max_dollars, c.mutants_remote_max_dollars.to_string()),
        lane!(c.mutants_seconds_per_mutant, spm.join(" ")),
        lane!(c.offload, c.offload.as_str().to_owned()),
        lane!(c.offload_repos, c.offload_repos.join(" ")),
        lane!(c.offload_min_rustc, n(c.offload_min_rustc)),
        lane!(c.offload_min_load, c.offload_min_load.to_string()),
        lane!(c.offload_min_mem_avail_gib, c.offload_min_mem_avail_gib.to_string()),
        lane!(c.offload_min_scopes, n(c.offload_min_scopes)),
        lane!(c.offload_type, c.offload_type.clone()),
        lane!(c.offload_ttl, n(c.offload_ttl)),
        lane!(c.local_slots, n(c.local_slots)),
        lane!(c.local_slot_wait, n(c.local_slot_wait)),
        lane!(c.pool, c.pool.as_str().to_owned()),
        lane!(c.pool_disk_wipe_pct, n(c.pool_disk_wipe_pct)),
        lane!(c.pool_resume_window_hours, n(c.pool_resume_window_hours)),
        lane!(c.pool_resume_min_runs, n(c.pool_resume_min_runs)),
        lane!(c.snapshot_base, c.snapshot_base.clone()),
        lane!(c.golden_repos, c.golden_repos.join(" ")),
        lane!(c.scope, c.scope.as_str().to_owned()),
        lane!(c.scope_slice, c.scope_slice.clone()),
        lane!(c.status_post, c.status_post.as_str().to_owned()),
        lane!(c.seed_target, c.seed_target.as_str().to_owned()),
        lane!(c.seed_timeout, n(c.seed_timeout)),
        named("browser_repos", &["lane.browser.repos"], browser.repos.join(" ")),
        named("browser_type", &["lane.browser.type"], browser.machine_type.clone()),
        named("browser_ttl", &["lane.browser.ttl"], n(browser.ttl)),
        named("browser_workers", &["lane.browser.workers"], n(browser.workers)),
        named("pool_hot_idle", &["pool.hot_idle_secs"], n(pool.hot_idle_secs)),
        named("pool_retire_age", &["pool.retire_age_secs"], n(pool.retire_age_secs)),
        named("pool_stopped_retire", &["pool.stopped_retire_secs"], n(pool.stopped_retire_secs)),
        named("min_plan_hours", &["pool.min_plan_hours"], n(pool.min_plan_hours)),
        named("pool_start_reserve", &["pool.cargo.start_reserve"], n(pool.cargo.start_reserve)),
        named("pool_max", &["pool.cargo.slots", "pool.cargo.repo_slots"], slots.join(" ")),
        named("pool_ttl", &["pool.cargo.ttl_secs"], n(pool.cargo.ttl_secs)),
        named("pool_wait", &["pool.cargo.wait_secs"], n(pool.cargo.wait_secs)),
        named("mutants_remote_start_reserve", &["pool.mutants.start_reserve"], n(pool.mutants.start_reserve)),
    ]
}

/// `settings` as the `name=value` lines of [`SETTINGS_ENV`].
#[must_use]
pub fn render(settings: &[Setting]) -> String {
    settings.iter().map(|setting| format!("{}={}\n", setting.name, setting.value)).collect()
}

/// Whether an agent session's override may change the setting `name` from `old` to `new`: it may
/// only move toward offloading, scoping and smaller local runs, as cargo-lane's override always
/// could.
#[must_use]
pub fn tightens(name: &str, new: &str, old: &str) -> bool {
    if new == old {
        return true;
    }
    let rank = |value: &str| match (name, value) {
        ("offload" | "scope", "off") | ("mutants_remote", _) if value != "auto" => 0,
        ("offload", "always") | ("scope", "on") => 2,
        _ => 1,
    };
    let number = |text: &str| text.parse::<f64>().ok();
    let at_most = || number(new).zip(number(old)).is_some_and(|(new, old)| new <= old);
    match name {
        "offload" | "mutants_remote" | "scope" => rank(new) >= rank(old),
        "local_slots"
        | "offload_min_rustc"
        | "offload_min_scopes"
        | "mutants_lane_build_jobs"
        | "mutants_lane_max_jobs"
        | "mutants_local_max"
        | "mutants_local_hard_max"
        | "mutants_remote_shards"
        | "mutants_remote_max_dollars"
        | "mutants_remote_ttl"
        | "offload_ttl"
        | "browser_ttl"
        | "browser_workers"
        | "pool_ttl"
        | "pool_hot_idle"
        | "offload_min_load" => at_most(),
        "seed_timeout" => at_most() && number(new).is_some_and(|new| new >= 1.0),
        "offload_min_mem_avail_gib" | "min_plan_hours" | "pool_start_reserve" | "mutants_remote_start_reserve" => {
            number(new).zip(number(old)).is_some_and(|(new, old)| new >= old)
        }
        "scope_slice"
        | "offload_repos"
        | "browser_repos"
        | "mutants_lane_memory_max"
        | "mutants_remote_type"
        | "mutants_remote_per_shard"
        | "mutants_seconds_per_mutant"
        | "offload_type"
        | "browser_type"
        | "pool_max"
        | "pool" => false,
        "seed_target" => new == "off",
        _ => true,
    }
}

/// What a lane run hands its script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// The settings, as [`render`] writes them.
    pub settings: String,
    /// One line per key of the override that the agent session could not use.
    pub refused: Vec<String>,
    /// Where the settings came from.
    pub source: String,
    /// The `[lane.cargo]` settings that [`Self::settings`] renders.
    pub cargo: CargoLane,
}

/// The settings a lane run uses: the config file at `location`, with the file the environment's
/// [`OVERRIDE_ENV`] names over it. Outside an agent session the override replaces the config file.
/// In an agent session ([`AGENT_ENV`]) it can only tighten it ([`tightens`]), or the defaults when
/// the file is missing or ignored, and each key it cannot change is refused. A config file or an
/// override that cannot be used is ignored whole, with one line to `warn`. So is an override that
/// takes the settings past [`MAX_SETTINGS_BYTES`], which leaves the config file in force, and a config
/// file that does, which leaves the lane on the defaults. A refused key's line names the value the
/// override asked for, never the one it keeps, which can hold private repository names.
pub fn for_run(location: &Location, env: impl Fn(&str) -> Option<OsString>, warn: impl FnMut(&str)) -> Run {
    let agent = AGENT_ENV.iter().any(|name| env(name).is_some_and(|value| !value.is_empty()));
    for_session(location, env, agent, warn)
}

pub(crate) fn for_session(
    location: &Location,
    env: impl Fn(&str) -> Option<OsString>,
    agent: bool,
    mut warn: impl FnMut(&str),
) -> Run {
    let home = location.home.as_deref();
    let file = location.file.as_deref();
    let shown = file.map_or_else(|| "no config file".to_owned(), |file| file.display().to_string());
    let defaults = || (Table::new(), Config::default(), "the defaults".to_owned());
    let ((mut merged, base, tightened), mut source) = match file.map(|file| (file, read_table(file, home))) {
        None | Some((_, Ok(None))) => (defaults(), format!("{shown} (missing; defaults)")),
        Some((_, Ok(Some((table, config))))) => ((table, config, shown.clone()), shown.clone()),
        Some((file, Err(err))) => {
            warn(&warning(file, &err));
            (defaults(), format!("{shown} (ignored; defaults)"))
        }
    };
    let mut config = base.clone();
    let mut refused = Vec::new();
    let kept = source.clone();
    let path =
        env(OVERRIDE_ENV).filter(|value| !value.is_empty()).map(PathBuf::from).filter(|path| !same_file(path, file));
    if let Some(path) = &path {
        match read_table(path, home) {
            Ok(Some((table, over))) => {
                if agent {
                    for (old, new) in settings(&base).iter().zip(settings(&over)) {
                        let set: Vec<(&str, &Value)> =
                            old.keys.iter().filter_map(|key| lookup(&table, key).map(|v| (*key, v))).collect();
                        if set.is_empty() {
                            continue;
                        }
                        if !tightens(old.name, &new.value, &old.value) {
                            refused.push(format!(
                                "ignoring {} = \"{}\" from {}: an agent session's override can only tighten {tightened}",
                                old.keys[0],
                                new.value,
                                path.display(),
                            ));
                            continue;
                        }
                        for (key, value) in set {
                            insert(&mut merged, key, value.clone());
                        }
                    }
                    config = parse_table(&merged, home).unwrap_or_else(|_| base.clone());
                    source = format!("{source}, tightened by {}", path.display());
                } else {
                    config = over;
                    source = format!("{} in place of {shown}", path.display());
                }
            }
            Ok(None) => warn(&format!(
                "drawbar: ignoring {} from {OVERRIDE_ENV}: it does not exist; the cargo lane keeps {shown}",
                path.display()
            )),
            Err(err) => warn(
                &format!(
                    "drawbar: ignoring {} from {OVERRIDE_ENV}: {err}; the cargo lane keeps {shown}",
                    path.display()
                )
                .replace('\n', "\\n")
                .replace('\r', "\\r"),
            ),
        }
    }
    let mut rendered = render(&settings(&config));
    let refusal_bytes = refused.iter().map(|line| line.len() + 1).sum::<usize>();
    if (rendered.len() > MAX_SETTINGS_BYTES || refusal_bytes > MAX_SETTINGS_BYTES) && source != kept {
        let fallback = render(&settings(&base));
        if fallback.len() <= MAX_SETTINGS_BYTES {
            warn(
                &format!(
                    "drawbar: ignoring {} from {OVERRIDE_ENV}: with it the cargo lane's settings come to more than \
                 {MAX_SETTINGS_BYTES} bytes; the cargo lane keeps {shown}",
                    path.as_deref().unwrap_or(Path::new("")).display()
                )
                .replace('\n', "\\n")
                .replace('\r', "\\r"),
            );
            rendered = fallback;
            config = base;
            refused.clear();
            source = kept;
        }
    }
    if rendered.len() > MAX_SETTINGS_BYTES {
        warn(&format!(
            "drawbar: ignoring the cargo lane's settings from {source}: they come to more than {MAX_SETTINGS_BYTES} \
             bytes; the cargo lane uses the defaults"
        )
        .replace('\n', "\\n")
        .replace('\r', "\\r"));
        config = Config::default();
        rendered = render(&settings(&config));
        refused.clear();
        source = format!("{shown} (ignored; defaults)");
    }
    Run { settings: rendered, refused, source: source.replace(['\n', '\r'], " "), cargo: config.lane.cargo }
}

fn same_file(path: &Path, file: Option<&Path>) -> bool {
    file.is_some_and(|file| fs::canonicalize(path).ok().zip(fs::canonicalize(file).ok()).is_some_and(|(a, b)| a == b))
}

/// The value at the dotted `key` in `table`.
#[must_use]
pub fn lookup<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
    let mut parts = key.split('.');
    let mut value = table.get(parts.next()?)?;
    for part in parts {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

/// Sets the dotted `key` in `table` to `value`, making the tables on the way.
pub fn insert(table: &mut Table, key: &str, value: Value) {
    let mut parts: Vec<&str> = key.split('.').collect();
    let Some(last) = parts.pop() else { return };
    let mut at = table;
    for part in parts {
        let entry = at.entry(part.to_owned()).or_insert_with(|| Value::Table(Table::new()));
        if !entry.is_table() {
            *entry = Value::Table(Table::new());
        }
        let Value::Table(next) = entry else { return };
        at = next;
    }
    at.insert(last.to_owned(), value);
}

#[cfg(test)]
mod tests;
