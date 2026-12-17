//! The `boat` shim (ADR 0041, ADR 0044): the drawbar binary run as `boat`, first on `PATH`.
//!
//! `boat new`, `boat run`, and `boat stop` or `boat delete` go through the pool in this process.
//! Billing, key and admin commands, and the ones that would start or rename a pooled sandbox
//! behind the pool's back, exit [`REFUSED`]. Every other command runs the real boat by its absolute
//! path in the caller's own environment, with a `--name` the caller gave `boat new` turned into
//! its sandbox's id, and a command run in a pooled sandbox keeps the caller's lease from ending
//! idle. A call from cargo-lane's scripts runs the real boat unchanged, with the pool's boat config.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::json;
use sha2::{Digest, Sha256};

use super::acquire::{Grant, HandBack, Lessee, Refusal};
use super::boat::{self, Cli, limit};
use super::holder::Holder;
use super::names::{self, Named};
use super::state::{Data, Status};
use super::time::now;
use super::{Pool, REFUSED, TEMPFAIL, USAGE_ERROR, boat_path, open_store, say};
use crate::config::{self, Location};

/// Commands that change billing, keys, the account or an agent's session, which exit 77.
pub const REFUSED_COMMANDS: [&str; 26] = [
    "billing",
    "wallet",
    "org",
    "api-key",
    "app",
    "webhook",
    "telemetry",
    "ai",
    "login",
    "logout",
    "onboard",
    "data-retention",
    "ci",
    "env",
    "host",
    "desktop",
    "browser",
    "prompt",
    "steer",
    "interrupt",
    "network",
    "share",
    "unshare",
    "key",
    "dpa",
    "subprocessors",
];

/// Subcommands of a refused command that only read, which reach the real boat.
const READ_SUBCOMMANDS: [(&str, &[&str]); 6] = [
    ("env", &["list", "info", "help"]),
    ("api-key", &["list", "usage", "help"]),
    ("ci", &["repos", "job", "logs", "help"]),
    ("org", &["list", "help"]),
    ("webhook", &["list", "help"]),
    ("data-retention", &["status", "help"]),
];

/// Refused commands that only read when they are given no subcommand.
const BARE_READS: [&str; 10] =
    ["billing", "wallet", "org", "telemetry", "ci", "env", "api-key", "webhook", "dpa", "subprocessors"];

/// `boat snapshot` subcommands that delete or share a snapshot.
const SNAPSHOT_REFUSED: [&str; 4] = ["delete", "rm", "share", "unshare"];

/// Commands that would start or rename a sandbox, which the pool alone does to its own.
const POOL_ONLY: [&str; 3] = ["resume", "fork", "rename"];

/// Commands that restart a sandbox, which reach a pooled one only for the agent that leases it.
const LESSEE_ONLY: [&str; 1] = ["recover"];

/// Options of `boat stop` and `boat delete` that pick another account, server or set of
/// sandboxes, which a hand back cannot honour.
const STOP_REFUSED: [&str; 3] = ["--org", "--api-url", "--label"];

/// The option that makes `boat stop` report an earlier stop rather than stop anything.
const STOP_READ: &str = "--status";

/// Commands that work in a sandbox, so their use keeps the caller's lease on it from ending idle.
const IN_SANDBOX: [&str; 6] = ["exec", "ssh", "scp", "push", "forward", "files"];

/// boat's global options that take a value.
const GLOBAL_VALUE: [&str; 3] = ["--api-url", "--org", "--key-file"];

/// boat's command options that take a value, which are never the sandbox an argument names.
const VALUE_OPTIONS: [&str; 27] = [
    "--api-url",
    "--org",
    "--key-file",
    "--cwd",
    "--timeout",
    "--status",
    "--kill",
    "--attach",
    "--to",
    "--ttl",
    "--hours",
    "-e",
    "--env",
    "--environment",
    "--type",
    "--from",
    "--name",
    "--network",
    "--allow",
    "--inbound",
    "--allow-from",
    "--visibility",
    "--file",
    "--setup-file",
    "--count",
    "--push",
    "--label",
];

/// `boat run` options that pick the sandbox it runs in.
const RUN_SHAPE: [&str; 6] = ["--from", "--type", "--env", "--environment", "--org", "--api-url"];

/// `boat run` options with a value that the pool's run handles itself, or drops: the pool's calls
/// use the pool's own boat config.
const RUN_VALUE: [&str; 4] = ["--push", "--cwd", "--timeout", "--key-file"];

/// Where cargo-lane's scripts live, under any prefix. A call from a process running one of them
/// runs the real boat unchanged, since cargo-lane keeps its own sandboxes.
pub const DIRECT_CALLERS: [&str; 1] = ["/cargo-lane/bin/"];

/// How many ancestors of the shim are checked for a direct caller.
const ANCESTORS: usize = 10;

/// Programs that only wrap the command they run, which a direct caller may run `boat` through.
const WRAPPERS: [&str; 6] = ["timeout", "env", "setsid", "flock", "nice", "stdbuf"];

/// The variables that name the agent session a call comes from, first match wins.
pub const SESSION_VARS: [&str; 3] = ["T3CODE_THREAD_ID", "CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID"];

/// Runs the shim with the arguments after `boat`.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = args.into_iter().collect();
    let location = Location::from_env();
    let cfg = config::load_at(&location, |line| eprintln!("{line}")).pool;
    let boat = match boat_path(&cfg, &location) {
        Ok(boat) => boat,
        Err(why) => return unavailable(&why),
    };
    if direct_caller() {
        return match Cli::new(boat, cfg.boat_config_home) {
            Ok(cli) => exec(cli.command().args(&args), &cli.path),
            Err(why) => unavailable(&why),
        };
    }
    let call = Call::parse(&args);
    let Some(command) = call.command.clone().filter(|_| !call.help) else {
        return passthrough(&boat, &args);
    };
    let rest = &args[call.at + 1..];
    let positionals = positionals(rest);
    let first = positionals.first().map(|(_, a)| a.as_str());
    if REFUSED_COMMANDS.contains(&command.as_str()) {
        let read = match first {
            None => BARE_READS.contains(&command.as_str()),
            Some(sub) => READ_SUBCOMMANDS.iter().any(|(c, subs)| *c == command && subs.contains(&sub)),
        };
        if read {
            return passthrough(&boat, &args);
        }
        return refuse(&[command.as_str()].into_iter().chain(first).collect::<Vec<_>>().join(" "));
    }
    if command == "snapshot" && first.is_some_and(|sub| SNAPSHOT_REFUSED.contains(&sub)) {
        return refuse(&format!("snapshot {}", first.unwrap_or_default()));
    }
    match command.as_str() {
        "new" | "run" | "stop" | "delete" => {}
        _ => return in_place(&boat, &args, call.at, &command, &positionals),
    }
    let Some(words) = utf8(&args) else {
        say("an argument to boat is not UTF-8");
        return ExitCode::from(USAGE_ERROR);
    };
    let rest = &words[call.at + 1..];
    let globals = &words[..call.at];
    if command == "stop" || command == "delete" {
        let option = |names: &[&str]| words.iter().take_while(|a| *a != "--").find(|a| names.contains(&option_name(a)));
        if let Some(flag) = option(&STOP_REFUSED) {
            return refuse(&format!("{command} {}", option_name(flag)));
        }
        if command == "stop" && option(&[STOP_READ]).is_some() {
            return passthrough(&boat, &args);
        }
        let Some(target) = first else { return refuse(&format!("{command} without a sandbox id")) };
        if positionals.len() > 1 {
            say(&format!("boat {command} takes one sandbox id"));
            return ExitCode::from(USAGE_ERROR);
        }
        return with_pool(&cfg, boat, |pool, _| stop(pool, &command, target, json_asked(&words)));
    }
    if let Some(flag) = globals.iter().find(|a| ["--org", "--api-url"].contains(&option_name(a))) {
        return refuse(&format!("{} {command}", option_name(flag)));
    }
    if command == "new" {
        let lessee = Lessee { owner: Some(owner()), alias: last_value(rest, "--name") };
        return with_pool(&cfg, boat, |pool, _| new(pool, rest, &lessee, json_asked(&words)));
    }
    let Some(run) = Run::parse(rest) else { return passthrough(&boat, &args) };
    with_pool(&cfg, boat, |pool, cli| run_in_pool(pool, cli, &run, json_asked(&words)))
}

/// The arguments before the command: the command's index, and whether help or a version was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Call {
    command: Option<String>,
    at: usize,
    help: bool,
}

impl Call {
    fn parse(args: &[OsString]) -> Self {
        let mut i = 0;
        let mut help = false;
        while let Some(arg) = args.get(i).map(|a| a.to_string_lossy()) {
            if !arg.starts_with('-') || arg == "-" {
                break;
            }
            help |= ["-h", "--help", "-V", "--version"].contains(&arg.as_ref());
            i += if GLOBAL_VALUE.contains(&arg.as_ref()) { 2 } else { 1 };
        }
        let command = args.get(i).map(|a| a.to_string_lossy().into_owned());
        let at = i.min(args.len());
        let help = help
            || args
                .get(at + 1..)
                .unwrap_or_default()
                .iter()
                .take_while(|a| *a != "--")
                .any(|a| a == "-h" || a == "--help");
        Self { command, at, help }
    }
}

/// The positional arguments of a command's arguments, with their index, up to `--`.
fn positionals(rest: &[OsString]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(arg) = rest.get(i) {
        let text = arg.to_string_lossy();
        if text == "--" {
            break;
        }
        if VALUE_OPTIONS.contains(&text.as_ref()) {
            i += 2;
            continue;
        }
        if !text.starts_with('-') || text == "-" {
            out.push((i, text.into_owned()));
        }
        i += 1;
    }
    out
}

fn option_name(arg: &str) -> &str {
    arg.split_once('=').map_or(arg, |(name, _)| name)
}

fn utf8(args: &[OsString]) -> Option<Vec<String>> {
    args.iter().map(|a| a.to_str().map(str::to_owned)).collect()
}

fn json_asked(words: &[String]) -> bool {
    words.iter().take_while(|a| *a != "--").any(|a| a == "--json")
}

fn last_value(args: &[String], flag: &str) -> Option<String> {
    let mut found = None;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            break;
        }
        if arg == flag {
            found = args.get(i + 1).cloned();
            i += 1;
        } else if let Some(value) = arg.strip_prefix(flag).and_then(|v| v.strip_prefix('=')) {
            found = Some(value.to_owned());
        }
        i += 1;
    }
    found.filter(|v| !v.is_empty())
}

/// Who is calling: a digest of the agent session [`SESSION_VARS`] names, or of the working
/// directory when none is set. Only the same caller hands back a lease it took.
#[must_use]
pub fn owner() -> String {
    let session = SESSION_VARS
        .iter()
        .find_map(|name| env::var(name).ok().filter(|v| !v.is_empty()).map(|v| format!("{name}={v}")));
    let key = session
        .unwrap_or_else(|| format!("cwd={}", env::current_dir().map(|d| d.display().to_string()).unwrap_or_default()));
    Sha256::digest(key.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether the process that ran this one, through any [`WRAPPERS`], runs a script from one of
/// the [`DIRECT_CALLERS`] directories. A program such as cargo or a test that a lane script started
/// is not one, so what it runs goes through the pool.
fn direct_caller() -> bool {
    let mut pid = rustix::process::getppid().map_or(0, |p| p.as_raw_nonzero().get().unsigned_abs());
    for _ in 0..ANCESTORS {
        if pid <= 1 {
            return false;
        }
        let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else { return false };
        let args: Vec<String> =
            cmdline.split(|b| *b == 0).take(2).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let runs_lane = args.iter().any(|arg| {
            !arg.starts_with('-') && DIRECT_CALLERS.iter().any(|dir| arg.contains(dir)) && Path::new(arg).is_file()
        });
        if runs_lane {
            return true;
        }
        let wraps = args
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .is_some_and(|name| WRAPPERS.iter().any(|w| name == *w));
        if !wraps {
            return false;
        }
        pid = parent_of(pid);
    }
    false
}

fn parent_of(pid: u32) -> u32 {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat.rsplit_once(')').and_then(|(_, after)| after.split_whitespace().nth(1)?.parse().ok()))
        .unwrap_or(0)
}

fn exec(cmd: &mut Command, path: &Path) -> ExitCode {
    let err = cmd.exec();
    say(&format!("cannot run {}: {err}", path.display()));
    ExitCode::from(TEMPFAIL)
}

/// Runs the real boat in the caller's own environment.
fn passthrough(boat: &Path, args: &[OsString]) -> ExitCode {
    exec(Command::new(boat).args(args), boat)
}

fn unavailable(why: &str) -> ExitCode {
    say(why);
    ExitCode::from(TEMPFAIL)
}

fn refuse(what: &str) -> ExitCode {
    say(&format!(
        "`boat {what}` is not available to agents on this machine (ADR 0041); tell the machine's owner what you \
         need and why"
    ));
    ExitCode::from(REFUSED)
}

/// Runs a command on the real boat, after turning the caller's alias for a pooled sandbox into its
/// id, refusing to start or rename a pooled sandbox, and recording the use of a pooled sandbox.
fn in_place(boat: &Path, args: &[OsString], at: usize, command: &str, positionals: &[(usize, String)]) -> ExitCode {
    let guarded = [&POOL_ONLY[..], &LESSEE_ONLY, &IN_SANDBOX].iter().any(|commands| commands.contains(&command));
    let data = open_store().and_then(|store| Ok((store.read()?, store)));
    let (data, store) = match data {
        Ok(found) => found,
        Err(why) if guarded => {
            return unavailable(&format!("cannot tell whether boat {command} names a pool sandbox: {why}"));
        }
        Err(_) => return passthrough(boat, args),
    };
    let owner = owner();
    let mut args = args.to_vec();
    let target = if command == "files" { positionals.get(1) } else { positionals.first() };
    let mut used = Vec::new();
    if command == "scp" {
        for (i, arg) in positionals {
            let Some((reference, path)) = arg.split_once(':') else { continue };
            if let Some((lease, alias)) = resolve(&data, reference, &owner) {
                if alias {
                    args[at + 1 + i] = OsString::from(format!("{}:{path}", lease.key));
                }
                used.push((reference.to_owned(), lease));
            }
        }
    } else if let Some((i, reference)) = target {
        if let Some((lease, alias)) = resolve(&data, reference, &owner) {
            if POOL_ONLY.contains(&command) {
                return refuse(&format!("{command} {reference}, a pool sandbox (`boat new` hands one out)"));
            }
            if alias {
                args[at + 1 + i] = OsString::from(&lease.key);
            }
            used.push((reference.clone(), lease));
        }
    }
    let lessee_only = LESSEE_ONLY.contains(&command);
    if used.is_empty() || !(lessee_only || IN_SANDBOX.contains(&command)) {
        return passthrough(boat, &args);
    }
    let me = Holder::me();
    let registered = store.with(|d| record(d, &used, &owner, lessee_only, me));
    let key = used.iter().map(|(_, seen)| seen.key.as_str()).collect::<Vec<_>>().join(" or ");
    match registered {
        Ok(Use::Recorded) => {}
        Ok(Use::NotYours) => return refuse(&format!("{command} {key}, a pool sandbox you hold no lease on")),
        Ok(Use::Moved) => {
            return unavailable(&format!(
                "pool sandbox {key} changed hands while boat {command} started; run it again"
            ));
        }
        Err(why) => {
            return unavailable(&format!("cannot record boat {command} on pool sandbox {key}: {why}"));
        }
    }
    passthrough(boat, &args)
}

/// Records `me` as a user of each pooled sandbox `used` names, when every reference in `used` still
/// names the sandbox and lease it named when the command was read.
fn record(d: &mut Data, used: &[(String, Lease)], owner: &str, lessee_only: bool, me: Option<Holder>) -> Use {
    if used.iter().any(|(reference, seen)| resolve(d, reference, owner).is_none_or(|(found, _)| found != *seen)) {
        return Use::Moved;
    }
    let yours = |lease: &Lease| lease.status == Status::Leased && lease.owner.as_deref() == Some(owner);
    if lessee_only && !used.iter().all(|(_, seen)| yours(seen)) {
        return Use::NotYours;
    }
    for (_, seen) in used {
        if let Some(m) = d.members.get_mut(&seen.key).filter(|m| m.status == Status::Leased) {
            m.last_active = Some(now());
            m.users.extend(me.filter(|me| !m.users.contains(me)));
        }
    }
    Use::Recorded
}

/// A pooled sandbox as a command named it: a command in it runs only while this is unchanged.
#[derive(Debug, PartialEq)]
struct Lease {
    key: String,
    status: Status,
    owner: Option<String>,
    since: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Use {
    Recorded,
    NotYours,
    Moved,
}

/// The pooled sandbox `reference` names, and whether it named it by the caller's alias.
fn resolve(data: &Data, reference: &str, owner: &str) -> Option<(Lease, bool)> {
    let m = data.find_for(reference, owner)?;
    m.id.as_ref()?;
    let alias = data.find(reference).is_none();
    Some((Lease { key: m.key(), status: m.status, owner: m.owner.clone(), since: m.since }, alias))
}

/// Runs `f` with the pool and the real boat at `boat`, called with the pool's boat config.
fn with_pool(cfg: &config::pool::Pool, boat: PathBuf, f: impl FnOnce(&Pool<'_>, &Cli) -> ExitCode) -> ExitCode {
    let found = Cli::new(boat, cfg.boat_config_home.clone()).and_then(|cli| Ok((cli, open_store()?)));
    let (cli, store) = match found {
        Ok(found) => found,
        Err(why) => return unavailable(&why),
    };
    let Some(me) = Holder::me() else {
        return unavailable("cannot read this process's start time from /proc");
    };
    f(&Pool { cfg, boat: &cli, store: &store, say: &say, me }, &cli)
}

fn new(pool: &Pool<'_>, args: &[String], lessee: &Lessee, json: bool) -> ExitCode {
    match pool.agent(args, None, pool.cfg.agent.wait_secs, None, lessee) {
        Ok(grant) => {
            announce(pool, &grant, json);
            ExitCode::SUCCESS
        }
        Err(refusal) => refused(&refusal),
    }
}

fn refused(refusal: &Refusal) -> ExitCode {
    if refusal.refused {
        say(&format!("{}; it is not available to agents on this machine (ADR 0041)", refusal.why));
        ExitCode::from(REFUSED)
    } else {
        say(&refusal.why);
        ExitCode::from(TEMPFAIL)
    }
}

fn how(grant: &Grant) -> &'static str {
    match grant.via {
        "running" => "reused a running pool sandbox",
        "resumed" => "resumed a stopped pool sandbox",
        _ => "started a new pool sandbox",
    }
}

fn announce(pool: &Pool<'_>, grant: &Grant, json: bool) {
    let shape = grant.detail.get("options").cloned().unwrap_or_default();
    if json {
        super::print_line(&json!({ "event": "created", "id": grant.id, "name": grant.name }));
        super::print_line(&json!({
            "event": "ready", "id": grant.id, "name": grant.name, "state": "running",
            "pool": { "note": how(grant), "shape": shape, "leaseUntil": grant.lease_until, "lease": grant.lease },
        }));
    } else {
        println!("{}", grant.id);
    }
    let minutes = grant.lease_until.map_or(0, |until| until.saturating_sub(now()) / 60);
    say(&format!(
        "{}: {} {}. It may hold files from earlier runs. `boat delete {}` hands it back; it is reclaimed after {minutes} \
         min, or {} min without boat commands.",
        how(grant),
        grant.id,
        grant.name,
        grant.id,
        pool.cfg.agent.lease_idle_secs / 60
    ));
}

/// Hands a pooled sandbox back, refuses a cargo-lane one, and stops, never deletes, any other.
fn stop(pool: &Pool<'_>, command: &str, target: &str, json: bool) -> ExitCode {
    let event = if command == "delete" { "deleted" } else { "stopped" };
    match pool.hand_back(target, &owner()) {
        Err(why) => unavailable(&why),
        Ok(HandBack::Released { id, retire, .. }) => {
            if json {
                super::print_line(&json!({ "id": id, "event": event, "pooled": true }));
            } else {
                println!("{id} handed back to the pool");
            }
            if retire {
                say(&format!(
                    "{id} was made with --no-env or still runs a command, so the pool deletes it rather than hand it \
                     out again"
                ));
            } else {
                say(&format!(
                    "{id} goes back to the pool for the next agent; it stops after {} min idle. Nothing is deleted.",
                    pool.cfg.hot_idle_secs / 60
                ));
            }
            ExitCode::SUCCESS
        }
        Ok(HandBack::NotHeld { id, name }) => not_held(&id, &name, event, json),
        Ok(HandBack::Running { id }) => {
            if json {
                super::print_line(&json!({ "id": id, "event": event, "pooled": true, "held": true }));
            } else {
                println!("{id} is still in a boat run");
            }
            say(&format!(
                "a `boat run` of yours holds {id} and hands it back when its command ends; nothing was changed. Stop \
                 that `boat run` to end it sooner."
            ));
            ExitCode::SUCCESS
        }
        Ok(HandBack::Cargo { name }) => refuse(&format!("{command} {name} (cargo-lane manages it)")),
        Ok(HandBack::Unknown) => stop_foreign(pool, command, event, target, json),
    }
}

fn not_held(id: &str, name: &str, event: &str, json: bool) -> ExitCode {
    if json {
        super::print_line(&json!({ "id": id, "event": event, "pooled": true, "held": false }));
    } else {
        println!("{id} is not yours to hand back");
    }
    say(&format!(
        "{id} ({name}) is a pool sandbox you hold no lease on now: your lease ended, or another agent has it; nothing \
         was changed"
    ));
    ExitCode::SUCCESS
}

fn stop_foreign(pool: &Pool<'_>, command: &str, event: &str, target: &str, json: bool) -> ExitCode {
    let Some(sandbox) = boat::info_named(pool.boat, target) else {
        say(&format!("cannot look up {target} in boat"));
        return ExitCode::FAILURE;
    };
    if protected(&sandbox.name) {
        return refuse(&format!("{command} {} (cargo-lane manages it)", sandbox.name));
    }
    if matches!(names::parse(&sandbox.name), Some(Named::Agent { .. })) {
        return not_held(&sandbox.id, &sandbox.name, event, json);
    }
    let answer = pool.boat.call(&["stop", &sandbox.id, "--json"], limit::STOP);
    if !answer.ok {
        say(&format!("boat stop {} failed: {}", sandbox.id, boat::last_error(&answer.text)));
        return ExitCode::FAILURE;
    }
    if json {
        super::print_line(&json!({ "id": target, "event": "stopped" }));
    } else {
        println!("{target} stopped");
    }
    say(&format!("{target} is not a pool sandbox; it was stopped, not deleted, and boat keeps its disk for 14 days"));
    ExitCode::SUCCESS
}

/// Whether a sandbox's name marks it as cargo-lane's.
#[must_use]
pub fn protected(name: &str) -> bool {
    matches!(names::parse(name), Some(Named::Cargo { .. }))
        || name.starts_with("cargo-lane-")
        || name.starts_with("golden-")
}

/// A `boat run`, as the pool runs it: in a pooled sandbox it holds while the command runs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    shape: Vec<String>,
    push: Option<String>,
    cwd: Option<String>,
    timeout: Option<String>,
    command: Vec<String>,
}

impl Run {
    /// Parses `boat run`'s arguments, `None` when they name no command.
    fn parse(args: &[String]) -> Option<Self> {
        let mut run = Self { shape: Vec::new(), push: None, cwd: None, timeout: None, command: Vec::new() };
        let mut i = 0;
        while let Some(arg) = args.get(i) {
            if arg == "--" {
                run.command = args[i + 1..].to_vec();
                break;
            }
            if !arg.starts_with('-') || arg == "-" {
                run.command = args[i..].to_vec();
                break;
            }
            let (name, joined) = arg.split_once('=').map_or((arg.as_str(), None), |(n, v)| (n, Some(v.to_owned())));
            let name = if name == "-e" { "--env" } else { name };
            let valued = RUN_SHAPE.contains(&name) || RUN_VALUE.contains(&name);
            if valued {
                let value = match joined {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i).cloned().unwrap_or_default()
                    }
                };
                match name {
                    "--push" => run.push = Some(value),
                    "--cwd" => run.cwd = Some(value),
                    "--timeout" => run.timeout = Some(value),
                    "--key-file" => {}
                    _ => run.shape.extend([name.to_owned(), value]),
                }
            } else if ["--no-env", "--personal"].contains(&name) {
                run.shape.push(name.to_owned());
            }
            i += 1;
        }
        (!run.command.is_empty()).then_some(run)
    }

    fn lease_secs(&self, cfg: &config::pool::Pool) -> u64 {
        self.timeout.as_deref().and_then(|t| t.parse::<u64>().ok()).map_or(cfg.agent.lease_secs, |t| t + 600)
    }
}

fn run_in_pool(pool: &Pool<'_>, boat: &Cli, run: &Run, json: bool) -> ExitCode {
    let lessee = Lessee { owner: Some(owner()), alias: None };
    let grant = match pool.agent(
        &run.shape,
        Some(run.lease_secs(pool.cfg)),
        pool.cfg.agent.wait_secs,
        Some(pool.me),
        &lessee,
    ) {
        Ok(grant) => grant,
        Err(refusal) => return refused(&refusal),
    };
    say(&format!("{}: {}; running the command there, then handing it back", how(&grant), grant.id));
    let code = run_command(boat, &grant.id, run, json);
    if let Some(lease) = &grant.lease {
        if let Err(why) = pool.release(lease, false) {
            say(&format!("could not hand {} back: {why}; the pool deletes it once this run exits", grant.id));
        }
    }
    code
}

fn run_command(boat: &Cli, id: &str, run: &Run, json: bool) -> ExitCode {
    let status = |cmd: &mut Command| cmd.status().ok().and_then(|s| s.code()).unwrap_or(1);
    let mut cwd = run.cwd.clone();
    if let Some(push) = &run.push {
        let dest = fs::canonicalize(push)
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| {
                PathBuf::from(push).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            });
        if !dest.is_empty() {
            let clear = format!("rm -rf -- '/home/user/{}'", dest.replace('\'', "'\\''"));
            let cleared = boat.command().args(["exec", id, "--timeout", "600", "--", &clear]).output();
            if !cleared.as_ref().is_ok_and(|out| out.status.success()) {
                let why = match cleared {
                    Ok(out) => boat::last_error(
                        &[out.stdout, out.stderr].map(|o| String::from_utf8_lossy(&o).into_owned()).concat(),
                    ),
                    Err(err) => err.to_string(),
                };
                say(&format!("could not remove {dest} from the sandbox before pushing, so nothing ran: {why}"));
                return ExitCode::FAILURE;
            }
            cwd.get_or_insert(dest);
        }
        let pushed = status(boat.command().args(["push", id, push]));
        if pushed != 0 {
            say("pushing the directory failed");
            return code(pushed);
        }
    }
    let mut exec = boat.command();
    exec.args(["exec", id, "--timeout", run.timeout.as_deref().unwrap_or("0")]);
    if let Some(cwd) = &cwd {
        exec.args(["--cwd", cwd]);
    }
    if json {
        exec.arg("--json");
    }
    exec.arg("--").args(&run.command);
    code(status(&mut exec))
}

fn code(status: i32) -> ExitCode {
    ExitCode::from(u8::try_from(status).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn finds_the_command_after_global_options() {
        let call = Call::parse(&os(&["--org", "acme", "--json", "new", "--type", "large"]));
        assert_eq!(call, Call { command: Some("new".into()), at: 3, help: false });
        assert!(Call::parse(&os(&["--version"])).help);
        assert!(Call::parse(&os(&["new", "--help"])).help);
        assert!(!Call::parse(&os(&["exec", "bx_1", "--", "ls", "--help"])).help);
        assert_eq!(Call::parse(&os(&[])).command, None);
    }

    #[test]
    fn positionals_skip_option_values() {
        let found = positionals(&os(&["--cwd", "build", "mine", "--json", "--", "build"]));
        assert_eq!(found, [(2, "mine".to_owned())]);
        assert_eq!(positionals(&os(&["get", "mine", "a.txt"])).len(), 3);
    }

    #[test]
    fn parses_a_run() {
        let run = Run::parse(&words(&["--type", "large", "-e", "A=1", "--push=.", "--timeout", "60", "make", "-j4"]))
            .unwrap();
        assert_eq!(run.shape, words(&["--type", "large", "--env", "A=1"]));
        assert_eq!((run.push.as_deref(), run.timeout.as_deref()), (Some("."), Some("60")));
        assert_eq!(run.command, words(&["make", "-j4"]));
        assert_eq!(Run::parse(&words(&["--", "ls", "-l"])).unwrap().command, words(&["ls", "-l"]));
        assert!(Run::parse(&words(&["--type", "large"])).is_none());
        let cfg = config::pool::Pool::default();
        assert_eq!(run.lease_secs(&cfg), 660);
        assert_eq!(Run::parse(&words(&["ls"])).unwrap().lease_secs(&cfg), cfg.agent.lease_secs);
    }

    #[test]
    fn finds_the_last_name() {
        assert_eq!(last_value(&words(&["--name", "a", "--name=b"]), "--name").as_deref(), Some("b"));
        assert_eq!(last_value(&words(&["--", "--name", "a"]), "--name"), None);
        assert_eq!(last_value(&words(&["--name="]), "--name"), None);
    }

    #[test]
    fn cargo_lane_names_are_protected() {
        assert!(protected("pool-cargo-acme--widgets-01"));
        assert!(protected("cargo-lane-run-widgets-1-2"));
        assert!(protected("golden-widgets"));
        assert!(!protected("pool-any-abcd1234-01"));
        assert!(!protected("mine"));
    }

    #[test]
    fn a_use_is_recorded_only_while_its_reference_names_the_lease_it_named() {
        use crate::pool::state::{Class, Member};
        let me = Holder::me().unwrap();
        let mut d = Data::default();
        let class = Class::Agent { shape: "abcd1234".into(), options: Vec::new() };
        let mut m = Member::pending("pool-any-abcd1234-01".into(), class, me, None);
        m.id = Some("bx_1".into());
        m.status = Status::Leased;
        m.owner = Some("a".into());
        m.alias = Some("build".into());
        d.members.insert(m.key(), m);
        let named = |d: &Data, reference: &str, owner: &str| {
            vec![(reference.to_owned(), resolve(d, reference, owner).unwrap().0)]
        };
        let (by_alias, by_id) = (named(&d, "build", "a"), named(&d, "bx_1", "a"));

        let mut same = d.clone();
        assert_eq!(record(&mut same, &by_alias, "a", true, Some(me)), Use::Recorded);
        assert_eq!(same.members["bx_1"].users, [me]);
        assert_eq!(record(&mut d.clone(), &named(&d, "bx_1", "b"), "b", true, Some(me)), Use::NotYours);

        let mut moved = d.clone();
        let m = moved.members.get_mut("bx_1").unwrap();
        m.release();
        m.status = Status::Leased;
        m.owner = Some("b".into());
        m.alias = Some("build".into());
        m.since += 1;
        for used in [&by_alias, &by_id] {
            assert_eq!(record(&mut moved, used, "a", false, Some(me)), Use::Moved);
        }
        assert!(moved.members["bx_1"].users.is_empty());

        let mut other = d.members["bx_1"].clone();
        other.id = Some("bx_2".into());
        other.name = "pool-any-abcd1234-02".into();
        other.alias = None;
        d.members.insert(other.key(), other);
        let both = [named(&d, "build", "a"), named(&d, "bx_2", "a"), named(&d, "bx_1", "a")].into_iter().flatten();
        assert_eq!(record(&mut d, &both.collect::<Vec<_>>(), "a", false, Some(me)), Use::Recorded);
        assert!(["bx_1", "bx_2"].iter().all(|key| d.members[*key].users == [me]));
    }

    #[test]
    fn the_owner_is_stable_and_short() {
        assert_eq!(owner(), owner());
        assert_eq!(owner().len(), 16);
    }
}
