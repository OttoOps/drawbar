//! Handing sandboxes out and taking them back.
//!
//! Each attempt lists boat's sandboxes, plans under the state lock, and calls boat only outside
//! it, under a [`Claim`] that frees the member again on any early return. A start, a resume or a
//! create, first passes the start budget under the start lock and leaves a [`Ticket`] counting it
//! until boat does.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::boat::{self, Kind, Sandbox, limit};
use super::budget::{self, Runtime};
use super::holder::Holder;
use super::names;
use super::shape;
use super::state::{Claim, Class, Data, Growth, Member, Policy, Start, Status, Ticket, Waiting, token};
use super::time::{now, now_ms};
use super::{Pool, REFUSED, TEMPFAIL, print_line};
use crate::config::pool::valid_slug;

/// How long a start waits for the start lock.
const START_LOCK_WAIT: Duration = Duration::from_secs(60);
/// How long a snapshot waits for boat to report its sandbox stopped.
const SNAPSHOT_STOP_WAIT: Duration = Duration::from_secs(600);
/// The shortest lease an agent may ask for.
const MIN_LEASE_SECS: u64 = 300;

/// An acquire, as `drawbar pool acquire` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// An agent sandbox of a shape.
    Agent {
        /// The `boat new` arguments.
        args: Vec<String>,
        /// `--ttl`: the lease in seconds.
        ttl: Option<u64>,
        /// `--wait`: seconds to wait for one.
        wait: Option<u64>,
        /// `--holder-pid`.
        holder: Option<u32>,
        /// `--group`: whose limits it counts against besides the class's.
        group: Option<String>,
    },
    /// A cargo-lane slot.
    Cargo(Cargo),
    /// Starts for a mutants batch.
    Mutants {
        /// `--count`.
        count: u64,
        /// `--holder-pid`.
        holder: Option<u32>,
    },
    /// A sandbox for one of cargo-lane's runs.
    OneShot(OneShot),
}

/// A cargo-lane slot acquire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cargo {
    /// `--repo`: `OWNER/REPO`.
    pub slug: String,
    /// `--from`: the snapshot a new slot is created from.
    pub from: String,
    /// `--prefer-create`: create in a free number, or in place of the least recently used stopped
    /// slot, before resuming one (ADR 0028).
    pub prefer_create: bool,
    /// `--avoid-id`: a sandbox not to hand out (ADR 0042).
    pub avoid_id: Option<String>,
    /// `--avoid-slot`: a slot name not to hand out (ADR 0042).
    pub avoid_slot: Option<String>,
    /// `--wait`: seconds to wait while every usable slot is held.
    pub wait: Option<u64>,
    /// `--ttl`: the auto-stop the slot is started or extended with, in place of
    /// `pool.cargo.ttl_secs`.
    pub ttl: Option<u64>,
    /// `--holder-pid`.
    pub holder: Option<u32>,
}

/// A one-shot acquire: a new sandbox for one run, one mutants shard or one golden build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneShot {
    /// `--name`: one of cargo-lane's one-shot names ([`names::ONE_SHOT_PREFIXES`]).
    pub name: String,
    /// `--from`: the snapshot it is created from.
    pub from: String,
    /// `--type`: the boat machine type, in place of `pool.cargo.type`.
    pub machine_type: Option<String>,
    /// `--ttl`: its auto-stop, in place of `pool.cargo.ttl_secs`.
    pub ttl: Option<u64>,
    /// `--batch`: the token of the mutants batch whose counted starts this create draws on, in
    /// place of a start of the cargo class's own.
    pub batch: Option<String>,
    /// `--holder-pid`.
    pub holder: Option<u32>,
}

impl Request {
    /// Parses the arguments after `drawbar pool acquire`.
    ///
    /// # Errors
    ///
    /// A message naming the first problem.
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let (class, rest) = args.split_first().ok_or("acquire needs a class: agent, cargo, mutants or oneshot")?;
        let mut flags: BTreeMap<&str, String> = BTreeMap::new();
        let mut switches: BTreeSet<&str> = BTreeSet::new();
        let mut boat_args = Vec::new();
        let valued: &[&str] = match class.as_str() {
            "agent" => &["--group", "--ttl", "--wait", "--holder-pid"],
            "cargo" => &["--repo", "--from", "--avoid-id", "--avoid-slot", "--wait", "--ttl", "--holder-pid"],
            "mutants" => &["--count", "--holder-pid"],
            "oneshot" => &["--name", "--from", "--type", "--ttl", "--batch", "--holder-pid"],
            other => return Err(format!("unknown pool class '{other}'")),
        };
        let mut i = 0;
        while i < rest.len() {
            let arg = rest[i].as_str();
            if arg == "--" && class == "agent" {
                boat_args = rest[i + 1..].to_vec();
                break;
            }
            let (name, joined) = arg.split_once('=').map_or((arg, None), |(n, v)| (n, Some(v.to_owned())));
            if let Some(&flag) = valued.iter().find(|&&f| f == name) {
                let value = match joined {
                    Some(v) => v,
                    None => {
                        i += 1;
                        rest.get(i).cloned().ok_or(format!("{flag} needs a value"))?
                    }
                };
                flags.insert(flag, value);
            } else if class == "cargo" && arg == "--prefer-create" {
                switches.insert("--prefer-create");
            } else {
                return Err(format!("unknown argument '{arg}' for acquire {class}"));
            }
            i += 1;
        }
        let number = |flag: &str| -> Result<Option<u64>, String> {
            flags
                .get(flag)
                .map(|v| v.parse::<u64>().map_err(|_| format!("{flag} needs a whole number, not '{v}'")))
                .transpose()
        };
        let holder = number("--holder-pid")?
            .map(|pid| {
                u32::try_from(pid).ok().filter(|p| *p > 0).ok_or(format!("--holder-pid {pid} is not a process id"))
            })
            .transpose()?;
        let ttl =
            number("--ttl")?.map(|t| if t == 0 { Err("--ttl needs 1 or more seconds") } else { Ok(t) }).transpose()?;
        match class.as_str() {
            "agent" => {
                let group = flags.get("--group").cloned();
                if group.as_deref().is_some_and(|g| !names::plain(g)) {
                    return Err("--group needs a name of letters, digits, `.`, `_` and `-`".to_owned());
                }
                Ok(Self::Agent { args: boat_args, ttl, wait: number("--wait")?, holder, group })
            }
            "cargo" => {
                let slug = flags
                    .get("--repo")
                    .map(|s| s.to_ascii_lowercase())
                    .ok_or("acquire cargo needs --repo OWNER/REPO")?;
                if !valid_slug(&slug) {
                    return Err(format!("--repo '{slug}' is not OWNER/REPO"));
                }
                let from = flags
                    .get("--from")
                    .cloned()
                    .filter(|f| !f.is_empty())
                    .ok_or("acquire cargo needs --from SNAPSHOT")?;
                Ok(Self::Cargo(Cargo {
                    slug,
                    from,
                    prefer_create: switches.contains("--prefer-create"),
                    avoid_id: flags.get("--avoid-id").cloned().filter(|v| !v.is_empty()),
                    avoid_slot: flags.get("--avoid-slot").cloned().filter(|v| !v.is_empty()),
                    wait: number("--wait")?,
                    ttl,
                    holder,
                }))
            }
            "oneshot" => {
                let name = flags.get("--name").cloned().ok_or("acquire oneshot needs --name NAME")?;
                if names::parse(&name) != Some(names::Named::OneShot) {
                    return Err(format!(
                        "--name '{name}' is not a cargo-lane one-shot name such as cargo-lane-run-REPO-SECS-PID"
                    ));
                }
                let from = flags
                    .get("--from")
                    .cloned()
                    .filter(|f| names::plain(f))
                    .ok_or("acquire oneshot needs --from SNAPSHOT")?;
                let machine_type = flags.get("--type").cloned();
                if machine_type.as_deref().is_some_and(|t| !names::plain(t)) {
                    return Err("--type needs a boat machine type such as large".to_owned());
                }
                let batch = flags.get("--batch").cloned().filter(|b| !b.is_empty());
                Ok(Self::OneShot(OneShot { name, from, machine_type, ttl, batch, holder }))
            }
            _ => {
                let count =
                    number("--count")?.filter(|n| *n > 0).ok_or("acquire mutants needs --count N, 1 or more")?;
                Ok(Self::Mutants { count, holder })
            }
        }
    }
}

/// A sandbox handed out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// Its boat id.
    pub id: String,
    /// Its name in boat.
    pub name: String,
    /// `agent` or `cargo`.
    pub class: &'static str,
    /// `running`, `resumed` or `created`.
    pub via: &'static str,
    /// Whether it spent a boat start.
    pub started: bool,
    /// Seconds spent waiting for it.
    pub waited: u64,
    /// Whether its disk has finished hydrating, when known.
    pub hydrated: Option<bool>,
    /// When the lease ends, if its holder has not exited first.
    pub lease_until: Option<u64>,
    /// The process whose exit ends the lease.
    pub holder: Option<u32>,
    /// The lease's token, which `drawbar pool release` takes to end this lease and no later one.
    pub lease: Option<String>,
    /// The snapshot it was created from, for a slot the pool created.
    pub from: Option<String>,
    /// Class details: `repo` and `slot`, or `shape`.
    pub detail: Value,
}

impl Grant {
    /// As the JSON `drawbar pool acquire` prints.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut out = json!({
            "id": self.id, "name": self.name, "class": self.class, "via": self.via, "start": self.started,
            "waited": self.waited, "hydrated": self.hydrated, "leaseUntil": self.lease_until,
            "holderPid": self.holder, "lease": self.lease, "from": self.from,
        });
        if let (Some(out), Some(detail)) = (out.as_object_mut(), self.detail.as_object()) {
            out.extend(detail.clone());
        }
        out
    }
}

/// Why nothing was handed out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Why, in one line.
    pub why: String,
    /// Whether boat failed on a sandbox, so another sandbox may serve a retry (ADR 0042).
    pub retry: bool,
    /// The sandbox boat failed on.
    pub sandbox: Option<String>,
    /// The slot boat failed on.
    pub slot: Option<String>,
    /// Whether the pool never serves this request.
    pub refused: bool,
}

impl Refusal {
    /// Nothing now, with no sandbox at fault.
    #[must_use]
    pub fn now(why: impl Into<String>) -> Self {
        Self { why: why.into(), retry: false, sandbox: None, slot: None, refused: false }
    }

    /// As the JSON `drawbar pool acquire` prints.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({ "error": self.why, "retry": self.retry, "sandbox": self.sandbox, "slot": self.slot })
    }
}

/// Who an agent lease is for, as the `boat` shim names its caller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lessee {
    /// A digest of the caller's agent session or working directory, which only that caller
    /// matches when it hands the lease back.
    pub owner: Option<String>,
    /// The `--name` the caller gave `boat new`, which stands for the sandbox's id in its later calls.
    pub alias: Option<String>,
    /// The group whose limits the sandbox counts against while it is held.
    pub group: Option<String>,
}

/// What a `boat stop` or `boat delete` from the shim did with a pooled sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandBack {
    /// It ended the caller's lease, and the sandbox is free for the next agent, or marked for
    /// deletion when `retire` says so.
    Released {
        /// Its key.
        id: String,
        /// Its name in boat.
        name: String,
        /// Whether it is to be deleted rather than handed out again.
        retire: bool,
    },
    /// The sandbox is in the pool, but the caller holds no lease on it now.
    NotHeld {
        /// Its key.
        id: String,
        /// Its name in boat.
        name: String,
    },
    /// A `boat run` of the caller's holds it, and hands it back when its command ends.
    Running {
        /// Its key.
        id: String,
    },
    /// A cargo-lane slot or one-shot sandbox, which only cargo-lane hands back.
    Cargo {
        /// Its name in boat.
        name: String,
    },
    /// No pooled sandbox has that id or name, and it is none of the caller's names.
    Unknown,
}

/// A mutants batch's starts, counted until its holder exits or releases them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    /// The token `drawbar pool release` takes.
    pub token: String,
    /// The starts counted.
    pub count: u64,
}

enum Agent {
    Got(Grant),
    Again(Duration),
    Wait(String, Duration),
}

enum Plan {
    Reuse(String),
    Evict(String),
    Retire(String),
    Resume(String),
    Create(String),
    Wait(String),
}

enum Slot {
    Got(Grant),
    Nothing(String),
    Failed(Refusal),
    NoNumber,
}

fn hold_for(pid: Option<u32>) -> Result<Option<Holder>, Refusal> {
    pid.map(|pid| Holder::of(pid).ok_or_else(|| Refusal::now(format!("process {pid} is not running")))).transpose()
}

fn still_held(holder: Option<Holder>) -> Result<(), Refusal> {
    holder.filter(|h| !h.alive()).map_or(Ok(()), |gone| {
        Err(Refusal::now(format!("process {} exited before the pool gave it a sandbox", gone.pid)))
    })
}

fn lease_to(m: &mut Member, holder: Option<Holder>, ttl: u64, lessee: &Lessee) {
    lease(m, holder, ttl);
    m.owner.clone_from(&lessee.owner);
    m.alias.clone_from(&lessee.alias);
    m.group.clone_from(&lessee.group);
}

fn lease(m: &mut Member, holder: Option<Holder>, ttl: u64) {
    let t = now();
    m.status = Status::Leased;
    m.holder = holder;
    m.lease_until = Some(t.saturating_add(ttl));
    m.confirm_running(t);
    m.last_active = Some(t);
    m.lease = Some(token("lease"));
}

/// The sandbox `boat list` shows for `m`, by its id, unless boat names it something else now.
#[must_use]
pub fn listed<'a>(list: &'a BTreeMap<String, Sandbox>, m: &Member) -> Option<&'a Sandbox> {
    m.id.as_ref().and_then(|id| list.get(id)).filter(|sb| sb.name.is_empty() || sb.name == m.name)
}

fn kind_of(list: &BTreeMap<String, Sandbox>, m: &Member) -> Option<Kind> {
    listed(list, m).map(Sandbox::kind)
}

/// Brings the state in line with a `boat list` taken at `listed_at`: records which members run,
/// and forgets free or leased members boat no longer lists under their pool names. Returns what
/// it forgot.
pub fn observe(d: &mut Data, list: &BTreeMap<String, Sandbox>, listed_at: u64) -> Vec<Member> {
    let mut gone = Vec::new();
    d.members.retain(|_, m| {
        if m.id.is_none() {
            return true;
        }
        if let Some(sb) = listed(list, m) {
            m.running = sb.kind() == Kind::Running || (sb.kind() == Kind::Busy && m.budget_until.is_some());
            if m.status != Status::Starting && m.since <= listed_at {
                if sb.kind() == Kind::Stopped {
                    m.budget_until = None;
                } else {
                    m.budget_until = m.budget_until.max(sb.archive_after);
                }
            }
            return true;
        }
        let settled = matches!(m.status, Status::Free | Status::Leased);
        if settled && m.created < listed_at && m.since < listed_at {
            gone.push(m.clone());
            return false;
        }
        true
    });
    gone
}

/// What the agent sandboxes of the pool take of its limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Load {
    /// Those that run, or that an acquire is starting or stopping.
    pub running: u64,
    /// The sizes of those, in halves of `default`.
    pub halves: u64,
    /// The sizes of those that run and that nobody holds.
    pub idle_halves: u64,
}

impl Load {
    /// The load of `d`'s agent sandboxes, as the last [`observe`] saw them.
    #[must_use]
    pub fn of(d: &Data) -> Self {
        let mut load = Self::default();
        for m in d.members.values() {
            let Class::Agent { options, .. } = &m.class else { continue };
            if m.status == Status::Free && !m.running {
                continue;
            }
            let halves = shape::half_sizes(options);
            load.running += 1;
            load.halves += halves;
            if m.running && m.available() {
                load.idle_halves += halves;
            }
        }
        load
    }
}

/// How many sandboxes of `d` the callers of `group` hold.
#[must_use]
pub fn held_by(d: &Data, group: &str) -> u64 {
    d.members.values().filter(|m| m.status != Status::Free && m.group.as_deref() == Some(group)).count() as u64
}

impl Pool<'_> {
    /// Counts `count` starts of `policy`, or of its group `group`, against the day's budget, under
    /// the start lock, and returns the ticket that keeps them counted until boat does.
    ///
    /// # Errors
    ///
    /// Why the budget refuses them, or why it could not be read.
    fn begin_start(
        &self,
        policy: Policy,
        group: Option<&str>,
        count: u64,
        holder: Option<Holder>,
        runtime: Option<Runtime<'_>>,
    ) -> Result<Ticket<'_>, String> {
        let _lock = self.store.start_lock(START_LOCK_WAIT)?;
        let read_ms = now_ms();
        let lim = boat::limits(self.boat)?;
        let token = token("start");
        self.store.with(|d| {
            let (in_flight, waiting) = (d.in_flight_since(read_ms), d.interactive_waiting());
            budget::verdict(&lim, self.cfg, policy, group, count, in_flight, waiting)?;
            let percent = budget::growth(&lim, self.cfg, in_flight, now());
            d.growth = Some(Growth { percent, at: now() });
            if policy == Policy::Agent {
                self.within_current_limits(d, &lim, group, in_flight, percent)?;
            }
            if let Some(runtime) = runtime {
                runtime.reserve(d, self.cfg, &lim, now())?;
            } else {
                budget::check_hours(&lim, self.cfg, budget::committed(d, self.cfg, now(), None))?;
            }
            d.starts.push(Start { token: token.clone(), policy, count, holder, at: now() });
            Ok::<_, String>(())
        })??;
        Ok(Ticket::new(self.store, token))
    }

    fn reserve_runtime(&self, runtime: Runtime<'_>, ticket: Option<Policy>) -> Result<(), String> {
        if self.cfg.min_plan_hours == 0 && ticket.is_none() {
            return Ok(());
        }
        let read_ms = now_ms();
        let lim = boat::limits(self.boat)?;
        self.store.with(|d| {
            if let Some(policy) = ticket {
                let others = d.in_flight_since(read_ms).saturating_sub(1);
                budget::verdict(&lim, self.cfg, policy, None, 1, others, false)?;
            }
            runtime.reserve(d, self.cfg, &lim, now())
        })?
    }

    fn cargo_runtime<'a>(&self, key: &'a str, seconds: u64, machine: Option<&str>) -> Runtime<'a> {
        let halves = shape::machine_halves(machine.or(Some(&self.cfg.cargo.machine_type)));
        Runtime { key, seconds, halves }
    }

    /// Whether the agent sandboxes that run, with the one this process is starting, stay within
    /// their limits as `lim` grows them to `percent` or eases them off ([`budget::ease`]). The plan
    /// for this start knew only an earlier reading. Easing never holds back one alone.
    fn within_current_limits(
        &self,
        d: &Data,
        lim: &boat::Limits,
        group: Option<&str>,
        in_flight: u64,
        percent: u64,
    ) -> Result<(), String> {
        let cfg = &self.cfg.agent.grown(percent);
        let keep = budget::reserve(self.cfg, Policy::Agent, group);
        let load = Load::of(d);
        let ease = budget::ease(lim, self.cfg, keep, in_flight, now()).filter(|_| load.running > 1);
        let now_of = |max: u64| ease.as_ref().map_or(max, |e| e.of(max));
        let over = |used: u64, max: Option<u64>| max.filter(|max| used > now_of(*max));
        let halves = cfg.max_running_size.map(|max| max.saturating_mul(2));
        let what = if let Some(max) = over(load.running, Some(cfg.max_running)) {
            format!("{} of {max} agent sandboxes", now_of(max))
        } else if let Some(max) = over(load.halves, halves) {
            format!("size {} of {}", shape::sizes(now_of(max)), shape::sizes(max))
        } else if let Some((name, max)) = group.and_then(|name| {
            let max = cfg.groups.get(name).and_then(|g| g.max_held);
            over(held_by(d, name), max).map(|max| (name, max))
        }) {
            format!("{} of {max} sandboxes of the {name} group", now_of(max))
        } else {
            return Ok(());
        };
        let why = ease.map_or_else(|| "the limits have not grown past that".to_owned(), |e| e.why);
        Err(format!("only {what} may run now, because {why}"))
    }

    /// Counts a mutants batch's starts, all of them before the first, and keeps them counted until
    /// `holder` exits or releases them.
    ///
    /// # Errors
    ///
    /// Why the batch may not start.
    pub fn mutants(&self, count: u64, holder: Option<Holder>) -> Result<Batch, Refusal> {
        let ticket = self.begin_start(Policy::Mutants, None, count, holder, None).map_err(Refusal::now)?;
        Ok(Batch { token: ticket.keep(), count })
    }

    /// Hands out an agent sandbox of the shape `args` give `boat new`, waiting up to `wait` seconds.
    ///
    /// # Errors
    ///
    /// [`Refusal`] when none comes free in time, or the shape is one the pool does not serve.
    pub fn agent(
        &self,
        args: &[String],
        ttl: Option<u64>,
        wait: u64,
        holder: Option<Holder>,
        lessee: &Lessee,
    ) -> Result<Grant, Refusal> {
        let request = shape::parse(args).map_err(|refused| Refusal {
            refused: true,
            ..Refusal::now(format!("`boat {}` is not served by the pool", refused.0))
        })?;
        let cfg = &self.cfg.agent;
        let size = shape::half_sizes(&request.options);
        let widest = cfg.max_running_size.filter(|max| size > max.saturating_mul(2 * cfg.max_growth));
        if let Some(max) = widest {
            let why = format!("the sandbox counts as {}, over pool.agent.max_running_size={max}", shape::sizes(size));
            return Err(Refusal { refused: true, ..Refusal::now(why) });
        }
        let ttl = ttl.or(request.ttl).unwrap_or(cfg.lease_secs).max(MIN_LEASE_SECS).min(cfg.lease_max_secs);
        let backstop = ttl + self.cfg.hot_idle_secs.saturating_mul(cfg.max_growth) + 600;
        let began = Instant::now();
        let deadline = began + Duration::from_secs(wait);
        let mut waiting = None;
        let mut noted: Option<Instant> = None;
        loop {
            let (why, pause) = match self.agent_attempt(&request, ttl, backstop, holder, lessee)? {
                Agent::Got(grant) => return Ok(Grant { waited: began.elapsed().as_secs(), ..grant }),
                Agent::Again(pause) if pause.is_zero() => continue,
                Agent::Again(pause) => ("a pool sandbox could not be changed".to_owned(), pause),
                Agent::Wait(why, pause) => (why, pause),
            };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Refusal::now(format!("no sandbox came free in {wait} s ({why}); try again later")));
            }
            if waiting.is_none() {
                waiting = Waiting::begin(self.store, Policy::Agent, self.me).ok();
            }
            if noted.is_none_or(|at| at.elapsed() >= Duration::from_secs(30)) {
                (self.say)(&format!("waiting for a sandbox: {why}; up to {} s more", left.as_secs()));
                noted = Some(Instant::now());
            }
            thread::sleep(pause.min(left));
        }
    }

    fn agent_attempt(
        &self,
        req: &shape::Request,
        ttl: u64,
        backstop: u64,
        holder: Option<Holder>,
        lessee: &Lessee,
    ) -> Result<Agent, Refusal> {
        let group = lessee.group.as_deref();
        let listed_at = now();
        let list = match boat::list(self.boat) {
            Ok(list) => list,
            Err(why) => return Ok(Agent::Wait(why, Duration::from_secs(15))),
        };
        let plan = self
            .store
            .with(|d| {
                observe(d, &list, listed_at);
                self.plan_agent(d, req, &list, group)
            })
            .map_err(Refusal::now)?;
        let seconds = backstop;
        let halves = shape::half_sizes(&req.options);
        let backstop = backstop.to_string();
        match plan {
            Plan::Wait(why) => Ok(Agent::Wait(why, Duration::from_secs(5))),
            Plan::Evict(key) => {
                let claim = Claim::new(self.store, key.clone(), self.me);
                if self.boat.call(&["stop", &key, "--json"], limit::STOP).ok {
                    let _ = claim.finish(|m| {
                        m.free();
                        m.running = false;
                    });
                    return Ok(Agent::Again(Duration::ZERO));
                }
                Ok(Agent::Again(Duration::from_secs(5)))
            }
            Plan::Retire(key) => {
                let claim = Claim::new(self.store, key.clone(), self.me);
                let deleted = self.delete(claim, &key, "to stay under pool.agent.max_members");
                Ok(Agent::Again(if deleted { Duration::ZERO } else { Duration::from_secs(5) }))
            }
            Plan::Reuse(key) => {
                let claim = Claim::new(self.store, key.clone(), self.me);
                if let Err(why) = self.reserve_runtime(Runtime { key: &key, seconds, halves }, None) {
                    return Ok(Agent::Wait(why, Duration::from_secs(15)));
                }
                let extended = self.boat.call(&["extend", &key, "--ttl", &backstop, "--json"], limit::CHANGE).ok;
                if extended {
                    let grant = claim.finish(|m| {
                        lease_to(m, holder, ttl, lessee);
                        self.agent_grant(m, "running", false)
                    });
                    return grant.map(Agent::Got).map_err(Refusal::now);
                }
                match boat::info(self.boat, &key) {
                    None => {
                        let _ = claim.forget();
                        Ok(Agent::Again(Duration::ZERO))
                    }
                    Some(sb) if sb.kind() == Kind::Stopped => {
                        drop(claim);
                        Ok(Agent::Again(Duration::ZERO))
                    }
                    Some(_) => {
                        let _ = claim.finish(|m| {
                            m.retire = true;
                            m.free();
                        });
                        Ok(Agent::Again(Duration::from_secs(1)))
                    }
                }
            }
            Plan::Resume(key) => {
                let claim = Claim::new(self.store, key.clone(), self.me);
                let runtime = Runtime { key: claim.key(), seconds, halves };
                let ticket = match self.begin_start(Policy::Agent, group, 1, Some(self.me), Some(runtime)) {
                    Ok(ticket) => ticket,
                    Err(why) => {
                        return Ok(Agent::Wait(format!("cannot start a sandbox: {why}"), Duration::from_secs(15)));
                    }
                };
                let answer = self.boat.call(&["resume", &key, "--ttl", &backstop, "--json"], limit::START);
                drop(ticket);
                if answer.ok {
                    let grant = claim.finish(|m| {
                        lease_to(m, holder, ttl, lessee);
                        self.agent_grant(m, "resumed", true)
                    });
                    return grant.map(Agent::Got).map_err(Refusal::now);
                }
                let err = boat::last_error(&answer.text);
                if ["expired", "not_found", "not found"].iter().any(|e| err.contains(e)) {
                    let _ = claim.forget();
                } else {
                    drop(claim);
                }
                self.start_failed(&err)
            }
            Plan::Create(key) => {
                let mut claim = Claim::new(self.store, key, self.me);
                let runtime = Runtime { key: claim.key(), seconds, halves };
                let ticket = match self.begin_start(Policy::Agent, group, 1, Some(self.me), Some(runtime)) {
                    Ok(ticket) => ticket,
                    Err(why) => {
                        return Ok(Agent::Wait(format!("cannot start a sandbox: {why}"), Duration::from_secs(15)));
                    }
                };
                let name = claim.key().trim_start_matches("pending-").to_owned();
                let mut args: Vec<String> = vec!["new".to_owned()];
                args.extend(shape::to_args(&req.options));
                args.extend(["--ttl".to_owned(), backstop, "--json".to_owned(), "--name".to_owned(), name]);
                let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                let answer = self.boat.call(&argv, limit::START);
                drop(ticket);
                match boat::ready_id(&answer.text).filter(|_| answer.ok) {
                    Some(id) => {
                        claim.set_id(&id).map_err(Refusal::now)?;
                        let grant = claim.finish(|m| {
                            lease_to(m, holder, ttl, lessee);
                            self.agent_grant(m, "created", true)
                        });
                        grant.map(Agent::Got).map_err(Refusal::now)
                    }
                    None => {
                        self.discard(claim, &answer.text);
                        self.start_failed(&boat::last_error(&answer.text))
                    }
                }
            }
        }
    }

    /// Deletes what a failed `boat new` left, when its answer names an id, and returns that id. When
    /// the delete fails too, keeps the sandbox as a member marked for deletion, for the reaper.
    fn discard(&self, mut claim: Claim<'_>, text: &str) -> Option<String> {
        let Some(id) = boat::any_id(text) else {
            if boat::rejected_create(text) {
                let _ = claim.forget();
            } else {
                (self.say)(
                    "boat did not confirm creation. Keeping the slot and its runtime reserved through auto-stop",
                );
            }
            return None;
        };
        if self.boat.call(&["delete", &id, "--yes", "--json"], limit::CHANGE).ok {
            let _ = claim.forget();
        } else if claim.set_id(&id).is_ok() {
            let _ = claim.finish(|m| {
                m.retire = true;
                m.free();
            });
            (self.say)(&format!("could not delete the failed create {id}; the reaper will retry"));
        }
        Some(id)
    }

    fn start_failed(&self, err: &str) -> Result<Agent, Refusal> {
        if !boat::soft_error(err) {
            (self.say)(&format!("boat refused the start: {err}"));
        }
        Ok(Agent::Wait(format!("the last start failed: {err}"), Duration::from_secs(15)))
    }

    fn agent_grant(&self, m: &Member, via: &'static str, started: bool) -> Grant {
        let (shape, options) = match &m.class {
            Class::Agent { shape, options } => (shape.clone(), shape::describe(options)),
            Class::Cargo { .. } | Class::OneShot => (String::new(), String::new()),
        };
        Grant {
            id: m.key(),
            name: m.name.clone(),
            class: "agent",
            via,
            started,
            waited: 0,
            hydrated: None,
            lease_until: if m.holder.is_some() { None } else { m.lease_until },
            holder: m.holder.map(|h| h.pid),
            lease: m.lease.clone(),
            from: None,
            detail: json!({ "shape": shape, "options": options }),
        }
    }

    fn plan_agent(
        &self,
        d: &mut Data,
        req: &shape::Request,
        list: &BTreeMap<String, Sandbox>,
        group: Option<&str>,
    ) -> Plan {
        let cfg = &self.cfg.agent.grown(d.grown(now(), self.cfg.agent.max_growth));
        if let Some(name) = group {
            let max = cfg.groups.get(name).and_then(|g| g.max_held);
            if let Some(max) = max.filter(|max| held_by(d, name) >= *max) {
                return Plan::Wait(format!("the {name} group holds its limit of {max} sandboxes"));
            }
        }
        let load = Load::of(d);
        let size = shape::half_sizes(&req.options);
        let room = cfg.max_running_size.map_or(u64::MAX, |max| max.saturating_mul(2));
        let agents: Vec<(&String, &Member)> =
            d.members.iter().filter(|(_, m)| matches!(m.class, Class::Agent { .. })).collect();
        let shape_of = |m: &Member| match &m.class {
            Class::Agent { shape, .. } => shape.clone(),
            Class::Cargo { .. } | Class::OneShot => String::new(),
        };
        let pick = |want: Kind, same_shape: bool, newest: bool| {
            let found = agents
                .iter()
                .filter(|(_, m)| m.available() && kind_of(list, m) == Some(want))
                .filter(|(_, m)| !same_shape || shape_of(m) == req.id);
            let found =
                if newest { found.max_by_key(|(_, m)| m.released) } else { found.min_by_key(|(_, m)| m.released) };
            found.map(|(k, _)| (*k).clone())
        };
        let members = agents.len() as u64;
        let (plan, status) = if let Some(key) = pick(Kind::Running, true, true) {
            (Plan::Reuse(key), Status::Starting)
        } else if load.halves - load.idle_halves + size > room {
            let used = shape::sizes(load.halves - load.idle_halves);
            return Plan::Wait(format!("pool sandboxes in use add up to {used} of size {}", shape::sizes(room)));
        } else if load.running >= cfg.max_running || load.halves + size > room {
            match pick(Kind::Running, false, false) {
                Some(key) => (Plan::Evict(key), Status::Stopping),
                None => return Plan::Wait(format!("all {} pool sandboxes are in use", cfg.max_running)),
            }
        } else if let Some(key) = pick(Kind::Stopped, true, true) {
            (Plan::Resume(key), Status::Starting)
        } else if members >= cfg.max_members {
            match pick(Kind::Stopped, false, false) {
                Some(key) => (Plan::Retire(key), Status::Stopping),
                None => return Plan::Wait(format!("the pool holds its limit of {} sandboxes", cfg.max_members)),
            }
        } else {
            let taken: BTreeSet<&str> =
                d.members.values().map(|m| m.name.as_str()).chain(list.values().map(|s| s.name.as_str())).collect();
            let name =
                (1..).map(|n| names::agent(&req.id, n)).find(|n| !taken.contains(n.as_str())).unwrap_or_default();
            let class = Class::Agent { shape: req.id.clone(), options: shape::redacted(&req.options) };
            let mut member = Member::pending(name, class, self.me, None);
            member.group = group.map(str::to_owned);
            let key = member.key();
            d.members.insert(key.clone(), member);
            return Plan::Create(key);
        };
        let key = match &plan {
            Plan::Reuse(k) | Plan::Evict(k) | Plan::Retire(k) | Plan::Resume(k) | Plan::Create(k) => k.clone(),
            Plan::Wait(_) => return plan,
        };
        if let Some(m) = d.members.get_mut(&key) {
            m.take(status, self.me);
            m.group = group.filter(|_| status == Status::Starting).map(str::to_owned);
        }
        plan
    }

    /// Deletes the claimed member `key`, recording `why`. A failed delete leaves it free and marked
    /// for deletion, for the reaper. Returns whether boat deleted it.
    pub fn delete(&self, claim: Claim<'_>, id: &str, why: &str) -> bool {
        let name = self.store.read().ok().and_then(|d| d.members.get(claim.key()).map(|m| m.name.clone()));
        let name = name.unwrap_or_else(|| id.to_owned());
        if self.boat.call(&["delete", id, "--yes", "--json"], limit::CHANGE).ok {
            let _ = claim.forget();
            (self.say)(&format!("deleted pool sandbox {name} ({id}): {why}"));
            true
        } else {
            let _ = claim.finish(|m| {
                m.retire = true;
                m.free();
            });
            (self.say)(&format!("could not delete pool sandbox {name} ({id}); the reaper will retry"));
            false
        }
    }

    /// Hands out one of `req.slug`'s cargo-lane slots (ADR 0019, ADR 0028, ADR 0042). It stops
    /// waiting, and starts nothing, once `holder` exits.
    ///
    /// # Errors
    ///
    /// [`Refusal`] with `retry` when boat failed on a sandbox, and without it when no slot is
    /// usable now or `holder` exited.
    pub fn cargo(&self, req: &Cargo, wait: u64, holder: Option<Holder>) -> Result<Grant, Refusal> {
        if self.cfg.cargo.slots_for(&req.slug) == 0 {
            let why = format!("the config gives {} no pool slots", req.slug);
            return Err(Refusal { refused: true, ..Refusal::now(why) });
        }
        let began = Instant::now();
        let deadline = began + Duration::from_secs(wait);
        let mut waiting = None;
        let mut said = false;
        loop {
            still_held(holder)?;
            let attempt = Instant::now();
            let (why, held) = match self.cargo_attempt(req, holder) {
                Ok(Ok(grant)) => return Ok(Grant { waited: attempt.duration_since(began).as_secs(), ..grant }),
                Ok(Err(nothing)) => nothing,
                Err(refusal) => return Err(refusal),
            };
            let left = deadline.saturating_duration_since(Instant::now());
            if !held {
                return Err(Refusal::now(why));
            }
            if left.is_zero() {
                let why = if said { format!("every pool sandbox stayed busy for {wait} s") } else { why };
                return Err(Refusal::now(why));
            }
            if !said {
                (self.say)(&format!(
                    "every usable pool sandbox for {} is busy; waiting up to {wait} s for one",
                    req.slug
                ));
                said = true;
            }
            if waiting.is_none() {
                waiting = Waiting::begin(self.store, Policy::Cargo, self.me).ok();
            }
            thread::sleep(Duration::from_secs(5).min(left));
        }
    }

    fn cargo_attempt(&self, req: &Cargo, holder: Option<Holder>) -> Result<Result<Grant, (String, bool)>, Refusal> {
        let listed_at = now();
        let list = boat::list(self.boat).map_err(|why| Refusal { retry: true, ..Refusal::now(why) })?;
        let repo = names::cargo_repo(&req.slug);
        let max = u32::try_from(self.cfg.cargo.slots_for(&req.slug)).unwrap_or(u32::MAX);
        let avoided = |m: &Member| {
            req.avoid_id.as_deref().is_some_and(|a| m.id.as_deref() == Some(a))
                || req.avoid_slot.as_deref() == Some(m.name.as_str())
        };
        let (deletes, take, stopped, held) = self
            .store
            .with(|d| {
                observe(d, &list, listed_at);
                let mut deletes = Vec::new();
                for (key, m) in &mut d.members {
                    let Class::Cargo { slug, slot } = &m.class else { continue };
                    if *slug != req.slug || m.status != Status::Free {
                        continue;
                    }
                    if m.id.as_ref().is_some_and(|id| list.contains_key(id)) && listed(&list, m).is_none() {
                        continue;
                    }
                    let why = if *slot > max {
                        format!("it is above pool.cargo.slots={max}")
                    } else if m.retire && kind_of(&list, m) != Some(Kind::Busy) {
                        "it was marked for deletion".to_owned()
                    } else {
                        continue;
                    };
                    m.take(Status::Stopping, self.me);
                    deletes.push((key.clone(), why));
                }
                let mine =
                    |m: &Member| matches!(&m.class, Class::Cargo { slug, slot } if *slug == req.slug && *slot <= max);
                let mut held = d.members.values().any(|m| {
                    mine(m) && !avoided(m) && (m.status != Status::Free || kind_of(&list, m) == Some(Kind::Busy))
                });
                let usable: Vec<&Member> =
                    d.members.values().filter(|m| mine(m) && m.available() && !avoided(m)).collect();
                let by_use = |want: Kind| {
                    let mut found: Vec<&Member> =
                        usable.iter().copied().filter(|m| kind_of(&list, m) == Some(want)).collect();
                    found.sort_by(|a, b| b.released.cmp(&a.released).then(a.name.cmp(&b.name)));
                    found.into_iter().map(Member::key).collect::<Vec<_>>()
                };
                let running = by_use(Kind::Running);
                let stopped = by_use(Kind::Stopped);
                held |= usable.iter().any(|m| kind_of(&list, m) == Some(Kind::Busy));
                let take = running.into_iter().next().inspect(|key| {
                    if let Some(m) = d.members.get_mut(key) {
                        m.take(Status::Starting, self.me);
                    }
                });
                (deletes, take, stopped, held)
            })
            .map_err(Refusal::now)?;
        let deleted = RefCell::new(BTreeSet::new());
        for (key, why) in deletes {
            let claim = Claim::new(self.store, key.clone(), self.me);
            if self.delete(claim, &key, &why) {
                deleted.borrow_mut().insert(key);
            }
        }
        let ttl = req.ttl.unwrap_or(self.cfg.cargo.ttl_secs);
        if let Some(key) = take {
            let hydrated = list.get(&key).and_then(|s| s.hydrated);
            let claim = Claim::new(self.store, key.clone(), self.me);
            self.reserve_runtime(self.cargo_runtime(&key, ttl, None), None).map_err(Refusal::now)?;
            if !self.boat.call(&["extend", &key, "--ttl", &ttl.to_string(), "--json"], limit::CHANGE).ok {
                let name = self
                    .store
                    .read()
                    .ok()
                    .and_then(|d| d.members.get(&key).map(|m| m.name.clone()))
                    .unwrap_or_default();
                match boat::info(self.boat, &key) {
                    None => {
                        let _ = claim.forget();
                    }
                    Some(sb) if sb.kind() == Kind::Stopped => {
                        drop(claim);
                        return Ok(Err((format!("boat extend of {key} failed"), true)));
                    }
                    Some(_) => {
                        self.delete(claim, &key, "boat could not extend it");
                    }
                }
                return Err(Refusal {
                    why: format!("boat extend of {key} failed"),
                    retry: true,
                    sandbox: Some(key),
                    slot: Some(name),
                    refused: false,
                });
            }
            let grant = claim.finish(|m| {
                lease(m, holder, ttl);
                self.cargo_grant(m, "running", false, hydrated, &req.slug)
            });
            return grant.map(Ok).map_err(Refusal::now);
        }
        let slot_of = |name: &str| match names::parse(name) {
            Some(names::Named::Cargo { repo: r, slot }) if r == repo => Some(slot),
            _ => None,
        };
        let avoided_slot = req.avoid_slot.as_deref().and_then(slot_of);
        let taken = |d: &Data| -> BTreeSet<u32> {
            let in_state = d.members.values().filter_map(|m| match &m.class {
                Class::Cargo { slug, slot } if *slug == req.slug => Some(*slot),
                _ => None,
            });
            let in_boat = list.values().filter(|s| !deleted.borrow().contains(&s.id)).filter_map(|s| slot_of(&s.name));
            in_state.chain(in_boat).chain(avoided_slot).collect()
        };
        if req.prefer_create && !stopped.is_empty() {
            match self.cargo_create(req, holder, max, &taken, None) {
                Slot::NoNumber => {}
                other => return self.slot_result(other, held),
            }
            match self.cargo_replace(req, holder, &stopped, &taken) {
                Slot::NoNumber => {}
                other => return self.slot_result(other, held),
            }
        }
        for key in &stopped {
            let Some(claim) = self.claim_if_free(key) else { continue };
            still_held(holder)?;
            let runtime = self.cargo_runtime(key, ttl, None);
            let ticket = match self.begin_start(Policy::Cargo, None, 1, Some(self.me), Some(runtime)) {
                Ok(ticket) => ticket,
                Err(why) => return Ok(Err((why, held))),
            };
            let answer = self.boat.call(&["resume", key, "--ttl", &ttl.to_string(), "--json"], limit::START);
            drop(ticket);
            let name =
                self.store.read().ok().and_then(|d| d.members.get(key).map(|m| m.name.clone())).unwrap_or_default();
            if answer.ok {
                let grant = claim.finish(|m| {
                    lease(m, holder, ttl);
                    self.cargo_grant(m, "resumed", true, None, &req.slug)
                });
                return grant.map(Ok).map_err(Refusal::now);
            }
            if answer.text.contains("snapshot_data_expired") {
                if self.delete(claim, key, "it lost its snapshot") {
                    deleted.borrow_mut().insert(key.clone());
                }
                continue;
            }
            let err = boat::last_error(&answer.text);
            if boat::soft_error(&answer.text) {
                drop(claim);
                return Ok(Err((format!("boat resume: {err}"), held)));
            }
            self.delete(claim, key, "its resume failed");
            return Err(Refusal {
                why: format!("boat resume of {key} failed: {err}"),
                retry: true,
                sandbox: Some(key.clone()),
                slot: Some(name),
                refused: false,
            });
        }
        match self.cargo_create(req, holder, max, &taken, None) {
            Slot::NoNumber => Ok(Err((format!("no pool sandbox for {} is usable now", req.slug), held))),
            other => self.slot_result(other, held),
        }
    }

    fn slot_result(&self, slot: Slot, held: bool) -> Result<Result<Grant, (String, bool)>, Refusal> {
        match slot {
            Slot::Got(grant) => Ok(Ok(grant)),
            Slot::Nothing(why) => Ok(Err((why, held))),
            Slot::Failed(refusal) => Err(refusal),
            Slot::NoNumber => Ok(Err(("no free slot number".to_owned(), held))),
        }
    }

    fn claim_if_free(&self, key: &str) -> Option<Claim<'_>> {
        let taken = self
            .store
            .with(|d| match d.members.get_mut(key) {
                Some(m) if m.available() => {
                    m.take(Status::Starting, self.me);
                    true
                }
                _ => false,
            })
            .unwrap_or(false);
        taken.then(|| Claim::new(self.store, key.to_owned(), self.me))
    }

    fn cargo_replace(
        &self,
        req: &Cargo,
        holder: Option<Holder>,
        stopped: &[String],
        taken: &dyn Fn(&Data) -> BTreeSet<u32>,
    ) -> Slot {
        let max = u32::try_from(self.cfg.cargo.slots_for(&req.slug)).unwrap_or(u32::MAX);
        for key in stopped.iter().rev() {
            let Some(claim) = self.claim_if_free(key) else { continue };
            if let Err(refusal) = still_held(holder) {
                return Slot::Failed(refusal);
            }
            let runtime = self.cargo_runtime(key, req.ttl.unwrap_or(self.cfg.cargo.ttl_secs), None);
            let ticket = match self.begin_start(Policy::Cargo, None, 1, Some(self.me), Some(runtime)) {
                Ok(ticket) => ticket,
                Err(why) => return Slot::Nothing(why),
            };
            let (name, slot) = match self.store.read().ok().and_then(|d| d.members.get(key).cloned()) {
                Some(Member { name, class: Class::Cargo { slot, .. }, .. }) => (name, slot),
                _ => continue,
            };
            (self.say)(&format!("replacing stopped pool sandbox {name} ({key}) with a create from {}", req.from));
            if !self.boat.call(&["delete", key, "--yes", "--json"], limit::CHANGE).ok {
                (self.say)(&format!("could not delete {name} ({key}); resuming it instead"));
                return Slot::NoNumber;
            }
            let _ = claim.forget();
            return self.cargo_create(req, holder, max, taken, Some((slot, ticket)));
        }
        Slot::NoNumber
    }

    fn cargo_create(
        &self,
        req: &Cargo,
        holder: Option<Holder>,
        max: u32,
        taken: &dyn Fn(&Data) -> BTreeSet<u32>,
        replacing: Option<(u32, Ticket<'_>)>,
    ) -> Slot {
        let (want, ticket) = replacing.map_or((None, None), |(slot, ticket)| (Some(slot), Some(ticket)));
        let reserved = self.store.with(|d| {
            let slot = match want {
                Some(w) => {
                    let in_state = d
                        .members
                        .values()
                        .any(|m| matches!(&m.class, Class::Cargo { slug, slot } if *slug == req.slug && *slot == w));
                    (!in_state).then_some(w)?
                }
                None => {
                    let used = taken(d);
                    (1..=max).find(|n| !used.contains(n))?
                }
            };
            let class = Class::Cargo { slug: req.slug.clone(), slot };
            let member = Member::pending(names::cargo(&req.slug, slot), class, self.me, Some(req.from.clone()));
            let key = member.key();
            d.members.insert(key.clone(), member);
            Some(key)
        });
        let key = match reserved {
            Ok(Some(key)) => key,
            Ok(None) => return Slot::NoNumber,
            Err(why) => return Slot::Failed(Refusal::now(why)),
        };
        let mut claim = Claim::new(self.store, key, self.me);
        let ttl_secs = req.ttl.unwrap_or(self.cfg.cargo.ttl_secs);
        let runtime = self.cargo_runtime(claim.key(), ttl_secs, None);
        let ticket = match ticket {
            Some(ticket) => {
                if let Err(why) = self.reserve_runtime(runtime, Some(Policy::Cargo)) {
                    return Slot::Nothing(why);
                }
                ticket
            }
            None => {
                if let Err(refusal) = still_held(holder) {
                    return Slot::Failed(refusal);
                }
                match self.begin_start(Policy::Cargo, None, 1, Some(self.me), Some(runtime)) {
                    Ok(ticket) => ticket,
                    Err(why) => return Slot::Nothing(why),
                }
            }
        };
        let name = claim.key().trim_start_matches("pending-").to_owned();
        let ttl = ttl_secs.to_string();
        let args = [
            "new",
            "--from",
            &req.from,
            "--type",
            &self.cfg.cargo.machine_type,
            "--ttl",
            &ttl,
            "--no-env",
            "--name",
            &name,
            "--json",
        ];
        let answer = self.boat.call(&args, limit::START);
        drop(ticket);
        if let Some(id) = boat::ready_id(&answer.text).filter(|_| answer.ok) {
            if let Err(why) = claim.set_id(&id) {
                return Slot::Failed(Refusal::now(why));
            }
            let grant = claim.finish(|m| {
                lease(m, holder, ttl_secs);
                self.cargo_grant(m, "created", true, Some(false), &req.slug)
            });
            return grant.map_or_else(|why| Slot::Failed(Refusal::now(why)), Slot::Got);
        }
        let id = self.discard(claim, &answer.text);
        let err = boat::last_error(&answer.text);
        if boat::soft_error(&answer.text) {
            return Slot::Nothing(format!("boat new: {err}"));
        }
        Slot::Failed(Refusal {
            why: format!("boat new failed: {err}"),
            retry: true,
            sandbox: id,
            slot: Some(name),
            refused: false,
        })
    }

    fn cargo_grant(&self, m: &Member, via: &'static str, started: bool, hydrated: Option<bool>, slug: &str) -> Grant {
        let slot = match &m.class {
            Class::Cargo { slot, .. } => *slot,
            Class::Agent { .. } | Class::OneShot => 0,
        };
        Grant {
            id: m.key(),
            name: m.name.clone(),
            class: "cargo",
            via,
            started,
            waited: 0,
            hydrated,
            lease_until: if m.holder.is_some() { None } else { m.lease_until },
            holder: m.holder.map(|h| h.pid),
            lease: m.lease.clone(),
            from: m.from.clone(),
            detail: json!({ "repo": slug, "slot": format!("{slot:02}"), "manifest": m.manifest }),
        }
    }

    /// Hands back what `reference` names: the lease whose token it is, the mutants batch whose
    /// token it is, or the sandbox whose id or pool name it is, under whatever lease it has now. A
    /// lease that has already ended changes nothing. With `retire`, and always for a one-shot
    /// sandbox, deletes the sandbox.
    ///
    /// # Errors
    ///
    /// When nothing has that name, or another process is starting or stopping it.
    pub fn release(&self, reference: &str, retire: bool) -> Result<Value, String> {
        let batch = self.store.with(|d| {
            let found = d.starts.iter().any(|s| s.token == reference);
            d.end_starts(now_ms(), |s| s.token == reference);
            found
        })?;
        if batch {
            return Ok(json!({ "released": reference, "class": "mutants" }));
        }
        let found = self.store.with(|d| {
            let leased = d.members.iter().find(|(_, m)| m.lease.as_deref() == Some(reference));
            let key = match leased.map(|(key, _)| key.clone()) {
                Some(key) => key,
                None if reference.starts_with("lease-") => return Some(Ok(None)),
                None => d.find(reference).map(Member::key)?,
            };
            let m = d.members.get_mut(&key)?;
            if matches!(m.status, Status::Starting | Status::Stopping) {
                return Some(Err(format!("{} is being started or stopped by another process", m.name)));
            }
            let retire = retire || m.class == Class::OneShot;
            m.retire |= m.run().is_some_and(|run| run != self.me);
            m.release();
            if retire {
                m.retire = true;
                m.take(Status::Stopping, self.me);
            }
            Some(Ok(Some((key, m.name.clone(), m.class.name(), retire))))
        })?;
        let found = found.ok_or_else(|| format!("no pool sandbox or batch is named {reference}"))??;
        let Some((key, name, class, retire)) = found else {
            return Ok(json!({ "released": null, "lease": reference, "note": "that lease had already ended" }));
        };
        let mut out = json!({ "released": key, "name": name, "class": class, "retired": false });
        if retire {
            let deleted = self.delete(Claim::new(self.store, key.clone(), self.me), &key, "released for retirement");
            out["retired"] = json!(deleted);
        }
        Ok(out)
    }

    /// Hands back the sandbox `reference` names, by its id, its name or `owner`'s alias for it,
    /// when `owner` holds its lease now. A lease that ended, or that another caller or a `boat run`
    /// holds, stays as it is, so a late `boat delete` never takes a sandbox from the agent or the
    /// command that has it now.
    ///
    /// # Errors
    ///
    /// When the state cannot be read or written.
    pub fn hand_back(&self, reference: &str, owner: &str) -> Result<HandBack, String> {
        self.store.with(|d| {
            let Some(key) = d.find_for(reference, owner).map(Member::key) else { return HandBack::Unknown };
            let Some(m) = d.members.get_mut(&key) else { return HandBack::Unknown };
            if m.class.lane() {
                return HandBack::Cargo { name: m.name.clone() };
            }
            let name = m.name.clone();
            if m.status != Status::Leased || m.owner.as_deref() != Some(owner) {
                return HandBack::NotHeld { id: key, name };
            }
            if m.run().is_some() {
                return HandBack::Running { id: key };
            }
            m.release();
            HandBack::Released { id: key, name, retire: m.retire }
        })
    }

    /// Creates a sandbox for one of cargo-lane's runs, which is never handed out again. Its start
    /// counts against the cargo class's reserve, or is one of the starts the mutants batch
    /// `req.batch` counted, which moves to this create and leaves the count when boat answers it.
    /// A sandbox whose holder exited while boat started it is deleted at once.
    ///
    /// # Errors
    ///
    /// [`Refusal`] with `retry` when `boat new` failed, whatever its error, since a one-shot run
    /// retries on a new sandbox (ADR 0042), and without it when the budget or the batch refuses the
    /// start.
    pub fn oneshot(&self, req: &OneShot, holder: Option<Holder>) -> Result<Grant, Refusal> {
        let member = Member::pending(req.name.clone(), Class::OneShot, self.me, Some(req.from.clone()));
        let key = member.key();
        let added = self
            .store
            .with(|d| {
                let taken = d.find(&req.name).is_some();
                if !taken {
                    d.members.insert(key.clone(), member);
                }
                !taken
            })
            .map_err(Refusal::now)?;
        if !added {
            let why = format!("the pool already holds a sandbox named {}", req.name);
            return Err(Refusal { refused: true, ..Refusal::now(why) });
        }
        let mut claim = Claim::new(self.store, key, self.me);
        still_held(holder)?;
        let ttl = req.ttl.unwrap_or(self.cfg.cargo.ttl_secs);
        let runtime = self.cargo_runtime(claim.key(), ttl, req.machine_type.as_deref());
        let ticket = match &req.batch {
            Some(batch) => {
                self.reserve_runtime(runtime, Some(Policy::Mutants)).map_err(Refusal::now)?;
                match self.store.with(|d| d.draw(batch, self.me)).and_then(|result| result) {
                    Ok(drawn) => Ticket::new(self.store, drawn),
                    Err(why) => {
                        let _ = claim.forget();
                        return Err(Refusal::now(why));
                    }
                }
            }
            None => self.begin_start(Policy::Cargo, None, 1, Some(self.me), Some(runtime)).map_err(Refusal::now)?,
        };
        let ttl_text = ttl.to_string();
        let machine_type = req.machine_type.as_deref().unwrap_or(&self.cfg.cargo.machine_type);
        let args = [
            "new",
            "--from",
            &req.from,
            "--type",
            machine_type,
            "--ttl",
            &ttl_text,
            "--no-env",
            "--name",
            &req.name,
            "--json",
        ];
        let answer = self.boat.call(&args, limit::START);
        drop(ticket);
        if let Some(id) = boat::ready_id(&answer.text).filter(|_| answer.ok) {
            claim.set_id(&id).map_err(Refusal::now)?;
            if let Some(gone) = holder.filter(|h| !h.alive()) {
                self.delete(claim, &id, "its holder exited while boat started it");
                return Err(Refusal::now(format!("process {} exited while boat started {}", gone.pid, req.name)));
            }
            return claim
                .finish(|m| {
                    lease(m, holder, ttl);
                    oneshot_grant(m)
                })
                .map_err(Refusal::now);
        }
        let id = self.discard(claim, &answer.text);
        Err(Refusal {
            why: format!("boat new failed: {}", boat::last_error(&answer.text)),
            retry: true,
            sandbox: id,
            slot: Some(req.name.clone()),
            refused: false,
        })
    }

    /// Saves the one-shot sandbox that lease `lease` holds as snapshot `name`, then deletes it,
    /// saved or not: it stops the sandbox and waits for boat to report it stopped first.
    ///
    /// # Errors
    ///
    /// When no one-shot sandbox holds that lease, the state cannot be used, or the snapshot was
    /// not saved.
    pub fn snapshot(&self, lease: &str, name: &str) -> Result<Value, String> {
        let found = self.store.with(|d| {
            let m = d.members.values_mut().find(|m| m.lease.as_deref() == Some(lease) && m.status == Status::Leased)?;
            if m.class != Class::OneShot {
                return Some(Err(format!("{} is not a one-shot sandbox", m.name)));
            }
            m.retire = true;
            m.take(Status::Stopping, self.me);
            Some(Ok(m.key()))
        })?;
        let key = found.ok_or_else(|| format!("no one-shot sandbox holds lease {lease} now"))??;
        let claim = Claim::new(self.store, key.clone(), self.me);
        let saved = self.stop_and_save(&key, name);
        let deleted = self.delete(claim, &key, "its golden build ended");
        saved.map_err(|why| format!("could not save {key} as snapshot {name}: {why}"))?;
        (self.say)(&format!("saved {key} as snapshot {name}"));
        Ok(json!({ "released": key, "class": "oneshot", "retired": deleted, "snapshot": name }))
    }

    fn stop_and_save(&self, id: &str, name: &str) -> Result<(), String> {
        let stop = self.boat.call(&["stop", id, "--json"], limit::STOP);
        if !stop.ok {
            return Err(format!("boat stop failed: {}", boat::last_error(&stop.text)));
        }
        let deadline = Instant::now() + SNAPSHOT_STOP_WAIT;
        while boat::info(self.boat, id).is_none_or(|sb| sb.kind() != Kind::Stopped) {
            if Instant::now() >= deadline {
                return Err(format!("boat did not report it stopped in {} s", SNAPSHOT_STOP_WAIT.as_secs()));
            }
            thread::sleep(Duration::from_secs(3));
        }
        let saved = self.boat.call(&["snapshot", id, name, "--json"], limit::START);
        if !saved.ok {
            return Err(format!("boat snapshot failed: {}", boat::last_error(&saved.text)));
        }
        Ok(())
    }

    /// Records `manifest` on the cargo-lane slot that lease `lease` holds: the digest of the
    /// manifest the lane synced into it, which its next sync trusts.
    ///
    /// # Errors
    ///
    /// When no slot holds that lease now, or the state cannot be used.
    pub fn note(&self, lease: &str, manifest: &str) -> Result<Value, String> {
        let noted = self.store.with(|d| {
            let m = d.members.values_mut().find(|m| m.lease.as_deref() == Some(lease) && m.status == Status::Leased)?;
            if !matches!(m.class, Class::Cargo { .. }) {
                return Some(Err(format!("{} is not a cargo-lane slot", m.name)));
            }
            m.manifest = Some(manifest.to_owned());
            Some(Ok(m.key()))
        })?;
        let key = noted.ok_or_else(|| format!("no cargo-lane slot holds lease {lease} now"))??;
        Ok(json!({ "noted": key, "lease": lease, "manifest": manifest }))
    }

    /// Records that the leased sandbox `reference` was used now, which keeps a lease no process
    /// holds from ending for idleness.
    ///
    /// # Errors
    ///
    /// When the state cannot be read or written.
    pub fn touch(&self, reference: &str) -> Result<bool, String> {
        self.store.with(|d| {
            let key = d.find(reference).map(Member::key);
            key.and_then(|k| d.members.get_mut(&k))
                .filter(|m| m.status == Status::Leased)
                .map(|m| m.last_active = Some(now()))
                .is_some()
        })
    }
}

fn oneshot_grant(m: &Member) -> Grant {
    Grant {
        id: m.key(),
        name: m.name.clone(),
        class: "oneshot",
        via: "created",
        started: true,
        waited: 0,
        hydrated: None,
        lease_until: if m.holder.is_some() { None } else { m.lease_until },
        holder: m.holder.map(|h| h.pid),
        lease: m.lease.clone(),
        from: m.from.clone(),
        detail: json!({}),
    }
}

/// Runs `drawbar pool acquire`.
pub fn run(pool: &Pool<'_>, request: &Request) -> ExitCode {
    let answer = match request {
        Request::Agent { args, ttl, wait, holder, group } => hold_for(*holder)
            .and_then(|h| {
                let lessee = Lessee { group: group.clone(), ..Lessee::default() };
                pool.agent(args, *ttl, wait.unwrap_or(pool.cfg.agent.wait_secs), h, &lessee)
            })
            .map(|g| g.to_json()),
        Request::Cargo(req) => hold_for(req.holder)
            .and_then(|h| pool.cargo(req, req.wait.unwrap_or(pool.cfg.cargo.wait_secs), h))
            .map(|g| g.to_json()),
        Request::Mutants { count, holder } => hold_for(*holder)
            .and_then(|h| pool.mutants(*count, h))
            .map(|b| json!({ "class": "mutants", "token": b.token, "count": b.count })),
        Request::OneShot(req) => hold_for(req.holder).and_then(|h| pool.oneshot(req, h)).map(|g| g.to_json()),
    };
    match answer {
        Ok(value) => {
            print_line(&value);
            ExitCode::SUCCESS
        }
        Err(refusal) => {
            (pool.say)(&refusal.why);
            print_line(&refusal.to_json());
            ExitCode::from(if refusal.refused { REFUSED } else { TEMPFAIL })
        }
    }
}

/// How `drawbar pool release` ends what it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// Hands it back to the pool.
    Release,
    /// Hands it back and deletes it.
    Retire,
    /// Saves a one-shot sandbox as this snapshot, then deletes it.
    Snapshot(String),
}

/// Runs `drawbar pool release`.
pub fn run_release(pool: &Pool<'_>, reference: &str, ending: &Ending) -> ExitCode {
    let answer = match ending {
        Ending::Release => pool.release(reference, false),
        Ending::Retire => pool.release(reference, true),
        Ending::Snapshot(name) => pool.snapshot(reference, name),
    };
    print_answer(pool, answer)
}

/// Runs `drawbar pool note`.
pub fn run_note(pool: &Pool<'_>, lease: &str, manifest: &str) -> ExitCode {
    print_answer(pool, pool.note(lease, manifest))
}

fn print_answer(pool: &Pool<'_>, answer: Result<Value, String>) -> ExitCode {
    match answer {
        Ok(value) => {
            print_line(&value);
            ExitCode::SUCCESS
        }
        Err(why) => {
            (pool.say)(&why);
            print_line(&json!({ "error": why }));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Request, String> {
        Request::parse(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_each_class() {
        assert_eq!(
            parse(&[
                "agent",
                "--group",
                "browser",
                "--ttl=600",
                "--holder-pid",
                "42",
                "--",
                "--type",
                "large",
                "--wait"
            ]),
            Ok(Request::Agent {
                args: vec!["--type".into(), "large".into(), "--wait".into()],
                ttl: Some(600),
                wait: None,
                holder: Some(42),
                group: Some("browser".into()),
            })
        );
        assert_eq!(
            parse(&[
                "cargo",
                "--repo",
                "Acme/Widgets",
                "--from",
                "golden-widgets",
                "--prefer-create",
                "--avoid-slot",
                "pool-cargo-widgets-02",
                "--wait",
                "0"
            ]),
            Ok(Request::Cargo(Cargo {
                slug: "acme/widgets".into(),
                from: "golden-widgets".into(),
                prefer_create: true,
                avoid_id: None,
                avoid_slot: Some("pool-cargo-widgets-02".into()),
                wait: Some(0),
                ttl: None,
                holder: None,
            }))
        );
        assert_eq!(parse(&["mutants", "--count", "8"]), Ok(Request::Mutants { count: 8, holder: None }));
        assert_eq!(
            parse(&[
                "oneshot",
                "--name",
                "cargo-lane-mutants-widgets-1796378400-42-3",
                "--from=golden-widgets",
                "--type",
                "xlarge",
                "--ttl",
                "14400",
                "--batch",
                "start-1-2",
                "--holder-pid",
                "42"
            ]),
            Ok(Request::OneShot(OneShot {
                name: "cargo-lane-mutants-widgets-1796378400-42-3".into(),
                from: "golden-widgets".into(),
                machine_type: Some("xlarge".into()),
                ttl: Some(14400),
                batch: Some("start-1-2".into()),
                holder: Some(42),
            }))
        );
    }

    #[test]
    fn rejects_bad_requests() {
        for (args, problem) in [
            (&["pets"][..], "unknown pool class"),
            (&[], "needs a class"),
            (&["cargo", "--from", "x"], "needs --repo"),
            (&["cargo", "--repo", "widgets", "--from", "x"], "not OWNER/REPO"),
            (&["cargo", "--repo", "acme/widgets"], "needs --from"),
            (&["mutants"], "needs --count"),
            (&["mutants", "--count", "0"], "needs --count"),
            (&["agent", "--ttl", "soon"], "whole number"),
            (&["agent", "--holder-pid", "0"], "not a process id"),
            (&["agent", "--prefer-create"], "unknown argument"),
            (&["cargo", "--repo"], "needs a value"),
            (&["cargo", "--repo", "acme/widgets", "--from", "x", "--ttl", "0"], "1 or more seconds"),
            (&["oneshot", "--from", "x"], "needs --name"),
            (&["oneshot", "--name", "mine", "--from", "x"], "not a cargo-lane one-shot name"),
            (&["oneshot", "--name", "pool-cargo-acme--widgets-01", "--from", "x"], "not a cargo-lane one-shot name"),
            (&["oneshot", "--name", "cargo-lane-run-widgets-1-2"], "needs --from"),
            (&["oneshot", "--name", "cargo-lane-run-widgets-1-2", "--from", "a b"], "needs --from"),
            (&["oneshot", "--name", "cargo-lane-run-widgets-1-2", "--from", "x", "--type", "-x;"], "machine type"),
            (&["oneshot", "--name", "cargo-lane-run-widgets-1-2", "--from", "x", "--count", "2"], "unknown argument"),
        ] {
            let err = parse(args).unwrap_err();
            assert!(err.contains(problem), "{args:?}: {err}");
        }
    }
}
