//! The one count of the day's boat starts, and each class's reserve against it.
//!
//! Every class reads the same `boat limits` and the same starts in flight, and may start a sandbox
//! only while more than its reserve would be left. The reserves are ordered so that the class that
//! can wait stops first: mutants at 250, other agents at 150, cargo-lane's slots at 60. A class that
//! can wait also stops while an agent is waiting for a sandbox.

use super::boat::Limits;
use super::state::Policy;
use crate::config::pool::Pool;

fn fits_daily_budget(remaining: u64, in_flight: u64, keep: u64, count: u64) -> bool {
    remaining.checked_sub(in_flight).and_then(|left| left.checked_sub(keep)).is_some_and(|room| count <= room)
}

/// The reserve `policy` keeps, from the config.
#[must_use]
pub fn reserve(cfg: &Pool, policy: Policy) -> u64 {
    match policy {
        Policy::Cargo => cfg.cargo.start_reserve,
        Policy::Agent => cfg.agent.start_reserve,
        Policy::Mutants => cfg.mutants.start_reserve,
    }
}

/// Whether `policy` may start `count` sandboxes now, with `in_flight` starts boat may not count
/// yet and `waiting` true while an acquire an agent waits on is waiting.
///
/// # Errors
///
/// Why not, in one line.
pub fn verdict(
    lim: &Limits,
    cfg: &Pool,
    policy: Policy,
    count: u64,
    in_flight: u64,
    waiting: bool,
) -> Result<(), String> {
    if lim.can_start != Some(true) {
        return Err("boat says no sandbox can start now".to_owned());
    }
    if let Some(frees) = &lim.window_full {
        return Err(format!("boat's start window is full until {frees}"));
    }
    let Some(remaining) = lim.day_remaining else {
        return Err("boat limits gave no daily start count".to_owned());
    };
    if lim.hour_remaining == Some(0) {
        return Err("no boat start is left this hour".to_owned());
    }
    if lim.minute_remaining == Some(0) {
        return Err("no boat start is left this minute".to_owned());
    }
    let hours = lim.plan_hours.unwrap_or(0.0);
    #[allow(clippy::cast_precision_loss)]
    if cfg.min_plan_hours > 0 && hours < cfg.min_plan_hours as f64 {
        return Err(format!("only {hours} included boat hours are left (pool.min_plan_hours={})", cfg.min_plan_hours));
    }
    if policy.can_wait() && waiting {
        return Err(format!("an agent is waiting for a sandbox, so the {} class does not start one", policy.name()));
    }
    let keep = reserve(cfg, policy);
    if !fits_daily_budget(remaining, in_flight, keep, count) {
        let left = remaining.saturating_sub(in_flight);
        let need = if count > 1 { format!(", and needs {count}") } else { String::new() };
        return Err(format!(
            "{left} boat starts are left today; the {} class starts a sandbox only while more than {keep} remain{need}",
            policy.name()
        ));
    }
    Ok(())
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;

    fn lim(remaining: u64) -> Limits {
        Limits {
            can_start: Some(true),
            day_remaining: Some(remaining),
            hour_remaining: Some(10),
            minute_remaining: Some(2),
            plan_hours: Some(500.0),
            ..Limits::default()
        }
    }

    #[test]
    fn each_class_keeps_its_reserve_of_one_count() {
        let cfg = Pool::default();
        let ok =
            |remaining, policy, count, flight| verdict(&lim(remaining), &cfg, policy, count, flight, false).is_ok();
        assert!(ok(61, Policy::Cargo, 1, 0));
        assert!(!ok(60, Policy::Cargo, 1, 0));
        assert!(ok(151, Policy::Agent, 1, 0));
        assert!(!ok(150, Policy::Agent, 1, 0));
        assert!(!ok(151, Policy::Agent, 1, 1));
        assert!(ok(151, Policy::Cargo, 1, 1));
        assert!(ok(258, Policy::Mutants, 8, 0));
        assert!(!ok(257, Policy::Mutants, 8, 0));
        let why = verdict(&lim(257), &cfg, Policy::Mutants, 8, 0, false).unwrap_err();
        assert!(why.contains("more than 250 remain, and needs 8"), "{why}");
    }

    #[test]
    fn the_class_that_can_wait_yields_to_a_waiting_agent() {
        let cfg = Pool::default();
        assert!(verdict(&lim(500), &cfg, Policy::Mutants, 1, 0, true).unwrap_err().contains("waiting"));
        assert!(verdict(&lim(500), &cfg, Policy::Agent, 1, 0, true).is_ok());
        assert!(verdict(&lim(500), &cfg, Policy::Cargo, 1, 0, true).is_ok());
    }

    #[test]
    fn boat_limits_that_say_no_or_say_too_little_refuse() {
        let cfg = Pool::default();
        let no = |l: Limits| verdict(&l, &cfg, Policy::Cargo, 1, 0, false).unwrap_err();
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
                1,
                0,
                false
            )
            .is_ok()
        );
        let unplanned = Pool { min_plan_hours: 0, ..Pool::default() };
        assert!(verdict(&Limits { plan_hours: None, ..lim(500) }, &unplanned, Policy::Cargo, 1, 0, false).is_ok());
    }
}
