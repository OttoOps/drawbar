//! The `[pool]` table: the machine-wide boat pool (ADR 0041), its shared retirement rule (ADR
//! 0033), and one subtable per class of sandbox, each with its reserve against the one count of the
//! day's boat starts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use super::{ConfigError, count, expand, invalid, section};

/// Default `pool.hot_idle_secs`.
pub const DEFAULT_HOT_IDLE_SECS: u64 = 180;
/// Default `pool.retire_age_secs`.
pub const DEFAULT_RETIRE_AGE_SECS: u64 = 86_400;
/// Default `pool.stopped_retire_secs`.
pub const DEFAULT_STOPPED_RETIRE_SECS: u64 = 600;
/// Default `pool.min_plan_hours`.
pub const DEFAULT_MIN_PLAN_HOURS: u64 = 40;
/// The most slots `pool.cargo.slots` or `pool.cargo.repo_slots` may give one repository.
pub const MAX_CARGO_SLOTS: u64 = 99;

/// The `[pool]` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    /// `pool.enabled`: whether `drawbar install` puts the `boat` shim on `PATH` and enables the
    /// reaper. `false` takes them off again.
    pub enabled: bool,
    /// `pool.boat`: the real boat CLI, called by this absolute path, `~/` already expanded. `None`
    /// takes the one install recorded, else the first `boat` on `PATH` outside `~/.local/bin`, else
    /// `~/.ascii/bin/boat`, skipping drawbar and any path that runs through `~/.local/bin/boat`.
    pub boat: Option<PathBuf>,
    /// `pool.boat_config_home`: the directory the pool's own boat calls take as `XDG_CONFIG_HOME`,
    /// which holds the boat credential only the pool uses. `None` leaves boat's default.
    pub boat_config_home: Option<PathBuf>,
    /// `pool.hot_idle_secs`: how long a running sandbox nobody holds stays up before the reaper stops it.
    pub hot_idle_secs: u64,
    /// `pool.retire_age_secs`: a stopped sandbox created longer ago than this is deleted (ADR 0033).
    pub retire_age_secs: u64,
    /// `pool.stopped_retire_secs`: a sandbox stopped longer than this is deleted (ADR 0033).
    pub stopped_retire_secs: u64,
    /// `pool.min_plan_hours`: no class starts a sandbox while boat reports fewer included hours left.
    pub min_plan_hours: u64,
    /// `[pool.agent]`.
    pub agent: AgentClass,
    /// `[pool.cargo]`.
    pub cargo: CargoClass,
    /// `[pool.mutants]`.
    pub mutants: MutantsClass,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            enabled: true,
            boat: None,
            boat_config_home: None,
            hot_idle_secs: DEFAULT_HOT_IDLE_SECS,
            retire_age_secs: DEFAULT_RETIRE_AGE_SECS,
            stopped_retire_secs: DEFAULT_STOPPED_RETIRE_SECS,
            min_plan_hours: DEFAULT_MIN_PLAN_HOURS,
            agent: AgentClass::default(),
            cargo: CargoClass::default(),
            mutants: MutantsClass::default(),
        }
    }
}

/// `[pool.agent]`: every other agent's sandboxes, pooled by the shape of their `boat new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentClass {
    /// `pool.agent.start_reserve`: starts left today that this class never spends.
    pub start_reserve: u64,
    /// `pool.agent.hour_reserve`: starts left this hour that this class never spends.
    pub hour_reserve: u64,
    /// `pool.agent.max_running`: running sandboxes of this class at once.
    pub max_running: u64,
    /// `pool.agent.max_running_size`: what the running sandboxes of this class may add up to, in
    /// boat's `default` size. `None` leaves their sizes out of it.
    pub max_running_size: Option<u64>,
    /// `pool.agent.ease_below`: the percentage of boat's daily or hourly starts under which the
    /// running limits shrink with what is left, down to the reserve. 0 keeps them fixed.
    pub ease_below: u64,
    /// `pool.agent.max_growth`: how many times over the limits of this class and the time an idle
    /// sandbox stays up may grow while the plan's hours run ahead of its month. 1 keeps them.
    pub max_growth: u64,
    /// `pool.agent.max_members`: sandboxes of this class, running or stopped.
    pub max_members: u64,
    /// `pool.agent.lease_secs`: how long an acquire holds a sandbox when it names no time.
    pub lease_secs: u64,
    /// `pool.agent.lease_max_secs`: the longest lease an acquire may ask for.
    pub lease_max_secs: u64,
    /// `pool.agent.lease_idle_secs`: a lease no process holds ends after this long without use.
    pub lease_idle_secs: u64,
    /// `pool.agent.wait_secs`: how long an acquire waits for a sandbox before it gives up.
    pub wait_secs: u64,
    /// `[pool.agent.groups.NAME]`: tighter limits for the acquires that name a group.
    pub groups: BTreeMap<String, AgentGroup>,
}

impl AgentClass {
    /// These settings with every limit on running, kept and held sandboxes at `percent` of itself.
    #[must_use]
    pub fn grown(&self, percent: u64) -> Self {
        let grow = |n: u64| n.saturating_mul(percent) / 100;
        let mut out = self.clone();
        out.max_running = grow(self.max_running);
        out.max_running_size = self.max_running_size.map(grow);
        out.max_members = grow(self.max_members);
        for group in out.groups.values_mut() {
            group.max_held = group.max_held.map(grow);
        }
        out
    }
}

/// `[pool.agent.groups.NAME]`: limits on top of the class's for the acquires with `--group NAME`.
/// `None` leaves only the class's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentGroup {
    /// `max_held`: sandboxes the group's callers hold at once.
    pub max_held: Option<u64>,
    /// `start_reserve`, in place of the class's when it is higher.
    pub start_reserve: Option<u64>,
    /// `hour_reserve`, in place of the class's when it is higher.
    pub hour_reserve: Option<u64>,
}

impl Default for AgentClass {
    fn default() -> Self {
        Self {
            start_reserve: 150,
            hour_reserve: 0,
            max_running: 12,
            max_running_size: None,
            ease_below: 50,
            max_growth: 1,
            max_members: 24,
            lease_secs: 3600,
            lease_max_secs: 14_400,
            lease_idle_secs: 1800,
            wait_secs: 900,
            groups: BTreeMap::new(),
        }
    }
}

/// `[pool.cargo]`: cargo-lane's slots, per repository, which keep their warm `target/` (ADR 0019).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoClass {
    /// `pool.cargo.start_reserve`: starts left today that this class never spends.
    pub start_reserve: u64,
    /// `pool.cargo.slots`: slots per repository that `repo_slots` does not name.
    pub slots: u64,
    /// `pool.cargo.repo_slots`: slots for each `OWNER/REPO` named.
    pub repo_slots: BTreeMap<String, u64>,
    /// `pool.cargo.ttl_secs`: the auto-stop a slot is created or resumed with.
    pub ttl_secs: u64,
    /// `pool.cargo.wait_secs`: how long an acquire waits while every usable slot is held.
    pub wait_secs: u64,
    /// `pool.cargo.type`: the boat machine type a slot is created with.
    pub machine_type: String,
}

impl Default for CargoClass {
    fn default() -> Self {
        Self {
            start_reserve: 60,
            slots: 4,
            repo_slots: BTreeMap::new(),
            ttl_secs: 7200,
            wait_secs: 600,
            machine_type: "large".to_owned(),
        }
    }
}

impl CargoClass {
    /// The slot count for `slug`.
    #[must_use]
    pub fn slots_for(&self, slug: &str) -> u64 {
        self.repo_slots.iter().find(|(repo, _)| repo.eq_ignore_ascii_case(slug)).map_or(self.slots, |(_, n)| *n)
    }
}

/// `[pool.mutants]`: a batch of one-shot mutants shards, which can wait and so stops first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutantsClass {
    /// `pool.mutants.start_reserve`: starts that must still be left after the whole batch.
    pub start_reserve: u64,
}

impl Default for MutantsClass {
    fn default() -> Self {
        Self { start_reserve: 250 }
    }
}

/// Whether `slug` is `OWNER/REPO` with only letters, digits, `.`, `_` and `-` in each part.
#[must_use]
pub fn valid_slug(slug: &str) -> bool {
    slug.split_once('/').is_some_and(|(owner, repo)| valid_name(owner) && valid_name(repo))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(super) fn parse_pool(table: &Table, home: Option<&Path>, out: &mut Pool) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("pool.{name}");
        match name.as_str() {
            "enabled" => out.enabled = value.as_bool().ok_or_else(|| invalid(&key, "true or false", value))?,
            "boat" => out.boat = Some(path(&key, value, home)?),
            "boat_config_home" => out.boat_config_home = Some(path(&key, value, home)?),
            "hot_idle_secs" => out.hot_idle_secs = count(&key, value)?,
            "retire_age_secs" => out.retire_age_secs = count(&key, value)?,
            "stopped_retire_secs" => out.stopped_retire_secs = count(&key, value)?,
            "min_plan_hours" => out.min_plan_hours = count(&key, value)?,
            "agent" => parse_agent(section(&key, value)?, &mut out.agent)?,
            "cargo" => parse_cargo(section(&key, value)?, &mut out.cargo)?,
            "mutants" => parse_mutants(section(&key, value)?, &mut out.mutants)?,
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_agent(table: &Table, out: &mut AgentClass) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("pool.agent.{name}");
        match name.as_str() {
            "start_reserve" => out.start_reserve = count(&key, value)?,
            "hour_reserve" => out.hour_reserve = count(&key, value)?,
            "max_running" => out.max_running = positive(&key, value)?,
            "max_running_size" => out.max_running_size = Some(positive(&key, value)?),
            "ease_below" => {
                let percent = count(&key, value).ok().filter(|&n| n <= 100);
                out.ease_below = percent.ok_or_else(|| invalid(&key, "a whole number from 0 to 100", value))?;
            }
            "max_growth" => {
                let times = count(&key, value).ok().filter(|n| (1..=10).contains(n));
                out.max_growth = times.ok_or_else(|| invalid(&key, "a whole number from 1 to 10", value))?;
            }
            "max_members" => out.max_members = positive(&key, value)?,
            "lease_secs" => out.lease_secs = positive(&key, value)?,
            "lease_max_secs" => out.lease_max_secs = positive(&key, value)?,
            "lease_idle_secs" => out.lease_idle_secs = positive(&key, value)?,
            "wait_secs" => out.wait_secs = count(&key, value)?,
            "groups" => {
                for (group, value) in section(&key, value)? {
                    let key = format!("{key}.{group}");
                    if !valid_name(group) {
                        let problem = "must be named with letters, digits, `.`, `_` and `-`".to_owned();
                        return Err(ConfigError::Invalid { key, problem });
                    }
                    out.groups.insert(group.clone(), parse_group(&key, section(&key, value)?)?);
                }
            }
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_group(key: &str, table: &Table) -> Result<AgentGroup, ConfigError> {
    let mut out = AgentGroup::default();
    for (name, value) in table {
        let key = format!("{key}.{name}");
        match name.as_str() {
            "max_held" => out.max_held = Some(positive(&key, value)?),
            "start_reserve" => out.start_reserve = Some(count(&key, value)?),
            "hour_reserve" => out.hour_reserve = Some(count(&key, value)?),
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(out)
}

fn parse_cargo(table: &Table, out: &mut CargoClass) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("pool.cargo.{name}");
        match name.as_str() {
            "start_reserve" => out.start_reserve = count(&key, value)?,
            "slots" => out.slots = slot_count(&key, value)?,
            "repo_slots" => {
                let repos = section(&key, value)?;
                out.repo_slots = repos
                    .iter()
                    .map(|(slug, n)| {
                        let key = format!("{key}.{slug}");
                        if !valid_slug(slug) {
                            return Err(ConfigError::Invalid {
                                key,
                                problem: "must name a repository as OWNER/REPO".to_owned(),
                            });
                        }
                        Ok((slug.clone(), slot_count(&key, n)?))
                    })
                    .collect::<Result<_, _>>()?;
            }
            "ttl_secs" => out.ttl_secs = positive(&key, value)?,
            "wait_secs" => out.wait_secs = count(&key, value)?,
            "type" => {
                let what = "a boat machine type such as \"large\"";
                let text = value.as_str().ok_or_else(|| invalid(&key, what, value))?;
                let plain = !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
                out.machine_type = plain.then(|| text.to_owned()).ok_or_else(|| invalid(&key, what, value))?;
            }
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn parse_mutants(table: &Table, out: &mut MutantsClass) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = format!("pool.mutants.{name}");
        match name.as_str() {
            "start_reserve" => out.start_reserve = count(&key, value)?,
            _ => return Err(ConfigError::UnknownKey(key)),
        }
    }
    Ok(())
}

fn path(key: &str, value: &Value, home: Option<&Path>) -> Result<PathBuf, ConfigError> {
    let what = "an absolute path or a path starting with `~/`";
    let text = value.as_str().ok_or_else(|| invalid(key, what, value))?;
    expand(text, home).ok_or_else(|| invalid(key, what, value))
}

fn positive(key: &str, value: &Value) -> Result<u64, ConfigError> {
    count(key, value).ok().filter(|&n| n > 0).ok_or_else(|| invalid(key, "a whole number, 1 or more", value))
}

fn slot_count(key: &str, value: &Value) -> Result<u64, ConfigError> {
    count(key, value)
        .ok()
        .filter(|&n| n <= MAX_CARGO_SLOTS)
        .ok_or_else(|| invalid(key, &format!("a whole number from 0 to {MAX_CARGO_SLOTS}"), value))
}
