//! `drawbar pool status`: today's boat starts, whether each class may start a sandbox, and every
//! pooled sandbox with who holds it.

use std::process::ExitCode;

use serde_json::{Value, json};

use super::Pool;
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
    let classes: Vec<(Policy, Result<(), String>)> = [Policy::Cargo, Policy::Agent, Policy::Mutants]
        .into_iter()
        .map(|policy| {
            let verdict = limits.as_ref().map_err(Clone::clone).and_then(|lim| {
                budget::verdict(lim, pool.cfg, policy, 1, data.in_flight(), data.interactive_waiting())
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
    if json {
        let limits_json = match &limits {
            Ok(lim) => json!({ "dayUsed": lim.day_used, "dayRemaining": lim.day_remaining }),
            Err(why) => json!({ "error": why }),
        };
        let classes_json: Vec<Value> = classes
            .iter()
            .map(|(policy, verdict)| {
                json!({
                    "class": policy.name(), "reserve": budget::reserve(pool.cfg, *policy),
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
                    "released": m.released, "retire": m.retire,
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
            "starts": limits_json, "inFlight": data.in_flight(), "waiting": data.waiters.len(),
            "classes": classes_json, "members": members_json,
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
        for (policy, verdict) in &classes {
            let reserve = budget::reserve(pool.cfg, *policy);
            match verdict {
                Ok(()) => println!("{} class: reserve {reserve}; may start", policy.name()),
                Err(why) => println!("{} class: reserve {reserve}; may not start ({why})", policy.name()),
            }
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
