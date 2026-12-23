//! The one count of the day's boat starts, and each class's reserve against it.
//!
//! Every class reads the same `boat limits` and the same starts in flight, and may start a sandbox
//! only while more than its reserve would be left. The reserves are ordered so that the class that
//! can wait stops first: mutants at 250, other agents at 150, cargo-lane's slots at 60. A class that
//! can wait also stops while an agent is waiting for a sandbox. A group of agents can keep a higher
//! reserve than its class, and both can keep one of the hour's starts.
//!
//! Before those cutoffs the agent class's running limits ease off ([`ease`]), so it slows down while
//! starts or plan hours run low and speeds up again as boat's windows free them. They can also grow
//! ([`growth`]) while the plan has more hours left than its month can use.

use super::boat::Limits;
use super::shape;
use super::state::{Class, Data, Member, Policy, Status};
use crate::config::pool::Pool;

/// The boat starts a caller leaves for others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reserve {
    /// Of the day's.
    pub day: u64,
    /// Of the hour's.
    pub hour: u64,
}

/// The reserve `policy` keeps, or its group `group` when that is higher, from the config.
#[must_use]
pub fn reserve(cfg: &Pool, policy: Policy, group: Option<&str>) -> Reserve {
    match policy {
        Policy::Cargo => Reserve { day: cfg.cargo.start_reserve, hour: 0 },
        Policy::Agent => {
            let group = group.and_then(|g| cfg.agent.groups.get(g));
            Reserve {
                day: cfg.agent.start_reserve.max(group.and_then(|g| g.start_reserve).unwrap_or(0)),
                hour: cfg.agent.hour_reserve.max(group.and_then(|g| g.hour_reserve).unwrap_or(0)),
            }
        }
        Policy::Mutants => Reserve { day: cfg.mutants.start_reserve, hour: 0 },
    }
}

/// A plan's billing period, which boat gives only the end of.
const PERIOD_SECS: f64 = 30.0 * 86_400.0;

/// How far the agent class's running limits shrink.
#[derive(Debug, Clone, PartialEq)]
pub struct Ease {
    /// The part of each limit that stays, from 0 to 1.
    pub share: f64,
    /// What runs low.
    pub why: String,
}

impl Ease {
    /// `limit` shrunk, and never below 1.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss)]
    pub fn of(&self, limit: u64) -> u64 {
        ((limit as f64 * self.share).ceil() as u64).max(1)
    }
}

/// The part of the plan's hours that is left, next to the part of its month.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pace {
    hours: f64,
    month: f64,
}

impl Pace {
    /// The pace `lim` shows at `t`, when boat gives the plan's hours and the end of its period.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn of(lim: &Limits, t: u64) -> Option<Self> {
        let total = lim.plan_total.filter(|n| *n > 0.0)?;
        let left = lim.plan_ends?.saturating_sub(t) as f64;
        Some(Self { hours: lim.plan_hours? / total, month: (left / PERIOD_SECS).min(1.0) })
    }

    /// Above 1 while hours would be left over at the end of the month.
    fn ratio(self) -> f64 {
        self.hours / self.month.max(f64::EPSILON)
    }

    /// In words.
    #[must_use]
    pub fn why(self) -> String {
        format!("{:.0}% of the plan's hours are left for {:.0}% of its month", 100.0 * self.hours, 100.0 * self.month)
    }
}

/// How far the emptier of boat's windows of starts shrinks the limits: not at all while `below` of
/// it is left, then in a straight line down to the reserve `keep`.
#[allow(clippy::cast_precision_loss)]
fn low_window(lim: &Limits, keep: Reserve, in_flight: u64, below: f64) -> Option<Ease> {
    let window = |left: Option<u64>, limit: Option<u64>, keep: u64, name: &str| {
        let (left, limit, keep) = (left?.saturating_sub(in_flight) as f64, limit? as f64, keep as f64);
        let full = limit * below;
        (left < full && keep < full).then(|| Ease {
            share: ((left - keep) / (full - keep)).max(0.0),
            why: format!("{left} of boat's {limit} starts {name} are left"),
        })
    };
    let day = window(lim.day_remaining, lim.day_limit, keep.day, "today");
    let hour = window(lim.hour_remaining, lim.hour_limit, keep.hour, "this hour");
    day.into_iter().chain(hour).min_by(|a, b| a.share.total_cmp(&b.share))
}

/// How far the agent class's running limits shrink now, or `None` while nothing runs low: with the
/// emptier window of starts below `pool.agent.ease_below` percent, or with the plan's hours while a
/// smaller part of them is left than of the month they should last.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn ease(lim: &Limits, cfg: &Pool, keep: Reserve, in_flight: u64, t: u64) -> Option<Ease> {
    if cfg.agent.ease_below == 0 {
        return None;
    }
    let window = low_window(lim, keep, in_flight, cfg.agent.ease_below as f64 / 100.0);
    let plan = Pace::of(lim, t).filter(|p| p.ratio() < 1.0).map(|p| Ease { share: p.ratio(), why: p.why() });
    window.into_iter().chain(plan).min_by(|a, b| a.share.total_cmp(&b.share))
}

/// The percentage the agent class's limits grow to now, 100 for no growth: as far as the plan's
/// hours run ahead of its month, up to `pool.agent.max_growth` times, while at least half of the
/// day's and the hour's starts is left. Hours left at the end of the month are lost.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss)]
pub fn growth(lim: &Limits, cfg: &Pool, in_flight: u64, t: u64) -> u64 {
    let most = 100 * cfg.agent.max_growth;
    let counted = lim.day_limit.is_some() && lim.hour_limit.is_some();
    if most <= 100 || !counted || low_window(lim, Reserve { day: 0, hour: 0 }, in_flight, 0.5).is_some() {
        return 100;
    }
    Pace::of(lim, t).map_or(100, |p| ((100.0 * p.ratio()) as u64).clamp(100, most))
}

#[derive(Clone, Copy)]
pub(super) struct Runtime<'a> {
    pub key: &'a str,
    pub seconds: u64,
    pub halves: u64,
}

fn outstanding(m: &Member, cfg: &Pool, t: u64) -> u64 {
    if !m.running && !matches!(m.status, Status::Starting | Status::Leased) {
        return 0;
    }
    let halves = m.budget_halves.unwrap_or_else(|| match &m.class {
        Class::Agent { options, .. } => shape::half_sizes(options),
        Class::Cargo { .. } | Class::OneShot => shape::machine_halves(Some("xlarge")),
    });
    let from = if m.status == Status::Starting && m.holder.is_some() { m.since.min(t) } else { t };
    let until = m
        .budget_until
        .or(m.lease_until)
        .unwrap_or_else(|| if m.running { t.saturating_add(cfg.cargo.ttl_secs) } else { t });
    until.saturating_sub(from).saturating_mul(halves)
}

pub(super) fn committed(d: &Data, cfg: &Pool, t: u64, except: Option<&str>) -> u64 {
    d.members
        .iter()
        .filter(|(k, _)| Some(k.as_str()) != except)
        .map(|(_, m)| outstanding(m, cfg, t))
        .fold(0, u64::saturating_add)
}

pub(super) fn hours(half_seconds: u64) -> f64 {
    shape::sizes(half_seconds) / 3600.0
}

#[allow(clippy::cast_precision_loss)]
pub(super) fn check_hours(lim: &Limits, cfg: &Pool, reserved: u64) -> Result<(), String> {
    let left = lim.plan_hours.unwrap_or(0.0);
    let needed = hours(reserved);
    if cfg.min_plan_hours > 0 && left < cfg.min_plan_hours as f64 + needed {
        return Err(format!(
            "only {left} included boat hours are left, {needed:.3} needed through auto-stop (pool.min_plan_hours={})",
            cfg.min_plan_hours
        ));
    }
    Ok(())
}

impl Runtime<'_> {
    pub(super) fn reserve<'a>(
        self,
        d: &'a mut Data,
        cfg: &Pool,
        lim: &Limits,
        t: u64,
    ) -> Result<&'a mut Member, String> {
        let held = committed(d, cfg, t, Some(self.key));
        let m = d
            .members
            .get_mut(self.key)
            .filter(|m| m.status == Status::Starting)
            .ok_or_else(|| format!("the pool lost track of {}", self.key))?;
        let halves = if m.id.is_some() && matches!(m.class, Class::Cargo { .. }) {
            m.budget_halves.unwrap_or_else(|| shape::machine_halves(Some("xlarge")))
        } else {
            self.halves.max(m.budget_halves.unwrap_or(0))
        };
        let until = t.saturating_add(self.seconds).max(m.budget_until.unwrap_or(0));
        let cost = until.saturating_sub(t).saturating_mul(halves);
        check_hours(lim, cfg, held.saturating_add(cost))?;
        m.budget_until = Some(until);
        m.budget_halves = Some(halves);
        m.since = t;
        Ok(m)
    }
}

/// Whether `policy`, or its group `group`, may start `count` sandboxes now, with `in_flight` starts
/// boat may not count yet and `waiting` true while an acquire an agent waits on is waiting.
///
/// # Errors
///
/// Why not, in one line.
pub fn verdict(
    lim: &Limits,
    cfg: &Pool,
    policy: Policy,
    group: Option<&str>,
    count: u64,
    in_flight: u64,
    waiting: bool,
) -> Result<(), String> {
    if lim.can_start != Some(true) {
        return Err("boat says no sandbox can start now".to_owned());
    }
    if lim.paid_start && cfg.min_plan_hours > 0 {
        return Err("boat quotes a paid start and the pool requires included credits".into());
    }
    if let Some(frees) = &lim.window_full {
        return Err(format!("boat's start window is full until {frees}"));
    }
    let Some(remaining) = lim.day_remaining else {
        return Err("boat limits gave no daily start count".to_owned());
    };
    let who = group.map_or_else(|| format!("{} class", policy.name()), |g| format!("{g} group"));
    let keep = reserve(cfg, policy, group);
    if lim.hour_remaining == Some(0) {
        return Err("no boat start is left this hour".to_owned());
    }
    if let Some(left) = lim.hour_remaining.map(|n| n.saturating_sub(in_flight)) {
        if left.saturating_sub(keep.hour) < count {
            return Err(format!(
                "{left} boat starts are left this hour; the {who} needs {count} above its reserve of {}",
                keep.hour
            ));
        }
    } else if keep.hour > 0 {
        return Err(format!("boat limits gave no hourly start count, and the {who} has an hour_reserve"));
    }
    if let Some(left) = lim.minute_remaining.map(|n| n.saturating_sub(in_flight)) {
        if left < count {
            return Err(format!("{left} boat starts are left this minute, and the {who} needs {count}"));
        }
    }
    check_hours(lim, cfg, 0)?;
    if policy.can_wait() && waiting {
        return Err(format!("an agent is waiting for a sandbox, so the {who} does not start one"));
    }
    let left = remaining.saturating_sub(in_flight);
    if left.saturating_sub(keep.day) < count {
        let need = if count > 1 { format!(", and needs {count}") } else { String::new() };
        return Err(format!(
            "{left} boat starts are left today; the {who} starts a sandbox only while more than {} remain{need}",
            keep.day
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::pool::AgentGroup;

    fn lim(remaining: u64) -> Limits {
        Limits {
            can_start: Some(true),
            day_remaining: Some(remaining),
            hour_remaining: Some(10),
            minute_remaining: Some(10),
            plan_hours: Some(500.0),
            ..Limits::default()
        }
    }

    #[test]
    fn each_class_keeps_its_reserve_of_one_count() {
        let cfg = Pool::default();
        let ok = |remaining, policy, count, flight| {
            verdict(&lim(remaining), &cfg, policy, None, count, flight, false).is_ok()
        };
        assert!(ok(61, Policy::Cargo, 1, 0));
        assert!(!ok(60, Policy::Cargo, 1, 0));
        assert!(ok(151, Policy::Agent, 1, 0));
        assert!(!ok(150, Policy::Agent, 1, 0));
        assert!(!ok(151, Policy::Agent, 1, 1));
        assert!(ok(151, Policy::Cargo, 1, 1));
        assert!(ok(258, Policy::Mutants, 8, 0));
        assert!(!ok(257, Policy::Mutants, 8, 0));
        let why = verdict(&lim(257), &cfg, Policy::Mutants, None, 8, 0, false).unwrap_err();
        assert!(why.contains("more than 250 remain, and needs 8"), "{why}");
    }

    #[test]
    fn a_group_keeps_the_higher_of_its_reserve_and_its_classs() {
        let mut cfg = Pool::default();
        cfg.agent.hour_reserve = 20;
        let group = |day, hour| AgentGroup { start_reserve: Some(day), hour_reserve: Some(hour), max_held: None };
        cfg.agent.groups.insert("browser".into(), group(300, 60));
        cfg.agent.groups.insert("greedy".into(), group(0, 0));
        let of = |g| reserve(&cfg, Policy::Agent, g);
        assert_eq!(of(Some("browser")), Reserve { day: 300, hour: 60 });
        assert_eq!(of(Some("greedy")), Reserve { day: 150, hour: 20 });
        assert_eq!((of(Some("other")), of(None)), (of(Some("greedy")), of(Some("greedy"))));

        let hour = |left| Limits { hour_remaining: Some(left), ..lim(500) };
        let try_one = |lim: &Limits, group, flight| verdict(lim, &cfg, Policy::Agent, group, 1, flight, false);
        assert!(try_one(&hour(61), Some("browser"), 0).is_ok());
        let why = try_one(&hour(61), Some("browser"), 1).unwrap_err();
        assert!(why.contains("60 boat starts are left this hour; the browser group"), "{why}");
        assert!(try_one(&hour(60), None, 0).is_ok());
        assert!(try_one(&hour(20), None, 0).unwrap_err().contains("the agent class"));
        let uncounted = Limits { hour_remaining: None, ..lim(500) };
        assert!(try_one(&uncounted, None, 0).unwrap_err().contains("no hourly start count"));
        assert!(verdict(&uncounted, &Pool::default(), Policy::Agent, None, 1, 0, false).is_ok());
        assert!(try_one(&Limits { hour_remaining: Some(100), ..lim(300) }, Some("browser"), 0).is_err());
        assert!(verdict(&hour(1), &cfg, Policy::Cargo, None, 1, 5, false).is_err());
    }

    #[test]
    fn starts_keep_short_window_reserves_including_batches_and_existing_tickets() {
        let cfg = Pool::default();
        let check = |limits: Limits, count, flight| verdict(&limits, &cfg, Policy::Mutants, None, count, flight, false);
        assert!(check(lim(500), 8, 2).is_ok());
        assert!(check(lim(500), 9, 2).unwrap_err().contains("this hour"));
        let short = Limits { minute_remaining: Some(3), ..lim(500) };
        assert!(check(short.clone(), 3, 1).unwrap_err().contains("this minute"));
        assert!(check(short, 1, 3).unwrap_err().contains("this minute"));
        assert!(check(Limits { paid_start: true, ..lim(500) }, 1, 0).unwrap_err().contains("paid start"));
    }

    #[test]
    fn running_limits_ease_off_as_starts_and_hours_run_low() {
        let cfg = Pool::default();
        let keep = Reserve { day: 150, hour: 0 };
        let full = Limits { day_limit: Some(900), hour_limit: Some(200), ..lim(900) };
        let full = Limits { hour_remaining: Some(200), ..full };
        let share = |lim: &Limits, flight| ease(lim, &cfg, keep, flight, 0).map(|e| e.share);
        assert_eq!(share(&full, 0), None);
        assert_eq!(share(&Limits { day_remaining: Some(450), ..full.clone() }, 0), None);
        assert_eq!(share(&Limits { day_remaining: Some(300), ..full.clone() }, 0), Some(0.5));
        assert_eq!(share(&Limits { day_remaining: Some(330), ..full.clone() }, 30), Some(0.5));
        assert_eq!(share(&Limits { day_remaining: Some(100), ..full.clone() }, 0), Some(0.0));
        let both = Limits { day_remaining: Some(300), hour_remaining: Some(25), ..full.clone() };
        let low = ease(&both, &cfg, keep, 0, 0).unwrap();
        assert_eq!((low.share, low.why.as_str()), (0.25, "25 of boat's 200 starts this hour are left"));
        assert_eq!([48, 10, 1, 0].map(|n| low.of(n)), [12, 3, 1, 1]);
        assert_eq!(share(&Limits { hour_limit: None, ..both }, 0), Some(0.5));

        let day = 86_400;
        let plan = |hours, days: u64| Limits {
            plan_hours: Some(hours),
            plan_total: Some(1000.0),
            plan_ends: Some(days * day),
            ..full.clone()
        };
        assert_eq!(share(&plan(500.0, 15), 0), None);
        assert_eq!(share(&plan(250.0, 15), 0), Some(0.5));
        assert_eq!(share(&plan(1000.0, 31), 0), None);
        assert_eq!(share(&plan(100.0, 0), 0), None);

        let mut grow = Pool::default();
        grow.agent.max_growth = 2;
        let percent = |lim: &Limits| growth(lim, &grow, 0, 0);
        assert_eq!(
            [plan(500.0, 15), plan(750.0, 15), plan(900.0, 3), plan(250.0, 15)].map(|l| percent(&l)),
            [100, 150, 200, 100]
        );
        assert_eq!(growth(&plan(750.0, 15), &cfg, 0, 0), 100);
        assert_eq!(percent(&Limits { hour_remaining: Some(99), ..plan(750.0, 15) }), 100);
        assert_eq!(percent(&Limits { hour_limit: None, ..plan(750.0, 15) }), 100);
        assert_eq!(percent(&full), 100);

        let mut fixed = Pool::default();
        fixed.agent.ease_below = 0;
        assert_eq!(ease(&plan(1.0, 30), &fixed, keep, 0, 0), None);
    }

    #[test]
    fn the_class_that_can_wait_yields_to_a_waiting_agent() {
        let cfg = Pool::default();
        assert!(verdict(&lim(500), &cfg, Policy::Mutants, None, 1, 0, true).unwrap_err().contains("waiting"));
        assert!(verdict(&lim(500), &cfg, Policy::Agent, None, 1, 0, true).is_ok());
        assert!(verdict(&lim(500), &cfg, Policy::Cargo, None, 1, 0, true).is_ok());
    }

    #[test]
    fn boat_limits_that_say_no_or_say_too_little_refuse() {
        let cfg = Pool::default();
        let no = |l: Limits| verdict(&l, &cfg, Policy::Cargo, None, 1, 0, false).unwrap_err();
        assert!(no(Limits { can_start: Some(false), ..lim(500) }).contains("no sandbox can start"));
        assert!(no(Limits { can_start: None, ..lim(500) }).contains("no sandbox can start"));
        assert!(no(Limits { window_full: Some("later".into()), ..lim(500) }).contains("until later"));
        assert!(no(Limits { day_remaining: None, ..lim(500) }).contains("no daily start count"));
        assert!(no(Limits { hour_remaining: Some(0), ..lim(500) }).contains("this hour"));
        assert!(no(Limits { minute_remaining: Some(0), ..lim(500) }).contains("this minute"));
        assert!(no(Limits { plan_hours: Some(12.0), ..lim(500) }).contains("pool.min_plan_hours=40"));
        assert!(no(Limits { plan_hours: None, ..lim(500) }).contains("pool.min_plan_hours"));
        assert!(
            verdict(
                &Limits { hour_remaining: None, minute_remaining: None, ..lim(500) },
                &cfg,
                Policy::Cargo,
                None,
                1,
                0,
                false
            )
            .is_ok()
        );
        let unplanned = Pool { min_plan_hours: 0, ..Pool::default() };
        assert!(
            verdict(&Limits { plan_hours: None, ..lim(500) }, &unplanned, Policy::Cargo, None, 1, 0, false).is_ok()
        );
    }
}
