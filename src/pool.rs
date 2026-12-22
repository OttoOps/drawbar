//! The machine-wide boat pool (ADR 0041): one pool of boat sandboxes for every agent on this
//! machine, with one count of the day's starts, one reaper and one retirement rule (ADR 0033).
//!
//! It holds classes of sandbox. Agent sandboxes are pooled by the shape of their `boat new`, and
//! cargo-lane's slots per repository, which keeps their warm `target/` (ADR 0019). cargo-lane's
//! one-shot sandboxes, for a run, a mutants shard or a golden build, are created for that use and
//! deleted after it (ADR 0045). A mutants batch counts its starts before its first shard, and its
//! shards draw on them. Each class keeps its own reserve against the one count ([`budget`]).
//!
//! `drawbar pool acquire`, `release`, `note` and `snapshots` are the interface for a caller outside
//! this binary, such as cargo-lane's bash: each prints one JSON object on stdout. `drawbar pool reap` is the
//! reaper, and `drawbar pool status` reports the pool.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::{Value, json};

use crate::config::{self, Location};
use crate::output;

pub mod acquire;
pub mod boat;
pub mod budget;
pub mod holder;
pub mod names;
pub mod reap;
pub mod report;
pub mod shape;
pub mod shim;
pub mod state;
pub mod time;

use boat::Boat;
use holder::Holder;
use state::Store;

/// Exit status when the pool cannot serve the request now: `EX_TEMPFAIL`.
pub const TEMPFAIL: u8 = 75;
/// Exit status for a request the pool refuses to serve at all.
pub const REFUSED: u8 = 77;
/// Exit status for a usage error.
pub const USAGE_ERROR: u8 = 2;

const USAGE: &str = "Usage: drawbar pool <command>

Commands:
  status [--json]           Report today's boat starts, each class's reserve, and every pooled sandbox
  reap [--json]             Stop idle sandboxes nobody holds and delete retired ones (ADR 0033)
  acquire agent [--group NAME] [--ttl SECS] [--wait SECS] [--holder-pid PID]
                [-- BOAT-NEW-ARGS...]
                            Hand out a sandbox of the shape BOAT-NEW-ARGS give, within the limits
                            of pool.agent and pool.agent.groups.NAME
  acquire cargo --repo OWNER/REPO --from SNAPSHOT [--prefer-create] [--avoid-id ID]
                [--avoid-slot NAME] [--wait SECS] [--ttl SECS] [--holder-pid PID]
                            Hand out one of the repository's cargo-lane slots
  acquire mutants --count N [--holder-pid PID]
                            Count N one-shot starts for a mutants batch against its reserve
  acquire oneshot --name NAME --from SNAPSHOT [--type TYPE] [--ttl SECS] [--batch TOKEN]
                  [--holder-pid PID]
                            Create a cargo-lane sandbox for one use, on a start of the cargo
                            class or one the mutants batch TOKEN counted
  release REF [--retire | --snapshot NAME]
                            End the lease or batch whose token REF is, or, by a sandbox's id or name,
                            whatever lease it has now; with --retire also delete the sandbox, and
                            with --snapshot save the one-shot sandbox of lease REF as NAME first
  note LEASE --manifest SHA256
                            Record the manifest digest cargo-lane synced into the slot LEASE holds
  snapshots                 List the snapshots the pool's boat config sees, as {\"snapshots\": [NAME...]}

acquire and release print one JSON object on stdout. acquire exits 0 with what it handed out, 75 with
{\"error\", \"retry\", \"sandbox\", \"slot\"} when the pool cannot serve it now, and 77 when it never will.
With --holder-pid, the hold ends when that process exits; without it, after the lease time.";

/// What a pool command works with.
pub struct Pool<'a> {
    /// The `[pool]` settings.
    pub cfg: &'a config::pool::Pool,
    /// The real boat CLI.
    pub boat: &'a dyn Boat,
    /// The state directory.
    pub store: &'a Store,
    /// Where progress lines go.
    pub say: &'a dyn Fn(&str),
    /// This process, which holds every record it makes for its own work.
    pub me: Holder,
}

/// Runs `drawbar pool`.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<String> = match args.into_iter().map(OsString::into_string).collect() {
        Ok(args) => args,
        Err(_) => return usage("an argument is not UTF-8"),
    };
    let Some((command, rest)) = args.split_first() else {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    };
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let parsed = match command.as_str() {
        "status" => output::Options::parse(rest.iter().map(OsString::from)).map(Command::Status),
        "reap" => output::Options::parse(rest.iter().map(OsString::from)).map(Command::Reap),
        "acquire" => acquire::Request::parse(rest).map(Command::Acquire),
        "release" => parse_release(rest),
        "note" => parse_note(rest),
        "snapshots" => match rest {
            [] => Ok(Command::Snapshots),
            [extra, ..] => Err(format!("unexpected argument '{extra}'")),
        },
        other => Err(format!("unknown pool command '{other}'")),
    };
    let command = match parsed {
        Ok(Command::Status(o) | Command::Reap(o)) if o.help => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(command) => command,
        Err(message) => return usage(&message),
    };
    let json_answer =
        matches!(command, Command::Acquire(_) | Command::Release { .. } | Command::Note { .. } | Command::Snapshots);
    let fail = |why: String, code: u8| {
        say(&why);
        if json_answer {
            print_line(&json!({ "error": why, "retry": false }));
        }
        ExitCode::from(code)
    };
    let (location, cfg) = match settings() {
        Ok(settings) => settings,
        Err(why) => return fail(why, TEMPFAIL),
    };
    let boat = match real_boat(&cfg, &location) {
        Ok(boat) => boat,
        Err(why) => return fail(why, TEMPFAIL),
    };
    let store = match open_store() {
        Ok(store) => store,
        Err(why) => return fail(why, TEMPFAIL),
    };
    let Some(me) = Holder::me() else {
        return fail("cannot read this process's start time from /proc".to_owned(), TEMPFAIL);
    };
    let pool = Pool { cfg: &cfg, boat: &boat, store: &store, say: &say, me };
    match command {
        Command::Status(options) => report::run(&pool, options.json),
        Command::Reap(options) => reap::run(&pool, options.json),
        Command::Acquire(request) => acquire::run(&pool, &request),
        Command::Release { reference, ending } => acquire::run_release(&pool, &reference, &ending),
        Command::Note { lease, manifest } => acquire::run_note(&pool, &lease, &manifest),
        Command::Snapshots => match boat::snapshots(&boat) {
            Ok(names) => {
                print_line(&json!({ "snapshots": names }));
                ExitCode::SUCCESS
            }
            Err(why) => fail(why, TEMPFAIL),
        },
    }
}

enum Command {
    Status(output::Options),
    Reap(output::Options),
    Acquire(acquire::Request),
    Release { reference: String, ending: acquire::Ending },
    Note { lease: String, manifest: String },
    Snapshots,
}

fn settings() -> Result<(Location, config::pool::Pool), String> {
    let location = crate::lane::location();
    let file = location.file.as_deref().ok_or("cannot locate the pool config")?;
    let cfg = config::load_file(file, location.home.as_deref())
        .map_err(|e| format!("cannot use {} ({e}). Fix the config before using Boat", file.display()))?;
    Ok((location, cfg.pool))
}

/// Where the real boat CLI is, as `[pool]`, install's record and `PATH` name it.
///
/// # Errors
///
/// When no real boat is found.
pub fn boat_path(cfg: &config::pool::Pool, location: &Location) -> Result<PathBuf, String> {
    boat::locate(cfg.boat.as_deref(), std::env::var_os("PATH"), location.home.as_deref())
}

/// The real boat CLI the pool calls, with the pool's boat config.
///
/// # Errors
///
/// When no real boat is found, or `pool.boat_config_home` is not private to this user.
pub fn real_boat(cfg: &config::pool::Pool, location: &Location) -> Result<boat::Cli, String> {
    boat::Cli::new(boat_path(cfg, location)?, cfg.boat_config_home.clone())
}

/// The pool's state directory, opened.
///
/// # Errors
///
/// When there is no state directory, or it cannot be made private.
pub fn open_store() -> Result<Store, String> {
    let home = crate::lane::managed_home();
    let dir = state::dir_from_lookup(|name| match (&home, name) {
        (Some(path), "HOME") => Some(path.as_os_str().to_owned()),
        (Some(_), "XDG_STATE_HOME") => None,
        _ => std::env::var_os(name),
    })
    .ok_or("neither XDG_STATE_HOME nor HOME is an absolute path")?;
    Store::open(dir)
}

fn parse_release(args: &[String]) -> Result<Command, String> {
    let mut reference = None;
    let mut ending = acquire::Ending::Release;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let next = match arg.as_str() {
            "--retire" => acquire::Ending::Retire,
            "--snapshot" => {
                let name = args.next().filter(|n| names::plain(n)).ok_or("--snapshot needs a snapshot name")?;
                acquire::Ending::Snapshot(name.clone())
            }
            flag if flag.starts_with('-') => return Err(format!("unknown argument '{flag}'")),
            name if reference.is_none() => {
                reference = Some(name.to_owned());
                continue;
            }
            extra => return Err(format!("unexpected argument '{extra}'")),
        };
        if ending != acquire::Ending::Release {
            return Err("release takes one of --retire and --snapshot".to_owned());
        }
        ending = next;
    }
    let reference = reference.ok_or("release needs the sandbox id, its pool name, or a batch token")?;
    Ok(Command::Release { reference, ending })
}

fn parse_note(args: &[String]) -> Result<Command, String> {
    let digest = |d: &str| d.len() == 64 && d.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    match args {
        [lease, flag, manifest] if flag == "--manifest" && !lease.starts_with('-') && digest(manifest) => {
            Ok(Command::Note { lease: lease.clone(), manifest: manifest.clone() })
        }
        _ => Err("note needs LEASE --manifest SHA256, the manifest's digest in lowercase hex".to_owned()),
    }
}

fn usage(message: &str) -> ExitCode {
    eprintln!("drawbar: {message} (run `drawbar pool --help`)");
    ExitCode::from(USAGE_ERROR)
}

/// Prints one progress line on stderr as `drawbar pool: <line>`.
pub fn say(line: &str) {
    let _ = writeln!(io::stderr().lock(), "drawbar pool: {line}");
}

/// Prints `value` as one line of JSON on stdout.
pub fn print_line(value: &Value) {
    let mut stdout = io::stdout().lock();
    if serde_json::to_writer(&mut stdout, value).is_ok() {
        let _ = writeln!(stdout);
    }
}
