//! The one reaper for every pooled sandbox.
//!
//! Under its own lock it lists boat's sandboxes once, then, for each member nobody holds:
//!
//! - ends a lease whose sandbox stopped, or an agent lease no process holds that went unused for
//!   `pool.agent.lease_idle_secs`, unless a command the boat shim started still runs in it;
//! - stops a running sandbox idle more than `pool.hot_idle_secs`, or for an agent sandbox as many
//!   times that as the agent class's limits have grown;
//! - deletes a stopped sandbox created more than `pool.retire_age_secs` ago, or stopped more than
//!   `pool.stopped_retire_secs` ago (ADR 0033), and one marked for deletion.
//!
//! When `pool.agent.max_growth` lets those limits grow, it first records how far they do now.
//!
//! It applies the same retirement rule to stopped sandboxes with a pool name that the state does
//! not know, and the stop rule alone to cargo-lane's one-shot sandboxes, and leaves running ones it
//! does not know to their auto-stop. It leaves a member whose hold changed since the list, and
//! before each stop or delete it checks that it still holds the member and asks boat about that
//! sandbox again, and leaves it when either changed.

use std::process::ExitCode;

use serde_json::{Value, json};

use super::acquire::{listed, observe};
use super::boat::{self, Kind, Sandbox, limit};
use super::budget;
use super::names::{self, Named};
use super::state::{Claim, Class, Growth, Status};
use super::time::{now, now_ms, span};
use super::{Pool, print_line};
use crate::output;

/// One thing the reaper did or decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// `stop`, `delete`, `forget`, `free`, `leave` or `failed`.
    pub decision: &'static str,
    /// The sandbox's name.
    pub name: String,
    /// Its boat id.
    pub id: String,
    /// Why.
    pub reason: String,
}

impl Decision {
    fn line(&self) -> String {
        let verb = match self.decision {
            "stop" => "stopped",
            "delete" => "deleted",
            "forget" => "forgot",
            "free" => "ended the lease on",
            "leave" => "left",
            _ => "could not change",
        };
        format!("{verb} {} ({}): {}", self.name, self.id, self.reason)
    }

    fn to_json(&self) -> Value {
        json!({ "decision": self.decision, "sandbox": self.name, "id": self.id, "reason": self.reason })
    }
}

/// What one reap did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reaped {
    /// Each decision, in order.
    pub decisions: Vec<Decision>,
    /// Another reap held the lock, so this one did nothing.
    pub skipped: bool,
}

impl Reaped {
    /// Whether any stop or delete failed.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.decisions.iter().any(|d| d.decision == "failed")
    }
}

#[derive(Debug)]
enum Action {
    Stop { key: String, name: String, last_use: u64 },
    Delete { key: Option<String>, id: String, name: String, kind: Kind, why: String, rule: Rule },
}

#[derive(Debug, Clone, Copy)]
enum Rule {
    Marked,
    Retire,
    OneShot,
}

impl Pool<'_> {
    fn retirement(&self, sb: &Sandbox, t: u64, age_too: bool) -> Option<String> {
        let old = sb.created.filter(|c| age_too && t.saturating_sub(*c) > self.cfg.retire_age_secs);
        if let Some(created) = old {
            return Some(format!("created {} ago", span(t - created)));
        }
        let stopped = sb.stopped.filter(|s| t.saturating_sub(*s) > self.cfg.stopped_retire_secs)?;
        Some(format!("stopped {} ago", span(t - stopped)))
    }

    /// Runs one reap.
    ///
    /// # Errors
    ///
    /// When the state cannot be used, or boat cannot list its sandboxes; nothing is changed then.
    pub fn reap(&self) -> Result<Reaped, String> {
        let Some(_lock) = self.store.reap_lock()? else {
            return Ok(Reaped { skipped: true, ..Reaped::default() });
        };
        let listed_at = now();
        let list = boat::list(self.boat).map_err(|why| format!("{why}; leaving every sandbox alone"))?;
        let read_ms = now_ms();
        let limits = (self.cfg.agent.max_growth > 1).then(|| boat::limits(self.boat).ok()).flatten();
        let mut decisions = Vec::new();
        let actions = self.store.with(|d| {
            let t = now();
            if let Some(lim) = &limits {
                let percent = budget::growth(lim, self.cfg, d.in_flight_since(read_ms), t);
                d.growth = Some(Growth { percent, at: t });
            }
            let agent_idle = self.cfg.hot_idle_secs.saturating_mul(d.grown(t, self.cfg.agent.max_growth)) / 100;
            for m in observe(d, &list, listed_at) {
                let id = m.id.clone().unwrap_or_default();
                decisions.push(Decision {
                    decision: "forget",
                    name: m.name,
                    id,
                    reason: "boat no longer lists it under its pool name".into(),
                });
            }
            let mut actions = Vec::new();
            for (key, m) in &mut d.members {
                let Some(sb) = listed(&list, m) else { continue };
                if m.since >= listed_at {
                    continue;
                }
                let kind = sb.kind();
                if m.status == Status::Leased && (!m.users.is_empty() || m.run().is_some()) {
                    continue;
                }
                if m.status == Status::Leased {
                    let idle = t.saturating_sub(m.last_active.unwrap_or(m.since));
                    let why = if kind == Kind::Stopped {
                        Some("its sandbox stopped".to_owned())
                    } else if matches!(m.class, Class::Agent { .. })
                        && m.holder.is_none()
                        && idle > self.cfg.agent.lease_idle_secs
                    {
                        Some(format!("unused for {}", span(idle)))
                    } else {
                        None
                    };
                    let Some(why) = why else { continue };
                    m.release();
                    decisions.push(Decision { decision: "free", name: m.name.clone(), id: key.clone(), reason: why });
                }
                if m.status != Status::Free {
                    continue;
                }
                let retired = (kind == Kind::Stopped).then(|| self.retirement(sb, t, true)).flatten();
                let delete = |why: String, rule| Action::Delete {
                    key: Some(key.clone()),
                    id: key.clone(),
                    name: m.name.clone(),
                    kind,
                    why,
                    rule,
                };
                let hot_idle = if matches!(m.class, Class::Agent { .. }) { agent_idle } else { self.cfg.hot_idle_secs };
                let action = if m.retire && kind != Kind::Busy {
                    delete("marked for deletion".to_owned(), Rule::Marked)
                } else if kind == Kind::Running && t.saturating_sub(m.released) > hot_idle {
                    Action::Stop { key: key.clone(), name: m.name.clone(), last_use: m.released }
                } else if let Some(why) = retired {
                    delete(why, Rule::Retire)
                } else {
                    continue;
                };
                m.take(Status::Stopping, self.me);
                actions.push(action);
            }
            let known: std::collections::BTreeSet<&String> = d.members.values().filter_map(|m| m.id.as_ref()).collect();
            for sb in list.values().filter(|sb| !known.contains(&sb.id) && sb.kind() == Kind::Stopped) {
                let rule = match names::parse(&sb.name) {
                    Some(Named::Agent { .. } | Named::Cargo { .. }) => Rule::Retire,
                    Some(Named::OneShot) => Rule::OneShot,
                    None => continue,
                };
                if let Some(why) = self.retirement(sb, t, matches!(rule, Rule::Retire)) {
                    let id = sb.id.clone();
                    actions.push(Action::Delete {
                        key: None,
                        id,
                        name: sb.name.clone(),
                        kind: Kind::Stopped,
                        why,
                        rule,
                    });
                }
            }
            actions
        })?;
        for action in actions {
            decisions.push(self.act(action));
        }
        Ok(Reaped { decisions, skipped: false })
    }

    fn act(&self, action: Action) -> Decision {
        match action {
            Action::Stop { key, name, last_use } => {
                let claim = Claim::new(self.store, key.clone(), self.me);
                let decision =
                    |decision, reason: String| Decision { decision, name: name.clone(), id: key.clone(), reason };
                if !claim.held() {
                    return decision("leave", "another process took it; leaving it".into());
                }
                let Some(sb) = boat::info(self.boat, &key).filter(|s| s.name == name && s.kind() == Kind::Running)
                else {
                    return decision("leave", "it changed since the list; leaving it for the next reap".into());
                };
                match sb.touched {
                    None => {
                        return decision("leave", "boat reports no auto-stop time; leaving it to its auto-stop".into());
                    }
                    Some(touched) if touched > last_use + 60 => {
                        return decision(
                            "leave",
                            "it was extended after its last use here; leaving it to its auto-stop".into(),
                        );
                    }
                    Some(_) => {}
                }
                if !self.boat.call(&["stop", &key, "--json"], limit::STOP).ok {
                    return decision("failed", "boat stop failed".into());
                }
                let _ = claim.finish(|m| {
                    m.free();
                    m.running = false;
                });
                decision("stop", format!("idle {}", span(now().saturating_sub(last_use))))
            }
            Action::Delete { key, id, name, kind, why, rule } => {
                let claim = key.map(|k| Claim::new(self.store, k, self.me));
                let decision =
                    |decision, reason: String| Decision { decision, name: name.clone(), id: id.clone(), reason };
                if claim.as_ref().is_some_and(|c| !c.held()) {
                    return decision("leave", "another process took it; leaving it".into());
                }
                let current = boat::info(self.boat, &id).filter(|s| s.name == name && s.kind() == kind);
                let still = current.is_some_and(|sb| match rule {
                    Rule::Marked => true,
                    Rule::Retire => self.retirement(&sb, now(), true).is_some(),
                    Rule::OneShot => self.retirement(&sb, now(), false).is_some(),
                });
                if !still {
                    return decision("leave", "it changed since the list; leaving it for the next reap".into());
                }
                if !self.boat.call(&["delete", &id, "--yes", "--json"], limit::CHANGE).ok {
                    if let Some(claim) = claim {
                        let _ = claim.finish(|m| m.retire = true);
                    }
                    return decision("failed", format!("boat delete failed ({why})"));
                }
                if let Some(claim) = claim {
                    let _ = claim.forget();
                }
                decision("delete", why)
            }
        }
    }
}

/// Runs `drawbar pool reap`.
pub fn run(pool: &Pool<'_>, json: bool) -> ExitCode {
    match pool.reap() {
        Ok(reaped) if reaped.skipped => {
            (pool.say)("another pool reap is running");
            if json {
                output::print_json(&json!({ "skipped": true, "decisions": [] }));
            }
            ExitCode::SUCCESS
        }
        Ok(reaped) => {
            if json {
                let list: Vec<Value> = reaped.decisions.iter().map(Decision::to_json).collect();
                output::print_json(&json!({ "skipped": false, "decisions": list }));
            } else {
                for d in &reaped.decisions {
                    println!("{}", d.line());
                }
            }
            if reaped.failed() { ExitCode::FAILURE } else { ExitCode::SUCCESS }
        }
        Err(why) => {
            (pool.say)(&format!("reap: {why}"));
            if json {
                print_line(&json!({ "error": why }));
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::time::Duration;

    use super::*;
    use crate::config;
    use crate::pool::boat::{Answer, Boat};
    use crate::pool::holder::Holder;
    use crate::pool::state::{Member, Store, token};

    struct LeasedAfterTheList<'a> {
        store: &'a Store,
        borrower: Holder,
        calls: RefCell<Vec<String>>,
    }

    impl Boat for LeasedAfterTheList<'_> {
        fn call(&self, args: &[&str], _: Duration) -> Answer {
            self.calls.borrow_mut().push(args.join(" "));
            if args.first() != Some(&"list") {
                return Answer { ok: false, text: String::new() };
            }
            self.store
                .with(|d| {
                    let m = d.members.get_mut("bx_1").unwrap();
                    m.status = Status::Leased;
                    m.holder = Some(self.borrower);
                    m.since = now();
                })
                .unwrap();
            let text = r#"{"sandboxes":[{"id":"bx_1","name":"pool-cargo-acme--widgets-01","state":"stopped","createdAt":"2026-12-01T00:00:00Z","stoppedAt":"2026-12-01T01:00:00Z"}]}"#;
            Answer { ok: true, text: text.to_owned() }
        }
    }

    #[test]
    fn a_lease_granted_after_the_list_is_left_alone() {
        let base = std::env::temp_dir().join(format!("drawbar-pool-reap-{}", token("test")));
        fs::create_dir_all(&base).unwrap();
        fs::set_permissions(&base, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let store = Store::open(base.join("pool")).unwrap();
        let me = Holder::me().unwrap();
        let borrower = Holder::of(std::os::unix::process::parent_id()).unwrap();
        store
            .with(|d| {
                let class = Class::Cargo { slug: "acme/widgets".into(), slot: 1 };
                let mut m = Member::pending("pool-cargo-acme--widgets-01".into(), class, me, None);
                m.id = Some("bx_1".into());
                m.free();
                m.released = 1;
                d.members.insert("bx_1".into(), m);
            })
            .unwrap();
        let cfg = config::pool::Pool::default();
        let boat = LeasedAfterTheList { store: &store, borrower, calls: RefCell::default() };
        let pool = Pool { cfg: &cfg, boat: &boat, store: &store, say: &|_| {}, me };
        let reaped = pool.reap().unwrap();
        assert!(reaped.decisions.is_empty(), "{:?}", reaped.decisions);
        assert_eq!(*boat.calls.borrow(), ["list --all --json"]);
        let m = &store.read().unwrap().members["bx_1"];
        assert_eq!((m.status, m.holder), (Status::Leased, Some(borrower)));
        let _ = fs::remove_dir_all(base);
    }
}
