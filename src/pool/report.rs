//! `drawbar pool status`: today's boat starts, whether each class may start a sandbox, and every
//! pooled sandbox with who holds it.

use std::collections::BTreeMap;
use std::process::ExitCode;

use serde_json::{Value, json};

use super::Pool;
use super::acquire::{Load, held_by, observe};
use super::boat;
use super::budget;
use super::shape;
use super::state::{Class, Member, Policy, Status};
use super::time::{now, span};
use crate::output;

/// Runs `drawbar pool status`.
pub fn run(pool: &Pool<'_>, json: bool) -> ExitCode {
    let data = match pool.store.read() {
        Ok(data) => data,
        Err(why) => {
            (pool.say)(&why);
            return ExitCode::FAILURE;
        }
    };
    let limits = boat::limits(pool.boat);
    let list = boat::list(pool.boat);
    let t = now();
    let mut seen = data.clone();
    if let Ok(list) = &list {
        observe(&mut seen, list, t);
    }
    let reserved = budget::committed(&seen, pool.cfg, t, None);
    let classes: Vec<(Policy, Result<(), String>)> = [Policy::Cargo, Policy::Agent, Policy::Mutants]
        .into_iter()
        .map(|policy| {
            let verdict = limits.as_ref().map_err(Clone::clone).and_then(|lim| {
                budget::verdict(lim, pool.cfg, policy, None, 1, data.in_flight(), data.interactive_waiting())?;
                budget::check_hours(lim, pool.cfg, reserved)
            });
            (policy, verdict)
        })
        .collect();
    let state_of = |m: &Member| match (&list, &m.id) {
        (Ok(list), Some(id)) => list.get(id).map_or("gone", |s| s.state.as_str()).to_owned(),
        (Ok(_), None) => "creating".to_owned(),
        (Err(_), _) => "unknown".to_owned(),
    };
    let mut members: Vec<&Member> = data.members.values().collect();
    members.sort_by(|a, b| (a.class.name(), &a.name).cmp(&(b.class.name(), &b.name)));
    let grown = data.grown(t, pool.cfg.agent.max_growth);
    let cfg = &pool.cfg.agent.grown(grown);
    let load = list.as_ref().ok().map(|_| Load::of(&seen));
    let ease = limits.as_ref().ok().and_then(|lim| {
        budget::ease(lim, pool.cfg, budget::reserve(pool.cfg, Policy::Agent, None), data.in_flight(), t)
    });
    if json {
        let groups_json: BTreeMap<&String, Value> = cfg
            .groups
            .iter()
            .map(|(name, group)| (name, json!({ "held": held_by(&data, name), "maxHeld": group.max_held })))
            .collect();
        let limits_json = match &limits {
            Ok(lim) => json!({ "dayUsed": lim.day_used, "dayRemaining": lim.day_remaining }),
            Err(why) => json!({ "error": why }),
        };
        let classes_json: Vec<Value> = classes
            .iter()
            .map(|(policy, verdict)| {
                json!({
                    "class": policy.name(), "reserve": budget::reserve(pool.cfg, *policy, None).day,
                    "mayStart": verdict.is_ok(), "why": verdict.as_ref().err(),
                })
            })
            .collect();
        let members_json: Vec<Value> = members
            .iter()
            .map(|m| {
                let mut out = json!({
                    "id": m.id, "name": m.name, "class": m.class.name(), "status": m.status.name(),
                    "state": state_of(m), "holderPid": m.holder.map(|h| h.pid), "leaseUntil": m.lease_until,
                    "released": m.released, "retire": m.retire, "group": m.group,
                });
                match &m.class {
                    Class::Agent { shape: id, options } => {
                        out["shape"] = json!(id);
                        out["options"] = json!(shape::describe(options));
                    }
                    Class::Cargo { slug, slot } => {
                        out["repo"] = json!(slug);
                        out["slot"] = json!(slot);
                    }
                    Class::OneShot => out["from"] = json!(m.from),
                }
                out
            })
            .collect();
        output::print_json(&json!({
            "plan": {"hoursRemaining": limits.as_ref().ok().and_then(|l| l.plan_hours),
                     "hoursCommitted": budget::hours(reserved), "minPlanHours": pool.cfg.min_plan_hours,
                     "paidStart": limits.as_ref().ok().map(|l| l.paid_start)},
            "starts": limits_json, "inFlight": data.in_flight(), "waiting": data.waiters.len(),
            "classes": classes_json, "members": members_json,
            "agents": {
                "running": load.map(|l| l.running), "maxRunning": cfg.max_running,
                "size": load.map(|l| shape::sizes(l.halves)), "maxSize": cfg.max_running_size,
                "grown": grown, "eased": ease.as_ref().map(|e| json!({ "share": e.share, "why": e.why })),
                "groups": groups_json,
            },
            "listError": list.as_ref().err(),
        }));
    } else {
        match &limits {
            Ok(lim) => println!(
                "boat starts today: {} used, {} left; {} in flight",
                lim.day_used.map_or("?".to_owned(), |n| n.to_string()),
                lim.day_remaining.map_or("?".to_owned(), |n| n.to_string()),
                data.in_flight()
            ),
            Err(why) => println!("boat starts today: unknown ({why})"),
        }
        if let Ok(lim) = &limits {
            println!(
                "included VM-hours: {} left, {:.2} through auto-stop, {} reserved{}",
                lim.plan_hours.map_or("?".to_owned(), |n| format!("{n:.2}")),
                budget::hours(reserved),
                pool.cfg.min_plan_hours,
                if lim.paid_start { ", next start costs extra" } else { "" }
            );
        }
        for (policy, verdict) in &classes {
            let reserve = budget::reserve(pool.cfg, *policy, None).day;
            match verdict {
                Ok(()) => println!("{} class: reserve {reserve}; may start", policy.name()),
                Err(why) => println!("{} class: reserve {reserve}; may not start ({why})", policy.name()),
            }
        }
        if let Some(load) = load {
            let size = cfg
                .max_running_size
                .map_or(String::new(), |max| format!(", of size {} of {max}", shape::sizes(load.halves)));
            println!("agent sandboxes running: {} of {}{size}", load.running, cfg.max_running);
        }
        if grown > 100 {
            let why = limits.as_ref().ok().and_then(|lim| budget::Pace::of(lim, t));
            println!("agent limits grown to {grown}%{}", why.map_or(String::new(), |p| format!(": {}", p.why())));
        }
        if let Some(ease) = &ease {
            println!("agent limits eased to {:.0}%: {}", 100.0 * ease.share, ease.why);
        }
        for (name, group) in &cfg.groups {
            let of = group.max_held.map_or(String::new(), |max| format!(" of {max}"));
            println!("{name} group: holds {}{of}", held_by(&data, name));
        }
        if !data.waiters.is_empty() {
            println!("acquires waiting: {}", data.waiters.len());
        }
        if let Err(why) = &list {
            println!("sandboxes: boat state unknown ({why})");
        }
        if members.is_empty() {
            println!("sandboxes: none");
        }
        for m in members {
            let who = match (m.status, m.holder) {
                (Status::Leased, Some(h)) => format!("held by process {}", h.pid),
                (Status::Leased, None) => {
                    format!("leased for {} more", span(m.lease_until.unwrap_or(t).saturating_sub(t)))
                }
                (Status::Free, _) => format!("idle {}", span(t.saturating_sub(m.released))),
                (_, Some(h)) => format!("{} by process {}", m.status.name(), h.pid),
                (_, None) => m.status.name().to_owned(),
            };
            let what = match &m.class {
                Class::Agent { options, .. } => shape::describe(options),
                Class::Cargo { slug, .. } => slug.clone(),
                Class::OneShot => format!("from {}", m.from.as_deref().unwrap_or("?")),
            };
            let retire = if m.retire { "; marked for deletion" } else { "" };
            println!(
                "  {:<28} {:<14} {:<6} {:<9} {} ({what}){retire}",
                m.name,
                m.id.as_deref().unwrap_or("-"),
                m.class.name(),
                state_of(m),
                who
            );
        }
    }
    if limits.is_err() || list.is_err() { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}
